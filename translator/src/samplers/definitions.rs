// SPDX-License-Identifier: MIT
//! Build the guarded SSA slice used by resource transformations.
//! Adapted from Ryujinx.Graphics.Shader/Translation/Optimizations/Utils.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use super::*;
use crate::opt_passes::{Definition, Input, Link};
use std::collections::HashMap;

/// Type/value encoding used by the native operand planners.
pub(crate) fn encode(value: V) -> [i32; 2] {
    match value {
        V::Arg(id) => [0, id],
        V::Const(n) => [1, n],
        V::Cbuf(slot, word) => [2, slot << 27 | word],
        V::Label(_) => [3, 0],
        V::Local(_) => [4, 0],
        V::Reg(index, kind) => [5, kind << 24 | index],
        V::Undef => [6, 0],
    }
}

pub(crate) struct Definitions<'a> {
    code: &'a [Inst],
    pub(super) graph: &'a Graph,
    producers: HashMap<V, usize>,
    labels: HashMap<V, usize>,
}

#[derive(Default)]
struct Slice {
    ids: HashMap<V, u32>,
    values: Vec<V>,
    defs: Vec<Definition>,
    inputs: Vec<Input>,
}

impl Slice {
    fn id(&mut self, v: V) -> u32 {
        *self.ids.entry(v).or_insert_with(|| {
            let [kind, value] = encode(v);
            let id = self.values.len() as u32;
            self.values.push(v);
            self.defs.push(Definition {
                kind,
                value,
                ..Definition::default()
            });
            id
        })
    }
}

impl<'a> Definitions<'a> {
    pub(crate) fn new(code: &'a [Inst], graph: &'a Graph) -> Self {
        let mut producers = HashMap::with_capacity(code.len());
        let mut labels = HashMap::with_capacity(graph.blocks.len());
        for (pc, inst) in code.iter().enumerate() {
            for &dst in &inst.dst {
                match dst {
                    V::Local(_) => {
                        producers.insert(dst, pc);
                    }
                    V::Label(_) if inst.op == op::MARK_LABEL => {
                        labels.insert(dst, graph.index[pc]);
                    }
                    _ => {}
                }
            }
        }
        Self {
            code,
            graph,
            producers,
            labels,
        }
    }

    pub(crate) fn position(&self, v: V) -> Option<usize> {
        self.producers.get(&v).copied()
    }

    pub(crate) fn producer(&self, v: V) -> Option<&'a Inst> {
        self.position(v).map(|pc| &self.code[pc])
    }

    pub(crate) fn find(&self, operand: V, block: usize, recurse: bool) -> Result<V> {
        if self.producer(operand).is_none_or(|inst| inst.op != PHI) {
            return Ok(operand);
        }
        // Planner IDs are 1-based. Reserve ID 1 for the phi being queried.
        let mut slice = Slice {
            values: vec![V::Undef],
            defs: vec![Definition::default()],
            ..Slice::default()
        };
        slice.id(operand);
        let mut links = Vec::with_capacity(self.graph.blocks.len() + 1);
        links.push(Link::default());
        let mut conditions = Vec::new();
        let node = |i: usize| (i + 1) as u32;
        for b in &self.graph.blocks {
            let mut link = Link {
                dom: if b.dom < self.graph.blocks.len() {
                    node(b.dom)
                } else {
                    0
                },
                next: b.next.map_or(0, node),
                branch: b.branch.map_or(0, node),
                ..Link::default()
            };
            if let &[prev] = b.pred.as_slice()
                && let Some(last) = self.code.get(self.graph.blocks[prev].end.wrapping_sub(1))
                && matches!(last.op, op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE)
                && let Some(&condition) = last.src.iter().find(|v| !matches!(v, V::Label(_)))
            {
                link.prev = node(prev);
                link.inst = last.op;
                link.condition = slice.id(condition);
                conditions.push(condition);
            }
            links.push(link);
        }

        // Visit phis and branch guards only. The IDs break cycles before we
        // enqueue more operands. A guard may be wrapped by a chain of copies
        // and inversions, so follow these iteratively too.
        let mut pending = vec![operand];
        pending.extend(conditions);
        while let Some(v) = pending.pop() {
            let id = slice.id(v);
            if slice.defs[id as usize].producer != 0 {
                continue;
            }
            let Some(pc) = self.position(v) else { continue };
            let inst = &self.code[pc];
            let merge = self.graph.index[pc];
            let first = slice.inputs.len() as u32;
            for (i, &src) in inst.src.iter().enumerate() {
                let value = slice.id(src);
                let block = if inst.op == PHI {
                    let pred = inst
                        .phi
                        .get(i)
                        .and_then(|label| self.labels.get(label))
                        .or_else(|| self.graph.blocks[merge].pred.get(i))
                        .context("Missing SSA predecessor")?;
                    if self.producer(src).is_some_and(|p| p.op == PHI) {
                        pending.push(src);
                    }
                    node(*pred)
                } else {
                    if i == 0 && matches!(inst.op, op::COPY | op::BITWISE_NOT | op::LOGICAL_NOT) {
                        pending.push(src);
                    }
                    0
                };
                slice.inputs.push(Input { block, value });
            }
            slice.defs[id as usize] = Definition {
                producer: id,
                inst: inst.op,
                storage: inst.storage,
                merge: if inst.op == PHI { node(merge) } else { 0 },
                first,
                count: inst.src.len() as u32,
                ..slice.defs[id as usize]
            };
        }
        // SAFETY: all slices are immutable and outlive the resolver, with
        // their exact element counts checked before narrowing.
        let value = unsafe {
            crate::opt_passes::feo_ryu_last_operation(
                links.as_ptr(),
                links.len().try_into()?,
                slice.defs.as_ptr(),
                slice.defs.len().try_into()?,
                slice.inputs.as_ptr(),
                slice.inputs.len().try_into()?,
                node(block) as i32,
                i32::from(recurse),
            )
        };
        ensure!(value > 0, "Invalid shader phi graph");
        slice
            .values
            .get(value as usize)
            .copied()
            .context("Invalid shader phi result")
    }
}
