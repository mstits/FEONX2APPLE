// SPDX-License-Identifier: MIT
//! Ampere transfers and guard insertion, adapted from nxnative's
//! Instructions/InstEmitAmpere.cs and Translation/Translator.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use super::{Block, Context, Flow, Op, Plans, Target, V, op, reg, replay, schedule, stage};
use anyhow::Result;

const PT: i32 = 7;
const CALL: u64 = 0x944;
const BRA: u64 = 0x947;
const BRX: u64 = 0x949;
const EXIT: u64 = 0x94d;
const RET: u64 = 0x950;
const BRXU: u64 = 0x958;
const KILL: u64 = 0x95b;

impl Flow<'_> {
    pub(super) fn ampere(
        &mut self,
        ctx: &mut Context,
        block: &Block,
        plans: &mut Plans,
    ) -> Result<()> {
        let first = ctx.ops.len();
        let mut last_jump = None;
        let mut scoreboard = schedule::Batch::default();
        for (index, instruction) in block.ops.iter().enumerate() {
            let plan = plans.next();
            let code = instruction.lo & 0xfff;
            let issue = ctx.ops.len();
            let skip = instruction.pred == PT && instruction.inverted;
            let guarded = instruction.pred != PT && code != BRA;
            if !skip {
                let mut mark = None;
                if guarded {
                    let label = ctx.label();
                    Self::guard(ctx, instruction, label);
                    // A pending commit needs a local join before falling
                    // through. Otherwise branch to the next block directly.
                    if index + 1 == block.ops.len()
                        && block.falls_through
                        && schedule::barrier(instruction) >= 6
                    {
                        last_jump = Some((issue, self.next_label(block)?));
                    } else {
                        mark = Some(label);
                    }
                }
                match code {
                    BRA => self.direct(ctx, instruction, plan)?,
                    BRX | BRXU => self.indirect(ctx, block, instruction, plan)?,
                    EXIT | KILL => self.terminal(ctx, instruction, plan)?,
                    CALL => {
                        let target = target(instruction.pc, plan);
                        // RT RPC and JUMP-like calls with no decoded RET
                        // were validated and flattened into this function.
                        if ctx.rt.is_none()
                            && let Some(&Target::Function(id)) = self.functions.get(&target)
                        {
                            ctx.write(op::CALL, [], [V::Const(id)]);
                        } else {
                            ctx.write(op::BRANCH, [self.label(target)?], []);
                        }
                    }
                    RET => {
                        if self.main {
                            return Err(replay::afail(instruction, "RET in the main function"));
                        }
                        ctx.write(op::RETURN, [], []);
                    }
                    _ => replay::emit(ctx, instruction, plan)?,
                }
                if let Some(label) = mark {
                    ctx.write(op::MARK_LABEL, [label], []);
                }
            }
            scoreboard.record(instruction, &ctx.ops[issue..], issue - first, skip, guarded)?;
        }
        scoreboard.apply(ctx, first, last_jump)
    }

    fn direct(&self, ctx: &mut Context, instruction: &Op, plan: &[i32]) -> Result<()> {
        if plan[0] == 16 && plan[1] == 0 {
            return Ok(());
        }
        let label = self.label(target(instruction.pc, plan))?;
        if plan.len() == 2 {
            ctx.write(op::BRANCH, [label], []);
        } else {
            let mut test = predicate(ctx, plan[2]);
            if plan.len() == 4 {
                let other = predicate(ctx, plan[3]);
                test = ctx.add(op::BITWISE_AND, [test, other]);
            }
            ctx.write(op::BRANCH_IF_TRUE, [label], [test]);
        }
        Ok(())
    }

    fn terminal(&self, ctx: &mut Context, instruction: &Op, plan: &[i32]) -> Result<()> {
        let discard = plan[1] != 0;
        if !discard && !self.main {
            return Err(replay::afail(instruction, "EXIT inside a called function"));
        }
        let mut skip = None;
        if plan[0] >= 0 {
            let label = ctx.label();
            let test = predicate(ctx, plan[0]);
            ctx.write(op::BRANCH_IF_FALSE, [label], [test]);
            skip = Some(label);
        }
        if discard {
            ctx.write(op::DISCARD, [], []);
        } else if stage::finish(ctx)? {
            ctx.write(op::RETURN, [], []);
        }
        if let Some(label) = skip {
            ctx.write(op::MARK_LABEL, [label], []);
        }
        Ok(())
    }
}

fn target(pc: u64, plan: &[i32]) -> u64 {
    let displacement = u64::from(plan[0] as u32) | ((plan[1] as u64) << 32);
    pc.wrapping_add(displacement)
}

fn predicate(ctx: &mut Context, test: i32) -> V {
    let p = reg(test & 7, if test & 16 != 0 { 4 } else { 2 });
    if test & 8 == 0 {
        p
    } else {
        ctx.add(op::BITWISE_NOT, [p])
    }
}
