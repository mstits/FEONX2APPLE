// SPDX-License-Identifier: MIT
//! Descriptor access replay, including dynamic NVN2 compute tables.
//! Adapted from Ryujinx.Graphics.Shader/Translation/Optimizations/Bindless*
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use super::*;
use crate::handle_lower as plan;

const C2_WORDS: i32 = (0x568 + 8 * 128) / 8;
const FIRST_TEMP: usize = 6;
type Registers = [V; 24];

/// All three access paths share a register file. Negative operands on loads
/// encode complemented literal word indices. On ALU operations the final
/// slot distinguishes immediates, registers and a literal zero for select.
fn emit(
    ctx: &mut Context,
    out: &mut Vec<Inst>,
    body: &[[i32; 4]],
    regs: &mut Registers,
    binding: i32,
) {
    for (i, &[inst, x, y, z]) in body.iter().enumerate() {
        let dst = ctx.local();
        let op = if inst == op::LOAD {
            let offset = if x < 0 {
                V::Const(!x)
            } else {
                regs[x as usize]
            };
            Inst {
                storage: storage::STORAGE_BUFFER,
                ..Inst::new(inst, [dst], [V::Const(binding), V::Const(0), offset])
            }
        } else {
            let a = regs[x as usize];
            match z {
                -1 => Inst::new(inst, [dst], [a, V::Const(y)]),
                -2 => Inst::new(inst, [dst], [a, regs[y as usize]]),
                0 => Inst::new(inst, [dst], [a, regs[y as usize], V::Const(0)]),
                _ => Inst::new(inst, [dst], [a, regs[y as usize], regs[z as usize]]),
            }
        };
        out.push(op);
        regs[FIRST_TEMP + i] = dst;
    }
}

fn access(inst: &Inst, pooled: bool, lod: i32, textures: i32, samplers: i32) -> Result<[i32; 76]> {
    let mut row = [0; 76];
    // SAFETY: row is an exclusive array large enough for the header and
    // all eighteen steps in the longest descriptor-query program.
    let status = unsafe {
        crate::bindless_lower::feo_ryu_bindless_access(
            row.as_mut_ptr(),
            row.len() as i32,
            inst.op,
            inst.index,
            i32::from(pooled),
            lod,
            textures,
            samplers,
        )
    };
    ensure!(status == 0, "Invalid dynamic texture access");
    Ok(row)
}

pub(super) fn metadata(
    ctx: &mut Context,
    out: &mut Vec<Inst>,
    inst: &Inst,
    slot: Option<i32>,
) -> Result<()> {
    let binding = ctx.resources.texture_query(slot);
    let lod = i32::from(bindless(inst));
    let row = access(inst, slot.is_none(), lod, 0, 0)?;
    let mut regs = [V::Undef; 24];
    if slot.is_none() {
        regs[1] = *inst.src.first().context("Missing texture handle")?;
    }
    if row[0] >= 0 {
        regs[2] = *inst
            .src
            .get(row[0] as usize)
            .context("Missing texture query LOD")?;
        regs[3] = V::Const(row[1]);
        regs[4] = V::Const(row[2]);
    }
    let count = row[3] as usize;
    emit(
        ctx,
        out,
        &row[4..].as_chunks::<4>().0[..count],
        &mut regs,
        binding,
    );
    let dst = *inst
        .dst
        .first()
        .context("Missing texture query destination")?;
    out.push(Inst::new(op::COPY, [dst], [regs[FIRST_TEMP + count - 1]]));
    Ok(())
}

pub(super) fn assign(
    ctx: &mut Context,
    inst: &mut Inst,
    slot: i32,
    handle: i32,
    length: i32,
    separate: bool,
) {
    let tex = inst.tex.as_mut().expect("texture IR");
    tex.flags &= !BINDLESS;
    tex.set = 0;
    tex.cbuf_slot = slot;
    tex.handle = handle;
    tex.binding = ctx.resources.texture(
        inst.op, tex.ty, tex.format, tex.flags, slot, handle, length, separate,
    );
}

/// Split the packed hardware handle into separately clamped texture and
/// sampler indices. Images have no sampler. Keep the C2-only proof on both
/// descriptor arrays so that shared declarations can merge it conservatively.
pub(super) fn dynamic(
    ctx: &mut Context,
    out: &mut Vec<Inst>,
    mut inst: Inst,
    plan: &[u32],
) -> Result<()> {
    let textures = plan[4] as i32;
    let samplers = plan[5] as i32;
    let row = access(&inst, false, 0, textures, samplers)?;
    let mut regs = [V::Undef; 24];
    regs[0] = inst.src[0];
    emit(
        ctx,
        out,
        &row[4..].as_chunks::<4>().0[..row[3] as usize],
        &mut regs,
        0,
    );
    inst.src[0] = regs[row[1] as usize];
    assign(ctx, &mut inst, 0, plan[2] as i32, textures, samplers != 0);
    let tex = inst.tex.as_mut().expect("texture IR");
    let slots = matches!(plan[0], plan::SLOT_ARRAY | plan::C2_SLOTS);
    if slots {
        ctx.resources
            .note_dynamic(tex.binding, plan[0] == plan::C2_SLOTS);
    }
    if samplers != 0 {
        inst.src.insert(1, regs[row[2] as usize]);
        tex.sampler_set = 0;
        tex.sampler_binding = ctx
            .resources
            .texture(inst.op, 0, tex.format, 0, 0, row[0], samplers, false);
        if slots {
            ctx.resources
                .note_dynamic(tex.sampler_binding, plan[0] == plan::C2_SLOTS);
        }
    }
    out.push(inst);
    Ok(())
}

/// A vector LDC with a variable component encodes the high and low parts
/// of a handle table index. Recognize the corresponding separate sampler
/// before matching the combined load. The host targets Vulkan SPIR-V.
pub(super) fn array(
    ctx: &mut Context,
    defs: &Definitions<'_>,
    block: usize,
    inst: &Inst,
) -> Result<Option<Vec<Inst>>> {
    let mut handle = defs.find(
        *inst.src.first().context("Missing bindless handle")?,
        block,
        true,
    )?;
    let mut sampler = (-1, 0);
    if let Some(or) = defs.producer(handle)
        && or.op == op::BITWISE_OR
        && let &[x, y] = or.src.as_slice()
    {
        let a = defs.find(x, block, true)?;
        let b = defs.find(y, block, true)?;
        match (a, b) {
            (V::Cbuf(bank, word), other) | (other, V::Cbuf(bank, word)) => {
                sampler = (bank, word);
                handle = other;
            }
            _ => {}
        }
    }
    let Some(load) = defs.producer(handle) else {
        return Ok(None);
    };
    if load.op != op::LOAD || load.storage != storage::CONSTANT_BUFFER {
        return Ok(None);
    }
    let &[
        V::Const(binding),
        V::Const(0),
        vector @ V::Local(_),
        element @ V::Local(_),
    ] = load.src.as_slice()
    else {
        return Ok(None);
    };
    let Some(slot) = ctx.resources.constant_slot(binding) else {
        return Ok(None);
    };
    let mut row = [0; 36];
    row[0] = slot;
    row[1] = sampler.0;
    row[2] = sampler.1;
    let is_image = image(inst.op);
    if slot == 0
        && let Some(layout) = ctx.job["nvn2_cs"].as_array()
    {
        // The accessor converts the full layout when c0 is queried, even
        // for image accesses and layouts too short for native remapping.
        row[5] = i32::from(layout.len() >= 5 && !is_image);
        for (index, src) in layout.iter().enumerate() {
            let word = crate::cli::integer(src)?;
            if index < 8 {
                row[6 + index] = word;
            }
        }
    }
    row[3] = if slot == 2 || row[5] != 0 {
        C2_WORDS
    } else {
        8192
    };
    row[4] = i32::from(is_image || inst.tex.expect("texture IR").ty & 255 == BUFFER);

    let mut regs = [V::Undef; 24];
    regs[0] = vector;
    regs[1] = element;
    let mut source = vector;
    for (i, triple) in row[14..26].as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let Some(inst) = defs.producer(source) else {
            break;
        };
        let &[x, y, ..] = inst.src.as_slice() else {
            break;
        };
        *triple = [inst.op, i32::from(matches!(y, V::Const(_))), encode(y)[1]];
        source = x;
        regs[i + 2] = x;
    }
    let plan = crate::bindless::lower(&row, false);
    let [slots, handle, length, n] = plan.words;
    if n == 0 {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(n as usize + 1);
    let mut inst = inst.clone();
    assign(ctx, &mut inst, slots, handle, length, false);
    emit(ctx, &mut out, &plan.ops[..n as usize], &mut regs, 0);
    inst.src[0] = regs[FIRST_TEMP + n as usize - 1];
    out.push(inst);
    Ok(Some(out))
}
