// SPDX-License-Identifier: MIT
//! Folding, simplification and copy propagation for flat SSA. Adapted from
//! Ryujinx.Graphics.Shader/Translation/Optimizations/{ConstantFolding,
//! Simplification,Optimizer}.cs. Copyright (c) Ryujinx Team and Contributors.
use super::*;
use std::sync::LazyLock;

const BASES: usize = 128;
const WIDTH: usize = 64;

static RULES: LazyLock<Vec<[u8; WIDTH]>> = LazyLock::new(|| {
    let mut rows = vec![[0; WIDTH]; 3 * BASES];
    for (index, row) in rows.iter_mut().enumerate() {
        crate::simplify::compile(index / BASES, index % BASES, row);
    }
    rows
});

fn kind(v: V) -> usize {
    match v {
        V::Const(x @ -1..=1) => (x + 2) as usize,
        V::Const(_) => 4,
        _ => 0,
    }
}

fn fold(ctx: &Context, inst: &mut Inst) -> Result<bool> {
    if inst.dst.len() != 1 || inst.src.is_empty() || inst.src.len() > 4 {
        return Ok(false);
    }
    if inst.op == op::LOAD && (inst.storage != storage::CONSTANT_BUFFER || inst.src.len() != 4) {
        return Ok(false);
    }
    let mut args = [0, 0, 0, inst.index];
    for (i, &src) in inst.src.iter().enumerate() {
        let V::Const(n) = src else {
            return Ok(false);
        };
        args[i] = n;
    }
    let value = match crate::folding::evaluate(inst.op, args) {
        Err(-1) => bail!("Shader constant division overflow"),
        Err(-2) => bail!("Invalid shader constant clamp bounds"),
        Err(_) => return Ok(false),
        Ok(result) if inst.op == op::LOAD => {
            let Some(slot) = ctx
                .resources
                .constant_slot(args[0])
                .filter(|_| args[1] == 0)
            else {
                return Ok(false);
            };
            if result < 0 {
                V::Const(0)
            } else {
                V::Cbuf(slot, result)
            }
        }
        Ok(result) => V::Const(result),
    };
    copy(inst, value);
    Ok(true)
}

/// The static simplifier asks for only the facts needed by this opcode.
fn simplify(
    ctx: &mut Context,
    code: &mut [Inst],
    defs: &Defs,
    index: usize,
    extra: &mut Vec<(usize, Inst)>,
) -> bool {
    let inst = &code[index];
    if inst.dst.len() != 1 || inst.base() as usize >= BASES || inst.op >> 16 >= 3 {
        return false;
    }
    let row = &RULES[(inst.op as usize >> 16) * BASES + inst.base() as usize];
    if row[0] == 0 || inst.src.is_empty() {
        return false;
    }
    let x = inst.src[0];
    let y = inst.src.get(1).copied().unwrap_or_default();
    let producer = |v| defs.producer(code, v);
    let boolean = |v| {
        if producer(v)
            .is_some_and(|a| (op::COMPARE_EQUAL..=op::COMPARE_NOT_EQUAL).contains(&a.base()))
        {
            5
        } else {
            kind(v)
        }
    };
    let key = match row[0] {
        2 => kind(x),
        3 => usize::from(producer(x).is_some_and(|a| a.op == op::BITWISE_NOT)),
        4 => boolean(x) * 6 + boolean(y),
        5 if let (Some(a), Some(b)) = (producer(x), producer(y))
            && a.op == op::BITWISE_EXCLUSIVE_OR
            && b.op == op::BITWISE_EXCLUSIVE_OR =>
        {
            32 | usize::from(x != y)
                | usize::from(b.src[0] == x) << 1
                | usize::from(b.src[1] == a.src[1]) << 2
                | usize::from(defs.uses(x) == 2) << 3
        }
        6 => usize::from(crate::replay::same_float(producer, x, y)),
        _ => kind(x) * 5 + kind(y),
    };
    let value = match row[1 + key] {
        1 => x,
        2 => y,
        3 => inst.src[2],
        4 | 8 => V::Const(0),
        5 => V::Const(-1),
        6 => producer(x).unwrap().src[0],
        7 => {
            let ai = defs.index(x).unwrap();
            let bi = defs.index(y).unwrap();
            let first = code[ai].src[0];
            let second = code[ai].src[1];
            copy(&mut code[ai], second);
            copy(&mut code[bi], first);
            x
        }
        9 => {
            let value = crate::replay::unwrap_for_isnan(producer, x);
            let result = ctx.local();
            let test = op::IS_NAN | (inst.op & !op::MASK);
            extra.push((index, Inst::new(test, [result], [value])));
            let dst = inst.dst[0];
            code[index] = Inst::new(op::BITWISE_NOT, [dst], [result]);
            return true;
        }
        _ => return false,
    };
    copy(&mut code[index], value);
    true
}

/// Collapse unpack(pack(a,b)) and recognize derivatives computed from a
/// quad shuffle plus a lane-dependent swizzled add.
fn bypass(code: &mut [Inst], defs: &Defs, i: usize) -> bool {
    let inst = &code[i];
    if !matches!(inst.op, op::UNPACK_HALF2X16 | op::SWIZZLE_ADD) {
        return false;
    }
    let Some(&dst) = inst.src.first() else {
        return false;
    };
    let Some(producer) = defs.producer(code, dst) else {
        return false;
    };
    if producer.dst.first() != Some(&dst) || producer.src.len() < 2 {
        return false;
    }
    static REWRITES: LazyLock<[policy::Rewrite; 3]> = LazyLock::new(policy::rewrites_for_copy);
    let d = defs.decision(producer, true);
    for rule in &REWRITES[d.first as usize..d.end as usize] {
        if rule.user != inst.op
            || (rule.lane != 0
                && (producer.src[1] != V::Const(rule.lane)
                    || producer.src.get(2) != Some(&V::Const(rule.bound))))
        {
            continue;
        }
        let mut facts = 1 | (u32::from(inst.index == 1) << 1);
        if rule.mask != 0 {
            facts |= u32::from(inst.src.get(1) == producer.src.first()) << 2;
            facts |= u32::from(inst.src.get(2) == Some(&V::Const(rule.mask))) << 3;
        }
        let pick = (rule.picks >> (2 * facts)) & 3;
        if pick != 0 {
            let value = producer.src[pick as usize - 1];
            code[i] = Inst::new(rule.result, std::mem::take(&mut code[i].dst), [value]);
            return true;
        }
    }
    false
}

fn resolve(aliases: &HashMap<V, V>, mut v: V) -> V {
    while let V::Local(_) = v
        && let Some(&source) = aliases.get(&v)
    {
        v = source;
    }
    v
}

/// One forward scan resolves ordinary chains. A second assignment sweep
/// covers back-edge operands and other uses that precede the definition.
pub(super) fn rewrite(ctx: &mut Context, code: &mut Vec<Inst>) -> Result<bool> {
    let defs = Defs::new(code);
    let mut keep = defs.live(code);
    let mut aliases = HashMap::new();
    let mut extra = Vec::new();
    let mut changed = false;
    for i in 0..code.len() {
        if !keep[i] {
            changed = true;
            continue;
        }
        for v in &mut code[i].src {
            *v = resolve(&aliases, *v);
        }
        changed |= bypass(code, &defs, i);
        changed |= fold(ctx, &mut code[i])? || simplify(ctx, code, &defs, i, &mut extra);
        let inst = &code[i];
        let d = defs.decision(inst, true);
        if d.flags & policy::FORWARD == 0 || inst.src.is_empty() || inst.dst.len() != 1 {
            continue;
        }
        let dst = inst.dst[0];
        let src = inst.src[0];
        if d.flags & policy::REQUIRE_EQUAL != 0 && !inst.src.iter().all(|&v| v == src) {
            continue;
        }
        if dst != src && defs.index(dst).is_some() && defs.immutable(src) {
            aliases.insert(dst, src);
            keep[i] = false;
            changed = true;
        }
    }
    if !changed {
        return Ok(false);
    }
    let mut insert = extra.into_iter().peekable();
    let mut result = Vec::with_capacity(code.len());
    for (i, mut inst) in code.drain(..).enumerate() {
        if !keep[i] {
            continue;
        }
        if insert.peek().is_some_and(|(j, _)| *j == i) {
            let (_, mut test) = insert.next().unwrap();
            test.src[0] = resolve(&aliases, test.src[0]);
            result.push(test);
        }
        for v in &mut inst.src {
            *v = resolve(&aliases, *v);
        }
        result.push(inst);
    }
    *code = result;
    Ok(true)
}
