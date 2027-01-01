// SPDX-License-Identifier: MIT
//! Lower the continuation scheduler and partition large RT libraries for
//! Metal visible function tables. Adapted from RayTracingDriver.cs and
//! TranslatorContext.GenerateRt in nxnative.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use super::*;
use crate::{backend, cli::Shard, ray_hit, shader_context};
use anyhow::bail;

fn schedule(rt: &Program) -> Result<Vec<i32>> {
    let bank = rt.bank()?;
    let params = [
        bank.state,
        bank.hit,
        bank.fault,
        rt.core_offset,
        WORDS,
        BIAS + rt.local_bytes,
        BIAS + rt.continuation_bytes,
    ];
    let mut jobs = Vec::with_capacity(rt.entries.len());
    let mut stages = Vec::with_capacity(rt.entries.len());
    for (e, function) in rt.functions() {
        jobs.push(ray_control::Entry {
            id: e.id,
            function: function as i32,
            stage: e.stage,
        });
        stages.push([e.id, e.owner, e.stage]);
    }
    let steps: Vec<_> = ray_control::dispatch(&jobs)
        .into_iter()
        .map(|step| [step.kind, step.id, step.value])
        .collect();
    ray_hit::driver::build(&params, &stages, &steps).context("Invalid ray scheduler plan.")
}

/// A scheduler value ID always denotes one operand, including labels shared
/// by forward and backward branches. Constant bank reads refer to c[3].
pub(super) fn driver(ctx: &mut Context) -> Result<Function> {
    const BAD: &str = "Invalid ray scheduler extent.";
    let words = schedule(ctx.rt.as_ref().context("Missing RT program")?)?;
    let Some((body, &[count, op_count])) = words.split_last_chunk::<2>() else {
        bail!(BAD)
    };
    let (values, mut code) = body
        .split_at_checked(usize::try_from(count)? * 2)
        .context(BAD)?;
    let values: Vec<_> = values
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[kind, value]| {
            Ok(match kind {
                1 => V::Const(value),
                2 => V::Cbuf(3, value),
                3 => ctx.label(),
                4 => ctx.local(),
                _ => bail!(BAD),
            })
        })
        .collect::<Result<_>>()?;
    let value = |id: i32| values.get(id as usize).copied().context(BAD);
    let mut ops = Vec::with_capacity(usize::try_from(op_count)?);
    for _ in 0..op_count {
        let (&[op, storage, dest, n], tail) = code.split_first_chunk::<4>().context(BAD)?;
        let (sources, tail) = tail.split_at_checked(n as usize).context(BAD)?;
        code = tail;
        let src = sources.iter().copied().map(value).collect::<Result<_>>()?;
        let dst = if dest < 0 {
            Vec::new()
        } else {
            vec![value(dest)?]
        };
        ops.push(Inst {
            op,
            storage,
            src,
            dst,
            ..Default::default()
        });
    }
    ensure!(code.is_empty(), BAD);
    Ok(Function {
        id: 0,
        name: "fun0".to_owned(),
        ops,
        ..Default::default()
    })
}

fn link_symbol(id: usize) -> Function {
    Function {
        name: format!("dmsh_rt_entry_{id}"),
        id: id as i32,
        ops: vec![Inst::new(op::RETURN, [], [])],
        ..Default::default()
    }
}

/// The Metal linker extracts one driver and the original entry bodies in
/// disjoint ranges. The driver refers to parameterless symbols replaced by
/// VFT calls in rt_compile. The synthetic main in each entry unit keeps all
/// of its symbols reachable for SPIRV-Cross. Helper IDs are unchanged.
///
/// Move the active IR slices into each module instead of cloning the whole
/// library for every range. Restore the complete context even on failure.
fn partition(ctx: &mut Context, ends: &[i32]) -> Result<Vec<Shard>> {
    let entries = *ends.last().context("Missing RT partition")? as usize - 1;
    let mut bodies: Vec<_> = (1..=entries)
        .map(|i| std::mem::replace(&mut ctx.functions[i], link_symbol(i)))
        .collect();
    let mut shards = Vec::with_capacity(1 + ends.len());
    let mut first = 1;
    let result = (|| -> Result<()> {
        shards.push(Shard {
            name: "driver".to_owned(),
            functions: Vec::new(),
            code: backend::emit(ctx)?,
        });
        for (batch, &end) in ends.iter().enumerate() {
            let end = end as usize;
            let mut main = Function {
                name: "fun0".to_owned(),
                ..Default::default()
            };
            let mut names = Vec::with_capacity(end - first);
            for i in first..end {
                let f = &mut ctx.functions[i];
                names.push(f.name.clone());
                std::mem::swap(&mut f.ops, &mut bodies[i - 1].ops);
                main.ops.push(Inst::new(op::CALL, [], [V::Const(f.id)]));
            }
            main.ops.push(Inst::new(op::RETURN, [], []));
            std::mem::swap(&mut main, &mut ctx.functions[0]);
            let unit = backend::emit(ctx);
            std::mem::swap(&mut main, &mut ctx.functions[0]);
            for i in first..end {
                std::mem::swap(&mut ctx.functions[i].ops, &mut bodies[i - 1].ops);
            }
            shards.push(Shard {
                name: format!("shard{batch}"),
                functions: names,
                code: unit?,
            });
            first = end;
        }
        Ok(())
    })();
    for (function, body) in ctx.functions.iter_mut().skip(1).zip(bodies) {
        *function = body;
    }
    result?;
    Ok(shards)
}

pub(crate) fn emit(ctx: &mut Context) -> Result<Vec<u32>> {
    let entries = ctx.rt.as_ref().context("Missing RT program")?.entries.len();
    let mut weights: Vec<_> = ctx
        .functions
        .iter()
        .map(|f| {
            f.ops
                .iter()
                .filter(|inst| inst.op != op::MARK_LABEL)
                .count() as i32
        })
        .collect();
    let batches = shader_context::shards(&mut weights, entries)
        .context("Invalid RT function table")? as usize;
    if weights[0] == 0 {
        let code = backend::emit(ctx)?;
        if code.get(3).is_none_or(|&bound| bound <= 0x3f_ffff) {
            return Ok(code);
        }
    }
    ctx.shards = partition(ctx, &weights[1..=batches])?;
    Ok(Vec::new())
}
