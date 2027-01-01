// SPDX-License-Identifier: MIT
//! Native IR graph adapters for Ryujinx SampleMask and DirectCbeWrites.
//! Copyright (c) Ryujinx Team and Contributors and 2026 nxnative contributors.
use super::*;
use crate::{direct_cbe as cbe, sample_mask as sam};
use std::collections::HashSet;

pub(super) fn sample_mask(ctx: &mut Context, code: &mut Vec<Inst>) -> Result<()> {
    let graph = Graph::new(code)?;
    let defs = Defs::new(code);
    let mut ids = HashMap::new();
    let mut id = |v| {
        let next = ids.len() as i32 + 1;
        *ids.entry(v).or_insert(next)
    };
    let mut edges = Vec::new();
    let mut rows = Vec::with_capacity(code.len());
    for (i, inst) in code.iter().enumerate() {
        let start = i32::try_from(edges.len())?;
        for &src in &inst.src {
            let (kind, value) = facts(src);
            edges.push(sam::Edge {
                id: id(src),
                kind,
                value,
                producer: defs.index(src).map_or(-1, |i| i as i32),
            });
        }
        rows.push(sam::Row {
            block: graph.index[i] as i32,
            op: inst.op,
            sampler: inst.tex.map_or(-1, |tex| tex.ty),
            flags: inst.tex.map_or(0, |tex| tex.flags),
            dest: inst.dst.first().copied().map_or(0, &mut id),
            destinations: inst.dst.len() as i32,
            predicate_uses: inst.dst.get(1).map_or(0, |&v| defs.uses(v) as i32),
            start,
            end: i32::try_from(edges.len())?,
            edit: 0,
        });
    }
    sam::plan(&mut rows, &edges, code.len());
    let mut out = Vec::with_capacity(code.len());
    for (mut inst, row) in code.drain(..).zip(rows) {
        match row.edit {
            0 => {}
            1 => continue,
            2 => {
                ctx.note("Shader SAM/RAM region is not a zero-gradient cube comparison.");
                continue;
            }
            3 => {
                inst.src.push(V::Const(0));
                let tex = inst
                    .tex
                    .as_mut()
                    .ok_or_else(|| anyhow!("Missing SAM/RAM texture"))?;
                tex.flags |= 1 << 5;
            }
            4 => {
                inst.dst.truncate(1);
                let value = inst.src[0];
                copy(&mut inst, value);
            }
            5 => bail!("Invalid SAM/RAM operand count"),
            _ => bail!("Invalid SAM/RAM rewrite"),
        }
        out.push(inst);
    }
    *code = out;
    Ok(())
}

/// Resolve the two queryable header words before folding addresses, then
/// lift proven circular-buffer writes into the tessellation control outputs.
pub(super) fn cbe(ctx: &mut Context, code: &mut Vec<Inst>, header: bool) -> Result<bool> {
    let defs = Defs::new(code);
    let mut rows = Vec::with_capacity(code.len());
    let mut edges = Vec::new();
    for inst in code.iter() {
        rows.push(cbe::Row {
            op: inst.op,
            storage: inst.storage,
            start: i32::try_from(edges.len())?,
            count: i32::try_from(inst.src.len())?,
        });
        for &src in &inst.src {
            let node = if matches!(src, V::Const(_)) {
                -1
            } else if header {
                -2
            } else {
                defs.index(src).map_or(-2, |i| i as i32)
            };
            edges.push(cbe::Edge {
                node,
                value: facts(src).1,
            });
        }
    }
    let count = ctx.defs.output_words.len();
    let limit = if header {
        ctx.defs.per_patch
    } else {
        i32::try_from(count)?
    };
    let actions = cbe::actions(header, limit, &rows, &edges);
    let mut changed = false;
    let (mut lifted, mut copies, mut refused) = (0, 0, 0);
    let mut words = HashSet::new();
    let mut out = Vec::with_capacity(code.len());
    for (mut inst, cbe::Action(tag, k)) in code.drain(..).zip(actions) {
        changed |= tag != 0;
        match tag {
            0 => {}
            1 => copy(&mut inst, V::Const(k)),
            2 => {
                let value = inst.src[1];
                copy(&mut inst, value);
            }
            3 => {
                copies += 1;
                continue;
            }
            4 => {
                refused += 1;
                ctx.note("Hull shader store to the stage's circular buffer: its address is not the base plus a lane term and constants; dropped.");
                continue;
            }
            5 => {
                refused += 1;
                ctx.note(format!("Hull shader store to the stage's circular buffer: output word {k} past the header's {count}; dropped."));
                continue;
            }
            6 => {
                let lane = ctx.local();
                let offset = ctx.defs.output_words[k as usize];
                match crate::replay::output_store(ctx, offset, lane, inst.src[2]) {
                    Ok(store) => {
                        out.push(Inst {
                            storage: storage::INPUT,
                            ..Inst::new(op::LOAD, [lane], [V::Const(io::INVOCATION_ID)])
                        });
                        inst = store;
                        words.insert(k);
                        lifted += 1;
                    }
                    Err(reason) => {
                        refused += 1;
                        ctx.note(format!("Hull shader store to the stage's circular buffer: output word {k}: {reason}; dropped."));
                        continue;
                    }
                }
            }
            _ => bail!("Invalid hull shader edit"),
        }
        out.push(inst);
    }
    *code = out;
    if !header {
        let rejects = if refused == 0 {
            String::new()
        } else {
            format!(", {refused} stores not decoded")
        };
        ctx.note(format!("Hull shader writes its control points to the stage's circular buffer: {lifted} stores became outputs ({} of the header's {count} output words), {copies} copies of its outputs dropped{rejects}.", words.len()));
    }
    Ok(changed)
}
