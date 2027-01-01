// SPDX-License-Identifier: MIT
//! Ampere ALU lowering derived from InstEmitAmpereAlu.cs, copyright (c)
//! Ryujinx Team and Contributors and copyright (c) 2026 seedds.
//! Each instruction has a flags word followed by pairs of opcode and operands.
//! Positive opcodes are pinned Ryujinx IR. Negative actions resolve existing
//! managed resources, report errors at emission time or invoke shared helpers.
//! Operand slots are local, one-based and packed in evaluation order.

use std::cell::RefCell;

#[path = "amp_alu_more.rs"]
mod amp_alu_more;

const ABS: i32 = 1;
const ADD: i32 = 2;
const EXTRACT_S: i32 = 16;
const EXTRACT_U: i32 = 17;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const CLAMP: i32 = 29;
const EQ: i32 = 32;
const GT: i32 = 33;
const GE: i32 = 34;
const GE_U: i32 = 35;
const GT_U: i32 = 36;
const LT: i32 = 37;
const LE_U: i32 = 39;
const LT_U: i32 = 40;
const NE: i32 = 41;
const SELECT: i32 = 42;
const FMA: i32 = 68;
const HALF_FMA: i32 = 69;
const HALF2_ADD: i32 = 70;
const HALF2_MUL: i32 = 71;
const HALF2_FMA: i32 = 72;
const IS_NAN: i32 = 78;
const MAX: i32 = 89;
const MIN: i32 = 92;
const MIN_U: i32 = 93;
const MUL: i32 = 95;
const NEG: i32 = 98;
const PACK_HALF: i32 = 100;
const SHL: i32 = 104;
const ASR: i32 = 105;
const LSR: i32 = 106;
const SUB: i32 = 114;
const F32: i32 = 1 << 16;
const F64: i32 = 2 << 16;

// Bridge operations in the installed Ampere ALU reader. They only run
// when the original emitter runs, preserving short circuits and diagnostics.
const IMMEDIATE: i32 = -1;
const SOURCE: i32 = -2;
const SOURCE_HIGH: i32 = -3;
const FLOAT: i32 = -4;
const DOUBLE: i32 = -5;
const GPR: i32 = -6;
pub(crate) const READ_PRED: i32 = -7;
const SET_REG: i32 = -8;
const SET_PRED: i32 = -9;
const FAIL: i32 = -10;
const LUT: i32 = -12;
const PRED_LUT: i32 = -13;
const FLUSH_SIGNED: i32 = -14;
const SATURATE: i32 = -15;
const APPLY_FMZ: i32 = -16;
const ADD_ROUNDED: i32 = -17;
const MUL_RZ_FLAGS: i32 = -18;
const MUL_ROUNDED: i32 = -19;
const FMA_ROUNDED: i32 = -20;
pub(crate) const SET_DOUBLE: i32 = -21;
const FLOAT_MIN_MAX: i32 = -22;
const FLUSH_PAIR: i32 = -23;
const SECOND_RESULT: i32 = -24;
const FLOAT_COMPARE: i32 = -25;
const DOUBLE_HIGH: i32 = -27;
const UNPACK_HALF: i32 = -28;
pub(crate) const SOURCE_MODIFIERS: i32 = -29;
// Conversion corrections assign the same operand they read. Preserve its
// assignment link instead of looking up a second instance of the same GPR.
const REASSIGN: i32 = -35;

const UNIFORM: i32 = 1;
const ALU_SOURCES: i32 = 2;
const NO_ABS: i32 = 4;

pub(crate) fn half_mods(lo: u64, hi: u64) -> (u8, u8, u8) {
    let a = ((hi >> 10) & 3) | (((hi >> 9) & 1) << 2) | (((hi >> 8) & 1) << 3);
    let slot32 = if matches!((lo >> 9) & 7, 2 | 4) {
        0
    } else {
        lo >> 60
    };
    let slot64 = (hi >> 17) & 15;
    (a as u8, slot32 as u8, slot64 as u8)
}

pub(crate) struct Alu<'a> {
    bits: u128,
    form: i32,
    uniform: bool,
    start: usize,
    words: RefCell<&'a mut Vec<i32>>,
}

impl<'a> Alu<'a> {
    pub(crate) fn new(lo: u64, hi: u64, words: &'a mut Vec<i32>) -> Self {
        Self::with_flags(lo, hi, ALU_SOURCES, words)
    }

    pub(crate) fn with_flags(lo: u64, hi: u64, flags: i32, words: &'a mut Vec<i32>) -> Self {
        let start = words.len();
        words.push(flags);
        Self {
            bits: u128::from(lo) | (u128::from(hi) << 64),
            form: ((lo >> 9) & 7) as i32,
            uniform: flags & UNIFORM != 0,
            start,
            words: RefCell::new(words),
        }
    }

    pub(crate) fn field(&self, start: u32, width: u32) -> i32 {
        ((self.bits >> start) & ((1u128 << width) - 1)) as i32
    }

    pub(crate) fn bit(&self, index: u32) -> bool {
        self.field(index, 1) != 0
    }

    fn rd(&self) -> i32 {
        self.field(16, if self.uniform { 6 } else { 8 })
    }

    pub(crate) fn second(&self) -> i32 {
        if matches!(self.form, 2 | 3 | 7) { 2 } else { 1 }
    }

    fn negated(&self, index: i32) -> bool {
        if index == 0 {
            self.bit(72)
        } else if index == self.second() {
            self.form != 4 && !matches!(self.form, 2) && self.bit(63)
        } else {
            self.bit(75)
        }
    }

    fn zero_c(&self) -> bool {
        match self.form {
            2 | 3 => false,
            7 => self.field(32, 6) == 63,
            _ if self.uniform => self.field(64, 6) == 63,
            _ => self.field(64, 8) == 255,
        }
    }

    // Borrow only while appending, so nested expressions emit in IR order.
    pub(crate) fn emit(&self, op: i32, arg: i32) -> i32 {
        let mut words = self.words.borrow_mut();
        words.extend([op, arg]);
        ((words.len() - self.start) / 2) as i32
    }

    pub(crate) fn c(&self, value: i32) -> i32 {
        self.emit(IMMEDIATE, value)
    }
    pub(crate) fn get(&self, index: i32) -> i32 {
        self.emit(SOURCE, index)
    }
    fn high(&self, index: i32) -> i32 {
        self.emit(SOURCE_HIGH, index)
    }
    fn float(&self, index: i32) -> i32 {
        self.emit(FLOAT, index)
    }
    fn double(&self, index: i32) -> i32 {
        self.emit(DOUBLE, index)
    }
    fn reg(&self, index: i32) -> i32 {
        self.emit(GPR, index)
    }
    pub(crate) fn pred(&self, lo: u32, uniform: bool) -> i32 {
        let p = self.emit(READ_PRED, self.field(lo, 3) | (i32::from(uniform) << 3));
        if self.bit(lo + 3) {
            self.emit(NOT, p)
        } else {
            p
        }
    }

    pub(crate) fn set(&self, value: i32) {
        self.bin(SET_REG, value, self.rd());
    }
    pub(crate) fn set_pred(&self, lo: u32, value: i32) {
        let dest = self.field(lo, 3);
        if dest != 7 {
            self.bin(SET_PRED, value, dest);
        }
    }

    fn pair(&self, lo: i32, hi: i32) {
        let rd = self.rd();
        let zero = if self.uniform { 63 } else { 255 };
        if rd < zero {
            self.bin(SET_REG, lo, rd);
        }
        if rd + 1 < zero {
            self.bin(SET_REG, hi, rd + 1);
        }
    }

    fn fail(&self, kind: i32) {
        self.emit(FAIL, kind);
    }
    pub(crate) fn before_sources(&self, kind: i32) {
        self.words.borrow_mut()[self.start] &= !ALU_SOURCES;
        self.fail(kind);
    }

    pub(crate) fn bin(&self, op: i32, a: i32, b: i32) -> i32 {
        self.emit(op, a | (b << 8))
    }
    pub(crate) fn ternary(&self, op: i32, a: i32, b: i32, c: i32) -> i32 {
        self.emit(op, a | (b << 8) | (c << 16))
    }
    pub(crate) fn select(&self, cond: i32, yes: i32, no: i32) -> i32 {
        self.ternary(SELECT, cond, yes, no)
    }
    fn one_if(&self, cond: i32) -> i32 {
        self.select(cond, self.c(1), self.c(0))
    }
    fn carry(&self, sum: i32, prev: i32) -> i32 {
        self.one_if(self.bin(LT_U, sum, prev))
    }
    fn carry_in(&self, pos: u32) -> Option<i32> {
        (self.bit(74) && self.field(pos, 4) != 15)
            .then(|| self.one_if(self.pred(pos, self.uniform)))
    }
    fn logic(&self, lhs: i32, rhs: i32) -> i32 {
        match self.field(74, 2) {
            0 => self.bin(AND, lhs, rhs),
            1 => self.bin(OR, lhs, rhs),
            2 => self.bin(XOR, lhs, rhs),
            _ => lhs,
        }
    }
    fn compare_pair(&self, cmp: i32) {
        let pred = self.pred(87, self.uniform);
        // Read both predicate inputs before either destination is overwritten.
        let first = self.logic(cmp, pred);
        let second = self.logic(self.emit(NOT, cmp), pred);
        self.set_pred(81, first);
        self.set_pred(84, second);
    }
    fn isetp(&self) {
        let a = self.get(0);
        let b = self.get(self.second());
        let cond = self.field(76, 3);
        let lt = if self.bit(73) { LT } else { LT_U };
        let gt = if self.bit(73) { GT } else { GT_U };
        let cmp = if self.bit(72) {
            let low = self.pred(68, self.uniform);
            let eq = self.bin(EQ, a, b);
            match cond {
                0 => self.c(0),
                7 => self.c(-1),
                2 => self.bin(AND, eq, low),
                5 => self.bin(OR, self.bin(NE, a, b), low),
                _ => self.bin(
                    OR,
                    self.bin(if cond <= 3 { lt } else { gt }, a, b),
                    self.bin(AND, eq, low),
                ),
            }
        } else {
            match cond {
                0 => self.c(0),
                7 => self.c(-1),
                _ => {
                    let cmp = if self.bit(73) {
                        [0, LT, EQ, 38, GT, NE, GE, 0]
                    } else {
                        [0, LT_U, EQ, LE_U, GT_U, NE, GE_U, 0]
                    };
                    self.bin(cmp[cond as usize], a, b)
                }
            }
        };
        self.compare_pair(cmp);
    }

    fn iadd3(&self) {
        let mut terms = [0; 5];
        let mut plus_one = 0;
        for (i, term) in terms[..3].iter_mut().enumerate() {
            let v = self.get(i as i32);
            *term = if self.negated(i as i32) {
                plus_one += 1;
                self.emit(NOT, v)
            } else {
                v
            };
        }
        let mut n = 3;
        if self.bit(74) {
            for pos in [87, 77] {
                if let Some(carry) = self.carry_in(pos) {
                    terms[n] = carry;
                    n += 1;
                }
            }
        } else if plus_one != 0 {
            terms[n] = self.c(plus_one);
            n += 1;
        }
        let carries = self.field(81, 6) != 63;
        let mut sum = terms[0];
        let mut count = self.c(0);
        for &term in &terms[1..n] {
            let next = self.bin(ADD, sum, term);
            if carries {
                count = self.bin(ADD, count, self.carry(next, sum));
            }
            sum = next;
        }
        self.set(sum);
        if carries {
            self.set_pred(81, self.bin(NE, count, self.c(0)));
            self.set_pred(84, self.bin(LT_U, self.c(1), count));
        }
    }

    fn imad(&self, wide: bool, high: bool) {
        let neg = self.negated(2);
        if !(wide || high) {
            if self.field(81, 3) != 7 {
                return self.fail(1);
            }
            let mut res = self.bin(MUL, self.get(0), self.get(1));
            if self.bit(74) && neg {
                res = self.bin(ADD, res, self.emit(NOT, self.get(2)));
            } else if !self.zero_c() {
                let c = self.get(2);
                res = self.bin(ADD, res, if neg { self.emit(NEG, c) } else { c });
            }
            if let Some(carry) = self.carry_in(87) {
                res = self.bin(ADD, res, carry);
            }
            self.set(res);
            return;
        }
        if neg {
            return self.fail(if wide { 2 } else { 3 });
        }
        let a = self.get(0);
        let b = self.get(1);
        let mut lo = if wide { self.bin(MUL, a, b) } else { 0 };
        let mut hi = self.bin(if self.bit(73) { 96 } else { 97 }, a, b);
        let mut out = self.c(0);
        let carry_in = self.carry_in(87);
        if !self.zero_c() || carry_in.is_some() {
            if high {
                lo = self.bin(MUL, a, b);
            }
            let mut sum = self.bin(ADD, lo, self.get(2));
            let mut carry = self.carry(sum, lo);
            if let Some(cin) = carry_in {
                let next = self.bin(ADD, sum, cin);
                carry = self.bin(OR, carry, self.carry(next, sum));
                sum = next;
            }
            let hi1 = self.bin(ADD, hi, self.high(2));
            let hi2 = self.bin(ADD, hi1, carry);
            out = self.bin(OR, self.carry(hi1, hi), self.carry(hi2, hi1));
            hi = hi2;
            lo = sum;
        }
        self.set_pred(81, self.bin(NE, out, self.c(0)));
        if wide {
            self.pair(lo, hi);
        } else {
            self.set(hi);
        }
    }

    fn dot(&self) {
        if self.bit(72) || self.bit(75) || self.field(78, 3) != 0 || (!self.bit(76) && self.bit(77))
        {
            return self.fail(4);
        }
        let a = self.get(0);
        let b = self.get(1);
        let mut sum = self.get(2);
        let width = if self.bit(76) { 16 } else { 8 };
        let base = if self.bit(77) { 16 } else { 0 };
        for i in 0..32 / width {
            let part = |value, offset, w, sign| {
                self.ternary(
                    if sign { EXTRACT_S } else { EXTRACT_U },
                    value,
                    self.c(offset),
                    self.c(w),
                )
            };
            let lhs = part(a, i * width, width, self.bit(73));
            let rhs = part(b, base + i * 8, 8, self.bit(74));
            sum = self.bin(ADD, sum, self.bin(MUL, lhs, rhs));
        }
        self.set(sum);
    }

    fn safe_shift(&self, value: i32, shift: i32) -> i32 {
        self.select(
            self.bin(LT_U, shift, self.c(32)),
            self.bin(SHL, value, shift),
            self.c(0),
        )
    }
    fn right_shift(&self, value: i32, shift: i32) -> i32 {
        if !self.bit(73) {
            self.bin(ASR, value, self.bin(MIN_U, shift, self.c(31)))
        } else {
            let shr = self.bin(LSR, value, shift);
            self.select(self.bin(LT_U, shift, self.c(32)), shr, self.c(0))
        }
    }
    fn shift(&self) {
        let lo = self.get(0);
        let sh = self.get(1);
        let hi = self.get(2);
        let width = if self.bit(74) { 32 } else { 64 };
        let sh = if self.bit(75) {
            self.bin(AND, sh, self.c(width - 1))
        } else {
            self.bin(MIN_U, sh, self.c(width))
        };
        let right = self.bit(76);
        let high = self.bit(80);
        let res = if right == high {
            if right {
                self.right_shift(hi, sh)
            } else {
                self.safe_shift(lo, sh)
            }
        } else {
            let inner = self.bin(EQ, sh, self.c(0));
            let under = self.bin(LT_U, sh, self.c(32));
            let back = self.bin(SUB, self.c(32), sh);
            let over = self.bin(SUB, sh, self.c(32));
            let (a, b, first, second) = if right {
                (lo, hi, LSR, SHL)
            } else {
                (hi, lo, SHL, LSR)
            };
            let v = self.bin(OR, self.bin(first, a, sh), self.bin(second, b, back));
            let v = self.select(inner, a, v);
            let big = if right {
                self.right_shift(hi, over)
            } else {
                self.safe_shift(lo, over)
            };
            self.select(under, v, big)
        };
        self.set(res);
    }

    fn lea(&self) {
        let shift = self.field(75, 5);
        let neg_b = matches!(self.form, 1 | 5 | 6) && self.bit(63);
        let mut b = self.get(1);
        if neg_b {
            b = self.emit(NOT, b);
        }
        let lo = self.get(0);
        let mut t = if self.bit(80) {
            let hi = if self.bit(73) {
                self.bin(ASR, lo, self.c(31))
            } else {
                self.get(2)
            };
            if shift == 0 {
                hi
            } else {
                self.bin(
                    OR,
                    self.bin(SHL, hi, self.c(shift)),
                    self.bin(LSR, lo, self.c(32 - shift)),
                )
            }
        } else {
            self.bin(SHL, lo, self.c(shift))
        };
        if self.bit(72) {
            t = self.emit(NOT, t);
        }
        let mut sum = self.bin(ADD, t, b);
        let mut carry = self.bin(LT_U, sum, t);
        let mut add_term = |term| {
            let next = self.bin(ADD, sum, term);
            carry = self.bin(OR, carry, self.bin(LT_U, next, sum));
            sum = next;
        };
        if self.bit(74) {
            if let Some(input) = self.carry_in(87) {
                add_term(input);
            }
        } else {
            // Add each negation's +1 separately to preserve its carry.
            for neg in [neg_b, self.bit(72)] {
                if neg {
                    add_term(self.c(1));
                }
            }
        }
        self.set(sum);
        self.set_pred(81, carry);
    }

    fn mask(&self) {
        let a = self.get(0);
        let b = self.get(self.second());
        let low = self.bin(AND, a, self.c(31));
        let width = self.bin(AND, b, self.c(31));
        let sum = self.bin(ADD, low, width);
        let mut mask = self.bin(SHL, self.c(-1), low);
        let mut top = self.bin(GE_U, sum, self.c(32));
        if !self.bit(75) {
            let over = self.bin(GE_U, a, self.c(32));
            mask = self.select(over, self.c(0), mask);
            top = self.bin(OR, top, self.bin(OR, over, self.bin(GE_U, b, self.c(32))));
        }
        let above = self.select(
            self.bin(EQ, width, self.c(0)),
            self.c(-1),
            self.bin(SHL, self.c(-1), self.bin(AND, sum, self.c(31))),
        );
        let above = self.select(top, self.c(0), above);
        self.set(self.bin(AND, mask, self.emit(NOT, above)));
    }

    fn small_integer(&self, op: i32) {
        match op {
            0x017 | 0x085 | 0x014 => {
                if op == 0x014
                    && (self.field(81, 3) != 7
                        || self.bit(72)
                        || self.field(74, 7) != 0
                        || self.field(84, 7) != 0)
                {
                    return self.fail(5);
                }
                let a = self.get(0);
                let b = self.get(if op == 0x014 { 1 } else { self.second() });
                let unsigned = i32::from(!self.bit(73));
                let min = self.bin(MIN + unsigned, a, b);
                let max = self.bin(MAX + unsigned, a, b);
                if op == 0x014 {
                    self.set(self.bin(ADD, self.bin(SUB, max, min), self.get(2)));
                } else {
                    self.set(self.select(self.pred(87, self.uniform), min, max));
                }
            }
            0x013 => self.set(self.emit(ABS, self.get(1))),
            0x038 => {
                if !matches!(self.form, 1 | 4 | 5 | 6) {
                    return self.before_sources(6);
                }
                if self.field(72, 4) != 0
                    || self.field(78, 13) != 0
                    || (self.form != 4 && self.field(60, 4) != 0)
                {
                    return self.before_sources(7);
                }
                let (low, high) = match self.field(76, 2) {
                    0 => (0, 255),
                    1 => (-128, 127),
                    2 => (0, 65535),
                    _ => (-32768, 32767),
                };
                self.set(self.ternary(CLAMP, self.get(1), self.c(low), self.c(high)));
            }
            0x101 | 0x0be => self.set(self.emit(19, self.get(1))),
            0x109 | 0x0bf | 0x100 | 0x0bd => {
                let pop = matches!(op, 0x109 | 0x0bf);
                if !pop && self.field(81, 3) != 7 {
                    return self.before_sources(9);
                }
                let mut src = self.get(1);
                if self.bit(63) && matches!(self.form, 1 | 5 | 6) {
                    src = self.emit(NOT, src);
                }
                let mut res = self.emit(
                    if pop {
                        15
                    } else if self.bit(73) {
                        65
                    } else {
                        66
                    },
                    src,
                );
                if !pop && self.bit(74) {
                    res = self.select(
                        self.bin(NE, res, self.c(-1)),
                        self.bin(XOR, res, self.c(31)),
                        res,
                    );
                }
                self.set(res);
            }
            0x01a | 0x09a => {
                let n = self.get(self.second());
                let n = if self.bit(75) {
                    self.bin(AND, n, self.c(31))
                } else {
                    self.bin(MIN_U, n, self.c(32))
                };
                let res = self.ternary(
                    if self.bit(73) { EXTRACT_S } else { EXTRACT_U },
                    self.get(0),
                    self.c(0),
                    n,
                );
                self.set(self.select(self.bin(EQ, n, self.c(0)), self.c(0), res));
            }
            _ => {}
        }
    }

    pub(crate) fn four(&self, op: i32, a: i32, b: i32, c: i32, d: i32) -> i32 {
        self.emit(op, a | (b << 8) | (c << 16) | (d << 24))
    }

    fn lop3(&self) {
        let res = self.four(
            LUT,
            self.get(0),
            self.get(1),
            self.get(2),
            self.field(72, 8),
        );
        self.set(res);
        if self.field(81, 3) != 7 {
            let nz = self.bin(NE, res, self.c(0));
            let p = self.pred(87, self.uniform);
            self.set_pred(81, self.bin(if self.bit(80) { AND } else { OR }, nz, p));
        }
    }
    fn predicate_lut(&self, sign: bool) {
        if sign {
            if self.field(16, 8) != 0
                || self.field(40, 24) != 0
                || self.bit(80)
                || self.field(84, 3) != 7
                || self.field(87, 4) != 0
            {
                return self.fail(10);
            }
            if self.field(81, 3) != 7 {
                let negative = |index| self.bin(LT, self.get(index), self.c(0));
                self.set_pred(
                    81,
                    self.four(
                        PRED_LUT,
                        negative(0),
                        negative(1),
                        negative(2),
                        self.field(72, 8),
                    ),
                );
            }
        } else {
            let a = self.pred(87, self.uniform);
            let b = self.pred(77, self.uniform);
            let c = self.pred(68, self.uniform || self.bit(67));
            let lut = self.field(64, 3) | (self.field(72, 5) << 3);
            let r0 = self.four(PRED_LUT, a, b, c, lut);
            let r1 = self.four(PRED_LUT, a, b, c, self.field(16, 8));
            self.set_pred(81, r0);
            self.set_pred(84, r1);
        }
    }
    fn up2ur(&self) {
        if self.field(24, 6) != 63 || self.field(40, 24) != 0 {
            return self.fail(11);
        }
        let mut result = self.c(0);
        for bit in 0..8 {
            if self.bit(32 + bit) {
                let pred = self.emit(READ_PRED, bit as i32 | 8);
                result = self.bin(OR, result, self.select(pred, self.c(1 << bit), self.c(0)));
            }
        }
        self.set(result);
    }

    fn fp_alu(&self, op: i32) {
        let mode = self.field(78, 2);
        let ftz = mode != 0 && self.bit(80);
        let flush = |value| {
            if ftz {
                self.emit(FLUSH_SIGNED, value)
            } else {
                value
            }
        };
        let sat = |value| {
            if self.bit(77) {
                self.emit(SATURATE, value)
            } else {
                value
            }
        };
        let fmz = |a, b, res, zero| {
            if self.bit(76) {
                self.four(APPLY_FMZ, a, b, res, zero)
            } else {
                res
            }
        };
        let value = match op {
            0x021 => {
                let a = flush(self.float(0));
                let b = flush(self.float(self.second()));
                flush(self.ternary(ADD_ROUNDED, a, b, mode))
            }
            0x020 => {
                let a = self.float(0);
                let b = self.float(self.second());
                let scale = self.field(84, 3);
                if scale == 0 {
                    return self.fail(12);
                }
                let factor = if scale == 4 {
                    0
                } else {
                    self.c((127 + scale - 4) << 23)
                };
                if mode == 0 {
                    let v = fmz(a, b, self.bin(F32 | MUL, a, b), self.c(0));
                    if factor == 0 {
                        v
                    } else {
                        self.bin(F32 | MUL, v, factor)
                    }
                } else if mode == 3 && factor == 0 {
                    // Preserve deferred rounding flags for the SSA perspective-divide pass.
                    let product = self.bin(F32 | MUL, a, b);
                    self.ternary(MUL_RZ_FLAGS, product, self.field(80, 1), self.field(76, 1))
                } else {
                    let a = flush(a);
                    let b = flush(b);
                    let result = self.four(MUL_ROUNDED, a, b, factor, mode);
                    flush(fmz(a, b, result, self.c(0)))
                }
            }
            _ => {
                let a = flush(self.float(0));
                let b = flush(self.float(1));
                let c = flush(self.float(2));
                let product = self.four(FMA_ROUNDED, a, b, c, mode);
                flush(fmz(a, b, product, c))
            }
        };
        self.set(sat(value));
    }
    fn double_alu(&self, op: i32) {
        let a = self.double(0);
        let b = self.double(if op == 0x029 {
            if matches!(self.form, 4..=6) { 1 } else { 2 }
        } else if op == 0x02b {
            1
        } else {
            self.second()
        });
        let res = match op {
            0x029 => self.bin(F64 | ADD, a, b),
            0x028 => self.bin(F64 | MUL, a, b),
            _ => self.ternary(F64 | FMA, a, b, self.double(2)),
        };
        self.emit(SET_DOUBLE, res);
    }
    fn fp_compare(&self, op: i32) {
        let second = self.second();
        let mut a;
        let mut b;
        if op == 0x02a {
            a = self.double(0);
            b = self.double(second);
        } else {
            a = self.float(0);
            b = self.float(second);
            if op == 0x009 {
                self.set(self.ternary(FLOAT_MIN_MAX, self.pred(87, false), a, b));
                return;
            }
            if self.bit(80) {
                a = self.bin(FLUSH_PAIR, a, b);
                b = self.emit(SECOND_RESULT, 0);
            }
        }
        let cmp = self.four(
            FLOAT_COMPARE,
            a,
            b,
            crate::compare_more::ampere(self.field(76, 4)),
            i32::from(op == 0x02a),
        );
        if op == 0x00a {
            let res = self.logic(cmp, self.pred(87, false));
            self.set(self.select(res, self.c(1f32.to_bits() as i32), self.c(0)));
        } else {
            self.compare_pair(cmp);
        }
    }
    fn mufu(&self) {
        let half = self.bit(73);
        let src = if half {
            let [lo, hi] = self.half_lanes(1, 2 + self.field(60, 1));
            let source = self.emit(SOURCE_MODIFIERS, lo);
            self.emit(SOURCE_MODIFIERS, hi);
            source
        } else {
            self.float(1)
        };
        let op = self.field(74, 6);
        let value = match op {
            0 | 1 => {
                let turns = self.bin(F32 | SUB, src, self.emit(F32 | 103, src));
                let angle = self.bin(
                    F32 | MUL,
                    turns,
                    self.c(std::f32::consts::TAU.to_bits() as i32),
                );
                self.emit(F32 | if op == 0 { 54 } else { 111 }, angle)
            }
            2 => self.emit(F32 | 61, src),
            3 => self.emit(F32 | 81, src),
            4 => self.bin(F32 | 58, self.c(1f32.to_bits() as i32), src),
            5 => self.emit(F32 | 101, src),
            6 | 7 if half => return self.fail(13),
            6 | 7 => {
                let input = self.bin(99, self.c(0), src);
                let v = if op == 6 {
                    let one = self.bin(99, self.c(0), self.c(0x3ff00000));
                    self.bin(F64 | 58, one, input)
                } else {
                    self.emit(F64 | 101, input)
                };
                self.emit(DOUBLE_HIGH, v)
            }
            8 => self.emit(F32 | 112, src),
            9 => self.emit(F32 | 133, src),
            _ => return self.fail(14),
        };
        self.set(if half {
            self.bin(PACK_HALF, value, self.c(0))
        } else {
            value
        });
    }
    fn round_op(&self) -> i32 {
        [103, 67, 28, 119][self.field(78, 2) as usize]
    }
    fn unpack_half(&self, value: i32) -> i32 {
        self.bin(UNPACK_HALF, value, self.field(60, 1))
    }
    fn round(&self) {
        let size = self.field(84, 2);
        if size == 0 || self.field(75, 2) != size {
            return self.before_sources(15);
        }
        let source = match size {
            1 => self.emit(SOURCE_MODIFIERS, self.unpack_half(self.get(1))),
            2 => self.float(1),
            _ => self.double(1),
        };
        let result = self.emit(self.round_op() | if size == 3 { F64 } else { F32 }, source);
        match size {
            1 => self.set(self.bin(PACK_HALF, result, self.c(0))),
            2 => self.set(result),
            _ => {
                self.emit(SET_DOUBLE, result);
            }
        }
    }

    // Adjust the rounded representation one ULP in the requested direction.
    fn directed(&self, mut result: i32, gt: i32, lt: i32, negative: Option<i32>) -> i32 {
        let mode = self.field(78, 2);
        let (away, toward) = if let Some(neg) = negative {
            let pos = self.emit(NOT, neg);
            match mode {
                2 => (Some(self.bin(AND, lt, pos)), Some(self.bin(AND, lt, neg))),
                1 => (Some(self.bin(AND, gt, neg)), Some(self.bin(AND, gt, pos))),
                _ => (
                    None,
                    Some(self.bin(OR, self.bin(AND, gt, pos), self.bin(AND, lt, neg))),
                ),
            }
        } else if mode == 2 {
            (Some(lt), None)
        } else {
            (None, Some(gt))
        };
        for (check, delta) in [(away, 1), (toward, -1)] {
            if let Some(cond) = check {
                result = self.select(cond, self.bin(ADD, result, self.c(delta)), result);
            }
        }
        result
    }

    fn float_to_float(&self) {
        let src = self.field(84, 2);
        let dst = self.field(75, 2);
        if src == 0 || dst == 0 {
            return self.fail(16);
        }
        let value = match src {
            1 => self.unpack_half(self.get(1)),
            2 => self.get(1),
            _ if dst == 1 => self.emit(44, self.double(1)),
            _ => self.double(1),
        };
        let normalized = if src == 3 && dst != 1 { 3 } else { 2 };
        crate::conversion_more::f2f(self, value, normalized, dst, src != 3);
        if normalized == 2 && dst == 1 && self.field(78, 2) != 0 && self.rd() != 255 {
            let f = if src == 3 {
                value
            } else {
                self.emit(SOURCE_MODIFIERS, value)
            };
            let rd = self.reg(self.rd());
            let back = self.emit(UNPACK_HALF, self.bin(AND, rd, self.c(65535)));
            let gt = self.bin(F32 | LT, f, back);
            let lt = self.bin(F32 | LT, back, f);
            let neg = self.bin(F32 | LT, f, self.c(0));
            self.bin(REASSIGN, rd, self.directed(rd, gt, lt, Some(neg)));
        }
    }

    fn float_to_int(&self, wide: bool) {
        let src = self.field(84, 2);
        let dst = self.field(75, 2);
        let signed = self.bit(72);
        if wide && !(src == 3 && dst <= 2) {
            if !matches!(src, 2 | 3) || dst != 3 {
                return self.fail(17);
            }
            self.split_float(src, signed);
            return;
        }
        if !wide && !matches!(src, 1 | 2) {
            return self.fail(18);
        }
        if dst > 2 {
            return self.fail(19);
        }
        let dst_fmt = dst.max(1) | if signed { 4 } else { 0 };
        let value = match src {
            1 => self.unpack_half(self.get(1)),
            2 => self.get(1),
            _ => self.double(1),
        };
        crate::conversion_more::f2i(self, value, src.max(2), dst_fmt, self.field(78, 2));
        if dst == 0 && self.rd() != 255 {
            let (min, max) = if signed { (-128, 127) } else { (0, 255) };
            let rd = self.reg(self.rd());
            let clamped = self.ternary(
                if signed { CLAMP } else { 30 },
                rd,
                self.c(min),
                self.c(max),
            );
            self.bin(REASSIGN, rd, clamped);
        }
    }

    // Convert a floating source to a pair of saturated integer words. Keep
    // all shifts below the word width, including the zero/subnormal paths.
    fn split_float(&self, src: i32, signed: bool) {
        let bits = if src == 3 {
            self.emit(44, self.double(1))
        } else {
            let mut v = self.get(1);
            let abs = match self.form {
                2 | 3 | 7 => self.bit(74),
                4 => false,
                _ => self.bit(62),
            };
            if abs {
                v = self.bin(AND, v, self.c(i32::MAX));
            }
            if self.negated(1) {
                v = self.bin(XOR, v, self.c(i32::MIN));
            }
            v
        };
        let neg = self.bin(LT, bits, self.c(0));
        let e = self.bin(AND, self.bin(LSR, bits, self.c(23)), self.c(255));
        let m = self.bin(AND, bits, self.c(0x7fffff));
        let zero = self.bin(EQ, e, self.c(0));
        let nan = self.bin(
            AND,
            self.bin(EQ, e, self.c(255)),
            self.bin(NE, m, self.c(0)),
        );
        let sig = self.select(
            zero,
            if src == 2 && self.bit(80) {
                self.c(0)
            } else {
                m
            },
            self.bin(OR, m, self.c(0x800000)),
        );
        let left = self.bin(
            MIN,
            self.bin(MAX, self.bin(SUB, e, self.c(150)), self.c(0)),
            self.c(40),
        );
        let left_lo = self.bin(MIN, left, self.c(31));
        let wide = self.bin(GE, left, self.c(32));
        let big_lo = self.select(wide, self.c(0), self.bin(SHL, sig, left_lo));
        let big_hi = self.select(
            wide,
            self.bin(SHL, sig, self.bin(AND, left, self.c(31))),
            self.bin(
                LSR,
                self.bin(LSR, sig, self.c(1)),
                self.bin(SUB, self.c(31), left_lo),
            ),
        );
        let right = self.bin(
            MIN,
            self.bin(MAX, self.bin(SUB, self.c(150), e), self.c(1)),
            self.c(31),
        );
        let ip = self.bin(LSR, sig, right);
        let mode = self.field(78, 2);
        let small = if mode == 3 {
            ip
        } else {
            let rem = self.bin(SUB, sig, self.bin(SHL, ip, right));
            let up = if mode == 0 {
                let half = self.bin(SHL, self.c(1), self.bin(SUB, right, self.c(1)));
                self.bin(
                    OR,
                    self.bin(GT_U, rem, half),
                    self.bin(
                        AND,
                        self.bin(EQ, rem, half),
                        self.bin(NE, self.bin(AND, ip, self.c(1)), self.c(0)),
                    ),
                )
            } else {
                self.bin(
                    AND,
                    self.bin(NE, rem, self.c(0)),
                    if mode == 1 { neg } else { self.emit(NOT, neg) },
                )
            };
            self.bin(ADD, ip, self.one_if(up))
        };
        let big = self.bin(GE, e, self.c(150));
        let mut lo = self.select(big, big_lo, small);
        let mut hi = self.select(big, big_hi, self.c(0));
        if signed {
            let nlo = self.emit(NEG, lo);
            let nhi = self.neg_high(lo, hi);
            let over = self.bin(GE, e, self.c(190));
            lo = self.select(
                over,
                self.select(neg, self.c(0), self.c(-1)),
                self.select(neg, nlo, lo),
            );
            hi = self.select(
                over,
                self.select(neg, self.c(i32::MIN), self.c(i32::MAX)),
                self.select(neg, nhi, hi),
            );
        } else {
            let over = self.bin(GE, e, self.c(191));
            lo = self.select(neg, self.c(0), self.select(over, self.c(-1), lo));
            hi = self.select(neg, self.c(0), self.select(over, self.c(-1), hi));
        }
        lo = self.select(nan, self.c(0), lo);
        hi = self.select(nan, self.c(if self.bit(77) { 0 } else { i32::MIN }), hi);
        self.pair(lo, hi);
    }

    fn neg_high(&self, lo: i32, hi: i32) -> i32 {
        self.select(
            self.bin(EQ, lo, self.c(0)),
            self.emit(NEG, hi),
            self.emit(NOT, hi),
        )
    }

    fn int_to_float(&self, wide: bool) {
        let src = self.field(84, 2);
        let dst = self.field(75, 2);
        if wide && !(src <= 2 && dst == 3) {
            if src != 3 || !matches!(dst, 2 | 3) {
                return self.before_sources(20);
            }
            if self.form == 4 {
                return self.fail(21);
            }
            self.join_int(dst);
            return;
        }
        if !wide && (src > 2 || !matches!(dst, 1 | 2)) {
            return self.before_sources(22);
        }
        let select = if self.form == 4 { 0 } else { self.field(60, 2) };
        if select != 0 && src == 2 {
            return self.before_sources(23);
        }
        let signed = self.bit(74);
        let value = self.get(1);
        if src == 2 && dst == 2 && self.field(78, 2) != 0 {
            let f = self.emit(if signed { 49 } else { 51 }, value);
            let limit = self.c(if signed { 0x4f00_0000 } else { 0x4f80_0000 });
            let big = self.emit(NOT, self.bin(F32 | LT, f, limit));
            let back = self.emit(if signed { 45 } else { 46 }, f);
            let gt = self.bin(
                OR,
                big,
                self.bin(if signed { GT } else { GT_U }, back, value),
            );
            let lt = self.bin(
                AND,
                self.emit(NOT, big),
                self.bin(if signed { LT } else { LT_U }, back, value),
            );
            let neg = signed.then(|| self.bin(LT, value, self.c(0)));
            self.set(self.directed(f, gt, lt, neg));
        } else {
            let fmt = src | if signed { 4 } else { 0 };
            crate::conversion_more::i2f(
                self,
                value,
                fmt,
                dst,
                if src == 1 { select * 2 } else { select },
            );
        }
    }

    // Normalize an unsigned magnitude across the word boundary. The retained
    // leading bit adds one to the exponent so the initial bias is 126.
    fn join_int(&self, dst: i32) {
        let mut lo = self.get(1);
        let mut hi = self.high(1);
        let neg = self.bit(74).then(|| self.bin(LT, hi, self.c(0)));
        if let Some(sign) = neg {
            let nhi = self.neg_high(lo, hi);
            hi = self.select(sign, nhi, hi);
            lo = self.select(sign, self.emit(NEG, lo), lo);
        }
        let high_zero = self.bin(EQ, hi, self.c(0));
        let top = self.select(high_zero, lo, hi);
        let bottom = self.select(high_zero, self.c(0), lo);
        let leading = self.emit(66, self.bin(OR, top, self.c(1)));
        let shift = self.bin(SUB, self.c(31), leading);
        let high = self.bin(
            OR,
            self.bin(SHL, top, shift),
            self.bin(LSR, self.bin(LSR, bottom, self.c(1)), leading),
        );
        let low = self.bin(SHL, bottom, shift);
        let exp = self.bin(
            ADD,
            leading,
            self.select(high_zero, self.c(126), self.c(158)),
        );
        let mut bits = self.bin(
            ADD,
            self.bin(SHL, exp, self.c(23)),
            self.bin(LSR, high, self.c(8)),
        );
        let sticky = self.bin(NE, low, self.c(0));
        let any = |mask| self.bin(NE, self.bin(AND, high, self.c(mask)), self.c(0));
        let inc = match self.field(78, 2) {
            0 => Some(self.bin(AND, any(0x80), self.bin(OR, any(0x17f), sticky))),
            3 => None,
            mode => {
                let inexact = self.bin(OR, any(255), sticky);
                match (mode, neg) {
                    (1, None) => None,
                    (1, Some(sign)) => Some(self.bin(AND, inexact, sign)),
                    (_, None) => Some(inexact),
                    (_, Some(sign)) => Some(self.bin(AND, inexact, self.emit(NOT, sign))),
                }
            }
        };
        if let Some(up) = inc {
            bits = self.select(up, self.bin(ADD, bits, self.c(1)), bits);
        }
        if let Some(sign) = neg {
            bits = self.bin(OR, bits, self.select(sign, self.c(i32::MIN), self.c(0)));
        }
        let result = self.select(self.bin(EQ, top, self.c(0)), self.c(0), bits);
        if dst == 3 {
            self.emit(SET_DOUBLE, self.emit(43, result));
        } else {
            self.set(result);
        }
    }

    pub(crate) fn constant32(&self) -> bool {
        match self.form {
            1 => self.field(32, 8) == 255,
            2 | 4 => true,
            // A bindless access through the zero uniform register returns zero.
            3 | 5 => self.bit(91) && self.field(32, 6) == 63,
            6 | 7 => self.field(32, 6) == 63,
            _ => false,
        }
    }

    /// Decode paired half operands without allocating temporary lane arrays.
    /// Modifiers 0..1 select the swizzle, 2 and 3 select abs and neg, and
    /// bit 4 selects BF16. Only an immediate lacks a swizzle.
    pub(crate) fn half_lanes(&self, index: i32, mods: i32) -> [i32; 2] {
        let value = self.get(index);
        let bf16 = mods & 16 != 0;
        let immediate = index == self.second() && matches!(self.form, 2 | 4);
        let swizzle = if immediate { 0 } else { mods & 3 };
        let unpack = |hi| {
            if !bf16 {
                self.bin(UNPACK_HALF, value, i32::from(hi))
            } else if hi {
                self.bin(AND, value, self.c(!0xffff))
            } else {
                self.bin(SHL, value, self.c(16))
            }
        };
        let lanes = match swizzle {
            0 => [unpack(false), unpack(true)],
            1 => {
                if bf16 {
                    self.fail(32);
                }
                [value; 2]
            }
            _ => [unpack(swizzle == 3); 2],
        };
        lanes.map(|lane| {
            if bf16 {
                // Keep BF16 subnormal bits intact through integer modifiers.
                match mods & 12 {
                    4 => self.bin(AND, lane, self.c(i32::MAX)),
                    8 => self.bin(XOR, lane, self.c(i32::MIN)),
                    12 => self.bin(OR, lane, self.c(i32::MIN)),
                    _ => lane,
                }
            } else {
                let lane = if mods & 4 != 0 {
                    self.emit(F32 | ABS, lane)
                } else {
                    lane
                };
                if mods & 8 != 0 {
                    self.emit(F32 | NEG, lane)
                } else {
                    lane
                }
            }
        })
    }

    pub(crate) fn half_flush(&self, lanes: [i32; 2]) -> [i32; 2] {
        // Only an unmodified F32 broadcast may be a literal at this point:
        // an immediate always goes through unpack, which returns a local.
        if lanes[0] == lanes[1] {
            let end = self.start + lanes[0] as usize * 2;
            let source = {
                let words = self.words.borrow();
                (words[end - 1] == SOURCE).then_some(words[end])
            };
            let zero = match source {
                Some(0) => self.field(24, 8) == 255,
                Some(slot) if slot == self.second() => self.constant32(),
                Some(_) => self.field(64, 8) == 255,
                None => false,
            };
            if zero {
                return [self.c(0), self.c(0)];
            }
        }
        lanes.map(|lane| {
            // The F16 minimum normal value is 2^-14, a normal F32.
            let tiny = self.bin(F32 | LT, self.emit(F32 | ABS, lane), self.c(0x3880_0000));
            self.select(tiny, self.bin(AND, lane, self.c(i32::MIN)), lane)
        })
    }

    // Packed half modifiers are nibble encoded as neg, abs and a two-bit
    // swizzle. Immediate data fills the same bits and has no modifiers.
    fn half_pair(&self, op: i32) {
        let fma = matches!(op, 0x031 | 0x035);
        let sat = self.bit(77);
        let relu = op != 0x030 && self.bit(79);
        let rotate = fma && self.bit(86);
        let ftz = self.bit(80);
        let scalar = self.bit(78);
        let bf16 = self.bit(85);
        let (ma, m32, m64) = half_mods(self.bits as u64, (self.bits >> 64) as u64);
        let (ma, m32, m64) = (i32::from(ma), i32::from(m32), i32::from(m64));
        let packed = ma & 3 != 1 && m32 & 3 != 1 && (!fma || m64 & 3 != 1);
        let slot = self.second();
        let constant32 = self.constant32();
        let all_const =
            self.field(24, 8) == 255 && constant32 && (!fma || self.field(64, 8) == 255);
        // Keep constant-only operations in scalar IR for constant folding.
        if packed && !bf16 && !ftz && !scalar && !all_const {
            let flags =
                ma | (i32::from(sat) << 12) | (i32::from(relu) << 13) | (i32::from(rotate) << 14);
            let result = if fma {
                let (mb, mc) = if slot == 1 { (m32, m64) } else { (m64, m32) };
                self.four(
                    HALF2_FMA,
                    self.get(0),
                    self.get(1),
                    self.get(2),
                    self.c(flags | mb << 4 | mc << 8),
                )
            } else {
                self.ternary(
                    if op == 0x030 { HALF2_ADD } else { HALF2_MUL },
                    self.get(0),
                    self.get(slot),
                    self.c(flags | m32 << 4),
                )
            };
            return self.set(result);
        }
        let mut a = self.half_lanes(0, ma);
        let mut b = self.half_lanes(slot, m32);
        let mut c = [0; 2];
        if fma {
            c = self.half_lanes(3 - slot, m64);
            if slot == 2 {
                std::mem::swap(&mut b, &mut c);
            }
        }
        if ftz {
            a = self.half_flush(a);
            b = self.half_flush(b);
            if fma {
                c = self.half_flush(c);
            }
        }
        // H0_NH1 rotates the multiplier before multiply-add.
        if rotate {
            b = [self.emit(F32 | NEG, b[1]), b[0]];
        }
        let mut result = [0, 1].map(|lane| match op {
            0x030 => self.bin(F32 | ADD, a[lane], b[lane]),
            0x032 => self.bin(F32 | MUL, a[lane], b[lane]),
            _ => self.ternary(
                if packed && !scalar {
                    HALF_FMA
                } else {
                    F32 | FMA
                },
                a[lane],
                b[lane],
                c[lane],
            ),
        });
        if bf16 {
            return self.fail(26);
        }
        if relu {
            // ReLU passes through NaNs, unlike a plain maximum with zero.
            result = result.map(|x| {
                self.select(
                    self.emit(F32 | IS_NAN, x),
                    x,
                    self.bin(F32 | MAX, x, self.c(0)),
                )
            });
        }
        let saturate = |x| if sat { self.emit(SATURATE, x) } else { x };
        if scalar {
            return self.set(saturate(result[0]));
        }
        let [lo, hi] = result.map(saturate);
        let mut pair = self.bin(PACK_HALF, lo, hi);
        if ftz {
            // Flush subnormals after rounding and retain each sign bit.
            let sub = |mask| self.bin(EQ, self.bin(AND, pair, self.c(mask)), self.c(0));
            let low = sub(0x7c00);
            let high = sub(0x7c00_0000);
            let keep = self.bin(
                AND,
                self.select(low, self.c(!0x03ff), self.c(-1)),
                self.select(high, self.c(!0x03ff_0000), self.c(-1)),
            );
            pair = self.bin(AND, pair, keep);
        }
        self.set(pair);
    }

    fn pack_float(&self) {
        if self.bit(72) {
            return self.before_sources(24);
        }
        let mut b = self.float(self.second());
        if self.bit(78) {
            let low = self.bin(PACK_HALF, b, self.c(0));
            let high = self.bin(SHL, self.reg(self.field(64, 8)), self.c(16));
            self.set(self.bin(OR, high, low));
            return;
        }
        let mut a = self.float(0);
        let relu = self.bit(75);
        let toward_zero = self.field(79, 2) == 3;
        let rectify = |f| {
            let neg = self.bin(GE_U, f, self.c(i32::MIN));
            let not_nan = self.bin(LE_U, f, self.c(0xff800000u32 as i32));
            self.select(self.bin(AND, neg, not_nan), self.c(0), f)
        };
        if relu {
            b = rectify(b);
            a = rectify(a);
        }
        if self.bit(76) {
            let bf16 = |mut f| {
                let nan = self.bin(GT_U, self.bin(AND, f, self.c(i32::MAX)), self.c(0x7f800000));
                if !toward_zero {
                    let odd = self.bin(AND, self.bin(LSR, f, self.c(16)), self.c(1));
                    f = self.bin(ADD, f, self.bin(ADD, odd, self.c(0x7fff)));
                }
                self.select(nan, self.c(0x7fff), self.bin(LSR, f, self.c(16)))
            };
            self.set(self.bin(OR, self.bin(SHL, bf16(a), self.c(16)), bf16(b)));
            return;
        }
        let packed = self.bin(PACK_HALF, b, a);
        if !toward_zero && !relu {
            return self.set(packed);
        }
        let half = |f, mut h| {
            let magnitude = self.bin(AND, f, self.c(i32::MAX));
            if toward_zero {
                let nearest = self.emit(UNPACK_HALF, self.bin(AND, h, self.c(0x7fff)));
                let away = self.bin(
                    AND,
                    self.bin(LT_U, magnitude, self.c(0x7f800000)),
                    self.bin(GT_U, nearest, magnitude),
                );
                h = self.select(away, self.bin(ADD, h, self.c(-1)), h);
            }
            if relu {
                h = self.select(
                    self.bin(GT_U, magnitude, self.c(0x7f800000)),
                    self.c(0x7fff),
                    h,
                );
            }
            h
        };
        let low = half(b, self.bin(AND, packed, self.c(65535)));
        let high = half(a, self.bin(LSR, packed, self.c(16)));
        self.set(self.bin(OR, self.bin(SHL, high, self.c(16)), low));
    }

    fn pack_bytes(&self) {
        if self.field(72, 6) != 4 || self.field(64, 8) != 255 {
            return self.before_sources(25);
        }
        let byte = |src| {
            let rounded = self.emit(F32 | self.round_op(), self.float(src));
            let lower = self.bin(F32 | MAX, rounded, self.c(0));
            self.emit(
                46,
                self.bin(F32 | MIN, lower, self.c(255f32.to_bits() as i32)),
            )
        };
        self.set(self.bin(OR, self.bin(SHL, byte(0), self.c(8)), byte(self.second())));
    }
}

// AmpereTable first checks exact 12-bit encodings, then ALU form variants.
// Only explicitly handled encodings append a plan to the shared batch.
pub(crate) fn plan(_row: u32, lo: u64, hi: u64, words: &mut Vec<i32>) {
    let opcode = (lo & 0xfff) as i32;
    let op = match opcode {
        0x822 | 0x883 | 0x81c | 0x89c | 0x21f | 0x3c2 => opcode,
        0x29b | 0x89b => 0x09b,
        _ => match opcode & 0x1ff {
            op @ (0x007..=0x00c
            | 0x010..=0x014
            | 0x017
            | 0x019..=0x01b
            | 0x020
            | 0x021
            | 0x023..=0x02b
            | 0x030..=0x032
            | 0x035
            | 0x038
            | 0x03e
            | 0x043
            | 0x045
            | 0x085
            | 0x087
            | 0x08c
            | 0x090..=0x092
            | 0x099
            | 0x09a
            | 0x0a4
            | 0x0a5
            | 0x0bd..=0x0bf
            | 0x100
            | 0x101
            | 0x104..=0x109
            | 0x110..=0x113) => op,
            _ => return amp_alu_more::plan(opcode, lo, hi, words),
        },
    };
    let uniform = matches!(op, 0x085..=0x0bf | 0x883 | 0x89c | 0x3c2);
    let mut flags = if uniform { UNIFORM } else { 0 };
    if op < 0x200 || op == 0x21f {
        flags |= ALU_SOURCES;
    }
    if matches!(op, 0x03e | 0x043) {
        flags |= NO_ABS;
    }
    let a = if flags == ALU_SOURCES {
        Alu::new(lo, hi, words)
    } else {
        Alu::with_flags(lo, hi, flags, words)
    };
    match op {
        0x007 | 0x087 | 0x008 => {
            let p = a.pred(87, uniform);
            let read = |index| {
                if op == 0x008 {
                    a.float(index)
                } else {
                    a.get(index)
                }
            };
            a.set(a.select(p, read(0), read(a.second())));
        }
        0x009..=0x00b | 0x02a => a.fp_compare(op),
        0x00c | 0x08c => a.isetp(),
        0x010 | 0x090 => a.iadd3(),
        0x011 | 0x091 => a.lea(),
        0x012 | 0x092 => a.lop3(),
        0x019 | 0x099 => a.shift(),
        0x01b | 0x09b => a.mask(),
        0x020 | 0x021 | 0x023 => a.fp_alu(op),
        0x024 | 0x0a4 | 0x025 | 0x0a5 | 0x027 => a.imad(matches!(op, 0x025 | 0x0a5), op == 0x027),
        0x026 => a.dot(),
        0x028 | 0x029 | 0x02b => a.double_alu(op),
        0x030..=0x032 | 0x035 => a.half_pair(op),
        0x03e => a.pack_float(),
        0x043 => a.pack_bytes(),
        0x045 => a.set(a.emit(if a.bit(74) { 49 } else { 51 }, a.get(1))),
        0x104 | 0x110 => a.float_to_float(),
        0x105 | 0x111 => a.float_to_int(op == 0x111),
        0x106 | 0x112 => a.int_to_float(op == 0x112),
        0x107 | 0x113 => a.round(),
        0x108 => a.mufu(),
        0x3c2 => a.set(a.reg(a.field(24, 8))),
        0x822 => a.set(a.ternary(
            115,
            a.reg(a.field(24, 8)),
            a.reg(a.field(64, 8)),
            a.c(a.field(32, 8)),
        )),
        0x883 => a.up2ur(),
        0x81c | 0x89c | 0x21f => a.predicate_lut(op == 0x21f),
        _ => a.small_integer(op),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_are_self_contained_and_fit_the_managed_slots() {
        let mut words = Vec::new();
        let mut matched = 0;
        let mut seed = 0x5c46_c672_0914_38d5u64;
        for opcode in 0..4096 {
            for i in 0..32 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                words.clear();
                words.extend([29, -42]);
                plan(0, (seed & !4095) | opcode, seed.rotate_left(21), &mut words);
                assert_eq!(&words[..2], &[29, -42]);
                let packet = &words[2..];
                if packet.is_empty() {
                    continue;
                }
                matched += usize::from(i == 0);
                assert_eq!(packet.len() % 2, 1);
                assert!(packet.len() / 2 < 160);
                for (index, pair) in packet[1..].as_chunks::<2>().0.iter().enumerate() {
                    if pair[0] > 0 {
                        // Every direct IR operand references an earlier local slot.
                        let [a, b, c, d] = pair[1].to_le_bytes();
                        assert_ne!(a, 0);
                        assert!(c == 0 || b != 0);
                        assert!(d == 0 || pair[0] == 72);
                        assert!([a, b, c, d].iter().all(|&slot| slot as usize <= index));
                    } else {
                        assert!(
                            matches!(pair[0], -51 | -43..=-35 | -29..=-27 | -25..=-12 | -10..=-1)
                        );
                    }
                }
            }
        }
        assert_eq!(matched, 498);
    }

    fn execute_integer(packet: &[i32], src: [u32; 3]) -> (u32, [bool; 2]) {
        let mut values = [0; 160];
        let mut rd = None;
        let mut pred = [false; 2];
        for (index, pair) in packet[1..].as_chunks::<2>().0.iter().enumerate() {
            let [a, b, c, _] = pair[1].to_le_bytes().map(usize::from);
            let x: u32 = values[a];
            let y: u32 = values[b];
            values[index + 1] = match pair[0] {
                -1 => pair[1] as u32,
                -2 => src[a],
                -8 => {
                    rd = Some(x);
                    0
                }
                -9 => {
                    pred[b] = x != 0;
                    0
                }
                ADD => x.wrapping_add(y),
                SUB => x.wrapping_sub(y),
                NOT => !x,
                NE => u32::from(x != y),
                LT_U => u32::from(x < y),
                SELECT => {
                    if x == 0 {
                        values[c]
                    } else {
                        y
                    }
                }
                MIN_U => x.min(y),
                90 => x.max(y),
                MIN => (x as i32).min(y as i32) as u32,
                MAX => (x as i32).max(y as i32) as u32,
                op => panic!("unexpected integer operation {op}"),
            };
        }
        (rd.unwrap(), pred)
    }

    #[test]
    fn iadd3_emits_both_carry_predicates_after_negation() {
        let mut packet = vec![];
        for mask in 0..8u64 {
            let lo = 0x210 | ((mask & 2) << 62);
            let hi = (1 << 20) | ((mask & 1) << 8) | ((mask & 4) << 9);
            packet.clear();
            plan(0, lo, hi, &mut packet);
            for i in 0..512u32 {
                let src = [
                    i.wrapping_mul(0x9e37_79b9),
                    i.rotate_left(25),
                    if i & 1 == 0 { 0 } else { u32::MAX },
                ];
                let mut sum = 0;
                for (index, value) in src.into_iter().enumerate() {
                    sum += if mask & (1 << index) != 0 {
                        u64::from(!value) + 1
                    } else {
                        u64::from(value)
                    };
                }
                assert_eq!(
                    execute_integer(&packet, src),
                    (sum as u32, [sum >> 32 != 0, sum >> 32 > 1])
                );
            }
        }
    }

    #[test]
    fn absolute_difference_uses_b_for_comparison_and_c_as_addend_in_all_forms() {
        for form in 1..8 {
            for signed in [false, true] {
                let mut packet = vec![];
                plan(
                    0,
                    0x014 | form << 9,
                    (7 << 17) | (u64::from(signed) << 9),
                    &mut packet,
                );
                for i in 0..256u32 {
                    let a = i.wrapping_mul(0x0101_0101);
                    let b = i.rotate_left(29);
                    let c = !i;
                    let diff = if signed {
                        (a as i32).abs_diff(b as i32)
                    } else {
                        a.abs_diff(b)
                    };
                    assert_eq!(execute_integer(&packet, [a, b, c]).0, diff.wrapping_add(c));
                }
            }
        }
    }

    #[test]
    fn floating_round_selects_precision_and_rejects_size_changes_before_source_decode() {
        for src in 0..=3 {
            for dst in 0..=3 {
                for (mode, op) in [103, 67, 28, 119].into_iter().enumerate() {
                    let mut words = vec![];
                    plan(
                        0,
                        0x307,
                        (src << 20) | (dst << 11) | ((mode as u64) << 14),
                        &mut words,
                    );
                    if src == 0 || src != dst {
                        assert_eq!(words, [0, -10, 15]);
                    } else {
                        let precision = if src == 3 { F64 } else { F32 };
                        assert!(
                            words[1..]
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .any(|p| p[0] == op | precision)
                        );
                        assert_eq!(words[words.len() - 2], if src == 3 { -21 } else { -8 });
                    }
                }
            }
        }
    }

    #[test]
    fn half_fma_immediate_flags_and_constant_fallback() {
        // Form 2 encodes B at bit 64 and the immediate C at bit 32.
        // The top four bits of an immediate must never become modifiers.
        let mut packet = Vec::new();
        for imm in 0..16u64 {
            for flags in 0..128u64 {
                let mut lo = 0x431 | (imm << 60);
                let hi = ((flags & 7) << 8)
                    | (((flags >> 3) & 3) << 13)
                    | (((flags >> 5) & 3) << 19)
                    | (1 << 22);
                packet.clear();
                plan(0, lo, hi, &mut packet);
                let ops = packet[1..].as_chunks::<2>().0;
                if hi & ((1 << 10) | (1 << 14)) == 0 {
                    let ma = (((flags & 1) << 3) | ((flags & 2) << 1)) as i32;
                    let mb = (((flags >> 5) & 3) << 2) as i32;
                    let expected = ma | (mb << 4) | (((flags as i32 >> 3) & 1) << 12) | (1 << 14);
                    assert!(ops.contains(&[-1, expected]));
                    assert!(ops.iter().any(|pair| pair[0] == 72));
                } else {
                    assert!(ops.iter().any(|pair| pair[0] == (F32 | 68)));
                }
                lo |= 255 << 24;
                packet.clear();
                plan(0, lo, hi | 255, &mut packet);
                assert!(
                    packet[1..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .all(|pair| pair[0] != 72)
                );
            }
        }
    }

    #[test]
    fn bindless_half_sources_through_uniform_zero_are_constant() {
        for form in [3, 5] {
            for ur in 0..64 {
                let lo = 0x031 | (form << 9) | (255 << 24) | (ur << 32);
                let hi = 255 | (1 << 27);
                let mut packet = Vec::new();
                plan(0, lo, hi, &mut packet);
                let ops = packet[1..].as_chunks::<2>().0;
                assert_eq!(ops.iter().any(|p| p[0] == HALF2_FMA), ur != 63);
                assert_eq!(ops.iter().any(|p| p[0] == HALF_FMA), ur == 63);
            }
        }
    }

    #[test]
    fn conversion_corrections_assign_the_register_they_read() {
        for (opcode, hi) in [
            (0x304, (2 << 20) | (1 << 11) | (1 << 14)),
            (0x305, 2 << 20),
            (0x311, 3 << 20),
        ] {
            for rd in 0..=255 {
                let mut packet = Vec::new();
                plan(0, opcode | (rd << 16), hi, &mut packet);
                let ops = packet[1..].as_chunks::<2>().0;
                let [action, packed] = *ops.last().unwrap();
                if rd == 255 {
                    assert_ne!(action, REASSIGN);
                    continue;
                }
                assert_eq!(action, REASSIGN);
                let dest = (packed & 255) as usize;
                assert_eq!(ops[dest - 1], [GPR, rd as i32]);
                let read = ops[dest..].iter().find(|p| p[0] > 0).unwrap();
                assert_eq!(read[1] & 255, dest as i32);
            }
        }
    }

    #[test]
    fn bf16_unpack_preserves_payloads_and_changes_only_the_sign_bit() {
        // Include both signs of zero, subnormal numbers, infinities and NaNs.
        for word in [0x8000_0000u32, 0x8001_0001, 0xff80_7f80, 0xffc1_7f91] {
            for bits in 0..16 {
                let mut words = vec![];
                let pair = Alu::new(0x231, 0, &mut words).half_lanes(1, bits | 16);
                let ops = words[1..].as_chunks::<2>().0;
                if bits & 3 == 1 {
                    assert_eq!(ops[1], [FAIL, 32]);
                    continue;
                }
                let mut values = [0u32; 12];
                for (i, [op, arg]) in ops.iter().copied().enumerate() {
                    let [a, b, _, _] = arg.to_le_bytes().map(usize::from);
                    values[i + 1] = match op {
                        SOURCE => word,
                        IMMEDIATE => arg as u32,
                        SHL => values[a] << values[b],
                        AND => values[a] & values[b],
                        XOR => values[a] ^ values[b],
                        OR => values[a] | values[b],
                        _ => panic!("floating-point operation in BF16 lane {op}"),
                    };
                }
                for (i, slot) in pair.into_iter().enumerate() {
                    let high = match bits & 3 {
                        0 => i == 1,
                        2 => false,
                        _ => true,
                    };
                    let mut expected = if high { word & 0xffff_0000 } else { word << 16 };
                    if bits & 4 != 0 {
                        expected &= 0x7fff_ffff;
                    }
                    if bits & 8 != 0 {
                        expected ^= 0x8000_0000;
                    }
                    assert_eq!(values[slot as usize], expected);
                }
            }
        }
    }

    #[test]
    fn flushing_an_unmodified_zero_register_broadcast_materializes_two_zeros() {
        for form in 1..8u64 {
            for reg in 0..256 {
                let mut words = vec![31, 32, 33];
                let alu = Alu::new((form << 9) | (reg << 24), 0, &mut words);
                let pair = alu.half_lanes(0, 1);
                let [a, b] = alu.half_flush(pair);
                assert_ne!(a, b);
                let ops = words[4..].as_chunks::<2>().0;
                if reg == 255 {
                    assert_eq!(ops, &[[SOURCE, 0], [IMMEDIATE, 0], [IMMEDIATE, 0]]);
                } else {
                    for slot in [a, b] {
                        assert_eq!(ops[slot as usize - 1][0], SELECT);
                    }
                    assert_eq!(ops.iter().filter(|p| p[0] == F32 | LT).count(), 2);
                }
            }
        }
    }
}
