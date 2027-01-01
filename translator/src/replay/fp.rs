// SPDX-License-Identifier: MIT
//! Floating-point, comparison and conversion replay for Maxwell and Ampere.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit{AluHelper,
//! FloatArithmetic,FloatComparison,Conversion}.cs and Optimizer.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use super::*;
use crate::float_patterns::{Def, Graph, Site};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

pub(super) fn emit(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    match op.emitter {
        "EmitFloat" => arithmetic(ctx, plan),
        "EmitComparison" => comparison(ctx, plan),
        "EmitConversionPlan" => conversion(ctx, plan),
        other => bail!("Invalid floating-point emitter {other}"),
    }
}

pub(super) fn indexed(ctx: &mut Ctx, op: i32, index: i32, src: impl Into<Vec<V>>) -> V {
    let value = ctx.local();
    let mut inst = Inst::new(op, [value], src);
    inst.index = index;
    ctx.push(inst);
    value
}

pub(super) fn set_dest(ctx: &mut Ctx, value: V, rd: i32, wide: bool) {
    if wide {
        for index in [0, 1] {
            let component = indexed(ctx, op::UNPACK_DOUBLE2X32, index, [value]);
            ctx.copy(gpr(rd | index), component);
        }
    } else {
        ctx.copy(gpr(rd), value);
    }
}

pub(super) fn saturate(ctx: &mut Ctx, value: V, fp: i32) -> V {
    let (lo, hi) = if fp == op::FP64 {
        let low = ctx.add(op::PACK_DOUBLE2X32, [V::Const(0), V::Const(0)]);
        let high = ctx.add(op::PACK_DOUBLE2X32, [V::Const(0), V::Const(0x3ff0_0000)]);
        (low, high)
    } else {
        (V::Const(0), V::Const(0x3f80_0000))
    };
    ctx.add(fp | op::CLAMP, [value, lo, hi])
}

pub(super) fn abs_neg(ctx: &mut Ctx, mut value: V, abs: bool, neg: bool, fp: i32) -> V {
    if abs {
        value = ctx.add(fp | op::ABSOLUTE, [value]);
    }
    if neg {
        value = ctx.add(fp | op::NEGATE, [value]);
    }
    value
}

// emit_float uses three-bit slots. A result may replace any input slot.
// Wide immediate operands occupy the high word of a packed f64 only.
fn arithmetic(ctx: &mut Ctx, plan: &[i32]) -> Result<()> {
    let Some((&header, steps)) = plan.split_first() else {
        bail!("Missing Maxwell floating-point plan");
    };
    let fp = if header & 256 == 0 {
        op::FP32
    } else {
        op::FP64
    };
    let mut slots = [V::Undef; 8];
    let mut words = steps.iter().copied();
    while let Some(word) = words.next() {
        let step = word & 255;
        let dst = ((word >> 8) & 7) as usize;
        let arg = (word as u32 >> 11) as i32;
        slots[dst] = match step {
            0 => gpr(arg),
            1 => V::Const(
                words
                    .next()
                    .ok_or_else(|| anyhow!("Truncated Maxwell literal"))?,
            ),
            2 => V::Cbuf(arg >> 14, arg & 0x3fff),
            3 => pred(arg),
            4 => slots[arg as usize],
            5 | 6 => indexed(ctx, op::UNPACK_HALF2X16, step - 5, [slots[arg as usize]]),
            7..=9 => {
                let inst = (arg & 255) | if arg & 256 != 0 { fp } else { 0 };
                let inputs = [9, 12, 15].map(|pos| slots[((arg >> pos) & 7) as usize]);
                ctx.add(inst, &inputs[..(step - 6) as usize])
            }
            10 => saturate(ctx, slots[dst], fp),
            11 => flush_signed(ctx, slots[dst]),
            12 => replay(ctx, 25, &slots[..2]),
            13 => add_rounded(ctx, arg, slots[0], slots[1]),
            14 => multiply_rounded(
                ctx,
                arg,
                slots[0],
                slots[1],
                (slots[4] != V::Undef).then_some(slots[4]),
            ),
            15 => fma_rounded(ctx, arg, slots[0], slots[1], slots[2]),
            16 => deferred(ctx, slots[dst], arg),
            17 => {
                ctx.note(format!("Invalid FP multiply scale \"{arg}\"."));
                continue;
            }
            18 | 19 => {
                let inst = if step == 18 {
                    op::HALF2_ADD
                } else {
                    op::HALF2_MUL
                };
                ctx.add(inst, [slots[0], slots[1], V::Const(arg)])
            }
            20 => ctx.add(op::HALF2_FMA, [slots[0], slots[1], slots[2], V::Const(arg)]),
            21 => ctx.add(op::PACK_DOUBLE2X32, [gpr(arg & 255), gpr(arg >> 8)]),
            22 => ctx.add(op::PACK_DOUBLE2X32, [V::Const(0), V::Const(arg << 12)]),
            23 => ctx.add(
                op::PACK_DOUBLE2X32,
                [
                    V::Cbuf(arg >> 14, arg & 0x3fff),
                    V::Cbuf(arg >> 14, header >> 10),
                ],
            ),
            24 => V::Const(word & !0x7ff),
            25 => ctx.add(op::BITWISE_NOT, [pred(arg)]),
            _ => bail!("Invalid Maxwell floating-point step"),
        };
    }
    set_dest(ctx, slots[3], header & 255, fp == op::FP64);
    if header & 512 != 0 {
        set_fp_zn_flags(ctx, slots[3], fp);
    }
    Ok(())
}

fn comparison(ctx: &mut Ctx, plan: &[i32]) -> Result<()> {
    ensure!(
        !plan.is_empty() && plan.len() <= 36,
        "Invalid Maxwell comparison plan"
    );
    let mut values = [V::Undef; 36];
    for (index, &word) in plan.iter().enumerate() {
        let [inst, a, b, c] = word.to_le_bytes().map(i32::from);
        values[index] = match inst {
            240 => reg(a, b),
            241 => V::Const(word >> 8),
            243 => V::Cbuf(a & 31, (word as u32 >> 13) as i32),
            244 => {
                ctx.copy(reg(b, c), values[a as usize]);
                continue;
            }
            248 => V::Const(word & !255),
            op::CONDITIONAL_SELECT => ctx.add(inst, [a, b, c].map(|i| values[i as usize])),
            op::UNPACK_HALF2X16 => indexed(ctx, inst, b, [values[a as usize]]),
            op::ABSOLUTE | op::NEGATE | op::IS_NAN | op::BITWISE_NOT => {
                ctx.add(inst | c << 16, [values[a as usize]])
            }
            _ => ctx.add(inst | c << 16, [values[a as usize], values[b as usize]]),
        };
    }
    Ok(())
}

fn conversion(ctx: &mut Ctx, plan: &[i32]) -> Result<()> {
    ensure!(
        !plan.is_empty() && plan.len() <= 128 && plan.len().is_multiple_of(2),
        "Invalid Maxwell conversion plan"
    );
    let mut values = [V::Undef; 64];
    for (id, &[inst, arg]) in plan.as_chunks::<2>().0.iter().enumerate() {
        values[id] = match inst {
            -1 => V::Const(arg),
            -2 => reg(arg & 255, arg >> 8),
            -3 => V::Cbuf(arg >> 16, arg & 65535),
            -4 => {
                ctx.copy(
                    reg(arg & 255, (arg >> 8) & 255),
                    values[(arg >> 16) as usize],
                );
                continue;
            }
            -5 => bail!("Invalid floating point type \"{arg}\"."),
            -6 => {
                ctx.note("Invalid I2I encoding.");
                continue;
            }
            -7 => {
                ctx.note("Unimplemented 64-bits F2I.");
                continue;
            }
            _ => {
                let arity = (inst as u32 >> 24) as usize;
                let args = arg.to_le_bytes().map(|src| values[src as usize]);
                indexed(ctx, inst & 0x3ffff, (inst >> 20) & 1, &args[..arity])
            }
        };
    }
    Ok(())
}

// One immutable copy per translator. The first 46 entries delimit the 45
// programs. All operation records follow the proof and classification tables.
static PLANS: LazyLock<Vec<i32>> = LazyLock::new(crate::alu_analysis::build);
const RULES: usize = 46;
const CLASSIFICATIONS: usize = RULES + 3 * 512;
const WRAPPERS: usize = CLASSIFICATIONS + 1024;
const FOLDS: usize = WRAPPERS + 3 * 256;

fn replay(ctx: &mut Ctx, id: i32, inputs: &[V]) -> V {
    let plan = &*PLANS;
    let mut p = plan[id as usize] as usize;
    let end = plan[id as usize + 1] as usize;
    let mut values = [V::Undef; 16];
    values[..inputs.len()].copy_from_slice(inputs);
    let mut result = V::Undef;
    while p < end {
        let header = plan[p];
        p += 1;
        let count = ((header >> 18) & 3) as usize;
        let mut src = Vec::with_capacity(count);
        for i in 0..count {
            let value = plan[p];
            p += 1;
            src.push(if header & (1 << (25 + i)) != 0 {
                V::Const(value)
            } else {
                values[value as usize]
            });
        }
        result = match (header >> 28) & 3 {
            1 => V::Reg(0, 0),
            2 => V::Reg(1, 0),
            _ => ctx.local(),
        };
        values[((header >> 20) & 31) as usize] = result;
        let mut inst = Inst::new(header & 0x3ffff, [result], src);
        inst.force_precise = header & (1 << 30) != 0;
        ctx.push(inst);
    }
    result
}

pub(super) fn flush_signed(ctx: &mut Ctx, x: V) -> V {
    replay(ctx, 27, &[x])
}

pub(super) fn apply_fmz(ctx: &mut Ctx, a: V, b: V, result: V, zero: V) -> V {
    replay(ctx, 26, &[a, b, result, zero])
}

pub(super) fn add_rounded(ctx: &mut Ctx, mode: i32, a: V, b: V) -> V {
    replay(ctx, mode, &[a, b])
}

pub(super) fn multiply_rounded(ctx: &mut Ctx, mode: i32, a: V, b: V, scale: Option<V>) -> V {
    match scale {
        None => replay(ctx, 8 + mode, &[a, b]),
        Some(k) => {
            let bits = k
                .constant()
                .expect("FMUL scaling is an immediate power of two");
            let start = if f32::from_bits(bits as u32) < 1.0 {
                12
            } else {
                16
            };
            replay(ctx, start + mode, &[a, b, k])
        }
    }
}

pub(super) fn fma_rounded(ctx: &mut Ctx, mode: i32, a: V, b: V, c: V) -> V {
    replay(ctx, 4 + mode, &[a, b, c])
}

pub(super) fn set_zn_flags(ctx: &mut Ctx, value: V, extended: bool) {
    replay(ctx, 38 + i32::from(extended), &[value, V::Reg(0, 0)]);
}

pub(super) fn set_fp_zn_flags(ctx: &mut Ctx, value: V, fp: i32) {
    replay(ctx, 40 + i32::from(fp == op::FP64), &[value, V::Const(0)]);
}

pub(super) fn deferred(ctx: &mut Ctx, dst: V, flags: i32) -> V {
    let product = ctx
        .ops
        .last_mut()
        .expect("deferred multiplication follows product");
    debug_assert_eq!(product.dst, [dst]);
    product.fmul_rz_flags = flags;
    dst
}

// Resolve only local assignments. Distinct reads of a register carry no
// producer before SSA. The emitters use at most a handful of recent locals,
// whereas the optimizer supplies its complete SSA definition map.
fn producer(ops: &[Inst], v: V) -> Option<&Inst> {
    if matches!(v, V::Local(_)) {
        ops.iter().rev().find(|inst| inst.dst.contains(&v))
    } else {
        None
    }
}

fn wrapper(inst: i32) -> usize {
    if inst & !0x300ff != 0 || inst >= 0x30000 {
        return 0;
    }
    PLANS[WRAPPERS + ((inst & 255) | ((inst >> 8) & 768)) as usize] as usize
}

fn facts(bits: i32) -> i32 {
    let key = ((bits as u32 >> 22) & 1022) | u32::from(bits & 0x7f_ffff != 0);
    PLANS[CLASSIFICATIONS + key as usize]
}

struct Proofs<P>(P);

impl<'a, P: Fn(V) -> Option<&'a Inst>> Proofs<P> {
    fn resolve(&self, mut v: V, predicate: bool) -> Option<i32> {
        let mut state = if predicate { 4 } else { 0 };
        let mut depth = 0;
        while depth < 8 {
            let row = FOLDS + state * 9;
            if matches!(v, V::Local(_)) {
                let op = self.0(v)?;
                let action = wrapper(op.op);
                state = usize::try_from(PLANS[row + 2 + action]).ok()?;
                // A floating-point sign wrapper starts a new copy chain.
                depth = if matches!(action, 3 | 4) {
                    0
                } else {
                    depth + 1
                };
                v = *op.src.first()?;
                continue;
            }
            let bits = match v {
                V::Const(bits) => bits,
                V::Reg(7, 2 | 4) if predicate => 1,
                V::Reg(255, 1) if !predicate => 0,
                _ => return None,
            };
            let raw = if predicate {
                i32::from(bits != 0)
            } else {
                bits
            };
            return Some((raw & PLANS[row]) ^ PLANS[row + 1]);
        }
        None
    }

    fn has(&self, v: V, mask: i32) -> bool {
        self.resolve(v, false)
            .is_some_and(|bits| facts(bits) & mask == mask)
    }

    fn unwrap_flush(&self, op: &Inst) -> Option<V> {
        if op.op != op::CONDITIONAL_SELECT || op.src[1] != V::Const(0) {
            return None;
        }
        let lt = self.0(op.src[0])?;
        if lt.op != op::FP32 | op::COMPARE_LESS || lt.src[1] != V::Const(0x0080_0000) {
            return None;
        }
        let abs = self.0(lt.src[0])?;
        (abs.op == op::FP32 | op::ABSOLUTE && self.same(abs.src[0], op.src[2])).then_some(op.src[2])
    }

    fn unwrap(&self, inst: &Inst) -> Option<V> {
        match wrapper(inst.op) {
            3..=5 => inst.src.first().copied(), // Abs, Negate or wide sign
            6 => self.unwrap_flush(inst),
            _ => None,
        }
    }

    fn same(&self, mut a: V, mut b: V) -> bool {
        while a != b {
            let (Some(x), Some(y)) = (self.0(a), self.0(b)) else {
                return false;
            };
            if x.op != y.op {
                return false;
            }
            let (Some(lhs), Some(rhs)) = (self.unwrap(x), self.unwrap(y)) else {
                return false;
            };
            (a, b) = (lhs, rhs);
        }
        true
    }

    fn nan_value(&self, mut v: V) -> V {
        while let Some(inner) = self.0(v).and_then(|x| self.unwrap(x)) {
            v = inner;
        }
        v
    }

    fn protected_max(&self, op: &Inst) -> bool {
        let (Some(max), Some(eq)) = (self.0(op.src[2]), self.0(op.src[0])) else {
            return false;
        };
        if self.resolve(op.src[1], false) != Some(0)
            || max.op != op::FP32 | op::MAXIMUM
            || eq.op != op::COMPARE_EQUAL
            || eq.src[1] != V::Const(0)
        {
            return false;
        }
        let Some(shift) = self.0(eq.src[0]) else {
            return false;
        };
        if shift.op != op::SHIFT_LEFT || shift.src[1] != V::Const(1) {
            return false;
        }
        (0..2).any(|i| {
            self.resolve(max.src[i], false) == Some(0) && self.same(shift.src[0], max.src[1 - i])
        })
    }

    // Proof table goals are non-subnormal, nonnegative and not negative zero.
    // High bits are sufficient local conditions. Low bits select child proofs.
    fn prove(&self, v: V, goal: usize, depth: usize) -> bool {
        const ALWAYS: i32 = 32;
        const SQUARE: i32 = 64;
        const POSITIVE_CLAMP: i32 = 128;
        const NORMAL_CLAMP: i32 = 256;
        const FLUSHED: i32 = 512;
        const GUARDED_MAX: i32 = 1024;
        const NORMAL_SUM: i32 = 2048;
        if depth > 8 {
            return false;
        }
        if let Some(bits) = self.resolve(v, false) {
            return facts(bits) & (1 << goal) != 0;
        }
        let Some(op) = self.0(v) else { return false };
        let inst = op.op;
        if inst & !0x100ff != 0 {
            return false;
        }
        let idx = (inst & 255) | ((inst >> 8) & 256);
        let rule = PLANS[RULES + goal * 512 + idx as usize];
        if rule & ALWAYS != 0 || rule & SQUARE != 0 && self.same(op.src[0], op.src[1]) {
            return true;
        }
        if rule & (POSITIVE_CLAMP | NORMAL_CLAMP) != 0
            && let (Some(lo), Some(hi)) = (
                self.resolve(op.src[1], false),
                self.resolve(op.src[2], false),
            )
            && lo
                >= if rule & NORMAL_CLAMP != 0 {
                    0x0080_0000
                } else {
                    1
                }
            && (lo..=0x7f80_0000).contains(&hi)
        {
            return true;
        }
        if rule & FLUSHED != 0 && self.unwrap_flush(op).is_some()
            || rule & GUARDED_MAX != 0 && self.protected_max(op)
        {
            return true;
        }
        if rule & NORMAL_SUM != 0 {
            return (0..2)
                .any(|i| self.prove(op.src[i], 1, depth + 1) && self.has(op.src[1 - i], 2 | 32));
        }
        let children = (rule >> 2) & 7;
        children != 0
            && (0..3).all(|i| {
                children & (1 << i) == 0 || self.prove(op.src[i], (rule & 3) as usize, depth + 1)
            })
    }
}

pub(crate) fn same_float<'a>(producer: impl Fn(V) -> Option<&'a Inst>, a: V, b: V) -> bool {
    Proofs(producer).same(a, b)
}

pub(crate) fn unwrap_for_isnan<'a>(producer: impl Fn(V) -> Option<&'a Inst>, v: V) -> V {
    Proofs(producer).nan_value(v)
}

pub(super) fn minmax(ctx: &mut Ctx, is_min: V, a: V, b: V) -> V {
    let proofs = Proofs(|v| producer(&ctx.ops, v));
    if proofs.same(a, b) {
        return a;
    }
    let choice = match proofs.resolve(is_min, true) {
        None => 0,
        Some(0) => 2,
        Some(_) => 1,
    };
    for (x, y) in [(a, b), (b, a)] {
        if let Some(neg) = producer(&ctx.ops, y)
            && wrapper(neg.op) == 4
            && proofs.same(x, neg.src[0])
        {
            return replay(ctx, 28 + choice, &[x, y, is_min]);
        }
    }
    let simple =
        proofs.has(a, 8) || proofs.has(b, 8) || (proofs.prove(a, 2, 0) && proofs.prove(b, 2, 0));
    replay(
        ctx,
        (if simple { 31 } else { 34 }) + choice,
        &[a, b, is_min],
    )
}

fn flush_denormal(ctx: &mut Ctx, v: V) -> V {
    if let V::Const(bits) = v {
        return if facts(bits) & 1 == 0 { V::Const(0) } else { v };
    }
    if Proofs(|x| producer(&ctx.ops, x)).prove(v, 0, 0) {
        v
    } else {
        replay(ctx, 37, &[v])
    }
}

pub(super) fn flush_compare(ctx: &mut Ctx, a: V, b: V) -> (V, V) {
    let proofs = Proofs(|v| producer(&ctx.ops, v));
    if proofs.same(a, b) {
        return (a, b);
    }
    // A denormal and zero compare identically against a normal nonzero
    // constant or infinity under all sixteen comparison masks.
    let (keep_a, keep_b) = (proofs.has(b, 32), proofs.has(a, 32));
    let a = if keep_a { a } else { flush_denormal(ctx, a) };
    let b = if keep_b { b } else { flush_denormal(ctx, b) };
    (a, b)
}

pub(super) fn compare(ctx: &mut Ctx, plan: i32, a: V, b: V, fp: i32) -> V {
    let test = plan & 15;
    if matches!(test, 10 | 11) {
        return V::Const(-(test & 1));
    }
    let proofs = Proofs(|v| producer(&ctx.ops, v));
    if proofs.same(a, b) {
        let same = plan >> 6;
        if same < 2 {
            return V::Const(-same);
        }
        let v = proofs.nan_value(a);
        if fp == op::FP32
            && let V::Const(bits) = v
        {
            return V::Const(-i32::from(
                f32::from_bits(bits as u32).is_nan() ^ (same == 3),
            ));
        }
        let nan = ctx.add(fp | op::IS_NAN, [v]);
        return if same == 3 {
            ctx.add(op::BITWISE_NOT, [nan])
        } else {
            nan
        };
    }

    let mut result = (test != 12).then(|| ctx.add((op::COMPARE_EQUAL + test) | fp, [a, b]));
    if plan & 32 != 0 {
        for value in [a, b] {
            if fp == op::FP32 && Proofs(|v| producer(&ctx.ops, v)).has(value, 16) {
                continue;
            }
            let nan = ctx.add(fp | op::IS_NAN, [value]);
            result = Some(match result {
                None => nan,
                Some(previous) => ctx.add(op::BITWISE_OR, [previous, nan]),
            });
        }
    }
    let result = result.unwrap_or(V::Const(0));
    if plan & 16 != 0 {
        ctx.add(op::BITWISE_NOT, [result])
    } else {
        result
    }
}

// Walk only SSA producers that could form a perspective-correct interpolation
// divide. Repeated definitions (for example at a control-flow join) are not
// evidence of such a divide and terminate that path.
#[derive(Default)]
struct RzInputs {
    ids: HashMap<V, i32>,
    values: Vec<V>,
}

impl RzInputs {
    fn id(&mut self, v: V) -> i32 {
        *self.ids.entry(v).or_insert_with(|| {
            let index = self.values.len() as i32;
            self.values.push(v);
            index
        })
    }

    fn definitions(mut self, ops: &[Inst]) -> Vec<Def> {
        if self.values.is_empty() {
            return Vec::new();
        }
        let mut producers = HashMap::new();
        for inst in ops {
            for &dst in &inst.dst {
                if matches!(dst, V::Local(_)) {
                    producers
                        .entry(dst)
                        .and_modify(|entry| *entry = None)
                        .or_insert(Some(inst));
                }
            }
        }
        let mut defs = Vec::new();
        while defs.len() < self.values.len() {
            let v = self.values[defs.len()];
            let mut def = Def::default();
            if let V::Const(bits) = v {
                def.inst = -1;
                def.a = bits;
            } else if let Some(&Some(inst)) = producers.get(&v) {
                if inst.op == op::LOAD && inst.storage == storage::INPUT {
                    if let [var, component] = inst.src[..] {
                        def.inst = -2;
                        def.a = self.id(var);
                        def.b = self.id(component);
                    } else {
                        def.inst = -3;
                    }
                } else {
                    let widths = crate::opt_copy::decide(inst.base() as usize, 0).rz_inputs;
                    let count = (widths >> (2 * ((inst.op as u32 >> 16).min(3)))) & 3;
                    if count > 0 && inst.src.len() >= count as usize {
                        def.inst = inst.op;
                        def.a = self.id(inst.src[0]);
                        if count == 2 {
                            def.b = self.id(inst.src[1]);
                        }
                    }
                }
            }
            defs.push(def);
        }
        defs
    }
}

/// Unscaled FMUL.RZ keeps its original two operands until register promotion
/// can identify interpolation divides. Other products get the directed
/// correction immediately before their first use.
pub(crate) fn expand_deferred(ctx: &mut Ctx, ops: &mut Vec<Inst>) -> Result<()> {
    if !ops.iter().any(|inst| inst.fmul_rz_flags != 0) {
        return Ok(());
    }
    let mut sites = Vec::new();
    let mut inputs = RzInputs::default();
    let used: HashSet<V> = ops
        .iter()
        .flat_map(|inst| inst.src.iter().copied())
        .collect();
    for inst in ops.iter().filter(|inst| inst.fmul_rz_flags != 0) {
        ensure!(
            inst.op == op::FP32 | op::MULTIPLY && inst.src.len() == 2 && inst.dst.len() == 1,
            "Invalid deferred FMUL instruction"
        );
        let dst = inst.dst[0];
        let live = used.contains(&dst);
        sites.push(Site {
            dest: if live && ctx.defs.stage == 5 && matches!(dst, V::Local(_)) {
                inputs.id(dst)
            } else {
                -1
            },
            flags: inst.fmul_rz_flags,
            live: i32::from(live),
        });
    }
    let mut defs = inputs.definitions(ops);
    ensure!(
        Graph(&mut defs).plan(&mut sites),
        "Invalid deferred FMUL graph"
    );
    let mut sites = sites.into_iter();
    let start = ctx.ops.len();
    ctx.ops.reserve(ops.len());
    for mut inst in ops.drain(..) {
        if inst.fmul_rz_flags != 0 {
            inst.fmul_rz_flags = 0;
            let site = sites.next().expect("one site per deferred FMUL");
            if site.flags != 0 {
                // 20..23: round toward zero with optional FTZ and FMZ.
                // 24: an interpolation divide needs only zero-product handling.
                let id = if site.flags == 4 {
                    24
                } else {
                    20 + ((site.flags >> 1) & 3)
                };
                let value = replay(ctx, id, &inst.src);
                inst.op = op::COPY;
                inst.src.clear();
                inst.src.push(value);
            }
        }
        ctx.ops.push(inst);
    }
    ops.extend(ctx.ops.drain(start..));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Evaluate the actual SSA operations. Unlike a host-language !=, the
    // ordered SPIR-V comparison returns false when either operand is NaN.
    fn execute(ctx: &Ctx, inputs: [f32; 3]) -> i32 {
        let mut values = HashMap::new();
        for (i, x) in inputs.into_iter().enumerate() {
            values.insert(gpr(i as i32 + 3), x.to_bits() as i32);
        }
        for inst in &ctx.ops {
            let mut args = [0; 4];
            for (&src, slot) in inst.src.iter().zip(&mut args) {
                *slot = src.constant().unwrap_or_else(|| values[&src]);
            }
            let [x, y, z, _] = args.map(|v| f32::from_bits(v as u32));
            let result = match (inst.base(), inst.op & !op::MASK) {
                (op::COPY, _) => args[0],
                (op::CONDITIONAL_SELECT, _) => {
                    if args[0] != 0 {
                        args[1]
                    } else {
                        args[2]
                    }
                }
                (op::COMPARE_NOT_EQUAL, op::FP32) => {
                    -i32::from(!x.is_nan() && !y.is_nan() && x != y)
                }
                (op::FUSED_MULTIPLY_ADD, op::FP32) => x.mul_add(y, z).to_bits() as i32,
                (op::MINIMUM, op::FP32) => x.min(y).to_bits() as i32,
                (op::MAXIMUM, op::FP32) => x.max(y).to_bits() as i32,
                _ => crate::folding::evaluate(inst.op, args).unwrap(),
            };
            values.insert(inst.dst[0], result);
        }
        values[&gpr(2)]
    }

    #[test]
    fn maxwell_and_ampere_comparisons_follow_every_ordered_and_unordered_mask() {
        let samples = [
            0.,
            -0.,
            1.,
            -1.,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::from_bits(1),
            f32::from_bits(0x7fa0_0000),
            f32::NAN,
        ];
        for mask in 0..16 {
            for rhs in [3, 4] {
                let mut words = Vec::new();
                let raw = 2 | (3 << 8) | ((rhs as u64) << 20) | (7 << 39) | ((mask as u64) << 48);
                crate::emit_compare::plan(83, raw, 0, &mut words);
                let mut maxwell = Ctx::default();
                comparison(&mut maxwell, &words).unwrap();
                let mut ampere = Ctx::default();
                let v = compare(
                    &mut ampere,
                    crate::compare_more::ampere(mask),
                    gpr(3),
                    gpr(rhs),
                    op::FP32,
                );
                ampere.copy(gpr(2), v);
                for a in samples {
                    for b in samples {
                        let right = if rhs == 3 { a } else { b };
                        let bit = if a.is_nan() || right.is_nan() {
                            8
                        } else if a < right {
                            1
                        } else if a > right {
                            4
                        } else {
                            2
                        };
                        for ctx in [&maxwell, &ampere] {
                            assert_eq!(execute(ctx, [a, b, 0.]), -i32::from(mask & bit != 0));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn directed_add_product_and_fma_survive_replay_and_register_writes() {
        let mut seed = 0x71ae_51fbu32;
        for mode in 0..4 {
            for row in [57, 79, 68] {
                let mut ctx = Ctx::default();
                let mut plan = Vec::new();
                let raw = 2
                    | (3 << 8)
                    | (4 << 20)
                    | if row == 68 {
                        (5 << 39) | (mode << 51)
                    } else {
                        mode << 39
                    };
                crate::emit_float::plan(row, raw, 0, &mut plan);
                arithmetic(&mut ctx, &plan).unwrap();
                let mut ops = std::mem::take(&mut ctx.ops);
                expand_deferred(&mut ctx, &mut ops).unwrap();
                ctx.ops = ops;
                let precise = ctx.ops.iter().filter(|x| x.force_precise).count();
                assert_eq!(
                    precise,
                    match (row, mode) {
                        (_, 0) | (79, _) => 0,
                        (57, _) => 3,
                        _ => 16,
                    }
                );
                for _ in 0..256 {
                    // Binary64 holds the exact product plus addend for this range.
                    let args = [(); 3].map(|_| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        f32::from_bits((seed & 0x807f_ffff) | 0x3f80_0000)
                    });
                    let [a, b, c] = args.map(f64::from);
                    let exact = match row {
                        57 => a + b,
                        79 => a * b,
                        _ => a * b + c,
                    };
                    let nearest = exact as f32;
                    let rounded = if (mode == 1 || mode == 3 && exact > 0.)
                        && f64::from(nearest) > exact
                    {
                        nearest.next_down()
                    } else if (mode == 2 || mode == 3 && exact < 0.) && f64::from(nearest) < exact {
                        nearest.next_up()
                    } else {
                        nearest
                    };
                    assert_eq!(execute(&ctx, args), rounded.to_bits() as i32);
                }
            }
        }
    }

    #[test]
    fn both_halves_keep_their_lanes_and_double_words_keep_their_bank() {
        for i in 0..256u64 {
            let mut ctx = Ctx::default();
            let mut plan = Vec::new();
            let bank = i & 31;
            let address = 0x3fff - (i >> 5);
            let packed = (bank << 34) | (address << 20);
            let read = V::Cbuf(bank as i32, address as i32);
            let lane = (i >> 5) & 1;
            let half = packed | (lane << 41) | (1 << 10) | (2 << 8) | 2;
            crate::emit_convert::plan(53, half, 0, &mut plan);
            conversion(&mut ctx, &plan).unwrap();
            for (index, inst) in ctx.ops[..2].iter().enumerate() {
                assert_eq!((inst.op, inst.index), (op::UNPACK_HALF2X16, index as i32));
                assert_eq!(inst.src, [read]);
            }
            assert_eq!(ctx.ops[2].src, ctx.ops[lane as usize].dst);
            let double = packed | (3 << 10) | (2 << 8) | 2;
            plan.clear();
            ctx.ops.clear();
            crate::emit_convert::plan(53, double, 0, &mut plan);
            conversion(&mut ctx, &plan).unwrap();
            assert_eq!(ctx.ops[0].op, op::PACK_DOUBLE2X32);
            assert_eq!(
                ctx.ops[0].src,
                [read, V::Cbuf(bank as i32, address as i32 + 1)]
            );
            assert_eq!(ctx.ops[1].op, op::CONVERT_FP64_TO_FP32);
            assert_eq!(ctx.ops[2].dst, [gpr(2)]);
        }
    }

    #[test]
    fn ampere_minmax_and_flush_proofs_preserve_zero_sign_and_nan_origin() {
        for i in 0..256 {
            let mut ctx = Ctx::default();
            let min = i & 1 == 0;
            let a = if i & 2 == 0 { 0.0_f32 } else { -0.0 };
            let b = if i & 4 == 0 { 0.0_f32 } else { -0.0 };
            let p = V::Const(-i32::from(min));
            let choice = minmax(&mut ctx, p, gpr(3), gpr(4));
            ctx.copy(gpr(2), choice);
            let expected = if min {
                a.to_bits() | b.to_bits()
            } else {
                a.to_bits() & b.to_bits()
            };
            assert_eq!(execute(&ctx, [a, b, 0.]), expected as i32);

            let x = gpr(i % 255);
            let (left, right) = flush_compare(&mut ctx, x, V::Const(1 + i));
            assert_eq!(right, V::Const(0));
            assert_eq!(unwrap_for_isnan(|v| producer(&ctx.ops, v), left), x);
            let abs = abs_neg(&mut ctx, left, true, false, op::FP32);
            let copy = abs_neg(&mut ctx, left, true, false, op::FP32);
            assert!(same_float(|v| producer(&ctx.ops, v), abs, copy));
            assert_eq!(flush_compare(&mut ctx, x, V::Const(0x3f80_0000)).0, x);
        }
    }

    #[test]
    fn deferred_corrections_omit_only_the_fragment_interpolation_case() {
        for bits in 0..256 {
            let mut ctx = Ctx::default();
            ctx.defs.stage = if bits & 1 == 0 { 5 } else { 0 };
            let component = if bits & 2 == 0 { 3 } else { 1 };
            let w = ctx.load(
                storage::INPUT,
                [V::Const(io::FRAGMENT_COORD), V::Const(component)],
            );
            let attr = ctx.load(
                storage::INPUT,
                [V::Const(io::USER_DEFINED), V::Const(bits >> 4), V::Const(0)],
            );
            let attr = ctx.add(op::FP32 | op::MULTIPLY, [attr, w]);
            let reciprocal = ctx.add(op::FP32 | op::DIVIDE, [V::Const(0x3f80_0000), w]);
            let mut args = [attr, reciprocal];
            if bits & 4 != 0 {
                args.reverse();
            }
            for _ in 0..(bits >> 5) {
                args[0] = ctx.add(op::COPY, [args[0]]);
            }
            let mul = ctx.add(op::FP32 | op::MULTIPLY, args);
            let flags = 1 | ((bits >> 2) & 6);
            deferred(&mut ctx, mul, flags);
            ctx.copy(gpr(2), mul);
            let mut ops = std::mem::take(&mut ctx.ops);
            let old = ops.len();
            expand_deferred(&mut ctx, &mut ops).unwrap();
            let unchanged = bits & 3 == 0 && flags & 4 == 0;
            assert_eq!(ops.len() == old, unchanged);
            let last = &ops[ops.len() - 2];
            assert_eq!(last.dst, [mul]);
            assert_eq!(
                last.op,
                if unchanged {
                    op::FP32 | op::MULTIPLY
                } else {
                    op::COPY
                }
            );
            assert!(ops.iter().all(|x| x.fmul_rz_flags == 0));
            assert_eq!(ops.last().unwrap().src, [mul]);
        }
    }
}
