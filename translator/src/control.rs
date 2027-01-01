// SPDX-License-Identifier: MIT
//! Turn decoded Maxwell and Ampere functions into register IR. Adapted from
//! Ryujinx.Graphics.Shader/Translation/{Translator,EmitterContext}.cs and
//! Instructions/InstEmit{FlowControl,Ampere}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

mod ampere;
mod functions;
mod maxwell;
mod schedule;

use crate::{
    decode_native::{Block, Decoded, Op},
    emit_batch,
    ir::{Context, Function, V, op, reg},
    replay, stage,
};
use anyhow::{Result, anyhow, ensure};
use functions::{Functions, Target};
use std::collections::HashMap;

/// Infer compiler-generated helpers first, so calls to ordinary functions
/// can be encoded directly with their final IDs, including forward calls.
pub(crate) fn emit(ctx: &mut Context, decoded: &Decoded) -> Result<()> {
    let ray = ctx.rt.is_some();
    let functions = Functions::new(&decoded.functions, ctx.ampere, ray);
    ensure!(!functions.order.is_empty(), "Shader has no entry point.");
    let mut user = Vec::with_capacity(functions.order.len());
    for (index, function) in functions.order.iter().enumerate() {
        let id = index as i32 + i32::from(ray);
        ctx.global_vector_groups = 0;
        stage::start(ctx, id == 0)?;
        let mut flow = Flow::new(ctx, id == 0, &functions.targets, &function.blocks);
        let mut plans = Plans::new(&function.blocks)?;
        for block in &function.blocks {
            flow.enter(ctx, block.address)?;
            if ctx.ampere {
                flow.ampere(ctx, block, &mut plans)?;
            } else {
                flow.maxwell(ctx, block, &mut plans)?;
            }
        }
        if ray {
            // Reserve descriptor bindings in program order, before the
            // next function can issue any texture or global memory access.
            crate::ray::record_inputs(ctx, function.address)?;
        }
        user.push(Function {
            id,
            name: format!("fun{id}"),
            ops: std::mem::take(&mut ctx.ops),
            ..Default::default()
        });
    }
    // Replay can also append helpers; their IDs are independently allocated.
    user.append(&mut ctx.functions);
    ctx.functions = user;
    Ok(())
}

/// The batch planner produces a contiguous word stream with an offset
/// table. Advance before testing predicates, even for suppressed opcodes.
struct Plans {
    words: Vec<i32>,
    current: usize,
}

impl Plans {
    fn new(blocks: &[Block]) -> Result<Self> {
        let inputs: Vec<_> = blocks
            .iter()
            .flat_map(|b| b.ops.iter().map(|op| op.plan_input()))
            .collect();
        let words = emit_batch::build(&inputs)
            .ok_or_else(|| anyhow!("Invalid shader instruction batch."))?;
        Ok(Self { words, current: 0 })
    }

    fn next(&mut self) -> &[i32] {
        let i = self.current;
        self.current += 1;
        &self.words[self.words[i] as usize..self.words[i + 1] as usize]
    }
}

#[derive(Clone, Copy)]
struct BlockLabel {
    label: V,
    predecessors: usize,
    // A forward BRX chain moves each test to the target's entry.
    test: Option<(V, u64)>,
}

struct Flow<'a> {
    main: bool,
    functions: &'a HashMap<u64, Target>,
    blocks: HashMap<u64, BlockLabel>,
    // A push can be consumed by multiple blocks and a pop can have several
    // producers. Each such edge owns a separate selector local.
    pushes: HashMap<u64, Vec<(V, i32)>>,
    pops: HashMap<(u64, u64), V>,
}

impl<'a> Flow<'a> {
    fn new(
        ctx: &mut Context,
        main: bool,
        functions: &'a HashMap<u64, Target>,
        decoded: &[Block],
    ) -> Self {
        let mut flow = Self {
            main,
            functions,
            blocks: HashMap::with_capacity(decoded.len()),
            pushes: HashMap::new(),
            pops: HashMap::new(),
        };
        for block in decoded {
            flow.blocks.insert(
                block.address,
                BlockLabel {
                    label: ctx.label(),
                    predecessors: block.predecessors.len(),
                    test: None,
                },
            );
            for &(push, id, _) in &block.sync_targets {
                let selector = ctx.local();
                flow.pushes.entry(push).or_default().push((selector, id));
                flow.pops.insert((block.address, push), selector);
            }
        }
        flow
    }

    fn label(&self, address: u64) -> Result<V> {
        self.blocks
            .get(&address)
            .map(|b| b.label)
            .ok_or_else(|| anyhow!("Invalid branch target at 0x{address:X}."))
    }

    fn next_label(&self, block: &Block) -> Result<V> {
        let &address = block
            .successors
            .first()
            .ok_or_else(|| anyhow!("Missing fallthrough at 0x{:X}.", block.address))?;
        self.label(address)
    }

    fn enter(&self, ctx: &mut Context, address: u64) -> Result<()> {
        let block = &self.blocks[&address];
        ctx.write(op::MARK_LABEL, [block.label], []);
        if let Some((selector, next)) = block.test {
            let test = ctx.add(op::COMPARE_EQUAL, [selector, V::Const(address as i32)]);
            ctx.write(op::BRANCH_IF_FALSE, [self.label(next)?], [test]);
        }
        Ok(())
    }

    fn guard(ctx: &mut Context, op: &Op, label: V) {
        let kind = if op.has_uniform_guard { 4 } else { 2 };
        let branch = if op.inverted {
            op::BRANCH_IF_TRUE
        } else {
            op::BRANCH_IF_FALSE
        };
        ctx.write(branch, [label], [reg(op.pred, kind)]);
    }

    fn indirect(&mut self, ctx: &mut Context, block: &Block, op: &Op, plan: &[i32]) -> Result<()> {
        // The decoder stores the fallthrough edge, if present, before the
        // jump table edges. A skipped BRX cannot have computed its selector.
        let start = usize::from(block.falls_through);
        if block.successors.len() <= start {
            if op.ampere {
                return Err(replay::afail(
                    op,
                    "BRX with no target found in the c1 jump table",
                ));
            }
            ctx.note(format!(
                "Failed to find targets for BRX instruction at 0x{:X}.",
                op.pc
            ));
            return Ok(());
        }
        let (offset, source) = if op.ampere {
            (plan[0], reg(plan[1], if plan[2] == 0 { 1 } else { 3 }))
        } else {
            (8 + (plan[0] >> 8), reg(plan[0] & 255, 1))
        };
        let next = (op.pc as i32).wrapping_add(offset);
        let address = ctx.add(op::ADD, [source, V::Const(next)]);
        let mut targets = block.successors[start..].to_vec();
        targets.sort_unstable();
        if op.ampere {
            targets.dedup();
        }
        // Keep duplicate Maxwell addresses through the predecessor check.
        // A shared or backward target needs the descending compare sequence
        // here, so other incoming paths never read an undefined selector.
        let mut chain = true;
        for &target in &targets[..targets.len() - 1] {
            let label = self
                .blocks
                .get(&target)
                .ok_or_else(|| anyhow!("Invalid BRX target at 0x{target:X}."))?;
            if target <= block.address
                || label.predecessors > 1
                || (op.ampere
                    && (label.predecessors == 0
                        || (block.falls_through && target == block.successors[0])))
            {
                chain = false;
                break;
            }
        }
        if chain {
            for pair in targets.windows(2) {
                if pair[0] != pair[1] {
                    self.blocks.get_mut(&pair[0]).unwrap().test = Some((address, pair[1]));
                }
            }
        } else {
            let mut last = None;
            for &target in targets[1..].iter().rev() {
                if last != Some(target) {
                    let test = ctx.add(op::COMPARE_EQUAL, [address, V::Const(target as i32)]);
                    ctx.write(op::BRANCH_IF_TRUE, [self.label(target)?], [test]);
                }
                last = Some(target);
            }
        }
        ctx.write(op::BRANCH, [self.label(targets[0])?], []);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
