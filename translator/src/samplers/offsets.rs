// SPDX-License-Identifier: MIT
//! Lower gather offsets not accepted by SPIRV-Cross and Metal.
//! Adapted from Ryujinx.Graphics.Shader/Translation/Transforms/TexturePass.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use super::*;
use crate::texture_lower::{self, Fault, Sample};
use crate::transform_passes::{Step, TexturePlan};

const OFFSET: i32 = 64;
const OFFSETS: i32 = 128;
const ZERO: V = V::Const(0);
const STEPS: usize = 108;

fn layout(ctx: &Context, inst: &Inst, tex: Texture) -> Result<TexturePlan> {
    let separate = tex.sampler_binding >= 0;
    let indexed = ctx.resources.is_array(tex.binding, false);
    let sampler = separate && ctx.resources.is_array(tex.sampler_binding, false);
    let multiple = tex.flags & OFFSETS != 0;
    let constants = inst
        .src
        .iter()
        .take(32)
        .enumerate()
        .fold(0, |mask, (i, v)| {
            mask | (u32::from(matches!(v, V::Const(_))) << i)
        });
    // Host facts from the offline accessor. Render scale is fixed to 1,
    // coordinates are normalized and SNORM buffers are supported. Only
    // multi-offset gathers prohibit runtime offsets.
    let facts = u32::from(indexed)
        | (u32::from(sampler) << 1)
        | (u32::from(separate) << 2)
        | (u32::from(multiple) << 4)
        | (u32::from(!multiple) << 5)
        | (u32::from(ctx.defs.stage == 5) << 6);
    let sample = Sample {
        ty: tex.ty as u32,
        flags: tex.flags as u32,
        index: inst.index as u32,
        sources: inst.src.len() as u32,
        dests: inst.dst.len() as u32,
        constants,
        facts,
        ..Sample::default()
    };
    let p = match texture_lower::lower(&sample) {
        Ok(p) => p,
        Err(Fault::Sampler) => bail!("ArgumentException: Invalid sampler type \"{}\".", tex.ty),
        Err(Fault::Bounds) => {
            bail!("IndexOutOfRangeException: Index was outside the bounds of the array.")
        }
        Err(Fault::Overflow) => {
            bail!("OverflowException: Arithmetic operation resulted in an overflow.")
        }
        Err(Fault::Missing) => {
            bail!("NullReferenceException: Object reference not set to an instance of an object.")
        }
    };
    Ok(TexturePlan {
        dims: p.dims as i32,
        handles: p.handles as i32,
        normalize: p.normalize as i32,
        bias: p.bias as i32,
        bias_scale: p.bias_scale as i32,
        snorm: p.snorm as i32,
        mode: p.mode as i32,
        first: p.first as i32,
        remove: p.remove as i32,
        offsets: p.offsets as i32,
        replay: p.replay as i32,
    })
}

fn replay(ctx: &mut Context, inst: &Inst, tex: Texture, p: TexturePlan) -> Result<Vec<Inst>> {
    let mut steps = [Step::default(); STEPS];
    // SAFETY: the plan is an initialized record. The disjoint, initialized
    // array is writable through its entire capacity, including the tail.
    let n = unsafe {
        crate::transform_passes::feo_ryu_texture_steps(
            &p,
            0,
            steps.as_mut_ptr().cast(),
            STEPS as i32,
        )
    };
    let steps = steps.get(..n as usize).context("Invalid texture edits")?;
    let mut values = [V::Undef; STEPS];
    let mut args = Vec::new();
    let mut out = Vec::with_capacity(steps.len());
    let mut samples = Vec::with_capacity(4);
    for (
        i,
        &Step {
            op: command,
            a,
            b,
            c,
        },
    ) in steps.iter().enumerate()
    {
        let get = |id: i32| -> V {
            match id {
                -1 => ZERO,
                -2 => V::Const(1f32.to_bits() as i32),
                -3 => V::Const(p.bias_scale),
                n if n >= 0 => values[n as usize],
                _ => inst.src[(-4 - id) as usize],
            }
        };
        match command {
            -7 => {
                args.extend_from_slice(&inst.src[..p.first as usize]);
                args.extend_from_slice(&inst.src[(p.first + p.remove) as usize..]);
            }
            -6 => {
                let mut sampled = tex;
                sampled.flags &= !(OFFSET | OFFSETS);
                samples.push(Inst {
                    op: op::TEXTURE_SAMPLE,
                    index: if a < 0 { inst.index } else { b },
                    dst: if a < 0 {
                        inst.dst.clone()
                    } else {
                        vec![inst.dst[a as usize]]
                    },
                    src: args.clone(),
                    tex: Some(sampled),
                    ..Inst::default()
                });
            }
            -5 => args[a as usize] = get(b),
            -4 | -2 => {
                let (opcode, index, src) = if command == -4 {
                    (op::LOD, 0, args[..a as usize].to_vec())
                } else {
                    let mut src = inst.src[..p.handles as usize].to_vec();
                    src.push(get(b));
                    (op::TEXTURE_QUERY_SIZE, a, src)
                };
                values[i] = ctx.local();
                out.push(Inst {
                    index,
                    tex: Some(tex),
                    ..Inst::new(opcode, [values[i]], src)
                });
            }
            op::IS_NAN | op::CONVERT_FP32_TO_S32 | op::CONVERT_S32_TO_FP32 => {
                values[i] = value(ctx, &mut out, command, [get(a)]);
            }
            op::CONDITIONAL_SELECT => {
                values[i] = value(ctx, &mut out, command, [get(a), get(b), get(c)]);
            }
            n if n > 0 => values[i] = value(ctx, &mut out, n, [get(a), get(b)]),
            _ => bail!("Invalid Metal offset edit {command}"),
        }
    }
    // Each replacement gather was inserted before the previous one. They
    // all select W from their own adjusted coordinates and retain their
    // original component's destination, including sparse component masks.
    out.extend(samples.into_iter().rev());
    Ok(out)
}

pub(super) fn lower(ctx: &mut Context, ops: Vec<Inst>) -> Result<Vec<Inst>> {
    let mut edits = Vec::new();
    for (pc, inst) in ops.iter().enumerate() {
        if inst.op != op::TEXTURE_SAMPLE {
            continue;
        }
        let tex = inst.tex.context("Missing texture descriptor")?;
        if tex.flags & OFFSETS == 0 {
            continue;
        }
        let p = layout(ctx, inst, tex)?;
        if p.mode != 0 {
            edits.push((pc, replay(ctx, inst, tex, p)?));
        }
    }
    Ok(rewrite(ops, edits))
}
