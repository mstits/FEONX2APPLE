// SPDX-License-Identifier: MIT
//! Maxwell comparison and predicate lowering, adapted from Ryujinx.Graphics.Shader/
//! Instructions/InstEmit{Float,Integer}Comparison.cs and InstEmitAluHelper.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.
//!
//! Each word defines one operand. The low byte is the pinned Instruction or
//! an input tag, followed by up to three byte-sized indices into this plan.
//! Unary and binary FP instructions use the last byte for precision. All
//! comparison literals fit in one word, including widened half immediates.
//! No managed operand graph needs to cross the batch boundary.

type Id = i32;

const ABS: i32 = 1;
const ADD: i32 = 2;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const EQ: i32 = 32;
const GT: i32 = 33;
const GE: i32 = 34;
const GE_U: i32 = 35;
const GT_U: i32 = 36;
const LT: i32 = 37;
const LE: i32 = 38;
const LE_U: i32 = 39;
const LT_U: i32 = 40;
const NE: i32 = 41;
const SELECT: i32 = 42;
const IS_NAN: i32 = 78;
const NEG: i32 = 98;
const PACK_DOUBLE: i32 = 99;
const PACK_HALF: i32 = 100;
const SHL: i32 = 104;
const SUB: i32 = 114;
const UNPACK_HALF: i32 = 121;
const FP32: i32 = 1 << 24;
const FP64: i32 = 2 << 24;

const REGISTER: i32 = 240;
const SMALL: i32 = 241;
const CBUF: i32 = 243;
const WRITE: i32 = 244;
const HIGH: i32 = 248;

const FLAG: i32 = 0;
const GPR: i32 = 1;
const PRED: i32 = 2;

#[derive(Clone, Copy)]
enum Input {
    Reg(i32),
    Cbuf(i32),
    Imm(i32),
}

// Maxwell inputs have no producer outside this instruction. Keep just the
// facts needed by the pinned FTZ and NaN folds, including the original value
// under identical abs/neg wrappers. Independent unpack/pack results stay
// distinct even when they read the same register.
#[derive(Clone, Copy, PartialEq)]
enum Origin {
    Reg(i32),
    Const(i32),
    Local(Id),
}

#[derive(Clone, Copy)]
struct Float {
    id: Id,
    base: Id,
    origin: Origin,
    modifiers: u8,
}

impl Float {
    fn new(id: Id, origin: Origin) -> Self {
        Self {
            id,
            base: id,
            origin,
            modifiers: 0,
        }
    }

    fn same(self, other: Self) -> bool {
        self.origin == other.origin && self.modifiers == other.modifiers
    }

    fn magnitude(self) -> Option<i32> {
        match self.origin {
            Origin::Const(bits) => Some(bits & i32::MAX),
            _ => None,
        }
    }

    fn normal_or_inf(self) -> bool {
        matches!(self.magnitude(), Some(0x0080_0000..=0x7f80_0000))
    }
}

struct Builder<'a> {
    raw: u64,
    start: usize,
    words: &'a mut Vec<i32>,
}

impl Builder<'_> {
    fn bits(&self, offset: u32, mask: i32) -> i32 {
        (self.raw >> offset) as i32 & mask
    }

    fn bit(&self, offset: u32) -> bool {
        self.bits(offset, 1) != 0
    }

    fn op(&mut self, inst: i32, a: Id, b: Id) -> Id {
        let id = (self.words.len() - self.start) as Id;
        self.words.push(inst | (a << 8) | (b << 16));
        id
    }

    fn imm(&mut self, bits: i32) -> Id {
        // Integers are signed 20-bit or small masks. FP32 comes from
        // shifted Imm20 or widened halves, with a zero low byte.
        if bits & 255 == 0 {
            self.op(HIGH | bits, 0, 0)
        } else {
            self.op(SMALL, bits, 0)
        }
    }

    fn select(&mut self, condition: Id, yes: Id, no: Id) -> Id {
        self.op(SELECT | (no << 24), condition, yes)
    }

    fn source(&mut self, input: Input) -> Float {
        let (id, origin) = match input {
            Input::Reg(r) => (
                self.op(REGISTER, r, GPR),
                if r == 255 {
                    Origin::Const(0)
                } else {
                    Origin::Reg(r)
                },
            ),
            Input::Cbuf(slot_offset) => {
                let id = self.op(CBUF, slot_offset, 0);
                (id, Origin::Local(id))
            }
            Input::Imm(bits) => (self.imm(bits), Origin::Const(bits)),
        };
        Float::new(id, origin)
    }

    fn double(&mut self, input: Input) -> Float {
        let (lo, hi) = match input {
            Input::Reg(r) => (input, Input::Reg(r | 1)),
            // Keep the slot unchanged at the last word of a constant buffer.
            Input::Cbuf(packed) => (input, Input::Cbuf(packed + 32)),
            Input::Imm(_) => (Input::Imm(0), input),
        };
        let low = self.source(lo).id;
        let high = self.source(hi).id;
        let id = self.op(PACK_DOUBLE, low, high);
        Float::new(id, Origin::Local(id))
    }

    fn modify(&mut self, mut v: Float, abs: bool, neg: bool, precision: i32) -> Float {
        v.modifiers = u8::from(abs) | (u8::from(neg) << 1);
        if abs {
            v.id = self.op(precision | ABS, v.id, 0);
        }
        if neg {
            v.id = self.op(precision | NEG, v.id, 0);
        }
        v
    }

    fn half_pair(&mut self, input: Input, swizzle: i32, abs: bool, neg: bool) -> [Float; 2] {
        let v = self.source(input);
        let pair = match swizzle {
            1 => [v; 2],
            _ => {
                let lanes = [i32::from(swizzle == 3), i32::from(swizzle != 2)];
                lanes.map(|lane| {
                    let id = self.op(UNPACK_HALF, v.id, lane);
                    Float::new(id, Origin::Local(id))
                })
            }
        };
        pair.map(|v| self.modify(v, abs, neg, FP32))
    }

    fn flush(&mut self, v: Float) -> Float {
        if let Some(magnitude) = v.magnitude() {
            if magnitude == 0 || magnitude >= 0x0080_0000 {
                return v;
            }
            if v.modifiers == 0 {
                return self.source(Input::Imm(0));
            }
        }
        let abs = self.op(FP32 | ABS, v.id, 0);
        let min = self.imm(0x0080_0000);
        let denormal = self.op(FP32 | LT, abs, min);
        let zero = self.imm(0);
        let id = self.select(denormal, zero, v.id);
        Float::new(id, Origin::Local(id))
    }

    fn float_compare(&mut self, cond: i32, a: Float, b: Float, precision: i32) -> Id {
        // With relaxed Metal math, self-comparisons can lose NaN guards.
        // Preserve the explicit IsNan path and strip redundant wrappers.
        if a.same(b) {
            return match cond {
                0 | 1 | 4 | 5 => self.imm(0),
                10 | 11 | 14 | 15 => self.imm(-1),
                _ => {
                    let ordered = cond < 8;
                    if let Some(magnitude) = a.magnitude() {
                        return self.imm(-i32::from(ordered == (magnitude <= 0x7f80_0000)));
                    }
                    let nan = self.op(precision | IS_NAN, a.base, 0);
                    if ordered { self.op(NOT, nan, 0) } else { nan }
                }
            };
        }
        let may_nan = |v: Float| v.magnitude().is_none_or(|m| m > 0x7f80_0000);
        match cond {
            0 => self.imm(0),
            15 => self.imm(-1),
            7 | 8 | 10 => {
                // NUM/NAN need only the NaN tests. EQU additionally accepts
                // ordered equality. Omit checks on known non-NaN constants.
                let mut result = (cond == 10).then(|| self.op(precision | EQ, a.id, b.id));
                for v in [a, b] {
                    if may_nan(v) {
                        let nan = self.op(precision | IS_NAN, v.id, 0);
                        result = Some(match result {
                            Some(prev) => self.op(OR, prev, nan),
                            None => nan,
                        });
                    }
                }
                let result = result.unwrap_or_else(|| self.imm(0));
                if cond == 7 {
                    self.op(NOT, result, 0)
                } else {
                    result
                }
            }
            _ => {
                // Unordered LTU/LEU/GTU/NEU/GEU are negated ordered
                // comparisons, so they do not need separate NaN tests.
                let ordered = if cond > 8 { 15 - cond } else { cond };
                let cmp = self.op(precision | comparison(ordered, true), a.id, b.id);
                if cond > 8 { self.op(NOT, cmp, 0) } else { cmp }
            }
        }
    }

    fn integer_compare(&mut self, a: Id, b: Id, extended: bool) -> Id {
        let cond = self.bits(49, 7);
        let signed = self.bit(48);
        if cond == 0 || cond == 7 {
            return self.imm(-i32::from(cond == 7));
        }
        if !extended {
            return self.op(comparison(cond, signed), a, b);
        }

        // Preserve the preliminary subtract/borrow nodes of the pinned IR,
        // even though their result is dead by the time SSA optimization runs.
        let sub = self.op(SUB, a, b);
        let carry = self.op(REGISTER, 2, FLAG);
        let borrow = self.op(NOT, carry, 0);
        self.op(ADD, sub, borrow);
        if cond == 5 {
            let ne = self.op(NE, a, b);
            let z = self.op(REGISTER, 0, FLAG);
            let nz = self.op(NOT, z, 0);
            return self.op(OR, ne, nz);
        }
        // For equal high words, use the prior low-word flags. Otherwise
        // compare the high words with the instruction's signedness.
        let low = match cond {
            2 => self.op(REGISTER, 0, FLAG),
            4 => {
                let z = self.op(REGISTER, 0, FLAG);
                let nz = self.op(NOT, z, 0);
                let carry = self.op(REGISTER, 2, FLAG);
                self.op(AND, nz, carry)
            }
            6 => self.op(REGISTER, 2, FLAG),
            _ => {
                let carry = self.op(REGISTER, 2, FLAG);
                let borrow = self.op(NOT, carry, 0);
                if cond == 3 {
                    let z = self.op(REGISTER, 0, FLAG);
                    self.op(OR, z, borrow)
                } else {
                    borrow
                }
            }
        };
        let equal = self.op(EQ, a, b);
        let tie = self.op(AND, equal, low);
        if cond == 2 {
            return tie;
        }
        let high = self.op(comparison(if cond < 4 { 1 } else { 4 }, signed), a, b);
        self.op(OR, high, tie)
    }

    fn scalar_float(&mut self, a: Input, b: Input, double: bool, predicate: bool) -> Id {
        let (a, b, precision) = if double {
            (self.double(a), self.double(b), FP64)
        } else {
            (self.source(a), self.source(b), FP32)
        };
        let abs_a = self.bit(if predicate { 7 } else { 54 });
        let neg_b = self.bit(if predicate { 6 } else { 53 });
        let a = self.modify(a, abs_a, self.bit(43), precision);
        let b = self.modify(b, self.bit(44), neg_b, precision);
        let ftz = !double && self.bit(if predicate { 47 } else { 55 });
        let (a, b) = if ftz && !a.same(b) {
            // A denormal and zero compare identically against a normal
            // nonzero constant or infinity, so skip that side's flush.
            let lhs = if b.normal_or_inf() { a } else { self.flush(a) };
            let rhs = if a.normal_or_inf() { b } else { self.flush(b) };
            (lhs, rhs)
        } else {
            (a, b)
        };
        self.float_compare(self.bits(48, 15), a, b, precision)
    }

    fn half_compare(&mut self, a: Input, b: Input, predicate: bool) -> [Id; 2] {
        let a = self.half_pair(a, self.bits(47, 3), self.bit(44), self.bit(43));
        let cond = self.bits(if matches!(b, Input::Reg(_)) { 35 } else { 49 }, 15);
        let b = match b {
            Input::Reg(_) => self.half_pair(b, self.bits(28, 3), self.bit(30), self.bit(31)),
            Input::Cbuf(_) => self.half_pair(b, 1, predicate && self.bit(54), self.bit(56)),
            Input::Imm(bits) => [bits, bits >> 10].map(|v| {
                let literal = crate::folding::half((v as u16) << 6);
                self.source(Input::Imm(literal))
            }),
        };
        [0, 1].map(|i| self.float_compare(cond, a[i], b[i], FP32))
    }

    fn compare_select(&mut self, a: Input, b: Input, c: Input, integer: bool) {
        let a = self.source(a).id;
        let b = self.source(b).id;
        let c = self.source(c);
        let test = if integer {
            let zero = self.imm(0);
            self.integer_compare(c.id, zero, false)
        } else {
            let c = if self.bit(47) { self.flush(c) } else { c };
            let zero = self.source(Input::Imm(0));
            self.float_compare(self.bits(48, 15), c, zero, FP32)
        };
        let value = self.select(test, a, b);
        self.write(GPR, self.bits(0, 255), value);
    }

    fn write(&mut self, kind: i32, index: i32, value: Id) {
        self.op(WRITE | kind << 24, value, index);
    }

    fn write_flags(&mut self, value: Id, as_float: bool, extended: bool) {
        let kind = if as_float { FP32 } else { 0 };
        let zero = self.imm(0);
        let mut z = self.op(kind | EQ, value, zero);
        if extended && !as_float {
            let old = self.op(REGISTER, 0, FLAG);
            z = self.op(AND, z, old);
        }
        self.write(FLAG, 0, z);
        let zero = if as_float { zero } else { self.imm(0) };
        let n = self.op(kind | LT, value, zero);
        self.write(FLAG, 1, n);
    }

    fn write_results(&mut self, mut results: [Id; 2], output: Output, mode: bool, extended: bool) {
        let predicate = output == Output::Predicate;
        let packed = output == Output::Packed;
        let count = if predicate || packed { 2 } else { 1 };
        let mut pred = self.op(REGISTER, self.bits(39, 7), PRED);
        if self.bit(42) {
            pred = self.op(NOT, pred, 0);
        }
        let logic = [AND, OR, XOR, 0][self.bits(45, 3) as usize];
        if logic != 0 {
            for value in &mut results[..count] {
                *value = self.op(logic, *value, pred);
            }
        }
        if predicate {
            self.write(PRED, self.bits(3, 7), results[0]);
            self.write(PRED, self.bits(0, 7), results[1]);
            return;
        }
        if mode {
            for value in &mut results[..count] {
                let one = self.imm(1.0f32.to_bits() as i32);
                let zero = self.imm(0);
                *value = self.select(*value, one, zero);
            }
        }
        let [low, high] = results;
        let value = if !packed {
            low
        } else if mode {
            self.op(PACK_HALF, low, high)
        } else {
            let mask = self.imm(0xffff);
            let low = self.op(AND, low, mask);
            let shift = self.imm(16);
            let high = self.op(SHL, high, shift);
            self.op(OR, low, high)
        };
        self.write(GPR, self.bits(0, 255), value);
        if !packed && self.bit(47) {
            self.write_flags(value, mode, extended);
        }
    }
}

fn comparison(cond: i32, signed: bool) -> i32 {
    let codes = if signed {
        [0, LT, EQ, LE, GT, NE, GE, 0]
    } else {
        [0, LT_U, EQ, LE_U, GT_U, NE, GE_U, 0]
    };
    codes[(cond & 7) as usize]
}

#[derive(Clone, Copy, PartialEq)]
enum Output {
    Gpr,
    Packed,
    Predicate,
    Select,
}

pub(crate) fn plan(row: u32, lo: u64, _hi: u64, words: &mut Vec<i32>) {
    // The pinned InstTable groups register, immediate, cbuf and (CMP
    // only) reversed cbuf forms consecutively, in this order.
    let (first, output) = match row {
        44..=46 => (44, Output::Gpr),          // DSET
        47..=49 => (47, Output::Predicate),    // DSETP
        64..=67 => (64, Output::Select),       // FCMP
        83..=85 => (83, Output::Gpr),          // FSET
        86..=88 => (86, Output::Predicate),    // FSETP
        105..=107 => (105, Output::Packed),    // HSET2
        108..=110 => (108, Output::Predicate), // HSETP2
        124..=127 => (124, Output::Select),    // ICMP
        153..=155 => (153, Output::Gpr),       // ISET
        156..=158 => (156, Output::Predicate), // ISETP
        _ => return,
    };
    let mut ir = Builder {
        raw: lo,
        start: words.len(),
        words,
    };
    let integer = first >= 124;
    let halves = matches!(first, 105 | 108);
    let predicate = output == Output::Predicate;
    let a = Input::Reg(ir.bits(8, 255));
    let b = match row - first {
        0 => Input::Reg(ir.bits(20, 255)),
        1 => {
            let imm = ir.bits(20, 0x7ffff) | (ir.bits(56, 1) << 19);
            let bits = if integer {
                (imm << 12) >> 12
            } else if halves {
                imm
            } else {
                imm << 12
            };
            Input::Imm(bits)
        }
        _ => Input::Cbuf(ir.bits(34, 31) | (ir.bits(20, 0x3fff) << 5)),
    };
    if output == Output::Select {
        let c = Input::Reg(ir.bits(39, 255));
        let (b, c) = if row - first == 3 { (c, b) } else { (b, c) };
        ir.compare_select(a, b, c, integer);
        return;
    }

    let extended = integer && ir.bit(43);
    let (mut results, mode) = if halves {
        let mode = ir.bit(if matches!(b, Input::Reg(_)) { 49 } else { 53 });
        let mut results = ir.half_compare(a, b, predicate);
        if predicate && mode {
            results[0] = ir.op(AND, results[0], results[1]);
        }
        (results, mode)
    } else if integer {
        let a = ir.source(a).id;
        let b = ir.source(b).id;
        ([ir.integer_compare(a, b, extended), 0], ir.bit(44))
    } else {
        (
            [ir.scalar_float(a, b, first < 50, predicate), 0],
            ir.bit(52),
        )
    };
    // For HSETP2, H_AND combines both lanes before generating the
    // inverse predicate. Otherwise the two lane results are independent.
    if predicate && (!halves || mode) {
        results[1] = ir.op(NOT, results[0], 0);
    }
    ir.write_results(results, output, mode, extended);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emit(row: u32, raw: u64) -> Vec<i32> {
        let mut words = vec![42, -1];
        plan(row, raw, 0, &mut words);
        assert_eq!(&words[..2], &[42, -1]);
        words.split_off(2)
    }

    #[test]
    fn all_forms_fit_inline_replay_and_use_preceding_operands() {
        let mut seed = 0x86ea_521a_5504_c315u64;
        let mut forms = 0;
        for row in 0..=295 {
            if emit(row, 0).is_empty() {
                continue;
            }
            forms += 1;
            for _ in 0..256 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let words = emit(row, seed);
                assert!((1..=36).contains(&words.len()));
                for (i, word) in words.into_iter().enumerate() {
                    let [op, a, b, c] = word.to_le_bytes();
                    match i32::from(op) {
                        REGISTER | SMALL | HIGH | CBUF => continue,
                        WRITE | ABS | NEG | NOT | IS_NAN | UNPACK_HALF => (),
                        inst => {
                            assert!(usize::from(b) < i);
                            if inst == SELECT {
                                assert!(usize::from(c) < i);
                            }
                        }
                    }
                    assert!(usize::from(a) < i);
                }
            }
        }
        assert_eq!(forms, 32);
        // HSET2.EQU with two modified half pairs, inverted predicate and
        // a floating output uses the full inline array.
        let raw = (1 << 49) | (3 << 43) | (1 << 42) | (10 << 35) | (3 << 30);
        assert_eq!(emit(105, raw).len(), 36);
        assert!(emit(u32::MAX, u64::MAX).is_empty());
    }

    #[test]
    fn extended_integer_plans_compare_whole_words() {
        let cases = [0u64, 1, u32::MAX as u64, 1 << 32, 1 << 63, u64::MAX];
        for signed in [false, true] {
            for cond in 0..8u64 {
                // ISET.X.R with no predicate merge and a GPR destination.
                let code =
                    (cond << 49) | (u64::from(signed) << 48) | (3 << 45) | (1 << 43) | (1 << 20);
                let words = emit(153, code);
                for x in cases {
                    for y in cases {
                        let mut slots = [0i32; 36];
                        let mut out = None;
                        for (i, word) in words.iter().enumerate() {
                            let [op, a, b, _] = word.to_le_bytes();
                            if matches!(i32::from(op), SMALL | HIGH) {
                                slots[i] = if i32::from(op) == SMALL {
                                    word >> 8
                                } else {
                                    word & !255
                                };
                                continue;
                            }
                            let (lhs, rhs) = (slots[usize::from(a)], slots[usize::from(b)]);
                            let flag = |v: bool| -i32::from(v);
                            slots[i] = match i32::from(op) {
                                REGISTER => match (i32::from(b), a) {
                                    (GPR, 0) => (x >> 32) as i32,
                                    (GPR, 1) => (y >> 32) as i32,
                                    (FLAG, 0) => flag(x as u32 == y as u32),
                                    (FLAG, 2) => flag(x as u32 >= y as u32),
                                    (PRED, _) => 0,
                                    _ => panic!("unexpected input"),
                                },
                                EQ => flag(lhs == rhs),
                                NE => flag(lhs != rhs),
                                GT => flag(lhs > rhs),
                                LT => flag(lhs < rhs),
                                GT_U => flag((lhs as u32) > rhs as u32),
                                LT_U => flag((lhs as u32) < rhs as u32),
                                ADD => lhs.wrapping_add(rhs),
                                SUB => lhs.wrapping_sub(rhs),
                                AND => lhs & rhs,
                                OR => lhs | rhs,
                                NOT => !lhs,
                                WRITE => {
                                    out = Some(lhs);
                                    continue;
                                }
                                _ => panic!("unexpected opcode"),
                            };
                        }
                        let order = if signed {
                            (x as i64).cmp(&(y as i64))
                        } else {
                            x.cmp(&y)
                        };
                        let bit = if order.is_lt() {
                            1
                        } else if order.is_eq() {
                            2
                        } else {
                            4
                        };
                        assert_eq!(out, Some(-i32::from(cond & bit != 0)));
                    }
                }
            }
        }
    }

    #[test]
    fn self_comparisons_keep_nan_guards_after_modifiers_and_ftz() {
        for cond in 0..16u64 {
            // Both inputs are -abs(R5) with FTZ enabled. A guard must
            // test R5 directly to avoid relaxed Metal self-compare folds.
            let raw = (cond << 48) | (3 << 53) | (1 << 55) | (3 << 43) | (5 << 8) | (5 << 20);
            let words = emit(83, raw);
            let guards = words
                .iter()
                .filter(|&&w| w & 255 == IS_NAN)
                .copied()
                .collect::<Vec<_>>();
            if matches!(cond, 2 | 3 | 6 | 7 | 8 | 9 | 12 | 13) {
                assert_eq!(guards, [IS_NAN | FP32]);
                assert_eq!(words.iter().any(|w| w & 255 == NOT), cond < 8);
            } else {
                assert!(guards.is_empty());
            }
            assert!(!words.iter().any(|w| w & 255 == SELECT));
        }
    }

    #[test]
    fn split_immediates_and_reversed_buffer_keep_all_bits() {
        let raw = (1 << 56) | (0x7ffff << 20);
        assert_eq!(emit(125, raw)[1], SMALL | (-1 << 8));
        assert_eq!(emit(65, raw)[1], HIGH | (-1 << 12));
        let buffer = emit(127, raw | (42 << 39));
        assert_eq!(buffer[1], REGISTER | 42 << 8 | GPR << 16);
        assert_eq!(buffer[2], CBUF | 31 << 8 | 0x3fff << 13);
        let double = emit(46, raw);
        assert_eq!(double[4], CBUF | 31 << 8 | 0x4000 << 13);
    }
}
