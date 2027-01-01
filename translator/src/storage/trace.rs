// SPDX-License-Identifier: MIT
//! Trace both words of global addresses through the SSA graph. Adapted from
//! Ryujinx.Graphics.Shader/Translation/Optimizations/GlobalToStorage.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;
use crate::samplers::{Definitions, encode};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Target {
    pub bank: i32,
    pub word: i32,
    pub handle: bool,
}

#[derive(Debug, Clone, Copy)]
struct Found {
    target: Target,
    offset: Option<V>,
    delta: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Spill {
    kind: i32,
    base: Option<V>,
    index: i32,
}

#[derive(Default)]
pub(super) struct Path {
    pub direct: Option<(Target, V, i32)>,
    pub targets: Vec<Target>,
    pub raw: bool,
    pub pure: bool,
    pub untraced: bool,
}

impl Path {
    fn add(&mut self, target: Target) {
        // A plain pointer in a user uniform has no size field. Only a
        // descriptor in c0/c24 or a verified bindless handle has a range.
        self.pure = false;
        if (!target.handle && !matches!(target.bank, 0 | 24))
            || (target.bank == 0 && target.word >= 0x900 / 4)
        {
            self.untraced = true;
        } else {
            self.targets.push(target);
        }
    }
}

// Build the compact arithmetic slice once. Both the bindless descriptor check
// and the unified-memory window planner consume the same address graph.
#[derive(Default)]
pub(super) struct Expressions {
    ids: HashMap<V, i32>,
    values: Vec<V>,
    pub nodes: Vec<[i32; 7]>,
}

impl Expressions {
    pub fn get(&self, id: i32) -> V {
        if id < 0 {
            V::Const(0)
        } else {
            self.values[id as usize]
        }
    }

    pub fn id(&self, value: V) -> i32 {
        self.ids.get(&value).copied().unwrap_or(0)
    }

    fn intern(&mut self, value: V) -> i32 {
        *self.ids.entry(value).or_insert_with(|| {
            self.values.push(value);
            self.values.len() as i32 - 1
        })
    }

    fn build(code: &[Inst], defs: &Definitions<'_>, graph: &Graph) -> Self {
        let mut result = Self::default();
        result.values.push(V::Undef); // slot zero is absent, separate from an undefined input
        result.nodes.push([0, 0, 0, 0, 0, 0, -1]);
        for inst in code.iter().filter(|i| is_global(i)) {
            for &v in inst.src.iter().take(2) {
                result.intern(v);
            }
        }
        while result.nodes.len() < result.values.len() {
            let value = result.values[result.nodes.len()];
            let [ty, raw] = encode(value);
            let mut row = [ty, raw, 0, 0, 0, 0, if ty == 4 { -2 } else { -1 }];
            if let Some(pc) = defs.position(value) {
                let inst = &code[pc];
                row[2] = inst.op;
                row[6] = graph.index[pc] as i32;
                let n = match inst.op {
                    op::COPY => 1,
                    op::CONDITIONAL_SELECT => 3,
                    op::ADD
                    | op::BITWISE_AND
                    | op::BITWISE_OR
                    | op::MULTIPLY
                    | op::SHIFT_LEFT
                    | op::SHIFT_RIGHT_U32
                    | op::COMPARE_LESS_U32
                    | op::COMPARE_NOT_EQUAL => 2,
                    PHI => {
                        // Phi operands may be selected by a guard. For window
                        // placement the phi result itself is still an opaque leaf.
                        for &v in &inst.src {
                            result.intern(v);
                        }
                        0
                    }
                    _ => 0,
                };
                for (j, &source) in inst.src.iter().take(n).enumerate() {
                    row[3 + j] = result.intern(source);
                }
            }
            result.nodes.push(row);
        }
        result
    }
}

pub(super) struct Trace<'a> {
    pub code: &'a [Inst],
    pub graph: &'a Graph,
    pub defs: Definitions<'a>,
    pub expressions: Expressions,
    pub ampere: bool,
    embedded: bool,
    raw_only: bool,
    spills: HashMap<Spill, Option<Found>>,
}

impl<'a> Trace<'a> {
    pub fn new(ctx: &Context, code: &'a [Inst], graph: &'a Graph) -> Result<Self> {
        let defs = Definitions::new(code, graph);
        let expressions = Expressions::build(code, &defs, graph);
        let mut trace = Self {
            code,
            graph,
            defs,
            expressions,
            ampere: ctx.ampere,
            embedded: !ctx.c1.is_empty(),
            raw_only: ctx.rt.is_some(),
            spills: HashMap::new(),
        };
        if !trace.raw_only {
            for (pc, op) in code.iter().enumerate() {
                if op.op == op::STORE
                    && let Some(key) = trace.spill(op)
                    && let Some(&value) = op.src.last()
                    && let Some(found) = trace.unique(value, None, graph.index[pc])?
                {
                    trace
                        .spills
                        .entry(key)
                        .and_modify(|entry| {
                            let Some(existing) = entry else { return };
                            if existing.target != found.target {
                                *entry = None;
                            } else if existing.offset != found.offset
                                || existing.delta != found.delta
                            {
                                existing.offset = None;
                                existing.delta = 0;
                            }
                        })
                        .or_insert(Some(found));
                }
            }
        }
        Ok(trace)
    }

    fn producer(&self, v: V, op: i32) -> Option<&'a Inst> {
        self.defs.producer(v).filter(|i| i.op == op)
    }

    fn last(&self, mut v: V, block: usize) -> Result<V> {
        for _ in 0..8 {
            v = self.defs.find(v, block, true)?;
            let Some(copy) = self.producer(v, op::COPY) else {
                break;
            };
            v = copy.src[0];
        }
        Ok(v)
    }

    fn spill(&self, inst: &Inst) -> Option<Spill> {
        if !matches!(inst.op, op::LOAD | op::STORE)
            || !matches!(inst.storage, kind::SHARED_MEMORY | kind::LOCAL_MEMORY)
        {
            return None;
        }
        let index = *inst.src.get(1)?;
        let shift = self.producer(index, op::SHIFT_RIGHT_U32);
        let amount = shift.and_then(|i| i.src[1].constant()).unwrap_or(-1);
        let source = shift.map(|i| i.src[0]);
        let sum = source.and_then(|v| self.producer(v, op::ADD));
        let left = sum.map(|i| i.src[0]);
        let right = sum.map(|i| i.src[1]);
        let ty = |v: Option<V>| v.map_or(0, |v| encode(v)[0]);
        let (base, index) = match gmem_lower::feo_ryu_gmem_spill(
            inst.storage,
            encode(index)[0],
            amount,
            ty(source),
            ty(left),
            ty(right),
        ) {
            1 => (None, index.constant()?),
            2 => (source, 0),
            3 => (right, left?.constant()?),
            4 => (left, right?.constant()?),
            _ => return None,
        };
        Some(Spill {
            kind: inst.storage,
            base,
            index,
        })
    }

    fn spilled(&self, value: V, delta: i32) -> Option<Found> {
        let spill = self.spill(self.defs.producer(value)?)?;
        let mut found = (*self.spills.get(&spill)?)?;
        found.delta = found.delta.wrapping_add(delta);
        Some(found)
    }

    pub fn arithmetic(&self) -> gmem_access::Graph<'_> {
        gmem_access::Graph {
            nodes: &self.expressions.nodes,
            ampere: self.ampere,
        }
    }

    // A shifted offset is not necessarily a bindless handle. Require the
    // matching high word and 49-bit mask, including the optional carry add.
    fn handle(&self, lo: V, hi: Option<V>, block: usize) -> Result<Option<V>> {
        let Some(hi) = hi.filter(|_| self.ampere) else {
            return Ok(None);
        };
        let Some(shift) = self.producer(lo, op::SHIFT_LEFT) else {
            return Ok(None);
        };
        if shift.src[1] != V::Const(4) {
            return Ok(None);
        }
        let handle = self.last(shift.src[0], block)?;
        let V::Cbuf(slot, word) = handle else {
            return Ok(None);
        };
        let hi = self.last(hi, block)?;
        let candidates = self
            .producer(hi, op::ADD)
            .map_or(&[][..], |i| i.src.as_slice());
        let ids = &self.expressions;
        for &candidate in std::iter::once(&hi).chain(candidates) {
            let candidate = self.last(candidate, block)?;
            if let Some([low, high]) = self.arithmetic().handle([ids.id(lo), ids.id(candidate)])
                && self.last(ids.get(low), block)? == handle
                && self.last(ids.get(high), block)? == V::Cbuf(slot, word + 1)
            {
                return Ok(Some(handle));
            }
        }
        Ok(None)
    }

    fn select(
        &self,
        inputs: [V; 2],
        hi: Option<V>,
        block: usize,
        delta: i32,
        standalone: bool,
    ) -> Result<Option<Found>> {
        let mut base = inputs;
        let mut handles = [false; 2];
        for (i, &v) in inputs
            .iter()
            .enumerate()
            .take(if standalone { 1 } else { 2 })
        {
            if let Some(handle) = self.handle(self.last(v, block)?, hi, block)? {
                base[i] = handle;
                handles[i] = true;
            }
        }
        let [ta, a] = encode(base[0]);
        let [tb, b] = if standalone { [0, 0] } else { encode(base[1]) };
        let n = gmem_lower::feo_ryu_gmem_descriptor(
            ta,
            a as u32,
            tb,
            b as u32,
            i32::from(self.embedded),
        );
        if n == 0 {
            return Ok(None);
        }
        let i = (n - 1) as usize;
        let V::Cbuf(bank, word) = base[i] else {
            return Ok(None);
        };
        Ok(Some(Found {
            target: Target {
                bank,
                word,
                handle: handles[i],
            },
            // Keep a shifted operand as-is whenever it is the offset.
            offset: Some(inputs[1 - i]),
            delta,
        }))
    }

    fn unique(&self, lo: V, hi: Option<V>, block: usize) -> Result<Option<Found>> {
        if self.raw_only {
            return Ok(None);
        }
        let value = self.last(lo, block)?;
        if let Some(result) = self.select([value, V::Const(0)], hi, block, 0, true)? {
            return Ok(Some(result));
        }
        let Some(mut add) = self.producer(value, op::ADD) else {
            return Ok(self.spilled(value, 0));
        };
        let mut delta = 0;
        if let Some((base, k)) = plus_constant(add) {
            let base = self.last(base, block)?;
            if let Some(found) = self.select([base, V::Const(k)], hi, block, 0, true)? {
                return Ok(Some(found));
            }
            let Some(inner) = self.producer(base, op::ADD) else {
                return Ok(self.spilled(base, k));
            };
            add = inner;
            delta = k;
        }
        self.select([add.src[0], add.src[1]], hi, block, delta, false)
    }

    pub fn path(&self, pc: usize) -> Result<Path> {
        let inst = &self.code[pc];
        let block = self.graph.index[pc];
        let (lo, hi) = (inst.src[0], inst.src[1]);
        let unique = self.unique(lo, Some(hi), block)?;
        let mut path = Path {
            raw: unique.is_none(),
            pure: unique.is_none(),
            ..Path::default()
        };
        if let Some(Found {
            target,
            offset: Some(offset),
            delta,
        }) = unique
        {
            path.direct = Some((target, offset, delta));
            return Ok(path);
        }
        if self.raw_only {
            return Ok(path);
        }

        let base = self
            .producer(lo, op::ADD)
            .and_then(plus_constant)
            .map_or(lo, |v| v.0);
        let Some(_) = self.producer(base, PHI) else {
            if let Some(found) = unique {
                path.add(found.target);
            }
            return Ok(path);
        };
        // A phi can loop back to itself. Visit each merge once, following
        // incoming values in predecessor order to preserve guard semantics.
        let mut pending = VecDeque::from([base]);
        let mut visited = HashSet::from([base]);
        while let Some(v) = pending.pop_front() {
            let position = self.defs.position(v).unwrap();
            let phi = &self.code[position];
            let pred = &self.graph.blocks[self.graph.index[position]].pred;
            ensure!(
                phi.src.len() == pred.len(),
                "Global address phi predecessor count mismatch"
            );
            for (&source, &owner) in phi.src.iter().zip(pred) {
                if let Some(found) = self.unique(source, None, owner)? {
                    path.add(found.target);
                } else if self.producer(source, PHI).is_some() {
                    if visited.insert(source) {
                        pending.push_back(source);
                    }
                } else {
                    path.untraced = true;
                }
            }
        }
        path.targets
            .sort_unstable_by_key(|t| (t.word, t.handle, t.bank));
        path.targets.dedup();
        Ok(path)
    }
}

fn plus_constant(add: &Inst) -> Option<(V, i32)> {
    match add.src.as_slice() {
        &[base @ V::Local(_), V::Const(k)] | &[V::Const(k), base @ V::Local(_)] => Some((base, k)),
        _ => None,
    }
}
