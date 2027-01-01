// SPDX-License-Identifier: MIT
//! SharedMemoryFence from Ryujinx.Graphics.Shader/Translation/Transforms.
//! Copyright (c) Ryujinx Team and Contributors, 2026 nxnative contributors.

use super::{COMPUTE, SHARED_MEMORY, helper};
use crate::fence::{self, ATOMIC, Block, Body, ORDER, READ, WRITE};
use crate::ir::{Context, Inst, V, op, storage};
use crate::opt::Graph;
use anyhow::{Result, ensure};
use std::collections::HashMap;

fn event(inst: &Inst, functions: &HashMap<i32, i32>) -> Option<i32> {
    match inst.base() {
        op::CALL => Some(match inst.src.first() {
            Some(V::Const(id)) => functions.get(id).copied().unwrap_or(ATOMIC),
            _ => ATOMIC,
        }),
        op::BARRIER | op::GROUP_MEMORY_BARRIER | op::MEMORY_BARRIER | op::SUBGROUP_BARRIER => {
            Some(ORDER)
        }
        op::MATRIX_LOAD => Some(READ),
        opcode
            if matches!(
                inst.storage,
                storage::SHARED_MEMORY..=storage::SHARED_MEMORY16
            ) =>
        {
            match opcode {
                op::LOAD => Some(READ),
                op::STORE => Some(WRITE),
                op::ATOMIC_ADD..=op::ATOMIC_XOR => Some(ATOMIC),
                _ => None,
            }
        }
        _ => None,
    }
}

// Metal replaces the full bodies of these helpers. Model what remains
// after replacement, including HMMA reading from LDSM's shared memory.
fn effect(name: &str) -> i32 {
    match name {
        helper::FENCE_NAME => ORDER,
        n if n.starts_with("dmsh_shared_store") => WRITE,
        n if n.starts_with("dmsh_hmma") => READ,
        _ => 0,
    }
}

pub(crate) fn fence(ctx: &mut Context, own_count: usize) -> Result<()> {
    if ctx.defs.stage != COMPUTE || ctx.features & SHARED_MEMORY == 0 {
        return Ok(());
    }
    ensure!(
        own_count <= ctx.functions.len(),
        "Invalid shader function count"
    );
    // Function IDs can be sparse or negative. The fence planner uses
    // nonnegative dense indices, reserving negative numbers for effects.
    let ids = ctx
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.id, i as i32))
        .collect::<HashMap<_, _>>();
    let mut bodies = Vec::with_capacity(ctx.functions.len());
    let mut blocks = Vec::new();
    let mut events = Vec::new();
    let mut sites = Vec::new();
    for (i, f) in ctx.functions.iter().enumerate() {
        let first = i32::try_from(blocks.len())?;
        let kind = if f.ops.is_empty() { 0 } else { effect(&f.name) };
        if i < own_count || kind == 0 {
            let cfg = Graph::new(&f.ops)?;
            for b in cfg.blocks {
                let start = i32::try_from(events.len())?;
                for (offset, inst) in f.ops[b.start..b.end].iter().enumerate() {
                    if let Some(code) = event(inst, &ids) {
                        events.push(code);
                        if i < own_count {
                            sites.push((i, b.start + offset));
                        }
                    }
                }
                blocks.push(Block {
                    first: start,
                    end: i32::try_from(events.len())?,
                    next: b.next.map_or(-1, |x| x as i32),
                    branch: b.branch.map_or(-1, |x| x as i32),
                });
            }
        }
        bodies.push(Body {
            first,
            end: i32::try_from(blocks.len())?,
            kind,
        });
    }
    if sites.is_empty() {
        return Ok(());
    }
    ensure!(
        fence::valid(&bodies, &blocks, &events),
        "Invalid shader fence graph"
    );
    let mut analysis = fence::Analysis::default();
    analysis.resolve(&bodies, own_count, &blocks, &events);
    let n = analysis.plan(&bodies[..own_count], &blocks, &mut events) as usize;
    if n == 0 {
        return Ok(());
    }

    let id = helper(ctx, helper::FENCE, 0)?;
    let mut insertions = events[..n].iter().map(|&i| sites[i as usize]).peekable();
    // The planner returns unique sites in program order. A single rebuild
    // per affected function avoids repeated suffix copies in long kernels.
    while let Some(&(index, _)) = insertions.peek() {
        let code = &mut ctx.functions[index].ops;
        let mut result = Vec::with_capacity(code.len() + 1);
        for (i, inst) in code.drain(..).enumerate() {
            if insertions.next_if_eq(&(index, i)).is_some() {
                result.push(Inst::new(op::CALL, [], [V::Const(id)]));
            }
            result.push(inst);
        }
        *code = result;
    }
    Ok(())
}
