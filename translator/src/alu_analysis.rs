// SPDX-License-Identifier: MIT
//! FP32 proofs and directed-rounding lowering, adapted from Ryujinx
//! InstEmitAluHelper.cs. Copyright (c) Ryujinx Team and Contributors,
//! Copyright (c) 2026 seedds.
//!
//! These expansions depend only on the rounding mode, scale direction
//! and a few operand facts. Build every variant once for the translator,
//! including deferred SSA repairs, instead of crossing the ABI per op.
use std::ptr;

// Pinned Ryujinx Instruction values. PRECISE is a plan flag, not an IR flag.
const FP: i32 = 1 << 16;
const FP64: i32 = 1 << 17;
const WRITE_ZF: i32 = 1 << 28;
const WRITE_NF: i32 = 1 << 29;
const PRECISE: i32 = 1 << 30;
const ABS: i32 = FP | 1;
const ADD: i32 = 2;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const CEIL: i32 = FP | 28;
const CLAMP: i32 = FP | 29;
const EQ: i32 = 32;
const GE: i32 = 34;
const GE_U: i32 = 35;
const LT: i32 = 37;
const LT_U: i32 = 40;
const NE: i32 = 41;
const SELECT: i32 = 42;
const WIDEN: i32 = 43;
const FROM_I32: i32 = 49;
const FROM_U32: i32 = 51;
const COPY: i32 = 53;
const EXP2: i32 = FP | 61;
const FLOOR: i32 = FP | 67;
const FMA: i32 = FP | 68;
const LOG2: i32 = FP | 81;
const MAX: i32 = 89;
const MIN: i32 = FP | 92;
const MUL: i32 = FP | 95;
const NEG: i32 = FP | 98;
const RSQRT: i32 = FP | 101;
const ROUND: i32 = FP | 103;
const SHL: i32 = 104;
const SHR_U: i32 = 106;
const SQRT: i32 = FP | 112;
const SUB: i32 = 114;
const TRUNC: i32 = FP | 119;
const UNPACK_HALF: i32 = 121;
const FADD: i32 = FP | ADD;
const FSUB: i32 = FP | SUB;
const FMAX: i32 = FP | MAX;

// The proof table is indexed by property and instruction. Each rule
// specifies any sufficient local facts, then a fallback conjunction of
// recursive proofs over selected inputs. Constant leaves and structural
// predicates are read directly on the managed operand graph.
const NON_SUBNORMAL: i32 = 0;
const NON_NEGATIVE: i32 = 1;
const NO_NEG_ZERO: i32 = 2;
const ALWAYS: i32 = 1 << 5;
const SQUARE: i32 = 1 << 6;
const POSITIVE_CLAMP: i32 = 1 << 7;
const NORMAL_CLAMP: i32 = 1 << 8;
const FLUSHED: i32 = 1 << 9;
const PROTECTED_MAX: i32 = 1 << 10;
const NORMAL_SUM: i32 = 1 << 11;

fn proof(goal: i32, inst: i32) -> i32 {
    let require = |mask| mask << 2 | goal;
    match (goal, inst) {
        (_, COPY) => require(1),
        (_, MIN | FMAX) => require(3),
        (
            NON_SUBNORMAL,
            UNPACK_HALF | FROM_I32 | FROM_U32 | FLOOR | CEIL | TRUNC | ROUND | SQRT | RSQRT | LOG2,
        ) => ALWAYS,
        (NON_SUBNORMAL, ABS | NEG) => require(1),
        (NON_SUBNORMAL, CLAMP) => NORMAL_CLAMP | require(7),
        (NON_SUBNORMAL, FADD) => NORMAL_SUM,
        (NON_SUBNORMAL, SELECT) => FLUSHED | require(6),
        (NON_SUBNORMAL, _) => 0,
        (_, ABS | EXP2 | FROM_U32) | (NO_NEG_ZERO, RSQRT | FROM_I32) => ALWAYS,
        (_, SQRT) => 1 << 2 | NO_NEG_ZERO,
        (_, FADD) => 3 << 2 | NON_NEGATIVE,
        (_, MUL) => SQUARE | 3 << 2 | NON_NEGATIVE,
        (_, CLAMP) => POSITIVE_CLAMP | require(7),
        (NO_NEG_ZERO, SELECT) => FLUSHED | PROTECTED_MAX | require(6),
        (_, SELECT) => require(6),
        _ => 0,
    }
}

// Classify an IEEE-754 leaf by sign, exponent and whether the fraction
// is nonzero. This distinguishes both zeros, subnormals, infinities and
// NaNs without ever rounding or quieting the input on the host.
const NONZERO: i32 = 1 << 3;
const NON_NAN: i32 = 1 << 4;
const NORMAL_OR_INF: i32 = 1 << 5;

fn classify(key: i32) -> i32 {
    let negative = key & 512 != 0;
    let exponent = (key >> 1) & 255;
    let fraction = key & 1 != 0;
    let zero = exponent == 0 && !fraction;
    let nan = exponent == 255 && fraction;
    let mut facts = 0;
    if exponent != 0 || zero {
        facts |= 1 << NON_SUBNORMAL;
    }
    if !negative && !nan {
        facts |= 1 << NON_NEGATIVE;
    }
    if !negative || !zero {
        facts |= 1 << NO_NEG_ZERO;
    }
    if !zero {
        facts |= NONZERO;
    }
    if !nan {
        facts |= NON_NAN;
    }
    if exponent != 0 && !nan {
        facts |= NORMAL_OR_INF;
    }
    facts
}

// Classify unary wrappers once for constant folding, float identity and
// NaN probes. FP64 sign operations preserve NaN but cannot fold as FP32.
#[repr(i32)]
#[derive(Clone, Copy)]
enum Wrapper {
    None,
    Copy,
    Invert,
    Abs,
    Neg,
    WideSign,
    Select,
}

fn wrapper(inst: i32) -> Wrapper {
    const ABS64: i32 = FP64 | 1;
    const NEG64: i32 = FP64 | 98;
    match inst {
        COPY => Wrapper::Copy,
        NOT => Wrapper::Invert,
        ABS => Wrapper::Abs,
        NEG => Wrapper::Neg,
        ABS64 | NEG64 => Wrapper::WideSign,
        SELECT => Wrapper::Select,
        _ => Wrapper::None,
    }
}

// The sign transform accumulated from outside to inside is one of
// identity, clear, toggle, set. An outer absolute value discards every
// inner sign operation. Predicates have their own two inversion states.
// Each row gives the terminal AND/XOR masks then one successor per wrapper.
// A negative successor marks an unsupported expression.
fn fold_row(state: i32) -> [i32; 9] {
    let predicate = state >= 4;
    let mask = if !predicate && state & 1 != 0 {
        i32::MAX
    } else {
        -1
    };
    let xor = if predicate {
        state & 1
    } else if state & 2 != 0 {
        i32::MIN
    } else {
        0
    };
    let mut row = [-1; 9];
    row[0] = mask;
    row[1] = xor;
    row[2 + Wrapper::Copy as usize] = state;
    if predicate {
        row[2 + Wrapper::Invert as usize] = state ^ 1;
    } else {
        row[2 + Wrapper::Abs as usize] = state | 1;
        row[2 + Wrapper::Neg as usize] = if state & 1 == 0 { state ^ 2 } else { state };
    }
    row
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Slot(usize),
    Bits(i32),
}
use Value::{Bits, Slot};
const A: Value = Slot(0);
const B: Value = Slot(1);
const C: Value = Slot(2);
const D: Value = Slot(3);
const ZERO: Value = Bits(0);
const ONE: Value = Bits(1);
const EXP_MASK: Value = Bits(0x7f80_0000);
const ABS_MASK: Value = Bits(i32::MAX);
const MANTISSA_SIGN: Value = Bits(i32::MIN | 0x7f_ffff);
const SIGN: Value = Bits(i32::MIN);
const MIN_NORMAL: Value = Bits(0x80_0000);
const RN: i32 = 0;
const RM: i32 = 1;
const RZ: i32 = 3;

struct Step {
    opcode: i32,
    arity: usize,
    inputs: [Value; 3],
}

#[derive(Default)]
struct Program(Vec<Step>);

impl Program {
    // Virtual slots 0..3 are arguments. Every operation produces the next
    // slot. Each literal creates a fresh operand, like separate Const calls.
    fn emit(&mut self, inst: i32, sources: &[Value]) -> Value {
        let slot = Slot(self.0.len() + 4);
        let mut inputs = [ZERO; 3];
        inputs[..sources.len()].copy_from_slice(sources);
        self.0.push(Step {
            opcode: inst,
            arity: sources.len(),
            inputs,
        });
        slot
    }

    // Recycle dead temporaries so even ErrFma fits a short inline array
    // of managed references. Header bits 0..17 encode the IR operation,
    // 18..19 arity, 20..24 destination, 25..27 one literal flag per input,
    // 28..29 flag register writes, and 30 precise arithmetic. Each source
    // that follows is either a slot number or a raw 32-bit payload.
    fn encode(&self, words: &mut Vec<i32>) {
        let mut last = vec![0; 4 + self.0.len()];
        for (index, step) in self.0.iter().enumerate() {
            for &src in &step.inputs[..step.arity] {
                if let Slot(slot) = src {
                    last[slot] = index + 1;
                }
            }
        }
        let mut slots = vec![0, 1, 2, 3];
        let mut live = 0u32;
        for (i, &end) in last[..4].iter().enumerate() {
            if end != 0 {
                live |= 1 << i;
            }
        }
        for (index, step) in self.0.iter().enumerate() {
            let at = words.len();
            words.push(step.opcode | (step.arity as i32) << 18);
            for (i, src) in step.inputs[..step.arity].iter().enumerate() {
                match *src {
                    Slot(slot) => {
                        let physical = slots[slot];
                        words.push(physical);
                        if last[slot] == index + 1 {
                            live &= !(1 << physical);
                        }
                    }
                    Bits(bits) => {
                        words[at] |= 1 << (25 + i);
                        words.push(bits);
                    }
                }
            }
            let dst = live.trailing_ones();
            assert!(dst < 16, "ALU plan exceeds replay slots");
            words[at] |= (dst as i32) << 20;
            slots.push(dst as i32);
            if last[index + 4] != 0 {
                live |= 1 << dst;
            }
        }
    }

    fn op(&mut self, inst: i32, a: Value, b: Value) -> Value {
        self.emit(inst, &[a, b])
    }

    fn select(&mut self, test: Value, yes: Value, no: Value) -> Value {
        self.emit(SELECT, &[test, yes, no])
    }

    fn significand(&mut self, x: Value) -> Value {
        let bits = self.op(AND, x, MANTISSA_SIGN);
        self.op(OR, bits, Bits(0x3f80_0000))
    }

    fn exponent(&mut self, x: Value) -> Value {
        let high = self.op(SHR_U, x, Bits(23));
        self.op(AND, high, Bits(255))
    }

    fn with_exponent(&mut self, x: Value, exponent: Value) -> Value {
        let bits = self.op(AND, x, MANTISSA_SIGN);
        let shifted = self.op(SHL, exponent, Bits(23));
        self.op(OR, bits, shifted)
    }

    fn abs_ge(&mut self, a: Value, b: Value) -> Value {
        let x = self.op(AND, a, ABS_MASK);
        let y = self.op(AND, b, ABS_MASK);
        self.op(GE_U, x, y)
    }

    fn is_zero(&mut self, x: Value) -> Value {
        let abs = self.op(AND, x, ABS_MASK);
        self.op(EQ, abs, ZERO)
    }

    fn finite_nonzero(&mut self, abs: Value) -> Value {
        let shifted = self.op(SUB, abs, ONE);
        self.op(LT_U, shifted, Bits(0x7f7f_ffff))
    }

    // For finite nonzero residuals correct by one ULP on the excluded
    // side. Overflow from finite inputs lies toward zero. RM also needs
    // the sign of an exact cancellation, passed separately.
    fn directed(
        &mut self,
        mode: i32,
        r: Value,
        error: Value,
        inputs: &[Value],
        neg_zero: Option<Value>,
    ) -> Value {
        let mut finite = None;
        for &input in inputs {
            let exp = self.op(AND, input, EXP_MASK);
            let current = self.op(NE, exp, EXP_MASK);
            finite = Some(match finite {
                Some(prev) => self.op(AND, prev, current),
                None => current,
            });
        }
        let r_abs = self.op(AND, r, ABS_MASK);
        let e_abs = self.op(AND, error, ABS_MASK);
        let r_ok = self.finite_nonzero(r_abs);
        let e_ok = self.finite_nonzero(e_abs);
        let ok = self.op(AND, r_ok, e_ok);
        let xor = self.op(XOR, r, error);
        let differ = self.op(LT, xor, ZERO);
        let inf = self.op(EQ, r_abs, EXP_MASK);
        let overflow = self.op(AND, inf, finite.expect("rounding requires inputs"));
        let lower = self.op(AND, ok, differ);
        let toward = self.op(OR, lower, overflow);
        let down = self.op(SUB, r, ONE);
        let rounded = if mode == RZ {
            self.select(toward, down, r)
        } else {
            let same = self.op(GE, xor, ZERO);
            let away = self.op(AND, ok, same);
            let neg = self.op(LT, r, ZERO);
            let pos = self.op(GE, r, ZERO);
            let up = self.op(ADD, r, ONE);
            let (increase, decrease) = if mode == RM { (neg, pos) } else { (pos, neg) };
            let high = self.op(AND, increase, away);
            let low = self.op(AND, decrease, toward);
            let adjusted = self.select(low, down, r);
            self.select(high, up, adjusted)
        };
        if let Some(sign) = neg_zero {
            let zero = self.op(EQ, r, ZERO);
            let negative = self.op(AND, zero, sign);
            self.select(negative, SIGN, rounded)
        } else {
            rounded
        }
    }

    fn add(&mut self, mode: i32) {
        let r = self.op(FADD, A, B);
        if mode == RN {
            return;
        }
        // Scale tiny addends by 2^100 to keep the residual normal.
        let bits = self.op(OR, A, B);
        let abs = self.op(AND, bits, ABS_MASK);
        let small = self.op(LT_U, abs, Bits(0x2000_0000));
        let k = self.select(small, Bits(0x7180_0000), Bits(0x3f80_0000));
        let a = self.op(MUL, A, k);
        let b = self.op(MUL, B, k);
        let sum = self.op(PRECISE | FADD, a, b);
        // FastTwoSum must subtract the larger addend to avoid overflow.
        let larger = self.abs_ge(A, B);
        let large = self.select(larger, a, b);
        let small = self.select(larger, b, a);
        let diff = self.op(PRECISE | FSUB, sum, large);
        let error = self.op(PRECISE | FSUB, small, diff);
        let neg_zero = (mode == RM).then(|| {
            let zero = self.is_zero(sum);
            let both = self.op(OR, A, B);
            let nonzero = self.op(NE, both, ZERO);
            self.op(AND, zero, nonzero)
        });
        self.directed(mode, r, error, &[A, B], neg_zero);
    }

    // The callers handle RN directly. Preserve this helper's correction
    // sequence even for an explicit RN request, matching the source IR.
    fn multiply(&mut self, mode: i32, a: Value, b: Value, scale: i32) -> Value {
        // Apply a power-of-two downscale to the larger operand, or
        // an upscale to the smaller, to avoid losing intermediate range.
        let (x, y) = if scale == 0 {
            (a, b)
        } else {
            let larger = self.abs_ge(a, b);
            let (first, second) = if scale == 1 { (a, b) } else { (b, a) };
            let factor = self.select(larger, first, second);
            let x = self.op(MUL, factor, C);
            let y = self.select(larger, second, first);
            (x, y)
        };
        let r = self.op(MUL, x, y);
        let a1 = self.significand(a);
        let b1 = self.significand(b);
        let product = self.op(MUL, a1, b1);
        let neg = self.emit(NEG, &[product]);
        let error = self.emit(FMA, &[a1, b1, neg]);
        self.directed(mode, r, error, &[a, b], None)
    }

    // Knuth TwoSum. Mark the entire residual computation precise so
    // Metal fast math cannot fold away the error.
    fn add_error(&mut self, a: Value, b: Value, sum: Value) -> Value {
        let bv = self.op(PRECISE | FSUB, sum, a);
        let av = self.op(PRECISE | FSUB, sum, bv);
        let da = self.op(PRECISE | FSUB, a, av);
        let db = self.op(PRECISE | FSUB, b, bv);
        self.op(PRECISE | FADD, da, db)
    }

    fn fma(&mut self, mode: i32) {
        let r = self.emit(FMA, &[A, B, C]);
        if mode == RN {
            return;
        }
        // Boldo and Muller's ErrFma on a rescaled copy. Normalize the
        // larger term to [1,4), retaining the sign and significand of
        // the other term at a minimum exponent of -70 (biased 57).
        let ea = self.exponent(A);
        let eb = self.exponent(B);
        let ec = self.exponent(C);
        let az = self.op(EQ, ea, ZERO);
        let bz = self.op(EQ, eb, ZERO);
        let pz = self.op(OR, az, bz);
        let cz = self.op(EQ, ec, ZERO);
        let ep = self.op(ADD, ea, eb);
        let pe = self.op(SUB, ep, Bits(127));
        let px = self.select(pz, Bits(-1000), pe);
        let cx = self.select(cz, Bits(-1000), ec);
        let m = self.op(MAX, px, cx);
        let a = self.significand(A);
        let ep = self.op(ADD, ea, eb);
        let diff = self.op(SUB, ep, m);
        let e = self.op(MAX, diff, Bits(57));
        let scaled = self.with_exponent(B, e);
        let b = self.select(pz, ZERO, scaled);
        let diff = self.op(SUB, ec, m);
        let biased = self.op(ADD, diff, Bits(127));
        let e = self.op(MAX, biased, Bits(57));
        let scaled = self.with_exponent(C, e);
        let c = self.select(cz, ZERO, scaled);

        let r1 = self.emit(FMA, &[a, b, c]);
        let u1 = self.op(PRECISE | MUL, a, b);
        let neg = self.emit(NEG, &[u1]);
        let u2 = self.emit(FMA, &[a, b, neg]);
        let alpha = self.op(PRECISE | FADD, c, u2);
        let z = self.add_error(c, u2, alpha);
        let beta1 = self.op(PRECISE | FADD, u1, alpha);
        let beta2 = self.add_error(u1, alpha, beta1);
        let diff = self.op(PRECISE | FSUB, beta1, r1);
        let gamma = self.op(PRECISE | FADD, diff, beta2);
        let err = self.op(PRECISE | FADD, gamma, z);
        let neg_zero = (mode == RM).then(|| {
            let x = self.op(NE, ea, ZERO);
            let y = self.op(NE, eb, ZERO);
            let product = self.op(AND, x, y);
            let signs = self.op(XOR, A, B);
            let neg = self.op(LT, signs, ZERO);
            let not_positive_zero = self.op(OR, product, neg);
            let zero = self.is_zero(r1);
            let c_bits = self.op(NE, C, ZERO);
            let signed = self.op(OR, not_positive_zero, c_bits);
            self.op(AND, zero, signed)
        });
        self.directed(mode, r, err, &[A, B, C], neg_zero);
    }

    fn flush_signed(&mut self, x: Value) -> Value {
        let abs = self.op(AND, x, ABS_MASK);
        let sub = self.op(LT_U, abs, MIN_NORMAL);
        let sign = self.op(AND, x, SIGN);
        self.select(sub, sign, x)
    }

    fn zero_factor(&mut self, a: Value, b: Value) -> Value {
        let x = self.op(FP | EQ, a, ZERO);
        let y = self.op(FP | EQ, b, ZERO);
        self.op(OR, x, y)
    }

    fn deferred(&mut self, ftz: bool, fmz: bool, round: bool) {
        let (a, b) = if ftz {
            (self.flush_signed(A), self.flush_signed(B))
        } else {
            (A, B)
        };
        let mut r = if round {
            self.multiply(RZ, a, b, 0)
        } else {
            self.op(MUL, a, b)
        };
        if fmz {
            let zero = self.zero_factor(a, b);
            r = self.select(zero, ZERO, r);
        }
        if ftz {
            self.flush_signed(r);
        }
    }

    // Extended integer operations retain the previous zero flag. For
    // floating-point comparisons both instructions share a single zero.
    fn zn_flags(&mut self, bank: i32, extended: bool) {
        let zero = match bank {
            FP => B,
            FP64 => self.emit(WIDEN, &[B]),
            _ => ZERO,
        };
        let equal = self.op(bank | EQ, A, zero);
        let zf = if extended {
            self.op(AND, equal, B)
        } else {
            equal
        };
        self.emit(COPY | WRITE_ZF, &[zf]);
        let nf = self.op(bank | LT, A, zero);
        self.emit(COPY | WRITE_NF, &[nf]);
    }

    // Predicate 0 is dynamic, 1 picks min, 2 picks max. Signed zero
    // ordering is OR for minimum and AND for maximum when both are zero.
    fn minmax(&mut self, kind: i32, predicate: i32) {
        if kind == 0 {
            let abs = self.emit(ABS, &[A]);
            if predicate != 2 {
                let neg = self.emit(NEG, &[abs]);
                if predicate == 0 {
                    self.select(C, neg, abs);
                }
            }
            return;
        }
        let tie = (kind == 2).then(|| {
            let either = self.op(OR, A, B);
            let shifted = self.op(SHL, either, ONE);
            let zero = self.op(EQ, shifted, ZERO);
            (zero, either)
        });
        let mut min = A;
        if predicate != 2 {
            min = self.op(MIN, A, B);
            if let Some((zero, either)) = tie {
                min = self.select(zero, either, min);
            }
        }
        if predicate != 1 {
            let max = if let Some((zero, _)) = tie {
                let both = self.op(AND, A, B);
                let max = self.op(FMAX, A, B);
                self.select(zero, both, max)
            } else {
                self.op(FMAX, A, B)
            };
            if predicate == 0 {
                self.select(C, min, max);
            }
        }
    }
}

const PROGRAMS: usize = 45;
const RULES: usize = PROGRAMS + 1;

pub(crate) fn build() -> Vec<i32> {
    let mut words = Vec::with_capacity(8192);
    words.resize(RULES, 0);
    for goal in 0..3 {
        for bank in [0, FP] {
            words.extend((0..256).map(|op| proof(goal, bank | op)));
        }
    }
    words.extend((0..1024).map(classify));
    for bank in [0, FP, FP64] {
        words.extend((0..256).map(|op| wrapper(bank | op) as i32));
    }
    words.extend((0..6).flat_map(fold_row));
    for id in 0..PROGRAMS {
        words[id] = words.len() as i32;
        let mut p = Program::default();
        let index = id as i32;
        match id {
            0..=3 => p.add(index),
            4..=7 => p.fma(index - 4),
            8..=19 => {
                p.multiply(index & 3, A, B, (index - 8) / 4);
            }
            20..=23 => p.deferred(id & 1 != 0, id & 2 != 0, true),
            24 => p.deferred(false, true, false),
            25 => {
                p.zero_factor(A, B);
            }
            26 => {
                let zero = p.zero_factor(A, B);
                p.select(zero, D, C);
            }
            27 => {
                p.flush_signed(A);
            }
            28..=36 => p.minmax((index - 28) / 3, (index - 28) % 3),
            37 => {
                let abs = p.emit(ABS, &[A]);
                let sub = p.op(FP | LT, abs, MIN_NORMAL);
                p.select(sub, ZERO, A);
            }
            38..=39 => p.zn_flags(0, id == 39),
            40 => p.zn_flags(FP, false),
            41 => p.zn_flags(FP64, false),
            42..=44 => {
                p.op([AND, OR, XOR][id - 42], A, B);
            }
            _ => unreachable!(),
        }
        p.encode(&mut words);
    }
    words[PROGRAMS] = words.len() as i32;
    words
}

/// One load per translator. Return the required size without writing
/// partial plans when capacity is insufficient.
///
/// # Safety
/// For positive capacity the caller pins a writable array of that many
/// i32 words for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_alu_plans(output: *mut i32, capacity: i32) -> i32 {
    if capacity < 0 || (capacity != 0 && (output.is_null() || !output.is_aligned())) {
        return -1;
    }
    let words = build();
    if words.len() <= capacity as usize {
        // SAFETY: the checked capacity covers all words and the input
        // is a fresh private allocation disjoint from the caller's array.
        unsafe { ptr::copy_nonoverlapping(words.as_ptr(), output, words.len()) };
    }
    words.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_every_ieee_leaf_group() {
        for sign in [0, i32::MIN] {
            for exp in 0..256 {
                for fraction in [0, 1, 0x3f_ffff, 0x40_0000, 0x7f_ffff] {
                    let bits = sign | (exp << 23) | fraction;
                    let x = f32::from_bits(bits as u32);
                    let key = ((bits as u32 >> 22) & 1022) as i32 | i32::from(fraction != 0);
                    let flags = classify(key);
                    assert_eq!(flags & 1 != 0, !x.is_subnormal());
                    assert_eq!(flags & 2 != 0, x.is_sign_positive() && !x.is_nan());
                    assert_eq!(flags & 4 != 0, bits != i32::MIN);
                    assert_eq!(flags & NONZERO != 0, x != 0.0);
                    assert_eq!(flags & NON_NAN != 0, !x.is_nan());
                    assert_eq!(flags & NORMAL_OR_INF != 0, x.is_normal() || x.is_infinite());
                }
            }
        }
    }

    #[test]
    fn sign_composition_respects_outer_absolute_and_predicate_inversion() {
        for pattern in 0u32..1024 {
            let mut state = 0;
            let mut pred = 4;
            for shift in 0..10 {
                let negate = pattern & (1 << shift) != 0;
                let action = if negate { NEG } else { ABS };
                state = fold_row(state)[2 + wrapper(action) as usize];
                pred = fold_row(pred)[2 + wrapper(if negate { NOT } else { COPY }) as usize];
            }
            for bits in [0, i32::MIN, 1, -1, 0x7fc0_0001] {
                let mut expected = bits;
                for shift in (0..10).rev() {
                    if pattern & (1 << shift) != 0 {
                        expected ^= i32::MIN;
                    } else {
                        expected &= i32::MAX;
                    }
                }
                let [mask, xor, ..] = fold_row(state);
                assert_eq!((bits & mask) ^ xor, expected);
            }
            assert_eq!(fold_row(pred)[1], (pattern.count_ones() & 1) as i32);
        }
        assert_eq!(fold_row(0)[2 + wrapper(NOT) as usize], -1);
        assert_eq!(fold_row(4)[2 + wrapper(ABS) as usize], -1);
    }

    #[test]
    fn proofs_distinguish_square_and_clamp_properties() {
        assert_eq!(proof(NO_NEG_ZERO, MUL), SQUARE | 3 << 2 | NON_NEGATIVE);
        assert_eq!(proof(NON_NEGATIVE, SQRT), 1 << 2 | NO_NEG_ZERO);
        assert_eq!(proof(NON_SUBNORMAL, CLAMP), NORMAL_CLAMP | 7 << 2);
        assert_eq!(
            proof(NO_NEG_ZERO, CLAMP),
            POSITIVE_CLAMP | 7 << 2 | NO_NEG_ZERO
        );
        assert_eq!(
            proof(NO_NEG_ZERO, SELECT),
            FLUSHED | PROTECTED_MAX | 6 << 2 | NO_NEG_ZERO
        );
        assert_eq!(proof(NON_NEGATIVE, SELECT), 6 << 2 | NON_NEGATIVE);
        assert_eq!(proof(NON_SUBNORMAL, MUL), 0);
        assert_eq!(proof(NON_SUBNORMAL, FADD), NORMAL_SUM);
    }

    #[test]
    fn exported_table_is_atomic_and_references_live_slots() {
        let table = build();
        let mut out = [-1; 8192];
        let n = table.len() as i32;
        // SAFETY: out is writable for every tested capacity.
        unsafe {
            assert_eq!(feo_ryu_alu_plans(ptr::null_mut(), 1), -1);
            assert_eq!(feo_ryu_alu_plans(out.as_mut_ptr(), n - 1), n);
            assert!(out.iter().all(|&i| i == -1));
            assert_eq!(feo_ryu_alu_plans(out.as_mut_ptr(), 8192), n);
        }
        assert_eq!(&out[..table.len()], table);
        assert_eq!(table[PROGRAMS], n);
        for id in 0..PROGRAMS {
            let mut live = [false; 16];
            live[..4].fill(true);
            let mut pos = table[id] as usize;
            let end = table[id + 1] as usize;
            assert!(pos < end);
            while pos < end {
                let h = table[pos];
                let arity = (h >> 18) & 3;
                assert!(arity > 0);
                pos += 1;
                for j in 0..arity {
                    if h & (1 << (25 + j)) == 0 {
                        assert!(live[table[pos] as usize]);
                    }
                    pos += 1;
                }
                live[((h >> 20) & 31) as usize] = true;
            }
            assert_eq!(pos, end);
        }
    }

    // Evaluate the encoded IR, including temporary reuse, independently
    // of the construction helpers. Comparisons produce all-one masks.
    fn eval(table: &[i32], id: usize, inputs: [f32; 3]) -> i32 {
        let mut slots = [0; 16];
        slots[..3].copy_from_slice(&inputs.map(|f| f.to_bits() as i32));
        let mut pos = table[id] as usize;
        let mut dst = 0;
        while pos < table[id + 1] as usize {
            let h = table[pos];
            pos += 1;
            let mut args = [0; 3];
            for (i, arg) in args.iter_mut().take(((h >> 18) & 3) as usize).enumerate() {
                let word = table[pos];
                pos += 1;
                *arg = if h & (1 << (25 + i)) != 0 {
                    word
                } else {
                    slots[word as usize]
                };
            }
            let [a, b, c] = args;
            let [x, y, z] = args.map(|i| f32::from_bits(i as u32));
            dst = ((h >> 20) & 31) as usize;
            const F_EQ: i32 = FP | EQ;
            slots[dst] = match h & 0x3ffff {
                AND => a & b,
                OR => a | b,
                XOR => a ^ b,
                EQ => -i32::from(a == b),
                NE => -i32::from(a != b),
                LT => -i32::from(a < b),
                GE => -i32::from(a >= b),
                LT_U => -i32::from((a as u32) < b as u32),
                GE_U => -i32::from(a as u32 >= b as u32),
                SELECT => {
                    if a != 0 {
                        b
                    } else {
                        c
                    }
                }
                ADD => a.wrapping_add(b),
                SUB => a.wrapping_sub(b),
                MAX => a.max(b),
                SHL => a << b,
                SHR_U => ((a as u32) >> b) as i32,
                F_EQ => -i32::from(x == y),
                NEG => a ^ i32::MIN,
                FADD => (x + y).to_bits() as i32,
                FSUB => (x - y).to_bits() as i32,
                MUL => (x * y).to_bits() as i32,
                FMA => x.mul_add(y, z).to_bits() as i32,
                MIN => x.min(y).to_bits() as i32,
                FMAX => x.max(y).to_bits() as i32,
                op => panic!("unhandled IR instruction {op}"),
            };
        }
        slots[dst]
    }

    #[test]
    fn directed_rounding_matches_exact_binary64_references() {
        fn round(value: f64, mode: usize) -> i32 {
            let nearest = value as f32;
            let rounded = if (mode == 1 || (mode == 3 && value > 0.0)) && f64::from(nearest) > value
            {
                nearest.next_down()
            } else if (mode == 2 || (mode == 3 && value < 0.0)) && f64::from(nearest) < value {
                nearest.next_up()
            } else {
                nearest
            };
            rounded.to_bits() as i32
        }
        let table = build();
        // Magnitudes in [1,2) keep the exact product and sum within
        // 49 significant bits. Vary all fraction bits and signs.
        let mut seed = 0x90c3_9211u32;
        for _ in 0..1024 {
            let inputs = [(); 3].map(|()| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                f32::from_bits((seed & 0x807f_ffff) | 0x3f80_0000)
            });
            let [x, y, z] = inputs.map(f64::from);
            for mode in 0..4 {
                assert_eq!(eval(&table, mode, inputs), round(x + y, mode));
                assert_eq!(eval(&table, 4 + mode, inputs), round(x * y + z, mode));
                if mode == 0 {
                    continue;
                }
                for (base, scale) in [(8, 1.0), (12, 0.125), (16, 4.0)] {
                    let args = [inputs[0], inputs[1], scale];
                    assert_eq!(
                        eval(&table, base + mode, args),
                        round(x * y * f64::from(scale), mode)
                    );
                }
            }
        }
    }

    #[test]
    fn residual_steps_are_precise_and_flag_writes_are_ordered() {
        let t = build();
        let headers = |id: usize| {
            let mut pos = t[id] as usize;
            let mut result = Vec::new();
            while pos < t[id + 1] as usize {
                let h = t[pos];
                result.push(h);
                pos += 1 + ((h >> 18) & 3) as usize;
            }
            result
        };
        for id in 0..8 {
            let ops = headers(id);
            let precise = ops.iter().filter(|op| **op & PRECISE != 0).count();
            let expected = match id {
                0 | 4 => 0,
                1..=3 => 3,
                _ => 16,
            };
            assert_eq!(precise, expected);
        }
        for id in 38..=41 {
            let writes: Vec<_> = headers(id)
                .into_iter()
                .map(|op| op & (WRITE_ZF | WRITE_NF))
                .filter(|&op| op != 0)
                .collect();
            assert_eq!(writes, [WRITE_ZF, WRITE_NF]);
        }
    }

    #[test]
    fn signed_zero_ties_and_deferred_fmz() {
        let t = build();
        assert_eq!(eval(&t, 1, [1.0, -1.0, 0.0]), i32::MIN);
        assert_eq!(eval(&t, 5, [2.0, 1.0, -2.0]), i32::MIN);
        assert_eq!(eval(&t, 27, [-f32::from_bits(1), 0.0, 0.0]), i32::MIN);
        for (a, b) in [(0.0, -0.0), (-0.0, 0.0)] {
            assert_eq!(eval(&t, 35, [a, b, 0.0]), i32::MIN);
            assert_eq!(eval(&t, 36, [a, b, 0.0]), 0);
        }
        for id in [22, 23, 24] {
            assert_eq!(eval(&t, id, [-0.0, f32::INFINITY, 0.0]), 0);
            assert_eq!(eval(&t, id, [f32::NAN, 0.0, 0.0]), 0);
        }
    }
}
