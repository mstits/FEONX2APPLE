// SPDX-License-Identifier: MIT
//! Replay Ampere write barriers. Adapted from nxnative's
//! Translation/Translator.cs, Copyright (c) Ryujinx Team and Contributors
//! and Copyright (c) 2026 seedds.

use super::{Context, Op, V, op, reg};
use crate::{
    driver_pass::{Edit, Scoreboard},
    ir::Inst,
};
use anyhow::{Result, anyhow, ensure};

const BRANCH: u16 = 1 << 14;
const DEPBAR: u64 = 0x91a;
const GUARDED: i32 = 1 << 9;
const FLUSH: i32 = 1 << 10;
const SHADOW: i32 = 5;
const ONE: V = V::Const(1.0_f32.to_bits() as i32);
const ZERO: V = V::Const(0);

pub(super) fn barrier(instruction: &Op) -> i32 {
    (instruction.hi >> 46) as i32 & 7
}

struct Occurrence {
    instruction: usize,
    // Sources use complemented indices to distinguish them from destinations.
    slot: i32,
    word: usize,
}

#[derive(Default)]
pub(super) struct Batch {
    words: Vec<i32>,
    occurrences: Vec<Occurrence>,
    has_writes: bool,
}

impl Batch {
    fn operand(&mut self, instruction: usize, slot: i32, value: V) {
        if let V::Reg(index, kind) = value {
            let key = (kind << 16) | index;
            self.occurrences.push(Occurrence {
                instruction,
                slot,
                word: self.words.len(),
            });
            self.words.push(if slot < 0 { !key } else { key });
            self.has_writes |= slot >= 0;
        }
    }

    pub(super) fn record(
        &mut self,
        instruction: &Op,
        ops: &[Inst],
        start: usize,
        skip: bool,
        guarded: bool,
    ) -> Result<()> {
        let branch = instruction.props & BRANCH != 0;
        let mut wait = (instruction.hi >> 52) as i32 & 63;
        if branch || instruction.lo & 0xfff == DEPBAR {
            wait |= FLUSH;
        }
        let barrier = if branch || skip {
            7
        } else {
            barrier(instruction)
        };
        if barrier >= 6 && (!self.has_writes || wait == 0) {
            return Ok(());
        }
        let issue = i32::try_from(start)?;
        let flags = wait | (barrier << 6) | if guarded { GUARDED } else { 0 };
        self.words.extend([issue, issue, flags, 0]);
        if barrier < 6 {
            let count = self.words.len() - 1;
            for (i, inst) in ops.iter().enumerate() {
                for (d, &dst) in inst.dst.iter().enumerate() {
                    self.operand(start + i, d as i32, dst);
                }
                for (s, &src) in inst.src.iter().enumerate() {
                    self.operand(start + i, !(s as i32), src);
                }
            }
            self.words[count] = i32::try_from(self.words.len() - count - 1)?;
        }
        Ok(())
    }

    pub(super) fn apply(
        mut self,
        ctx: &mut Context,
        first: usize,
        last_jump: Option<(usize, V)>,
    ) -> Result<()> {
        let plan = if self.has_writes {
            Scoreboard::default()
                .plan(&mut self.words)
                .ok_or_else(|| anyhow!("Invalid Ampere scoreboard"))?
        } else {
            Vec::new()
        };
        if let Some((jump, fallthrough)) = last_jump {
            let target = &mut ctx.ops[jump].dst[0];
            if plan.last().is_some_and(|last| last.at == i32::MAX) {
                let label = *target;
                ctx.write(op::MARK_LABEL, [label], []);
            } else {
                *target = fallthrough;
            }
        }
        if plan.is_empty() {
            return Ok(());
        }

        // Consume the old block in order. Only rename the register occurrences
        // as each original instruction is moved, after any guard copy has
        // read the original architectural predicate.
        let mut original = ctx.ops.split_off(first).into_iter().enumerate().peekable();
        let mut occurrences = self.occurrences.into_iter().peekable();
        for edit in &plan {
            while let Some((index, mut inst)) = original.next_if(|(i, _)| *i < edit.at as usize) {
                while let Some(change) = occurrences.next_if(|c| c.instruction == index) {
                    let issue = self.words[change.word];
                    if issue < 0 {
                        continue;
                    }
                    let value = V::Reg(plan[issue as usize].value, SHADOW);
                    if change.slot < 0 {
                        inst.src[(!change.slot) as usize] = value;
                    } else {
                        inst.dst[change.slot as usize] = value;
                    }
                }
                ctx.ops.push(inst);
            }
            let register = reg(edit.register & 65535, edit.register >> 16);
            if edit.issue < 0 {
                Self::issue(ctx, edit, register, original.peek().map(|(_, inst)| inst))?;
            } else {
                Self::commit(ctx, &plan[edit.issue as usize], register);
            }
        }
        ensure!(
            occurrences.all(|c| self.words[c.word] < 0),
            "Incomplete scoreboard plan."
        );
        ctx.ops.extend(original.map(|(_, op)| op));
        Ok(())
    }

    fn issue(ctx: &mut Context, edit: &Edit, register: V, jump: Option<&Inst>) -> Result<()> {
        ctx.copy(V::Reg(edit.value, SHADOW), register);
        if edit.guard >= 0 {
            let guard = V::Reg(edit.guard, SHADOW);
            let jump = jump.ok_or_else(|| anyhow!("Missing Ampere guard."))?;
            let (yes, no) = match jump.op {
                op::BRANCH_IF_TRUE => (ZERO, ONE),
                op::BRANCH_IF_FALSE => (ONE, ZERO),
                _ => return Err(anyhow!("Unexpected Ampere guard.")),
            };
            ctx.write(op::CONDITIONAL_SELECT, [guard], [jump.src[0], yes, no]);
        }
        Ok(())
    }

    fn commit(ctx: &mut Context, issue: &Edit, register: V) {
        let mut skip = None;
        if issue.guard >= 0 {
            let label = ctx.label();
            let condition = ctx.add(op::COMPARE_NOT_EQUAL, [V::Reg(issue.guard, SHADOW), ZERO]);
            ctx.write(op::BRANCH_IF_FALSE, [label], [condition]);
            skip = Some(label);
        }
        ctx.copy(register, V::Reg(issue.value, SHADOW));
        if let Some(label) = skip {
            ctx.write(op::MARK_LABEL, [label], []);
        }
    }
}
