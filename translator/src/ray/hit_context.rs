// SPDX-License-Identifier: MIT
//! Current-hit lowering from native continuation SSA. Adapted from
//! Ryujinx.Graphics.Shader/Translation/RayTracingHitContext.cs in nxnative.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use super::*;
use crate::opt;
use crate::ray_hit::{Block, Error, Graph, Node};
use anyhow::bail;

const NONE: usize = usize::MAX;
const UNSUPPORTED: &str = "Unsupported native current-hit access";

fn diagnostic(err: Error) -> anyhow::Error {
    let reason = match err {
        Error::Invalid => "invalid current-hit SSA graph",
        Error::Ambiguous => "ambiguous typed pointer pair",
        Error::NonConvergent => "pointer analysis did not converge",
        Error::NativeCall => "closest body transfers through a native call",
        Error::Observable => "unrecognized AS-derived observable operation",
        Error::LiveSlot(slot) => {
            return anyhow!(
                "{UNSUPPORTED}: AS-derived boundary slot {slot} is live in a successor"
            );
        }
    };
    anyhow!("{UNSUPPORTED}: {reason}")
}

fn exits(cfg: &opt::Graph, ops: &[Inst]) -> Result<()> {
    ensure!(!cfg.blocks.is_empty(), "{UNSUPPORTED}: missing SSA CFG");
    for &i in &cfg.postorder {
        let block = &cfg.blocks[i];
        ensure!(
            block.next.is_some() || block.branch.is_some() || ops[block.end - 1].op == op::RETURN,
            "A reachable native function exit has no explicit return."
        );
    }
    Ok(())
}

/// Feed the existing proof directly from renaming results. The graph owns
/// dense operand IDs. Recorded operation positions are valid for the whole
/// analysis because every function is borrowed immutably until all proofs
/// have succeeded.
fn snapshot(cfg: &opt::Graph, ops: &[Inst], bank: Bank) -> Result<(Graph, Vec<usize>)> {
    let mut ids = HashMap::new();
    let mut imports = vec![NONE; WORDS as usize];
    let mut blocks = Vec::with_capacity(cfg.blocks.len());
    let mut nodes = Vec::with_capacity(ops.len());
    let mut positions = Vec::with_capacity(ops.len());
    let mut constants = Vec::new();
    let mut definitions = Vec::new();
    for (index, b) in cfg.blocks.iter().enumerate() {
        let start = nodes.len();
        for (offset, inst) in ops[b.start..b.end].iter().enumerate() {
            if inst.op == op::MARK_LABEL {
                continue;
            }
            ensure!(
                !matches!(inst.op, op::CALL | op::DISCARD),
                "{UNSUPPORTED}: unsupported native successor transfer"
            );
            if inst.storage == storage::LOCAL_MEMORY
                && inst.src.first() == Some(&V::Const(bank.state))
            {
                ensure!(
                    matches!((inst.op, inst.src.len()), (op::LOAD, 2) | (op::STORE, 3))
                        && matches!(inst.src[1],V::Const(slot) if (0..WORDS).contains(&slot)),
                    "{UNSUPPORTED}: architectural bank access is not a constant slot load/store"
                );
            }
            let mut intern = |&v: &V| {
                *ids.entry(v).or_insert_with(|| {
                    let id = constants.len();
                    constants.push(v.constant().map(|s| s as u32));
                    definitions.push(NONE);
                    id
                })
            };
            let src = inst.src.iter().map(&mut intern).collect();
            let dst: Vec<_> = inst.dst.iter().map(&mut intern).collect();
            for (&v, &id) in inst.dst.iter().zip(&dst) {
                match v {
                    V::Label(_)
                        if matches!(
                            inst.op,
                            op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE
                        ) => {}
                    V::Local(_) if definitions[id] == NONE => definitions[id] = nodes.len(),
                    _ => bail!("{UNSUPPORTED}: CFG is not ordinary renamed SSA"),
                }
            }
            if nodes.len() < imports.len() {
                let slot = nodes.len();
                ensure!(
                    inst.op == op::LOAD
                        && inst.storage == storage::LOCAL_MEMORY
                        && inst.src == [V::Const(bank.state), V::Const(slot as i32)]
                        && dst.len() == 1,
                    "{UNSUPPORTED}: incomplete native entry import bank"
                );
                imports[slot] = dst[0];
            }
            let incoming = if inst.op == -1 {
                // Phi source order follows the predecessor list, including
                // coincident fallthrough and branch edges.
                ensure!(
                    inst.src.len() == b.pred.len()
                        && inst.phi.len() == b.pred.len()
                        && inst.phi.iter().zip(&b.pred).all(|(label, &pred)| {
                            ops[cfg.blocks[pred].start].dst.first() == Some(label)
                        }),
                    "{UNSUPPORTED}: inconsistent phi predecessor list"
                );
                b.pred.clone()
            } else {
                Vec::new()
            };
            nodes.push(Node {
                block: index,
                op: inst.op,
                storage: inst.storage,
                dest_count: dst.len(),
                src,
                dst,
                incoming,
            });
            positions.push(b.start + offset);
        }
        blocks.push(Block {
            next: b.next.unwrap_or(NONE),
            branch: b.branch.unwrap_or(NONE),
            pred: b.pred.clone(),
            range: start..nodes.len(),
        });
    }
    ensure!(
        !imports.contains(&NONE),
        "{UNSUPPORTED}: incomplete native entry import bank"
    );
    ensure!(
        ids.iter()
            .all(|(v, &id)| !matches!(v, V::Local(_)) || definitions[id] != NONE),
        "{UNSUPPORTED}: SSA source belongs to another function or has no definition"
    );
    let seeds = [imports[18], imports[19], imports[40]];
    Ok((
        Graph {
            state: bank.state,
            fault: bank.fault,
            seeds,
            imports,
            blocks,
            nodes,
            constants,
            definitions,
        },
        positions,
    ))
}

struct Replacements {
    function: usize,
    actions: Vec<(usize, i32)>,
}

fn edits(rt: &Program, functions: &[Function]) -> Result<Vec<Replacements>> {
    let bank = rt.bank()?;
    let mut live = [0; WORDS as usize];
    let mut closest = Vec::new();
    let mut successors = 0;
    for (entry, id) in rt.functions() {
        let f = functions
            .get(id)
            .filter(|f| f.id == id as i32)
            .context("Missing native function target")?;
        let cfg = opt::Graph::new(&f.ops)?;
        exits(&cfg, &f.ops)?;
        if entry.stage == RAY_GENERATION && entry.owner != entry.id {
            successors += 1;
            snapshot(&cfg, &f.ops, bank)?.0.live_inputs(&mut live);
        } else if entry.stage == CLOSEST_HIT {
            closest.push((id, cfg));
        }
    }
    ensure!(
        closest.is_empty() || successors > 0,
        "{UNSUPPORTED}: missing state, hit context or complete successor set"
    );
    let mut result = Vec::with_capacity(closest.len());
    for (id, cfg) in closest {
        let (g, positions) = snapshot(&cfg, &functions[id].ops, bank)?;
        let edits = g.plan(&live).map_err(diagnostic)?;
        result.push(Replacements {
            function: id,
            actions: positions
                .into_iter()
                .zip(edits)
                .filter(|&(_, edit)| edit != 0)
                .collect(),
        });
    }
    Ok(result)
}

pub(crate) fn hit(ctx: &mut Context) -> Result<()> {
    let rt = ctx.rt.as_ref().context("Missing RT program")?;
    let hit = rt.bank()?.hit;
    for Replacements {
        function: id,
        actions,
    } in edits(rt, &ctx.functions)?
    {
        let mut actions = actions.into_iter().peekable();
        let mut offset = 0;
        ctx.functions[id].ops.retain_mut(|inst| {
            let position = offset;
            offset += 1;
            let Some((_, word)) = actions.next_if(|&(i, _)| i == position) else {
                return true;
            };
            if word < 0 {
                return false;
            }
            *inst = Inst {
                storage: storage::LOCAL_MEMORY,
                ..Inst::new(
                    op::LOAD,
                    std::mem::take(&mut inst.dst),
                    [V::Const(hit), V::Const(word)],
                )
            };
            true
        });
    }
    Ok(())
}
