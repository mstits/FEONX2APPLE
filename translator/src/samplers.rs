// SPDX-License-Identifier: MIT
//! Lower NVN texture handles and descriptor queries to the Metal host ABI.
//! Adapted from Ryujinx.Graphics.Shader's BindlessElimination, BindlessToArray,
//! BindlessLocalMemory, ShaderProperties and TexturePass.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

mod access;
mod binding;
mod definitions;
mod offsets;

use crate::ir::*;
use crate::ir_formats::{Diagnostic, feo_ryu_ir_formats};
use crate::opt::Graph;
use anyhow::{Context as ErrorContext, Result, bail, ensure};
pub(crate) use definitions::{Definitions, encode};

const PHI: i32 = -1;
const BINDLESS: i32 = 1;
const LOD_LEVEL: i32 = 1 << 5;
const ATOMIC_METAL: i32 = 1 << 23;
const BUFFER: i32 = 2;
const SLOT_QUERY_SET: i32 = -2;
const WORD_MASK: i32 = (1 << 27) - 1;

fn image(inst: i32) -> bool {
    matches!(
        inst & op::MASK,
        op::IMAGE_LOAD | op::IMAGE_STORE | op::IMAGE_ATOMIC
    )
}

fn query(inst: i32) -> bool {
    matches!(inst, op::TEXTURE_QUERY_SIZE | op::TEXTURE_QUERY_SAMPLES)
}

fn bindless(inst: &Inst) -> bool {
    inst.tex.is_some_and(|tex| tex.flags & BINDLESS != 0)
}

pub(crate) fn format(
    ctx: &mut Context,
    handle: i32,
    slot: i32,
    inst: i32,
    flags: i32,
) -> Result<i32> {
    let access = if inst == op::IMAGE_ATOMIC {
        2 + i32::from(flags & ATOMIC_METAL != 0)
    } else {
        i32::from(ctx.rt.is_none())
    };
    let fmt = if access == 1 {
        0
    } else {
        ctx.query_texture_format(handle, slot)?
    };
    let result = feo_ryu_ir_formats(fmt, access);
    match result.diagnostic {
        Diagnostic::None => {}
        Diagnostic::Unknown => ctx.note(format!("Unknown format for texture {handle}.")),
        Diagnostic::Unsupported => ctx.note(format!(
            "Unsupported format for texture {handle}: {}.",
            crate::cli::format_name(fmt)
        )),
        Diagnostic::Reject => bail!(
            "NotSupportedException: Metal image atomics require an R32 integer descriptor format, got {}.",
            crate::cli::format_name(fmt)
        ),
    }
    Ok(result.format)
}

type Edits = Vec<(usize, Vec<Inst>)>;

/// Apply each replacement against the original instruction positions. Most
/// shaders need no edits, and even large shaders move untouched IR only once.
fn rewrite(ops: Vec<Inst>, mut edits: Edits) -> Vec<Inst> {
    if edits.is_empty() {
        return ops;
    }
    edits.sort_unstable_by_key(|e| e.0);
    let size = ops.len() - edits.len() + edits.iter().map(|e| e.1.len()).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    let mut iter = ops.into_iter();
    let mut start = 0;
    for (at, replacement) in edits {
        out.extend(iter.by_ref().take(at - start));
        iter.next();
        out.extend(replacement);
        start = at + 1;
    }
    out.extend(iter);
    out
}

fn value(ctx: &mut Context, out: &mut Vec<Inst>, opcode: i32, src: impl Into<Vec<V>>) -> V {
    let dst = ctx.local();
    out.push(Inst::new(opcode, [dst], src));
    dst
}

fn spilled(inst: &Inst) -> bool {
    !image(inst.op)
        && inst
            .tex
            .is_some_and(|t| t.flags & BINDLESS != 0 && t.ty & 255 == BUFFER)
}

fn unpack(bits: i32) -> V {
    V::Cbuf(((bits as u32) >> 27) as i32, bits & WORD_MASK)
}

fn recover(ctx: &mut Context, ops: &[Inst]) -> Result<Edits> {
    let graph = Graph::new(ops)?;
    let defs = Definitions::new(ops, &graph);
    let reads: Vec<_> = ops
        .iter()
        .enumerate()
        .filter_map(|(pc, inst)| {
            if !spilled(inst) {
                return None;
            }
            let load = defs.position(*inst.src.first()?)?;
            (ops[load].op == op::LOAD && ops[load].storage == storage::LOCAL_MEMORY)
                .then_some((pc, load))
        })
        .collect();
    if reads.is_empty() {
        return Ok(Vec::new());
    }

    // The spill planner compacts event rows in place. A load's original
    // instruction position is its unique ID throughout the function.
    let mut events = Vec::new();
    let event = |tag, id| {
        let mut row = [0; 14];
        row[0] = tag;
        row[1] = id;
        row
    };
    for (index, block) in graph.blocks.iter().enumerate() {
        events.push(event(-1, index as i32));
        for &pred in &block.pred {
            events.push(event(-2, pred as i32));
        }
        for pc in block.start..block.end {
            let inst = &ops[pc];
            if inst.op != op::CALL && inst.storage != storage::LOCAL_MEMORY {
                continue;
            }
            let producer = inst.src.get(2).and_then(|&v| defs.position(v));
            let id = if inst.op == op::LOAD {
                pc as i32
            } else {
                producer
                    .filter(|&p| ops[p].op == op::LOAD)
                    .map_or(-1, |p| p as i32)
            };
            let mut row = event(inst.op, id);
            row[2] = inst.src.len() as i32;
            for (arg, &src) in row[4..10].as_chunks_mut::<2>().0.iter_mut().zip(&inst.src) {
                *arg = encode(src);
            }
            if let Some(p) = producer {
                row[3] = ops[p].op;
                for (arg, &src) in row[10..].as_chunks_mut::<2>().0.iter_mut().zip(&ops[p].src) {
                    *arg = encode(src);
                }
            }
            events.push(row);
        }
    }
    for &(_, id) in &reads {
        events.push(event(-3, id as i32));
    }
    let words = events.as_flattened_mut();
    let first =
        crate::bindless_lower::recover(words).context("Invalid local memory graph")? as usize;
    let mut edits = Vec::new();
    for (&(pc, _), &[_, a, b, count, _]) in reads.iter().zip(&words.as_chunks::<5>().0[first..]) {
        if count == 0 {
            continue;
        }
        let mut replacement = Vec::with_capacity(count as usize);
        let mut read = ops[pc].clone();
        read.src[0] = if count == 2 {
            value(
                ctx,
                &mut replacement,
                op::BITWISE_OR,
                [unpack(a), unpack(b)],
            )
        } else {
            unpack(a)
        };
        replacement.push(read);
        edits.push((pc, replacement));
    }
    Ok(edits)
}

/// This must precede global-to-storage rewriting, which may add helpers
/// containing calls or local loads that were not in the original shader.
pub(crate) fn spills(ctx: &mut Context) -> Result<()> {
    for index in 0..ctx.functions.len() {
        if ctx.functions[index].ops.iter().any(spilled) {
            let ops = std::mem::take(&mut ctx.functions[index].ops);
            let edits = recover(ctx, &ops)?;
            ctx.functions[index].ops = rewrite(ops, edits);
        }
    }
    Ok(())
}

pub(crate) fn bind(ctx: &mut Context) -> Result<()> {
    for index in 0..ctx.functions.len() {
        let mut ops = std::mem::take(&mut ctx.functions[index].ops);
        if ops
            .iter()
            .any(|op| bindless(op) || op.tex.is_some_and(|t| t.set == SLOT_QUERY_SET))
        {
            // Resolve statically known bindings before filtering candidate
            // sets against the shader's accurate descriptor shapes.
            for defer in [true, false] {
                let (edits, pending) = binding::plan(ctx, &ops, defer)?;
                ops = rewrite(ops, edits);
                if !pending {
                    break;
                }
                ensure!(defer, "Unresolved texture binding after analysis");
            }
        }
        ctx.functions[index].ops = ops;
    }
    Ok(())
}

/// Offset arithmetic runs after bindless elimination and the last SSA
/// optimization sweep so constant gather offsets can stay intact.
pub(crate) fn lower(ctx: &mut Context) -> Result<()> {
    for index in 0..ctx.functions.len() {
        let ops = std::mem::take(&mut ctx.functions[index].ops);
        ctx.functions[index].ops = offsets::lower(ctx, ops)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod differential;
