// SPDX-License-Identifier: MIT
//! Shader optimization on the native register IR. Adapted from
//! Ryujinx.Graphics.Shader/Translation/Optimizations/Optimizer.cs.
//! Copyright (c) Ryujinx Team and Contributors and 2026 seedds.

mod algebra;
mod graph;
mod patterns;
mod special;

use crate::ir::*;
use crate::opt_copy as policy;
use anyhow::{Result, anyhow, bail, ensure};
pub(crate) use graph::{Graph, ssa};
use std::collections::HashMap;

const PHI: i32 = -1;

fn facts(value: V) -> (i32, i32) {
    match value {
        V::Arg(n) => (0, n),
        V::Const(n) => (1, n),
        V::Cbuf(slot, word) => (2, slot << 27 | word),
        V::Label(n) => (3, n),
        V::Local(_) => (4, 0),
        V::Reg(index, bank) => (5, bank << 24 | index),
        V::Undef => (6, 0),
    }
}

fn opcode(inst: &Inst) -> usize {
    match inst.op {
        PHI => policy::PHI,
        _ if inst.base() < op::COUNT => inst.base() as usize,
        _ => 0,
    }
}

fn copy(inst: &mut Inst, source: V) {
    *inst = Inst::new(op::COPY, std::mem::take(&mut inst.dst), [source]);
}

#[derive(Clone, Copy, Default)]
struct Definition {
    // Zero is absent. usize::MAX marks a mutable helper temporary.
    site: usize,
    uses: usize,
    last: usize,
}

impl Definition {
    fn write(&mut self, site: usize) {
        self.site = if self.site == 0 { site } else { usize::MAX };
    }
}

// Local IDs are allocated monotonically. Index the common contiguous range
// directly and retain a sparse table for distant IDs introduced by later
// passes. Neither allocation scales with another function's ID range.
struct Defs {
    base: i32,
    dense: Vec<Definition>,
    sparse: HashMap<V, Definition>,
}

impl Defs {
    fn new(code: &[Inst]) -> Self {
        let mut base = i32::MAX;
        let mut end = i32::MIN;
        for inst in code {
            for &dst in &inst.dst {
                if let V::Local(n) = dst {
                    base = base.min(n);
                    end = end.max(n);
                }
            }
        }
        let size = if base > end {
            0
        } else {
            (base.abs_diff(end) as usize + 1).min(2 * code.len())
        };
        let mut defs = Self {
            base,
            dense: vec![Definition::default(); size],
            sparse: HashMap::new(),
        };
        for (i, inst) in code.iter().enumerate() {
            for &dst in &inst.dst {
                if let V::Local(n) = dst
                    && let Some(cell) = defs.dense.get_mut(n.wrapping_sub(base) as usize)
                {
                    cell.write(i + 1);
                } else if matches!(dst, V::Local(_) | V::Arg(_)) {
                    defs.sparse.entry(dst).or_default().write(i + 1);
                }
            }
        }
        for (i, inst) in code.iter().enumerate() {
            for &src in &inst.src {
                if let V::Local(n) = src
                    && let Some(d) = defs
                        .dense
                        .get_mut(n.wrapping_sub(base) as usize)
                        .or_else(|| defs.sparse.get_mut(&src))
                    && d.last != i + 1
                {
                    d.last = i + 1;
                    d.uses += 1;
                }
            }
        }
        defs
    }

    fn lookup(&self, v: V) -> Option<&Definition> {
        let V::Local(n) = v else { return None };
        self.dense
            .get(n.wrapping_sub(self.base) as usize)
            .or_else(|| self.sparse.get(&v))
    }

    fn index(&self, v: V) -> Option<usize> {
        let site = self.lookup(v)?.site;
        if site == usize::MAX {
            None
        } else {
            site.checked_sub(1)
        }
    }

    fn producer<'a>(&self, code: &'a [Inst], v: V) -> Option<&'a Inst> {
        code.get(self.index(v)?)
    }

    fn uses(&self, v: V) -> usize {
        self.lookup(v).map_or(0, |d| d.uses)
    }

    fn immutable(&self, v: V) -> bool {
        match v {
            V::Local(_) => self.index(v).is_some(),
            V::Arg(_) => !self.sparse.contains_key(&v),
            V::Reg(..) => false,
            _ => true,
        }
    }

    fn external(&self, inst: &Inst) -> bool {
        inst.dst.is_empty()
            || inst
                .dst
                .iter()
                .any(|&v| v != V::Undef && self.index(v).is_none())
    }

    fn decision(&self, inst: &Inst, live: bool) -> policy::Decision {
        let mut state = 0;
        if self.external(inst) {
            state |= policy::EXTERNAL_OR_EMPTY;
        }
        if live {
            state |= policy::LIVE;
        }
        if inst.op != PHI && inst.op != inst.base() {
            state |= policy::QUALIFIED;
        }
        policy::decide(opcode(inst), state)
    }

    /// Start at externally observable effects and retain all of their inputs.
    /// The worklist can discard a dead recurrence as a unit and does not use
    /// the call stack for long chains or cyclic phis.
    fn live(&self, code: &[Inst]) -> Vec<bool> {
        let mut pending = Vec::new();
        let mut live = vec![false; code.len()];
        for (i, inst) in code.iter().enumerate() {
            if self.decision(inst, false).flags & policy::REMOVE == 0
                || matches!(
                    inst.op,
                    op::TTU_STEP
                        | op::RAY_QUERY_TRACE
                        | op::RAY_QUERY_INIT
                        | op::RAY_QUERY_PROCEED
                        | op::RAY_QUERY_CONFIRM
                        | op::RAY_QUERY_TERMINATE
                )
            {
                live[i] = true;
                pending.push(i);
            }
        }
        while let Some(index) = pending.pop() {
            for &v in &code[index].src {
                if let Some(i) = self.index(v)
                    && !live[i]
                {
                    live[i] = true;
                    pending.push(i);
                }
            }
        }
        live
    }
}

fn optimize(ctx: &mut Context, code: &mut Vec<Inst>) -> Result<()> {
    loop {
        let mut changed = algebra::rewrite(ctx, code)?;
        changed |= patterns::float(code)?;
        changed |= graph::prune(code)?;
        if !changed {
            return Ok(());
        }
    }
}

pub(crate) fn prepare(ctx: &mut Context) -> Result<()> {
    for index in 0..ctx.functions.len() {
        let mut code = std::mem::take(&mut ctx.functions[index].ops);
        crate::replay::expand_deferred(ctx, &mut code)?;
        patterns::xmad(ctx, &mut code)?;
        optimize(ctx, &mut code)?;
        if code.iter().any(|inst| matches!(inst.op, op::SAM | op::RAM)) {
            special::sample_mask(ctx, &mut code)?;
            optimize(ctx, &mut code)?;
        }
        if ctx.features & (1 << 14) != 0 {
            if special::cbe(ctx, &mut code, true)? {
                optimize(ctx, &mut code)?;
            }
            special::cbe(ctx, &mut code, false)?;
            optimize(ctx, &mut code)?;
        }
        ctx.functions[index].ops = code;
    }
    Ok(())
}

/// Run the final fold after binding analysis, before the texture transform
/// emits fixed-offset reads used for resource reflection.
pub(crate) fn late(ctx: &mut Context) -> Result<()> {
    for index in 0..ctx.functions.len() {
        let mut code = std::mem::take(&mut ctx.functions[index].ops);
        if ctx.defs.stage == 5 {
            patterns::fragment(&mut code)?;
        }
        optimize(ctx, &mut code)?;
        ctx.functions[index].ops = code;
    }
    Ok(())
}

pub(crate) fn finish(ctx: &mut Context) -> Result<()> {
    for index in 0..ctx.functions.len() {
        let mut code = std::mem::take(&mut ctx.functions[index].ops);
        graph::remove_phis(ctx, &mut code)?;
        ctx.functions[index].ops = code;
    }
    Ok(())
}

#[cfg(test)]
mod differential;
#[cfg(test)]
pub(crate) use differential::execute_test;
#[cfg(test)]
mod tests;
