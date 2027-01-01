// SPDX-License-Identifier: MIT
//! Replay the ordered source and destination plans produced by emit_texture.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit{Texture,Surface,AmpereMem}.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;

const BINDLESS: i32 = 1;
const LOD_LEVEL: i32 = 1 << 5;
const ROW_WRAP: i32 = 1 << 9;
const ATOMIC_METAL: i32 = 1 << 23;
const BUFFER: i32 = 2;
const TEXTURE_2D: i32 = 3;
const DEFAULT_SLOT: i32 = -1;
const METADATA_SET: i32 = -2;

// Texture instructions can overwrite a register that supplies multiple
// coordinates. Snapshot every physical read before writing destinations.
// A selector beyond RZ denotes a literal zero with no register read.
fn read(ctx: &mut Ctx, selector: i32) -> V {
    if selector == 0xffff {
        return V::Const(0);
    }
    let kind = if selector >= 256 { 3 } else { 1 };
    ctx.add(op::COPY, [reg(selector & 255, kind)])
}

fn bind(ctx: &mut Ctx, inst: i32, tex: &mut Texture) {
    if tex.flags & BINDLESS == 0 && tex.set != METADATA_SET {
        tex.binding = ctx.resources.texture(
            inst,
            tex.ty,
            tex.format,
            tex.flags,
            tex.cbuf_slot,
            tex.handle,
            1,
            false,
        );
    }
}

fn query_name(query: i32) -> String {
    match query {
        1 => "TexHeaderDimension",
        2 => "TexHeaderTextureType",
        5 => "TexHeaderSamplerPos",
        16 => "TexSamplerFilter",
        18 => "TexSamplerLod",
        20 => "TexSamplerWrap",
        22 => "TexSamplerBorderColor",
        _ => return query.to_string(),
    }
    .into()
}

// Source commands are issued in hardware order. Destination indices in the
// commands reorder packed offsets, array layers, derivatives and comparisons.
fn texture_sources(
    ctx: &mut Ctx,
    commands: &[i32],
    tex: &mut Texture,
    uniform: Option<V>,
    count: usize,
) -> Result<Vec<V>> {
    let mut args = vec![V::Undef; count];
    let mut length = count;
    let mut packed = [V::Undef; 2];
    for &cmd in commands {
        let action = cmd >> 24;
        let index = ((cmd >> 16) & 255) as usize;
        let arg = cmd & 65535;
        match action {
            0 => {
                let value = read(ctx, arg);
                if index != 255 {
                    args[index] = value;
                }
            }
            1 => args[index] = V::Const(arg),
            2 | 3 => packed[(action - 2) as usize] = read(ctx, arg),
            4 | 5 => {
                let value = packed[(action - 4) as usize];
                args[index] = ctx.add(
                    op::BITFIELD_EXTRACT_S32,
                    [value, V::Const(arg & 255), V::Const(arg >> 8)],
                );
            }
            6 => args[index] = ctx.add(op::BITWISE_AND, [packed[0], V::Const(65535)]),
            7 => args[index] = uniform.ok_or_else(|| anyhow!("Missing uniform handle."))?,
            8 => {
                let meta = ctx.query_texture_metadata_slot(tex.handle, tex.cbuf_slot)?;
                if meta >= 0 {
                    tex.set = METADATA_SET;
                    tex.binding = meta;
                    tex.ty = TEXTURE_2D;
                } else {
                    tex.ty = ctx.query_sampler_type(tex.handle, tex.cbuf_slot)?;
                }
            }
            9 => {
                // A linear read defaults to 2D rows. A known buffer drops
                // the padding coordinate and level. Ampere probes in two
                // steps, before the final zero operands have been written.
                if tex.ty == index as i32
                    && ctx.query_sampler_type(tex.handle, DEFAULT_SLOT)? == BUFFER
                {
                    length -= (arg >> 8) as usize;
                    tex.ty = arg & 255;
                    tex.flags &= !ROW_WRAP;
                    if tex.ty == BUFFER {
                        tex.flags &= !LOD_LEVEL;
                    }
                }
            }
            10 => {
                if tex.flags & ROW_WRAP != 0 {
                    ctx.record_texel_fetch_1d(tex.handle);
                }
            }
            _ => bail!("Invalid texture source command."),
        }
    }
    args.truncate(length);
    Ok(args)
}

fn texture(
    ctx: &mut Ctx,
    op: &Op,
    plan: &[i32],
    handle: i32,
    slot: i32,
    uniform: Option<V>,
) -> Result<()> {
    let inst = plan[0];
    let mut tex = Texture {
        ty: plan[1],
        flags: plan[2],
        cbuf_slot: slot,
        handle,
        ..Default::default()
    };
    let (commands, output) = plan[8..].split_at(plan[6] as usize);
    let args = texture_sources(ctx, commands, &mut tex, uniform, plan[5] as usize)?;
    if inst < 0 {
        if op.ampere {
            return Err(afail(op, format_args!("TXQ query {}", plan[4])));
        }
        ctx.note(format!(
            "Invalid or unsupported query type \"{}\".",
            query_name(plan[4])
        ));
        return Ok(());
    }
    bind(ctx, inst, &mut tex);
    let (dests, writes) = output.split_at(plan[7] as usize);
    let mut results = [V::Undef; 4];
    let results = &mut results[..dests.len()];
    for (&target, result) in dests.iter().zip(results.iter_mut()) {
        *result = if target & 256 != 0 {
            ctx.local()
        } else {
            gpr(target & 255)
        };
        if inst == op::TEXTURE_SAMPLE {
            continue;
        }
        let component = target >> 9;
        if component == -2 {
            ctx.write(op::COMMENT, [], []);
        }
        // Unsupported TMML z/w and absent query channels read as zero.
        let value = if component < 0 {
            V::Const(0)
        } else {
            let value = ctx.local();
            ctx.push(Inst {
                tex: Some(tex),
                index: component,
                ..Inst::new(inst, [value], args.clone())
            });
            if inst == op::LOD {
                // TMML returns signed fixed point with eight fraction bits.
                let scaled = ctx.add(
                    op::MULTIPLY | op::FP32,
                    [value, V::Const(256f32.to_bits() as i32)],
                );
                ctx.add(op::CONVERT_FP32_TO_S32, [scaled])
            } else {
                value
            }
        };
        ctx.copy(*result, value);
    }
    if inst == op::TEXTURE_SAMPLE {
        ctx.push(Inst {
            tex: Some(tex),
            index: plan[4],
            ..Inst::new(inst, results.to_vec(), args)
        });
    }
    // Compact Maxwell and Ampere instructions may split results between
    // register ranges. A lone half is packed with a zero in the high lane.
    let lane = |i: usize| results.get(i).copied().unwrap_or(V::Const(0));
    for &write in writes {
        let index = (write >> 16) as usize;
        let mut value = lane(index);
        if write & 512 != 0 {
            value = ctx.add(op::PACK_HALF2X16, [value, lane(index + 1)]);
        }
        if write & 256 == 0 {
            ctx.copy(gpr(write & 255), value);
        }
    }
    Ok(())
}

fn validate_atomic(mode: i32, details: i32) -> Result<()> {
    match mode {
        1 => bail!("Metal image atomics require a 32-bit integer source size."),
        2 => {
            let name = |values: &[&str], i: i32| {
                values
                    .get(i as usize)
                    .map_or_else(|| i.to_string(), |s| (*s).to_owned())
            };
            let op = name(
                &[
                    "Add", "Min", "Max", "Inc", "Dec", "And", "Or", "Xor", "Exch",
                ],
                details >> 8,
            );
            let dim = name(
                &["_1d", "_1dBuffer", "_1dArray", "_2d", "_2dArray", "_3d"],
                details & 255,
            );
            bail!(
                "Metal 64-bit image atomics: only a 2D / 2D-array / 3D U64 max or min with no result ({op}, {dim})."
            );
        }
        _ => Ok(()),
    }
}

fn surface(ctx: &mut Ctx, p: &[i32], handle: i32, slot: i32, forced: Option<i32>) -> Result<()> {
    let inst = p[0];
    let mut tex = Texture {
        ty: p[1],
        flags: p[2],
        handle,
        cbuf_slot: slot,
        ..Default::default()
    };
    let bindless = p[8] != 0;
    let tracing = ctx.rt.is_some();
    if inst == op::IMAGE_LOAD {
        ensure!(
            !tracing,
            "RT surface loads require a separately defined typed image-load contract."
        );
        if p[5] == 255 {
            return Ok(());
        }
    }
    if inst == op::IMAGE_STORE && tracing && !bindless && forced.is_none() {
        ensure!(
            p[7] != 0,
            "RT surface stores support only bound, formatted R/RG/RGBA operations."
        );
        return crate::ray::formatted_store(ctx, handle, slot, |ctx, format| {
            surface(ctx, p, handle, slot, Some(format))
        });
    }
    let atomic = inst == op::IMAGE_ATOMIC;
    if atomic {
        validate_atomic(p[11], p[12])?;
        tex.flags |= ATOMIC_METAL;
    }
    if tex.ty == 0 {
        ensure!(
            !(tracing && inst == op::IMAGE_STORE),
            "RT formatted image store has an unsupported surface dimension."
        );
        ctx.note(if !atomic {
            "Invalid image store sampler type."
        } else if p[5] < 0 {
            "Invalid image reduction sampler type."
        } else {
            "Invalid image atomic sampler type."
        });
        return Ok(());
    }

    // Atomics read the descriptor before their data, stores after. For
    // byte-addressed operations shift just X, skipping any handle prefix.
    let len = p[6] as usize + usize::from(atomic && p[11] == 3);
    let mut args = Vec::with_capacity(len);
    for &cmd in &p[14..] {
        if cmd == -1 {
            tex.format = match p[3] {
                format if format >= 0 => format,
                _ if bindless => 0,
                -1 => match forced {
                    Some(format) => format,
                    None => crate::samplers::format(ctx, handle, slot, inst, tex.flags)?,
                },
                format if slot != DEFAULT_SLOT => -format,
                _ => crate::samplers::format(ctx, handle, DEFAULT_SLOT, inst, tex.flags)?,
            };
        } else if cmd < 0 {
            let index = p[8] as usize;
            args[index] = ctx.add(op::SHIFT_RIGHT_S32, [args[index], V::Const(-2 - cmd)]);
        } else if args.len() < len {
            args.push(read(ctx, cmd));
        }
    }
    bind(ctx, inst, &mut tex);
    match inst {
        op::IMAGE_LOAD => {
            let dests: Vec<_> = (0..p[9]).map(|i| gpr(p[5] + i)).collect();
            let first = gpr(p[5]);
            ctx.push(Inst {
                tex: Some(tex),
                index: p[4],
                ..Inst::new(inst, dests, args)
            });
            if p[10] != 0 {
                let extended = if p[10] > 0 {
                    ctx.add(op::BITWISE_AND, [first, V::Const(p[10])])
                } else {
                    ctx.add(
                        op::BITFIELD_EXTRACT_S32,
                        [first, V::Const(0), V::Const(-p[10])],
                    )
                };
                ctx.copy(first, extended);
            }
        }
        op::IMAGE_STORE => ctx.push(Inst {
            tex: Some(tex),
            ..Inst::new(inst, [], args)
        }),
        op::IMAGE_ATOMIC => {
            let result = ctx.local();
            ctx.push(Inst {
                tex: Some(tex),
                ..Inst::new(inst, [result], args)
            });
            if p[5] >= 0 {
                ctx.copy(gpr(p[5]), result);
            }
        }
        _ => bail!("Invalid surface instruction."),
    }
    Ok(())
}

fn ampere_handle(ctx: &mut Ctx, op: &Op, bank: i32, offset: i32) -> Result<(i32, i32)> {
    if bank < 0 {
        return Ok((0, DEFAULT_SLOT));
    }
    let (bank, offset) = amp::map_c0(ctx, bank, offset).map_err(|e| afail(op, e))?;
    Ok((offset >> 2, if bank == 2 { DEFAULT_SLOT } else { bank }))
}

pub(super) fn emit(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    match op.emitter {
        "EmitTexturePlan" => {
            if plan.len() == 1 {
                if plan[0] < 0 {
                    ctx.note(if plan[0] == -1 {
                        "Invalid texture sampler type."
                    } else {
                        "Invalid texel fetch sampler type."
                    });
                }
                return Ok(());
            }
            texture(ctx, op, plan, plan[3], DEFAULT_SLOT, None)
        }
        "EmitSurfacePlan" => surface(ctx, plan, plan[13], DEFAULT_SLOT, None),
        "AApplyTexture" => {
            let uniform = match plan[1] {
                -1 => None,
                63 => Some(V::Const(0)),
                r => Some(read(ctx, 256 + r)),
            };
            match plan[0] {
                -1 => return Err(afail(op, "texture dimension 6")),
                -2 => return Err(afail(op, "texture residency predicate")),
                -3 => return Err(afail(op, format_args!("TEX lod mode {}", plan[2]))),
                -4 => return Err(afail(op, format_args!("TLD lod mode {}", plan[2]))),
                -5 => return Err(afail(op, "TLD4 offset mode 3")),
                _ => {}
            }
            let (handle, slot) = ampere_handle(ctx, op, plan[2], plan[3])?;
            if plan[0] == -6 {
                return Err(afail(op, "texture .SCR with more than four sources"));
            }
            texture(ctx, op, &plan[4..], handle, slot, uniform)
        }
        "AApplySurface" => {
            if plan[2] == 1 {
                return Err(afail(op, format_args!("SURED form {:08x}", plan[3])));
            }
            let (handle, slot) = ampere_handle(ctx, op, plan[0], plan[1])?;
            match plan[2] {
                2 => Err(afail(op, "SUATOM with a predicate result")),
                3 => Err(afail(op, "SUATOM.CAS with a predicate result")),
                _ => surface(ctx, &plan[4..], handle, slot, None),
            }
        }
        _ => bail!("Invalid texture emitter."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn replay(ctx: &mut Ctx, row: u32, lo: u64, hi: u64) -> Result<()> {
        let mut plan = Vec::new();
        let emitter = match row {
            0 => {
                crate::emit_amp_mem::plan(0, lo, hi, &mut plan);
                match lo & 0xfff {
                    0xb60..=0xb6f | 0xf60..=0xf6f => "AApplyTexture",
                    _ => "AApplySurface",
                }
            }
            _ => {
                crate::emit_texture::plan(row, lo, hi, &mut plan);
                if row < 260 {
                    "EmitSurfacePlan"
                } else {
                    "EmitTexturePlan"
                }
            }
        };
        let op = Op {
            lo,
            hi,
            emitter,
            ampere: row == 0,
            ..Default::default()
        };
        emit(ctx, &op, &plan)
    }

    #[test]
    fn linear_fetch_uses_the_descriptor_to_choose_buffer_or_rows() {
        for i in 0..256u64 {
            let slot = i % 32;
            let handle = 8 + slot * 2;
            let buffer = i & 32 != 0;
            let ty = if buffer { "buffer" } else { "2d" };
            let mask = 1 + i % 15;
            let rd = i % 240;
            let ra = (i * 13) % 254;
            let maxwell = rd | ra << 8 | mask << 31 | handle << 36;
            let ampere = 0xb66 | rd << 16 | ra << 24 | handle << 40 | 2 << 54;
            let hi = 255 | mask << 8 | 7 << 17 | 1 << 23;
            for (row, lo, high) in [(265, maxwell, 0), (0, ampere, hi)] {
                let mut ctx = Ctx {
                    job: json!({"tex": {slot.to_string(): ty}}),
                    ..Default::default()
                };
                replay(&mut ctx, row, lo, high).unwrap();
                let sample = ctx.ops.iter().find(|v| v.op == op::TEXTURE_SAMPLE).unwrap();
                let tex = sample.tex.unwrap();
                assert_eq!((tex.handle, tex.cbuf_slot), (handle as i32, DEFAULT_SLOT));
                assert_eq!(tex.ty, if buffer { BUFFER } else { TEXTURE_2D });
                assert_eq!(tex.flags, if buffer { 8 } else { 8 | ROW_WRAP | LOD_LEVEL });
                assert_eq!(sample.src.len(), if buffer { 1 } else { 3 });
                assert_eq!(ctx.ops[0].src, [gpr(ra as i32)]);
                assert_eq!(sample.src[0], ctx.ops[0].dst[0]);
                assert!(sample.src[1..].iter().all(|v| *v == V::Const(0)));
                assert_eq!(sample.index, mask as i32);
                assert_eq!(sample.dst.len(), mask.count_ones() as usize);
                assert!(ctx.notes.is_empty());
            }
        }
    }

    #[test]
    fn half_gathers_read_the_compare_word_after_the_packed_offsets() {
        for i in 0..256u64 {
            let a = (i * 5) % 250;
            let b = (i * 17) % 250;
            let rd = i % 128;
            let rd2 = rd + 126;
            let word = rd | a << 8 | b << 20 | rd2 << 28 | i << 36 | 3 << 50;
            let mut ctx = Ctx::default();
            replay(&mut ctx, 272, word, 0).unwrap();
            let ops = &ctx.ops;
            assert_eq!(ops[2].src, [gpr(b as i32)]);
            for (index, shift) in [(3, 0), (4, 8)] {
                assert_eq!(ops[index].op, op::BITFIELD_EXTRACT_S32);
                assert_eq!(
                    ops[index].src,
                    [ops[2].dst[0], V::Const(shift), V::Const(6)]
                );
            }
            assert_eq!(ops[5].src, [gpr(b as i32 + 1)]);
            let sample = &ops[6];
            assert_eq!(sample.op, op::TEXTURE_SAMPLE);
            assert_eq!(sample.src, [0usize, 1, 5, 3, 4].map(|j| ops[j].dst[0]));
            for (lane, dst) in [rd, rd2].into_iter().enumerate() {
                let pack = &ops[7 + lane * 2];
                assert_eq!(pack.op, op::PACK_HALF2X16);
                assert_eq!(pack.src, sample.dst[lane * 2..lane * 2 + 2]);
                assert_eq!(ops[8 + lane * 2].dst, [gpr(dst as i32)]);
            }
        }
    }

    #[test]
    fn image_read_clips_at_rz_and_extends_narrow_channels() {
        for i in 0..256u64 {
            let rd = 224 + i / 8;
            let size = i % 8;
            let dim = i % 6;
            let address = 72 + (i % 8) * 2;
            let maxwell = rd | size << 20 | 1 << 23 | dim << 33 | address << 36;
            let ampere = 0xb99 | rd << 16 | address << 40 | 2 << 54 | dim << 61;
            for (row, lo, hi) in [(251, maxwell, 0), (0, ampere, size << 9)] {
                let mut ctx = Ctx::default();
                replay(&mut ctx, row, lo, hi).unwrap();
                if rd == 255 {
                    assert!(ctx.ops.is_empty());
                    continue;
                }
                let image = ctx.ops.iter().find(|v| v.op == op::IMAGE_LOAD).unwrap();
                let tex = image.tex.unwrap();
                let count = [1, 1, 1, 1, 1, 2, 4, 4][size as usize];
                assert_eq!(tex.format, [3, 4, 8, 9, 11, 23, 35, 35][size as usize]);
                assert_eq!(image.index, (1 << count) - 1);
                assert_eq!(image.dst.len(), count.min(255 - rd) as usize);
                assert_eq!(image.dst[0], gpr(rd as i32));
                assert_eq!(image.src.len(), [2, 1, 3, 2, 3, 3][dim as usize]);
                if row != 0 {
                    let shr = ctx
                        .ops
                        .iter()
                        .find(|v| v.op == op::SHIFT_RIGHT_S32)
                        .unwrap();
                    assert_eq!(
                        shr.src[1],
                        V::Const([0, 0, 1, 1, 2, 3, 4, 4][size as usize])
                    );
                    assert_eq!(image.src[0], shr.dst[0]);
                }
                if size < 4 {
                    let extension = &ctx.ops[ctx.ops.len() - 2];
                    let bits = if size < 2 { 8 } else { 16 };
                    if size & 1 == 0 {
                        assert_eq!(extension.op, op::BITWISE_AND);
                        assert_eq!(extension.src[1], V::Const((1 << bits) - 1));
                    } else {
                        assert_eq!(extension.op, op::BITFIELD_EXTRACT_S32);
                        assert_eq!(extension.src[2], V::Const(bits));
                    }
                }
            }
        }
    }

    #[test]
    fn metal_wide_atomics_only_accept_discarded_minmax() {
        for i in 0..256u64 {
            let rd = if i & 1 == 0 { 255 } else { i % 240 };
            let mode = (i / 2) % 4;
            let dim = (i / 8) % 6;
            let address = 72 + (i / 32) * 2;
            let maxwell = rd | 4 << 20 | mode << 29 | dim << 33 | address << 36 | 2 << 51;
            let ampere = 0x593 | rd << 16 | 4 << 32 | address << 40 | 2 << 54 | dim << 61;
            let hi = 2 << 9 | 7 << 17 | mode << 23;
            for (row, lo, high) in [(246, maxwell, 0), (0, ampere, hi)] {
                let mut ctx = Ctx::default();
                let result = replay(&mut ctx, row, lo, high);
                if rd != 255 || !matches!(mode, 1 | 2) || dim < 3 {
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .contains("Metal 64-bit image atomics")
                    );
                    assert!(ctx.ops.is_empty());
                    continue;
                }
                result.unwrap();
                let atomic = ctx.ops.last().unwrap();
                assert_eq!(atomic.op, op::IMAGE_ATOMIC);
                let tex = atomic.tex.unwrap();
                assert_eq!(tex.format, 23);
                assert_eq!(tex.flags, (mode as i32) << 16 | ATOMIC_METAL | 1 << 22);
                assert_eq!(atomic.src.len(), if dim == 3 { 4 } else { 5 });
                assert_eq!(ctx.ops[ctx.ops.len() - 2].src, [gpr(5)]);
            }
        }
    }
    #[test]
    fn typed_size_queries_keep_channel_indices_and_one_binding() {
        for i in 0..256u64 {
            let slot = 128 + i % 128;
            let handle = 90 + 2 * (slot - 128);
            let mask = 1 + i % 15;
            let maxwell = 8 | 1 << 22 | mask << 31 | handle << 36;
            let ampere = 0xb6f | 8 << 16 | handle << 40 | 2 << 54;
            for (row, lo, hi) in [(278, maxwell, 0), (0, ampere, 255 | mask << 8)] {
                let mut ctx = Ctx {
                    job: json!({"tex": {slot.to_string(): "3d"}}),
                    ..Default::default()
                };
                replay(&mut ctx, row, lo, hi).unwrap();
                let mut queries = ctx.ops.iter().filter(|v| v.op == op::TEXTURE_QUERY_SIZE);
                for channel in (0..4).filter(|n| mask & (1 << n) != 0) {
                    let query = queries.next().unwrap();
                    let tex = query.tex.unwrap();
                    assert_eq!(query.index, channel);
                    assert_eq!((tex.ty, tex.handle), (4, handle as i32));
                    assert_eq!(query.src, ctx.ops[0].dst);
                }
                assert!(queries.next().is_none());
                assert_eq!(ctx.resources.textures.len(), 1);
                assert!(ctx.notes.is_empty());
            }
        }
    }

    #[test]
    fn ampere_uniform_handles_precede_coordinates_and_do_not_bind() {
        for i in 0..256u64 {
            let ur = i % 64;
            let ra = i % 240;
            let mask = 1 + i % 15;
            let lo = 0xf60 | 12 << 16 | ra << 24 | ur << 40 | 1 << 61;
            let hi = 255 | mask << 8 | 7 << 17 | 1 << 23;
            let mut ctx = Ctx::default();
            replay(&mut ctx, 0, lo, hi).unwrap();
            let sample = ctx.ops.iter().find(|v| v.op == op::TEXTURE_SAMPLE).unwrap();
            assert_eq!(sample.tex.unwrap().flags, BINDLESS | LOD_LEVEL);
            assert!(ctx.resources.textures.is_empty());
            let offset = usize::from(ur != 63);
            if offset == 0 {
                assert_eq!(sample.src[0], V::Const(0));
            } else {
                assert_eq!(ctx.ops[0].src, [reg(ur as i32, 3)]);
                assert_eq!(sample.src[0], ctx.ops[0].dst[0]);
            }
            assert_eq!(ctx.ops[offset].src, [gpr(ra as i32)]);
            assert_eq!(sample.src[1], ctx.ops[offset].dst[0]);
            assert_eq!(sample.src[2], ctx.ops[offset + 1].dst[0]);
            assert_eq!(sample.src[3], V::Const(0));
        }
    }
}
