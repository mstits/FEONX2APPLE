// SPDX-License-Identifier: MIT
//! Resolve SSA texture handles and replay the selected descriptor operations.
//! Adapted from Ryujinx.Graphics.Shader/Translation/Optimizations/BindlessElimination.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use super::*;
use crate::handle_lower as plan;
use std::collections::HashMap;

#[derive(Default)]
struct Values {
    ids: HashMap<V, u32>,
    values: Vec<V>,
}

impl Values {
    fn id(&mut self, value: V) -> u32 {
        *self.ids.entry(value).or_insert_with(|| {
            let id = self.values.len() as u32;
            self.values.push(value);
            id
        })
    }
}

fn loaded_slot(ctx: &Context, inst: &Inst) -> Option<i32> {
    if inst.op != op::LOAD {
        return None;
    }
    let binding = inst.src.first()?.constant()?;
    match inst.storage {
        storage::STORAGE_BUFFER => ctx.resources.compute_uniform(binding),
        storage::CONSTANT_BUFFER => ctx.resources.constant_slot(binding),
        _ => None,
    }
}

/// Keep both the raw SSA graph (for handle provenance and equivalence) and
/// the operand implied at this specific use by control-flow guards.
fn analyze(
    ctx: &Context,
    defs: &Definitions<'_>,
    block: usize,
    roots: &[(usize, &Inst)],
    defer: bool,
) -> Result<(Vec<u32>, Vec<V>)> {
    let mut values = Values::default();
    let mut graph = Vec::with_capacity(5 + 12 * roots.len());
    // The pool handle contains a 20-bit image and a 12-bit sampler.
    graph.extend([
        1,
        1 << 20,
        1 << 12,
        u32::from(!ctx.c1.is_empty()),
        u32::from(defer),
    ]);
    let mut count = 0;
    for &(_, inst) in roots {
        if !bindless(inst) {
            continue;
        }
        let t = inst.tex.context("Missing texture")?;
        let handle = *inst.src.first().context("Missing bindless handle")?;
        graph.extend([
            values.id(handle),
            inst.op as u32,
            t.ty as u32,
            t.flags as u32,
            t.format as u32,
        ]);
        count += 1;
    }
    let mut i = 0;
    while i < values.values.len() {
        let v = values.values[i];
        let [kind, bits] = encode(v);
        let producer = defs.producer(v);
        let opcode = producer.map_or(0, |p| p.op);
        let storage = producer.map_or(0, |p| p.storage);
        let slot = producer.and_then(|p| loaded_slot(ctx, p)).unwrap_or(-1);
        let resolved = if opcode == PHI {
            values.id(defs.find(v, block, true)?)
        } else {
            i as u32
        };
        let src = producer.map_or(&[][..], |p| p.src.as_slice());
        let n = crate::bindless_lower::feo_ryu_bindless_edges(opcode, storage, src.len() as i32);
        graph.extend([
            kind as u32,
            bits as u32,
            opcode as u32,
            storage as u32,
            slot as u32,
            resolved,
            n as u32,
        ]);
        for &arg in src
            .get(..n as usize)
            .context("Invalid bindless expression")?
        {
            graph.push(values.id(arg));
        }
        i += 1;
    }
    let plans = plan::lower(&graph, count).context("Invalid texture handle plans")?;
    Ok((plans, values.values))
}

fn bind(
    ctx: &mut Context,
    out: &mut Vec<Inst>,
    mut inst: Inst,
    slot: i32,
    handle: i32,
    options: u32,
) -> Result<()> {
    let tex = inst.tex.as_mut().context("Missing texture")?;
    if image(inst.op) && tex.format == 0 {
        tex.format = format(ctx, handle, slot, inst.op, tex.flags)?;
    }
    if options & plan::RETYPE != 0 {
        if query(inst.op) {
            let meta = ctx.query_texture_metadata_slot(handle, slot)?;
            if meta >= 0 {
                return access::metadata(ctx, out, &inst, Some(meta));
            }
        }
        let sampled = ctx.query_sampler_type(handle, slot)?;
        // SAFETY: tex.ty is an exclusively borrowed initialized integer.
        let extra = unsafe {
            crate::bindless_lower::feo_ryu_bindless_retype(
                &mut tex.ty,
                inst.op,
                sampled,
                options as i32,
                1,
            )
        };
        if extra > 0 {
            ensure!(inst.src.len() >= 2, "Missing bindless sample coordinate");
            if options & plan::INSERT_LOD != 0 {
                tex.flags |= LOD_LEVEL;
            }
            inst.src
                .splice(2..2, std::iter::repeat_n(V::Const(0), extra as usize));
        }
    }
    inst.src.remove(0);
    access::assign(ctx, &mut inst, slot, handle, 1, false);
    out.push(inst);
    Ok(())
}

fn describe(defs: &Definitions<'_>, v: V, depth: usize) -> String {
    match v {
        V::Cbuf(bank, word) => format!("c[{bank}][0x{:x}]", word.wrapping_mul(4)),
        V::Const(n) => format!("0x{n:x}"),
        V::Undef => "undefined".into(),
        V::Reg(..) => format!("r{}", encode(v)[1]),
        _ if depth > 4 => "...".into(),
        _ => match defs.producer(v) {
            Some(inst) => {
                let mut name = if inst.op == PHI {
                    "phi".to_string()
                } else {
                    crate::transforms::instruction_name(inst.op)
                };
                if inst.storage != storage::NONE {
                    name.push('.');
                    name.push_str(
                        crate::transforms::STORAGE_NAMES
                            .get(inst.storage as usize)
                            .copied()
                            .unwrap_or("?"),
                    );
                }
                let parts = inst
                    .src
                    .iter()
                    .map(|&src| describe(defs, src, depth + 1))
                    .collect::<Vec<_>>();
                format!("{name}({})", parts.join(", "))
            }
            None => match v {
                V::Arg(_) => "Argument",
                V::Label(_) => "Label",
                _ => "LocalVariable",
            }
            .into(),
        },
    }
}

type Choice = [u32; 4];

fn applicable(ctx: &Context, inst: &Inst, values: &[V], choices: &[Choice]) -> Vec<Choice> {
    let ty = inst.tex.expect("texture IR").ty;
    let shape = crate::bindless_lower::shape;
    choices
        .iter()
        .copied()
        .filter(|&[texture, ..]| {
            if choices.len() <= 1 {
                return true;
            }
            let V::Cbuf(bank, word) = values[texture as usize] else {
                return false;
            };
            ctx.resources
                .texture_types(bank, word, image(inst.op))
                .iter()
                .all(|&other| shape(other) == shape(ty))
        })
        .collect()
}

/// The last valid candidate supplies the default. Earlier matching handles
/// win in original candidate order. The handle planner never duplicates a
/// write, even when an SSA merge has multiple reaching definitions.
fn resolve(
    ctx: &mut Context,
    defs: &Definitions<'_>,
    out: &mut Vec<Inst>,
    inst: &Inst,
    values: &[V],
    choices: &[Choice],
    options: u32,
) -> Result<()> {
    let original = inst.src[0];
    let last = choices.len() - 1;
    let mut tests = Vec::with_capacity(last);
    for (i, &[texture, sampler, slot, handle]) in choices.iter().enumerate() {
        let mut candidate = values[texture as usize];
        if sampler != u32::MAX {
            candidate = value(
                ctx,
                out,
                op::BITWISE_OR,
                [candidate, values[sampler as usize]],
            );
        }
        let mut read = inst.clone();
        read.src[0] = candidate;
        if last != 0 {
            for dst in &mut read.dst {
                *dst = ctx.local();
            }
        }
        let result = read.dst.clone();
        if i == last {
            if last == 0 {
                ctx.note("Bindless handle taken from the one constant buffer handle among its phi inputs.");
            } else {
                ctx.note(format!("Bindless handle chosen at run time among {} constant buffer handles of its phi inputs.", choices.len()));
            }
            if std::env::var_os("DMSH_BINDLESS_TRACE").is_some() {
                eprintln!(
                    "bindless handle from {} phi candidate(s): {}",
                    choices.len(),
                    describe(defs, original, 0)
                );
            }
        }
        bind(ctx, out, read, slot as i32, handle as i32, options)?;
        if i != last {
            let matches = value(ctx, out, op::COMPARE_EQUAL, [original, candidate]);
            tests.push((matches, result));
        } else if last != 0 {
            for (component, &dst) in inst.dst.iter().enumerate() {
                let mut fallback = result[component];
                for (index, (condition, candidate)) in tests.iter().enumerate().rev() {
                    let selected = if index == 0 { dst } else { ctx.local() };
                    out.push(Inst::new(
                        op::CONDITIONAL_SELECT,
                        [selected],
                        [*condition, candidate[component], fallback],
                    ));
                    fallback = selected;
                }
            }
        }
    }
    Ok(())
}

fn dynamic(
    ctx: &mut Context,
    defs: &Definitions<'_>,
    out: &mut Vec<Inst>,
    inst: &Inst,
    row: &[u32],
) -> Result<()> {
    match row[0] {
        plan::SIGN_REQUIRED => bail!(
            "NotSupportedException: Metal image min/max requires known descriptor signedness."
        ),
        plan::UNSUPPORTED_ATOMIC => {
            bail!(
                "NotSupportedException: Metal image atomics require a statically resolved image handle."
            )
        }
        plan::POOL_QUERY => access::metadata(ctx, out, inst, None),
        plan::REJECT => {
            // With separate samplers enabled, only buffer texture handles
            // with no safe table provenance can reach the rejection case.
            let tex = inst.tex.context("Missing texture")?;
            ensure!(
                !image(inst.op) && tex.ty & 255 == BUFFER,
                "Invalid rejected sampler type"
            );
            let mut name = String::from("textureBuffer");
            if tex.ty & 512 != 0 {
                name.push_str("MS");
            }
            if tex.ty & 256 != 0 {
                name.push_str("Array");
            }
            ctx.note(format!(
                "Failed to find handle source for bindless access of type \"{name}\"."
            ));
            if std::env::var_os("DMSH_BINDLESS_TRACE").is_some() {
                eprintln!("bindless {name} handle: {}", describe(defs, inst.src[0], 0));
            }
            for &dst in &inst.dst {
                out.push(Inst::new(op::COPY, [dst], [V::Const(0)]));
            }
            Ok(())
        }
        plan::POOL | plan::SLOT_ARRAY | plan::C2_SLOTS => {
            let mut inst = inst.clone();
            if row[3] & plan::UNSIGNED != 0 {
                inst.tex.as_mut().context("Missing texture")?.format = 11;
            }
            access::dynamic(ctx, out, inst, row)
        }
        _ => bail!("Invalid bindless access mode"),
    }
}

pub(super) fn plan(ctx: &mut Context, ops: &[Inst], defer: bool) -> Result<(Edits, bool)> {
    let graph = Graph::new(ops)?;
    let defs = Definitions::new(ops, &graph);
    let mut edits = Vec::new();
    let mut pending = false;
    let mut roots = Vec::new();
    for (block, range) in graph.blocks.iter().enumerate() {
        // Array declarations precede regular binding assignments in a block.
        roots.clear();
        for (pc, inst) in ops.iter().enumerate().take(range.end).skip(range.start) {
            let Some(tex) = inst.tex else {
                continue;
            };
            if bindless(inst) {
                if defer && let Some(out) = access::array(ctx, &defs, block, inst)? {
                    edits.push((pc, out));
                    continue;
                }
            } else if tex.set != SLOT_QUERY_SET || !query(inst.op) {
                continue;
            }
            roots.push((pc, inst));
        }
        if roots.is_empty() {
            continue;
        }
        let (plans, values) = analyze(ctx, &defs, block, &roots, defer)?;
        let mut cursor = 0;
        for &(pc, inst) in &roots {
            let mut out = Vec::new();
            if !bindless(inst) {
                access::metadata(
                    ctx,
                    &mut out,
                    inst,
                    Some(inst.tex.context("Missing texture")?.binding),
                )?;
            } else {
                let row = &plans[cursor..cursor + plan::PLAN];
                cursor += plan::PLAN;
                let options = row[3];
                match row[0] {
                    plan::DEFER => {
                        pending = true;
                        continue;
                    }
                    plan::DIRECT => bind(
                        ctx,
                        &mut out,
                        inst.clone(),
                        row[1] as i32,
                        row[2] as i32,
                        options,
                    )?,
                    _ => {
                        let start = row[6] as usize;
                        let choices = plans[start..].as_chunks::<4>().0;
                        let matches = applicable(ctx, inst, &values, &choices[..row[7] as usize]);
                        if matches.is_empty() {
                            dynamic(ctx, &defs, &mut out, inst, row)?;
                        } else {
                            resolve(ctx, &defs, &mut out, inst, &values, &matches, options)?;
                        }
                    }
                }
            }
            edits.push((pc, out));
        }
    }
    Ok((edits, pending))
}
