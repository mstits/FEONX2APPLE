// SPDX-License-Identifier: MIT
//! Plan coalescing and hoists over immutable SSA positions. Adapted from
//! Ryujinx.Graphics.Shader/Translation/Optimizations/GlobalToStorage.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct Invariant {
    pub key: i32,
    pub at: usize,
    pub lo: V,
    pub hi: V,
    pub reconstruct: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Window {
    pub key: i32,
    pub at: usize,
    pub lo: V,
    pub hi: V,
    pub dynamic: Option<V>,
    pub mask: i32,
    pub min: i32,
    pub max: i32,
    pub end: i32,
    pub guarded: bool,
    pub reconstruct: bool,
    pub delta: i32,
}

pub(super) struct Access {
    pub pc: usize,
    pub path: trace::Path,
    pub window: Option<Window>,
    pub invariant: Option<Invariant>,
}

pub(super) struct Schedule {
    pub header: usize,
    pub accesses: Vec<Access>,
}

impl Trace<'_> {
    fn start(&self, block: usize) -> usize {
        let block = &self.graph.blocks[block];
        (block.start..block.end)
            .find(|&i| !matches!(self.code[i].op, op::MARK_LABEL | PHI))
            .unwrap_or(block.end)
    }

    fn end(&self, block: usize) -> usize {
        let end = self.graph.blocks[block].end;
        if end != 0
            && matches!(
                self.code[end - 1].op,
                op::BRANCH | op::BRANCH_IF_FALSE | op::BRANCH_IF_TRUE | op::RETURN | op::DISCARD
            )
        {
            end - 1
        } else {
            end
        }
    }

    // A dynamic expression with a known alignment can omit the overflow
    // guard when every member remains within one aligned interval.
    pub fn alignment(&self, dynamic: V) -> (i32, i32) {
        let graph = self.arithmetic();
        let id = graph.strip_adds(self.expressions.id(dynamic));
        let Some(inst) = self.defs.producer(self.expressions.get(id)) else {
            return (0, 0);
        };
        let factor = match inst.op {
            op::SHIFT_LEFT => inst.src[1].constant(),
            op::MULTIPLY | op::BITWISE_AND => {
                inst.src[1].constant().or_else(|| inst.src[0].constant())
            }
            _ => None,
        };
        (inst.op, factor.unwrap_or(0))
    }

    pub fn schedule(&self, enabled: bool) -> Result<Schedule> {
        let blocks = &self.graph.blocks;
        let expressions = &self.expressions;
        let mut rows = Vec::new();
        let mut accesses = Vec::new();
        for (pc, inst) in self
            .code
            .iter()
            .enumerate()
            .filter(|(_, inst)| is_global(inst))
        {
            let load = inst.op == op::LOAD;
            let vector =
                matches!(inst.op, op::LOAD | op::STORE) && inst.storage == GLOBAL && inst.count > 1;
            let width = match inst.storage {
                kind::GLOBAL_MEMORY_S8 | kind::GLOBAL_MEMORY_U8 => 1,
                kind::GLOBAL_MEMORY_S16 | kind::GLOBAL_MEMORY_U16 => 2,
                _ if vector && inst.lane == 0 => 4 * inst.count,
                _ => 4,
            };
            let path = self.path(pc)?;
            let flags = (i32::from(enabled && load && path.pure) * gmem_access::PURE)
                | (i32::from(path.raw) * gmem_access::RAW)
                | (i32::from(vector) * gmem_access::VECTOR)
                | (i32::from(load) * gmem_access::LOAD_ACCESS);
            rows.push([
                self.graph.index[pc] as i32,
                flags,
                expressions.id(inst.src[0]),
                expressions.id(inst.src[1]),
                width,
                inst.group,
                inst.lane,
            ]);
            accesses.push(Access {
                pc,
                path,
                window: None,
                invariant: None,
            });
        }
        // Fully traced descriptor accesses cannot use a pool window. In this
        // common case skip all dominator and loop planning.
        if !accesses.iter().any(|a| a.path.raw || a.path.untraced) {
            return Ok(Schedule {
                header: self.start(0),
                accesses,
            });
        }
        let mut tree = Vec::with_capacity(blocks.len() + 1);
        tree.push(blocks.len() as i32);
        tree.extend(blocks.iter().map(|b| b.dom as i32));
        let edges: Vec<_> = blocks
            .iter()
            .flat_map(|block| block.pred.iter().map(|&id| id as i32))
            .collect();
        let mut remaining = edges.as_slice();
        let predecessors = blocks
            .iter()
            .map(|block| {
                let (pred, rest) = remaining.split_at(block.pred.len());
                remaining = rest;
                pred
            })
            .collect();
        let output = gmem_access::analyze(self.arithmetic(), &tree, predecessors, &rows, enabled)
            .ok_or_else(|| anyhow!("Invalid raw global access graph"))?;
        let header = self.start(output[0].max(0) as usize);
        for &[
            member,
            anchor,
            lo,
            hi,
            dynamic,
            mask,
            min,
            max,
            end,
            count,
            hoist,
            reconstruct,
            offset,
            key,
            preheader,
            base_lo,
            base_hi,
        ] in output[1..].as_chunks::<17>().0
        {
            let reconstruct = reconstruct != 0;
            if anchor >= 0 {
                let at = if hoist >= 0 {
                    self.end(hoist as usize)
                } else {
                    accesses[anchor as usize].pc
                };
                accesses[member as usize].window = Some(Window {
                    key: anchor,
                    at,
                    lo: expressions.get(lo),
                    hi: expressions.get(hi),
                    dynamic: (dynamic != 0).then(|| expressions.get(dynamic)),
                    mask,
                    min,
                    max,
                    end,
                    guarded: count > 64,
                    reconstruct,
                    delta: offset - min,
                });
            }
            if key >= 0 {
                accesses[member as usize].invariant = Some(Invariant {
                    key,
                    at: self.end(preheader as usize),
                    lo: expressions.get(base_lo),
                    hi: expressions.get(base_hi),
                    reconstruct,
                });
            }
        }
        Ok(Schedule { header, accesses })
    }
}
