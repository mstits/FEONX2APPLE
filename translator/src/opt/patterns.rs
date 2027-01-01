// SPDX-License-Identifier: MIT
//! Replay of arithmetic pattern analysis on SSA. Adapted from Ryujinx
//! Graphics.Shader/Translation/Optimizations/{Optimizer,XmadOptimizer}.cs.
//! Copyright (c) Ryujinx Team and Contributors and 2026 seedds.
use super::*;
use crate::{float_opts as fp, xmad as xm};

#[derive(Default)]
struct Values {
    index: HashMap<V, i32>,
    ordered: Vec<V>,
}

impl Values {
    fn id(&mut self, v: V) -> i32 {
        *self.index.entry(v).or_insert_with(|| {
            let next = self.ordered.len() as i32;
            self.ordered.push(v);
            next
        })
    }

    fn value(&self, i: i32) -> V {
        self.ordered[i as usize]
    }
}

/// Build a shared producer graph, stopping at phis and unrelated operations.
/// The XMAD matcher accounts for overlapping roots in original program order.
pub(super) fn xmad(ctx: &mut Context, code: &mut Vec<Inst>) -> Result<()> {
    if !code.iter().any(|inst| inst.op == op::ADD) {
        return Ok(());
    }
    let defs = Defs::new(code);
    let mut values = Values::default();
    let mut edits = Vec::new();
    let mut roots = Vec::new();
    for (i, inst) in code.iter().enumerate() {
        let ([dst], [x, y]) = (&inst.dst[..], &inst.src[..]) else {
            continue;
        };
        if inst.op != op::ADD || defs.index(*dst) != Some(i) {
            continue;
        }
        let producer = |v| defs.producer(code, v).map(|a| a.op);
        if !match producer(*y) {
            Some(op::ADD) => true,
            Some(op::COPY | op::MULTIPLY) => producer(*x) == Some(op::SHIFT_LEFT),
            _ => false,
        } {
            continue;
        }
        roots.push(i);
        edits.push(xm::Edit {
            dest: values.id(*dst),
            x: values.id(*x),
            y: values.id(*y),
            addend: -1,
        });
    }
    if roots.is_empty() {
        return Ok(());
    }
    let mut rows = Vec::with_capacity(values.ordered.len() + roots.len());
    while rows.len() < values.ordered.len() {
        let v = values.ordered[rows.len()];
        let mut def = xm::Def::default();
        if let V::Const(bits) = v {
            def.inst = -1;
            def.a = bits;
        } else if let Some(a) = defs.producer(code, v) {
            match a.op {
                op::COPY => {
                    def.inst = a.op;
                    def.a = values.id(a.src[0]);
                }
                op::ADD
                | op::MULTIPLY
                | op::BITWISE_AND
                | op::BITWISE_OR
                | op::SHIFT_LEFT
                | op::SHIFT_RIGHT_U32 => {
                    def.inst = a.op;
                    def.a = values.id(a.src[0]);
                    def.b = values.id(a.src[1]);
                }
                _ => {}
            }
        }
        rows.push(def);
    }
    rows.resize(rows.len() + roots.len(), xm::Def::default());
    let count = xm::plan(&mut rows, &mut edits);
    ensure!(
        count == roots.len() as i32,
        "Incomplete Maxwell XMAD pattern"
    );
    let mut pending = roots
        .into_iter()
        .zip(edits)
        .filter(|(_, e)| e.x >= 0)
        .peekable();
    if pending.peek().is_none() {
        return Ok(());
    }
    let mut out = Vec::with_capacity(code.len());
    for (i, inst) in code.drain(..).enumerate() {
        if pending.peek().is_some_and(|(idx, _)| *idx == i) {
            let (_, edit) = pending.next().unwrap();
            let dest = inst.dst[0];
            let product = if edit.addend < 0 { dest } else { ctx.local() };
            out.push(Inst::new(
                op::MULTIPLY,
                [product],
                [values.value(edit.x), values.value(edit.y)],
            ));
            if edit.addend >= 0 {
                out.push(Inst::new(
                    op::ADD,
                    [dest],
                    [product, values.value(edit.addend)],
                ));
            }
        } else {
            out.push(inst);
        }
    }
    *code = out;
    Ok(())
}

/// Snapshot only conditional-select roots that can participate in zero
/// handling and subnormal elimination. Users are grouped by source so the
/// planner can update them as it shares flushes across dominated blocks.
pub(super) fn float(code: &mut [Inst]) -> Result<bool> {
    if !code.iter().any(|inst| inst.op == op::CONDITIONAL_SELECT) {
        return Ok(false);
    }
    let defs = Defs::new(code);
    let mut values = Values::default();
    // Zero is an absent producer in the floating-point graph.
    values.ordered.push(V::Undef);
    let mut root_sites = Vec::new();
    for (i, inst) in code.iter().enumerate() {
        if inst.op != op::CONDITIONAL_SELECT
            || inst.src.len() != 3
            || inst.dst.len() != 1
            || defs.index(inst.dst[0]) != Some(i)
        {
            continue;
        }
        if let Some(test) = defs.producer(code, inst.src[0])
            && (test.op == op::COMPARE_EQUAL || test.op == op::FP32 | op::COMPARE_LESS)
        {
            values.id(inst.dst[0]);
            root_sites.push(i);
        }
    }
    let roots = root_sites.len();
    if roots == 0 {
        return Ok(false);
    }

    let graph = Graph::new(code)?;
    let blocks = graph
        .blocks
        .iter()
        .map(|b| fp::Block {
            parent: b.dom as i32,
            end: root_sites.partition_point(|&i| i < b.end) as i32,
        })
        .collect::<Vec<_>>();
    let mut users = vec![Vec::new(); roots + 1];
    for (i, inst) in code.iter().enumerate() {
        for (slot, &src) in inst.src.iter().enumerate() {
            let Some(&dest) = values.index.get(&src) else {
                continue;
            };
            if dest as usize > roots || inst.src[..slot].contains(&src) {
                continue;
            }
            let mut user = 0;
            if let Some(&result) = inst.dst.first()
                && defs.index(result) == Some(i)
            {
                user = if (op::COMPARE_EQUAL..=op::COMPARE_NOT_EQUAL).contains(&inst.base()) {
                    values.id(result)
                } else {
                    values.index.get(&result).copied().unwrap_or(0)
                };
            }
            users[dest as usize].push(fp::Use { dest, user });
        }
    }
    let mut rows = vec![fp::Def::default()];
    while rows.len() < values.ordered.len() {
        let v = values.ordered[rows.len()];
        let (kind, value) = facts(v);
        let mut def = fp::Def {
            kind,
            value,
            ..Default::default()
        };
        if let Some(inst) = defs.producer(code, v).filter(|inst| inst.op != PHI) {
            def.inst = inst.op;
            def.arity = inst.src.len() as i32;
            let shift = ((inst.op as u32 >> 16).min(3)) * 2;
            let count = policy::decide(opcode(inst), 0).float_inputs >> shift & 3;
            for (source, slot) in inst
                .src
                .iter()
                .zip([&mut def.a, &mut def.b, &mut def.c])
                .take(count as usize)
            {
                *slot = values.id(*source);
            }
        }
        rows.push(def);
    }
    let users = users.into_iter().flatten().collect::<Vec<_>>();
    let edits = fp::optimize(&rows, &blocks, &users)
        .ok_or_else(|| anyhow!("Invalid float optimization graph"))?;
    for edit in &edits {
        ensure!(
            edit.slot != -2,
            "Invalid operand count for floating-point selection"
        );
        let target = defs
            .index(values.value(edit.target))
            .ok_or_else(|| anyhow!("Missing floating-point producer"))?;
        let value = values.value(edit.source);
        if edit.slot < 0 {
            copy(&mut code[target], value);
        } else {
            code[target].src[edit.slot as usize] = value;
        }
    }
    Ok(!edits.is_empty())
}

const MUL: i32 = op::FP32 | op::MULTIPLY;
const DIV: i32 = op::FP32 | op::DIVIDE;

fn describe(defs: &Defs, code: &[Inst], value: V) -> policy::Arm {
    let mut arm = policy::Arm::default();
    let Some(inst) = defs
        .producer(code, value)
        .filter(|a| matches!(a.op, MUL | DIV))
    else {
        return arm;
    };
    arm.inst = inst.op;
    arm.arity = inst.src.len() as i32;
    if let [left, right, ..] = inst.src[..] {
        (arm.left_kind, arm.left_value) = facts(left);
        if let Some(a) = defs.producer(code, left) {
            arm.left_inst = a.op;
            arm.left_storage = a.storage;
        }
        if let Some(b) = defs.producer(code, right) {
            arm.right_inst = b.op;
            arm.right_storage = b.storage;
            arm.right_arity = b.src.len() as i32;
            if b.op == op::LOAD
                && let [var, elem] = b.src[..]
            {
                (arm.variable_kind, arm.variable) = facts(var);
                (arm.element_kind, arm.element) = facts(elem);
            }
        }
    }
    arm
}

/// Cancel the W interpolation adjustment only for the paired reciprocal
/// and multiply proven to read the same fragment coordinate.
pub(super) fn fragment(code: &mut [Inst]) -> Result<()> {
    let defs = Defs::new(code);
    for i in 0..code.len() {
        if code[i].op != MUL {
            continue;
        }
        let [a, b] = code[i].src[..] else {
            bail!("Invalid fragment multiply")
        };
        let product = policy::Product {
            lhs: describe(&defs, code, a),
            rhs: describe(&defs, code, b),
            choice: 0,
        };
        let choice = product
            .choose()
            .map_err(|_| anyhow!("Invalid fragment product"))?;
        if choice != 0 {
            let arm = defs
                .producer(code, code[i].src[choice as usize - 1])
                .unwrap();
            let value = arm.src[0];
            copy(&mut code[i], value);
        }
    }
    Ok(())
}
