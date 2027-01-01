// SPDX-License-Identifier: MIT
//! TransformPasses from Ryujinx.Graphics.Shader/Translation/Transforms.
//! Copyright (c) Ryujinx Team and Contributors, 2026 nxnative contributors.
//!
//! Analyze the SSA graph before texture lowering. Replay local rewrites
//! afterwards, then place shared-memory fences on the final call graph.

mod helper;
#[cfg(test)]
mod integration;
mod ordering;
mod tensor;
#[cfg(test)]
mod tests;

use crate::ir::{Context, Inst, V, io, op, storage};
use crate::transform_passes::{Action, Row, Target, plan};
use anyhow::{Result, bail, ensure};
pub(crate) use helper::helper;
pub(crate) use ordering::fence;
use std::collections::{HashMap, HashSet};
pub(crate) use tensor::{STORAGE_NAMES, instruction_name};

const COMPUTE: i32 = 0;
const VERTEX: i32 = 1;
const FRAGMENT: i32 = 5;
const SPIRV: i32 = 1;
const DRAW_PARAMETERS: i32 = 1 << 4;
const SHUFFLE: i32 = 1 << 6;
const SHARED_MEMORY: i32 = 1 << 11;
const SUBGROUP: i32 = 32;

fn target(ctx: &Context) -> Target {
    Target {
        stage: ctx.defs.stage,
        language: SPIRV,
        features: ctx.features,
    }
}

// A shader's constant buffer may contain the draw parameters even if it
// never reads the corresponding built-ins. The offline accessor reports
// no host replacement for these fields and no vector indexing bug.
fn draw_parameters(code: &[Inst], target: Target) -> bool {
    code.iter().flat_map(|i| &i.src).any(|&v| {
        let V::Cbuf(0, word) = v else { return false };
        let mut row = Row {
            inst: -1,
            a: word,
            ..Row::default()
        };
        plan(std::slice::from_mut(&mut row), target) >= 0
    })
}

// A reciprocal of a biased value must preserve the bias even in shaders
// that otherwise permit contraction.
fn precision(code: &mut [Inst], target: Target) {
    const ADD: i32 = op::ADD | op::FP32;
    const DIVIDE: i32 = op::DIVIDE | op::FP32;
    if !code.iter().any(|i| i.op == DIVIDE) {
        return;
    }

    let producers: HashMap<_, _> = code
        .iter()
        .enumerate()
        .filter_map(|(i, inst)| {
            if inst.op == ADD && matches!(inst.src.get(1), Some(V::Const(_))) {
                Some((*inst.dst.first()?, i))
            } else {
                None
            }
        })
        .collect();
    for i in 0..code.len() {
        if code[i].op == DIVIDE
            && let [V::Const(bits), den @ V::Local(_)] = code[i].src[..]
            && let Some(&source) = producers.get(&den)
        {
            let mut row = Row {
                inst: DIVIDE,
                storage: ADD,
                flags: 3,
                a: bits,
                ..Row::default()
            };
            if plan(std::slice::from_mut(&mut row), target) >= 0 {
                code[source].force_precise = true;
            }
        }
    }
}

pub(crate) fn early(ctx: &mut Context) -> Result<()> {
    let target = target(ctx);
    let reduced = ctx.job["reduced"].as_bool().unwrap_or(false);
    for f in &mut ctx.functions {
        if target.stage == COMPUTE {
            tensor::prepare(&mut f.ops, ctx.defs.local)?;
        }
        match target.stage {
            VERTEX if ctx.features & DRAW_PARAMETERS == 0 && draw_parameters(&f.ops, target) => {
                ctx.features |= DRAW_PARAMETERS;
            }
            FRAGMENT if reduced => precision(&mut f.ops, target),
            _ => (),
        }
    }
    Ok(())
}

fn candidate(inst: &Inst, quad: bool) -> Option<Row> {
    // SPIR-V supports signed atomics and full-word stores natively.
    // Ignore these common operations before allocating the plan.
    let rewrite = match inst.op {
        op::STORE => matches!(
            inst.storage,
            storage::SHARED_MEMORY8 | storage::SHARED_MEMORY16
        ),
        op::SHUFFLE..=op::SHUFFLE_XOR => inst.src.len() == 3 && inst.dst.len() == 2,
        op::MATRIX_LOAD | op::MATRIX_MOVE | op::MATRIX_MULTIPLY_ADD => true,
        _ => false,
    };
    if !rewrite {
        return None;
    }
    let mut row = Row {
        inst: inst.op,
        storage: inst.storage,
        sources: inst.src.len() as i32,
        dests: inst.dst.len() as i32,
        ..Row::default()
    };
    if quad
        && matches!(inst.op, op::SHUFFLE..=op::SHUFFLE_XOR)
        && let [_, V::Const(index), V::Const(mask)] = inst.src[..]
    {
        row.flags = 7;
        row.a = index;
        row.b = mask;
    }
    Some(row)
}

fn matrix(ctx: &mut Context, inst: &Inst) -> Result<()> {
    use crate::replay::tensor::matrix_lane;
    let [dest] = inst.dst[..] else {
        bail!("Invalid matrix destination");
    };
    let lane = ctx.load(storage::INPUT, [V::Const(io::SUBGROUP_LANE_ID)]);
    let value = match (inst.op, &inst.src[..]) {
        (op::MATRIX_LOAD, [V::Const(id), V::Const(mode), addr, V::Const(matrix)]) => {
            let group = ctx.add(op::SHIFT_RIGHT_U32, [lane, V::Const(2)]);
            let thread = ctx.add(op::BITWISE_AND, [lane, V::Const(3)]);
            matrix_lane(
                ctx,
                i32::from(*mode != 0),
                group,
                thread,
                *addr,
                *id,
                *matrix,
            )
        }
        (op::MATRIX_MOVE, [src]) => matrix_lane(ctx, 2, lane, V::Undef, *src, 0, 0),
        _ => bail!("Invalid matrix sources"),
    };
    ctx.copy(dest, value);
    Ok(())
}

// Plan in pass order so helper IDs are stable, then replay in program
// order in one walk. Newly emitted shuffles are bare two-source operations
// and do not need a second lowering.
fn lower_function(ctx: &mut Context, function: usize) -> Result<()> {
    let target = target(ctx);
    let quad = target.features & SHUFFLE != 0
        && matches!(target.stage, COMPUTE | FRAGMENT)
        && !ctx.job["stage_memory"].is_array();
    let mut positions = Vec::new();
    let mut rows = Vec::new();
    for (i, inst) in ctx.functions[function].ops.iter().enumerate() {
        if let Some(row) = candidate(inst, quad) {
            positions.push(i);
            rows.push(row);
        }
    }
    let mut cursor = plan(&mut rows, target);
    if cursor < 0 {
        return Ok(());
    }

    let mut helpers = HashMap::new();
    let mut needs_valid = false;
    while cursor >= 0 {
        let index = cursor as usize;
        let row = &mut rows[index];
        if row.action == Action::Call as i32 {
            let inst = &ctx.functions[function].ops[positions[index]];
            let parameter = if row.b == 0 {
                SUBGROUP
            } else if let Some(V::Const(id)) = inst.src.first() {
                *id
            } else {
                bail!("Invalid shared memory ID");
            };
            let id = match helpers.entry((row.a, parameter)) {
                std::collections::hash_map::Entry::Occupied(e) => *e.get(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    *e.insert(helper(ctx, row.a, parameter)?)
                }
            };
            row.a = id;
        } else if row.action == Action::Quad as i32 {
            needs_valid = true;
        }
        cursor = row.next;
    }

    let code = std::mem::take(&mut ctx.functions[function].ops);
    let used: HashSet<_> = if needs_valid {
        code.iter().flat_map(|i| i.src.iter().copied()).collect()
    } else {
        HashSet::new()
    };
    ctx.ops.reserve(code.len());
    let mut edits = positions
        .into_iter()
        .zip(rows)
        .filter(|(_, row)| row.action != 0)
        .peekable();
    for (i, mut inst) in code.into_iter().enumerate() {
        if edits.peek().is_none_or(|(pos, _)| *pos != i) {
            ctx.push(inst);
            continue;
        }
        let (_, row) = edits.next().unwrap();
        if row.action == Action::Call as i32 {
            ensure!(
                inst.src.len() == (row.sources + row.b) as usize
                    && inst.dst.len() == row.dests as usize,
                "Invalid helper arity for instruction {}",
                inst.op
            );
            if row.b == 0 {
                inst.src.insert(0, V::Const(row.a));
            } else {
                inst.src[0] = V::Const(row.a);
            }
            ctx.write(op::CALL, inst.dst, inst.src);
        } else if row.action == Action::Quad as i32 {
            ctx.write(row.a, [inst.dst[0]], [inst.src[0], V::Const(row.b)]);
            if used.contains(&inst.dst[1]) {
                ctx.copy(inst.dst[1], V::Const(-1));
            }
        } else {
            matrix(ctx, &inst)?;
        }
    }
    ctx.functions[function].ops = std::mem::take(&mut ctx.ops);
    Ok(())
}

pub(crate) fn late(ctx: &mut Context) -> Result<()> {
    ensure!(
        ctx.ops.is_empty(),
        "Pending instructions at transform entry"
    );
    for f in 0..ctx.functions.len() {
        lower_function(ctx, f)?;
    }
    Ok(())
}
