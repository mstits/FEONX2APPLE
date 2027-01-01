// SPDX-License-Identifier: MIT
//! Maxwell instruction guards and control plan replay. Adapted from
//! Ryujinx.Graphics.Shader/Instructions/InstEmitFlowControl.cs and
//! Translation/Translator.cs. Copyright (c) Ryujinx Team and Contributors,
//! Copyright (c) 2026 seedds.

use super::{Block, Context, Flow, Plans, Target, V, anyhow, op, reg, replay, stage};
use anyhow::Result;

const NO_PRED: u16 = 1 << 15;
const PT: i32 = 7;
const REGISTER: i32 = 240;
const CONSTANT: i32 = 241;
const ONE: V = V::Const(1.0_f32.to_bits() as i32);

impl Flow<'_> {
    pub(super) fn maxwell(
        &mut self,
        ctx: &mut Context,
        block: &Block,
        plans: &mut Plans,
    ) -> Result<()> {
        for (index, instruction) in block.ops.iter().enumerate() {
            let plan = plans.next();
            let pc = instruction.pc;
            let row = instruction.row;
            if row == 0 && ctx.job["debug"] != false {
                ctx.note(format!(
                    "Invalid instruction at 0x{pc:06X} (0x{:016X}).",
                    instruction.lo
                ));
            }

            let no_pred = instruction.props & NO_PRED != 0;
            if !no_pred && instruction.pred == PT && instruction.inverted {
                continue;
            }
            // BRA and unambiguous stack pops test the predicate in their
            // own branch plan. A multi-target pop needs one outer guard.
            let own_guard = match row {
                18 => true,
                19 | 26 | 260 => block.sync_targets.len() <= 1,
                _ => no_pred,
            };
            let mut skip = None;
            if !own_guard && instruction.pred != PT {
                let label = if index + 1 == block.ops.len() && block.falls_through {
                    self.next_label(block)?
                } else {
                    *skip.insert(ctx.label())
                };
                Self::guard(ctx, instruction, label);
            }
            match row {
                0 | 33 => {} // Unrecognized encoding or DEPBAR (scheduling only).
                9 => barrier(ctx, plan[0]),
                18 => {
                    let &target = block
                        .successors
                        .last()
                        .ok_or_else(|| anyhow!("Missing branch target at 0x{pc:X}."))?;
                    self.branch(ctx, pc, target, plan)?;
                }
                19 | 26 | 260 => {
                    for &(push, id, target) in &block.sync_targets {
                        if block.sync_targets.len() == 1 {
                            self.branch(ctx, pc, target, plan)?;
                        } else {
                            let selector = self.pops[&(block.address, push)];
                            let condition = ctx.add(op::COMPARE_EQUAL, [selector, V::Const(id)]);
                            ctx.write(op::BRANCH_IF_TRUE, [self.label(target)?], [condition]);
                        }
                    }
                }
                20 => self.indirect(ctx, block, instruction, plan)?,
                21 => {
                    let target = pc.wrapping_add_signed(i64::from(plan[0]));
                    match self.functions.get(&target) {
                        Some(&Target::Function(id)) => ctx.write(op::CALL, [], [V::Const(id)]),
                        Some(&Target::Helper(kind)) => {
                            let action = plan[1 + usize::from(kind)];
                            if action != 0 {
                                ctx.write(action, [], []);
                            }
                        }
                        None => return Err(anyhow!("Missing function at 0x{target:X}.")),
                    }
                }
                50 if !self.main => ctx.note("Invalid exit on non-main function."),
                27 | 28 | 50 => replay_plan(ctx, plan, None)?,
                216 if self.main => ctx.note("Invalid return on main function."),
                162 | 182 | 216 => ctx.write(plan[0], [], []),
                195 | 196 | 239 => {
                    if let Some(consumers) = self.pushes.get(&pc) {
                        for &(selector, id) in consumers {
                            ctx.copy(selector, V::Const(id));
                        }
                    }
                }
                _ => replay::emit(ctx, instruction, plan)?,
            }
            if let Some(label) = skip {
                ctx.write(op::MARK_LABEL, [label], []);
            }
        }
        Ok(())
    }

    fn branch(&self, ctx: &mut Context, pc: u64, target: u64, plan: &[i32]) -> Result<()> {
        if pc.wrapping_add(8) != target {
            replay_plan(ctx, plan, Some(self.label(target)?))?;
        }
        Ok(())
    }
}

fn barrier(ctx: &mut Context, action: i32) {
    if action == op::BARRIER {
        ctx.write(op::BARRIER, [], []);
    } else {
        let mode = match action {
            1 => "Arv",
            2 => "Red",
            3 => "Scan",
            4 => "SyncAll",
            5 => "5",
            6 => "6",
            _ => "7",
        };
        ctx.note(format!("Invalid barrier mode: {mode}."));
    }
}

// Conditions, flag queries and EXIT predicates share the compact expression
// program generated by flow_lower. Keep slot zero reserved for absent sources.
fn replay_plan(ctx: &mut Context, plan: &[i32], mut label: Option<V>) -> Result<()> {
    let mut slots = [V::Undef; 16];
    let mut next = 1;
    for &word in plan {
        let opcode = word & 255;
        let x = (word >> 8) & 255;
        let y = (word >> 16) & 255;
        // Register numbers and constants are immediate fields, not slot IDs.
        match opcode {
            op::COPY => ctx.copy(reg(y, (word as u32 >> 24) as i32), slots[x as usize]),
            op::BRANCH | op::MARK_LABEL => {
                let target = label.ok_or_else(|| anyhow!("Unresolved control flow label."))?;
                ctx.write(opcode, [target], []);
            }
            op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE => {
                let target = *label.get_or_insert_with(|| ctx.label());
                ctx.write(opcode, [target], [slots[x as usize]]);
            }
            op::RETURN => {
                if stage::finish(ctx)? {
                    ctx.write(op::RETURN, [], []);
                }
            }
            _ => {
                slots[next] = match opcode {
                    REGISTER => reg(x, y),
                    CONSTANT => V::Const(word >> 8),
                    op::CONDITIONAL_SELECT => {
                        ctx.add(opcode, [slots[x as usize], ONE, V::Const(0)])
                    }
                    op::BITWISE_NOT => ctx.add(opcode, [slots[x as usize]]),
                    _ => ctx.add(opcode, [slots[x as usize], slots[y as usize]]),
                };
                next += 1;
            }
        }
    }
    Ok(())
}
