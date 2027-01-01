// SPDX-License-Identifier: MIT
//! Offline translator pass ordering, adapted from Ryujinx.Graphics.Shader's
//! Translation/{Translator,TranslatorContext,Optimizations/DoubleToFloat}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::{
    backend, cli, control, decode_native, geometry, hoist,
    ir::{Context, V, op},
    ir_ops, opt, ray, registers, replay, resources, samplers, stage, storage, transforms,
};
use anyhow::{Result, ensure};
use serde_json::Value;

const LOCAL_MEMORY: i32 = 1 << 10;
const SHARED_MEMORY: i32 = 1 << 11;
const FRAG_COORD_XY: i32 = 1 << 1;

/// Each attempt starts from the same code, including the metadata retry and
/// the independent vertex reader. Reusing a previous IR would retain stale
/// descriptor decisions and duplicate the compute-stage lowering.
pub(crate) fn translate(
    job: &Value,
    code: &[u8],
    queries: cli::Queries,
    reader: bool,
) -> Result<(Context, Vec<u32>)> {
    let c1 = cli::constants(job)?;
    let rt = ray::Program::parse(job)?;
    let defs = stage::parse(job, code)?;
    let ampere = job["arch"] == "sm86";
    let decoded = decode_native::decode(
        code,
        defs.header_size as u64,
        &c1,
        defs.stage,
        &defs.output_words,
        ampere,
        rt.as_ref().map(|program| program.addresses.as_slice()),
    )?;
    let resources = resources::Resources::new(defs.stage, rt.is_some(), defs.geometry);
    let mut ctx = Context {
        job: job.clone(),
        queries,
        resources,
        rt,
        c1,
        ampere,
        softfloat64: job["softfloat64"] == true,
        frag_out_map: defs.omap,
        defs,
        features: decoded.features,
        clip_distances: decoded.clip_distances,
        indexing: decoded.indexing,
        explicit_inputs: decoded.inputs.iter().fold(0_u32, |mask, &bit| {
            mask | 1_u32.wrapping_shl(bit as u32 / 4)
        }),
        outputs: decoded.output_mask(),
        ..Context::default()
    };
    for &(byte, count) in &decoded.missing {
        for i in 0..count {
            let offset = byte.wrapping_add(i.wrapping_mul(4));
            ctx.notes.push(format!(
                "c1 read out of bounds +{offset:X} (c1 length {})",
                ctx.c1.len()
            ));
        }
    }

    if ctx.defs.geometry && !reader {
        geometry::prepare(&mut ctx, &decoded)?;
    }
    if reader {
        ensure!(
            ctx.defs.geometry,
            "A vertex reader requires capture outputs"
        );
        geometry::reader(&mut ctx, &decoded)?;
    } else {
        if ctx.rt.is_some() {
            ray::validate(&mut ctx, &decoded)?;
        } else if ctx.features & LOCAL_MEMORY != 0 {
            ctx.resources.memory(0, ctx.defs.lmem);
        }
        if ctx.defs.stage == 0 && ctx.features & SHARED_MEMORY != 0 {
            ctx.resources.memory(1, ctx.defs.shared);
        }
        replay::prepare(&mut ctx, &decoded)?;
        control::emit(&mut ctx, &decoded)?;
        if ctx.rt.is_some() {
            ray::lower(&mut ctx, &decoded)?;
        } else {
            registers::fix_calls(&mut ctx.functions)?;
        }
        transform(&mut ctx)?;
    }
    resources::finalize(&mut ctx)?;
    ctx.uses_frag_coord = ctx.features & FRAG_COORD_XY != 0;
    if job["stage"] == "cs"
        && !reader
        && ctx.rt.is_none()
        && !ctx.defs.geometry
        && job["mesh_stage"].is_null()
        && job["local"].is_array()
    {
        hoist::extract(&mut ctx);
    }
    backend::io_notes(&mut ctx);
    let words = if ctx.rt.is_some() {
        ray::emit(&mut ctx)?
    } else {
        backend::emit(&ctx)?
    };
    Ok((ctx, words))
}

fn transform(ctx: &mut Context) -> Result<()> {
    let own_count = ctx
        .functions
        .iter()
        .take_while(|function| function.id >= 0)
        .count();
    opt::ssa(ctx)?;
    if ctx.rt.is_some() {
        // The hit-context proof consumes every function's SSA graph. It
        // must see the graph before per-function optimizations remove uses.
        ray::hit(ctx)?;
    }
    opt::prepare(ctx)?;
    samplers::spills(ctx)?;
    storage::lower(ctx)?;
    samplers::bind(ctx)?;
    if ctx.softfloat64 {
        lower_double(ctx, own_count)?;
    }
    opt::late(ctx)?;
    transforms::early(ctx)?;
    samplers::lower(ctx)?;
    transforms::late(ctx)?;
    if ctx.defs.geometry {
        geometry::lower(ctx)?;
    }
    transforms::fence(ctx, own_count)?;
    opt::finish(ctx)
}

fn lower_double(ctx: &mut Context, own_count: usize) -> Result<()> {
    for index in 0..own_count {
        let mut code = std::mem::take(&mut ctx.functions[index].ops);
        for inst in &mut code {
            match inst.op {
                op::PACK_DOUBLE2X32 => {
                    ensure!(inst.src.len() == 2, "Invalid double pack");
                    let id = transforms::helper(ctx, 1, 0)?;
                    inst.op = op::CALL;
                    inst.src.insert(0, V::Const(id));
                }
                op::UNPACK_DOUBLE2X32 => {
                    ensure!(
                        inst.dst.len() == 1 && inst.src.len() == 1 && (0..2).contains(&inst.index),
                        "Invalid double unpack"
                    );
                    let id = transforms::helper(ctx, 2, 0)?;
                    inst.op = op::CALL;
                    inst.src.insert(0, V::Const(id));
                    inst.dst.insert(1 - inst.index as usize, ctx.local());
                    inst.index = 0;
                }
                _ => inst.op = ir_ops::lower_double(inst.op),
            }
        }
        ctx.functions[index].ops = code;
    }
    Ok(())
}
