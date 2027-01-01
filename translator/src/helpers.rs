// SPDX-License-Identifier: MIT
//! Emit complete shader helper bodies from Ryujinx.Graphics.Shader/
//! Translation/HelperFunctionManager.cs. Copyright (c) Ryujinx Team and
//! Contributors and Copyright (c) 2026 nxnative contributors.
//!
//! The managed caller caches each body. Keep instruction order, argument
//! identity, storage classes and the two HMMA rounding points intact.
use std::ptr;

const ABS: i32 = 1;
const ADD: i32 = 2;
const CAS: i32 = 5;
const INSERT: i32 = 18;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const IF_FALSE: i32 = 25;
const IF_TRUE: i32 = 26;
const EQ: i32 = 32;
const GE: i32 = 34;
const LT: i32 = 37;
const LE_U: i32 = 39;
const NE: i32 = 41;
const SELECT: i32 = 42;
const TO_S32: i32 = 45;
const TO_F32: i32 = 49;
const COPY: i32 = 53;
const DIV: i32 = 58;
const MSB: i32 = 66;
const FMA: i32 = 68;
const GROUP_FENCE: i32 = 74;
const LOAD: i32 = 79;
const MARK: i32 = 88;
const MAX: i32 = 89;
const MIN: i32 = 92;
const MOD: i32 = 94;
const MUL: i32 = 95;
const NEG: i32 = 98;
const PACK: i32 = 100;
const RETURN: i32 = 102;
const SHL: i32 = 104;
const SAR: i32 = 105;
const SHR: i32 = 106;
const SHUFFLE: i32 = 107;
const STORE: i32 = 113;
const SUB: i32 = 114;
const UNPACK: i32 = 121;
const SYNC: i32 = 127;

const INPUT: i32 = 1 << 8;
const CBUF: i32 = 5 << 8;
const SHARED: i32 = 8 << 8;
const FP32: i32 = 1 << 16;
const HIGH: i32 = 1 << 18;

const TO_FLOAT: i32 = 1;
const TO_DOUBLE: i32 = 2;
const HMMA: i32 = 3;
const FENCE: i32 = 4;
const ATOMIC_MAX: i32 = 5;
const ATOMIC_MIN: i32 = 6;
const STORE_8: i32 = 7;
const STORE_16: i32 = 8;
const INDEX: i32 = 9;
const DOWN: i32 = 10;
const UP: i32 = 11;
const BFLY: i32 = 12;
const SCALE: i32 = 13;
const UNSCALE: i32 = 14;

#[derive(Clone, Copy)]
enum Value {
    Literal(i32),
    Ref(i32),
}
use Value::{Literal as c, Ref};

const fn arg(i: i32) -> Value {
    Ref(i + 1)
}

struct Emitter {
    words: Vec<i32>,
    slots: i32,
}

impl Emitter {
    fn new(input: i32, output: i32, returns: bool) -> Self {
        let mut words = Vec::with_capacity(if input > 3 { 2048 } else { 160 });
        words.extend([input, output, i32::from(returns), input + output, 0]);
        Self {
            words,
            slots: input + output,
        }
    }
    fn slot(&mut self) -> i32 {
        self.slots += 1;
        self.slots
    }
    // Header words hold arity, return status, slot count and operation count.
    // Each operation stores a packed instruction, a destination and source
    // references. Destination zero is void and negative destinations are labels.
    // A zero source introduces a literal. Negative sources create fresh arguments.
    fn emit(&mut self, op: i32, dest: i32, sources: &[Value]) {
        self.words[4] += 1;
        self.words
            .extend([op | ((sources.len() as i32) << 20), dest]);
        for &v in sources {
            match v {
                c(n) => self.words.extend([0, n]),
                Ref(id) => self.words.push(id),
            }
        }
    }
    fn value(&mut self, op: i32, sources: &[Value]) -> Value {
        let dst = self.slot();
        self.emit(op, dst, sources);
        Ref(dst)
    }
    fn one(&mut self, op: i32, x: Value) -> Value {
        self.value(op, &[x])
    }
    fn two(&mut self, op: i32, x: Value, y: Value) -> Value {
        self.value(op, &[x, y])
    }
    fn select(&mut self, cond: Value, yes: Value, no: Value) -> Value {
        self.value(SELECT, &[cond, yes, no])
    }
    fn ret(&mut self, v: Value) {
        self.emit(RETURN, 0, &[v]);
    }
    fn finish(mut self) -> Vec<i32> {
        self.words[3] = self.slots;
        self.words
    }
}

fn to_float() -> Emitter {
    let mut e = Emitter::new(2, 0, true);
    let low = e.two(AND, arg(0), c((1 << 22) - 1));
    let mant = e.two(SHR, arg(0), c(22));
    let high = e.two(AND, arg(1), c(0xfffff));
    let high = e.two(SHL, high, c(10));
    let mant = e.two(OR, mant, high);
    let sticky = e.select(low, c(1), c(0));
    let mant = e.two(OR, mant, sticky);
    let exp = e.two(SHR, arg(1), c(20));
    let exp = e.two(AND, exp, c(0x7ff));
    let sign = e.two(SAR, arg(1), c(31));
    let sign = e.two(SHL, sign, c(31));
    let nonzero = e.two(OR, mant, exp);
    let label = -e.slot();
    e.emit(IF_TRUE, label, &[nonzero]);
    e.ret(sign);
    e.emit(MARK, label, &[]);
    let finite = e.two(NE, exp, c(0x7ff));
    let mant = e.two(OR, mant, c(0x40000000));
    let exp = e.two(SUB, exp, c(0x381));
    let round = e.two(AND, mant, c(0x7f));
    let round = e.two(XOR, round, c(0x40));
    let mant = e.two(ADD, mant, c(0x40));
    let mant = e.two(SHR, mant, c(7));
    let mask = e.select(round, c(!0), c(!1));
    let mant = e.two(AND, mant, mask);
    let exp = e.select(mant, exp, c(0));
    let exp = e.select(finite, exp, c(0xff));
    let exp = e.two(SHL, exp, c(23));
    let bits = e.two(ADD, mant, exp);
    let result = e.two(ADD, bits, sign);
    e.ret(result);
    e
}

fn to_double() -> Emitter {
    let mut e = Emitter::new(1, 2, false);
    let mant = e.two(AND, arg(0), c(0x7fffff));
    let exp = e.two(SHR, arg(0), c(23));
    let exp = e.two(AND, exp, c(0xff));
    let sign = e.two(SAR, arg(0), c(31));
    let finite = e.two(NE, exp, c(0xff));
    let normalized = e.two(NE, exp, c(0));
    let zero = e.two(EQ, mant, c(0));
    let ordinary = e.two(OR, normalized, zero);
    let exp = e.two(ADD, exp, c(0x380));
    let msb = e.one(MSB, mant);
    let distance = e.two(SUB, c(32), msb);
    let adj = e.two(SUB, c(1), distance);
    let adj = e.two(SUB, adj, c(1));
    let shifted = e.two(SHL, mant, distance);
    let exp = e.select(finite, exp, c(0x7ff));
    let exp = e.select(ordinary, exp, adj);
    let mant = e.select(normalized, mant, shifted);
    let low = e.two(SHL, mant, c(29));
    let high = e.two(SHR, mant, c(3));
    let exp = e.two(SHL, exp, c(20));
    let high = e.two(ADD, high, exp);
    let sign = e.two(SHL, sign, c(31));
    let high = e.two(ADD, high, sign);
    e.emit(COPY, 2, &[low]);
    e.emit(COPY, 3, &[high]);
    e.emit(RETURN, 0, &[]);
    e
}

fn shared(kind: i32, id: i32) -> Emitter {
    let atomic = matches!(kind, ATOMIC_MIN | ATOMIC_MAX);
    let mut e = Emitter::new(2, 0, atomic);
    let (word, bit) = if atomic {
        (arg(0), c(0))
    } else {
        let word = e.two(SHR, arg(0), c(2));
        let byte = e.two(AND, arg(0), c(3));
        (word, e.two(SHL, byte, c(3)))
    };
    let head = -e.slot();
    let old = e.slot();
    let initial = e.two(LOAD | SHARED, c(id), word);
    e.emit(COPY, old, &[initial]);
    e.emit(MARK, head, &[]);
    let new = if atomic {
        e.two(if kind == ATOMIC_MIN { MIN } else { MAX }, Ref(old), arg(1))
    } else {
        e.value(
            INSERT,
            &[
                Ref(old),
                arg(1),
                bit,
                c(if kind == STORE_8 { 8 } else { 16 }),
            ],
        )
    };
    let result = e.value(CAS | SHARED, &[c(id), word, Ref(old), new]);
    let failed = e.two(NE, result, Ref(old));
    // Retry from the value returned by the exchange. A second plain load
    // may still observe the stale word on Metal.
    e.emit(COPY, old, &[result]);
    e.emit(IF_TRUE, head, &[failed]);
    if atomic {
        e.ret(Ref(old));
    } else {
        e.emit(RETURN, 0, &[]);
    }
    e
}

fn shuffle(kind: i32, subgroup: i32) -> Emitter {
    let mut e = Emitter::new(3, 1, true);
    let index = e.two(AND, arg(1), c(31));
    let clamp = if kind == UP {
        c(0)
    } else {
        e.two(AND, arg(2), c(31))
    };
    let mask = e.two(SHR, arg(2), c(8));
    let mask = e.two(AND, mask, c(31));
    let lane = e.one(LOAD | INPUT, c(29));
    let lane = if subgroup > 32 {
        e.two(AND, lane, c(31))
    } else {
        lane
    };
    let base = e.two(AND, lane, mask);
    let (source, valid) = if kind == UP {
        let src = e.two(SUB, lane, index);
        (src, e.two(GE, src, base))
    } else {
        let inv = e.one(NOT, mask);
        let clamp = e.two(AND, clamp, inv);
        let limit = e.two(OR, clamp, base);
        let src = match kind {
            INDEX => {
                let inv = e.one(NOT, mask);
                let low = e.two(AND, index, inv);
                e.two(OR, low, base)
            }
            DOWN => e.two(ADD, lane, index),
            _ => e.two(XOR, lane, index),
        };
        (src, e.two(LE_U, src, limit))
    };
    e.emit(COPY, 4, &[valid]);
    let source = if subgroup > 32 {
        let lane = e.one(LOAD | INPUT, c(29));
        let upper = e.two(AND, lane, c(0x60));
        e.two(OR, upper, source)
    } else {
        source
    };
    let shuffled = e.two(SHUFFLE, arg(0), source);
    let result = e.select(valid, shuffled, arg(0));
    e.ret(result);
    e
}

fn scale(kind: i32, stage: i32) -> Emitter {
    let bias = stage == 5 && kind == SCALE;
    let mut e = Emitter::new(if bias { 3 } else { 2 }, 0, true);
    let index = if stage == 1 {
        let count = e.two(LOAD | CBUF, c(0), c(4));
        e.two(ADD, arg(1), count)
    } else {
        arg(1)
    };
    let index = e.two(ADD, c(1), index);
    let factor = e.value(LOAD | CBUF, &[c(0), c(5), index]);
    let factor = if kind == UNSCALE {
        e.one(FP32 | ABS, factor)
    } else {
        factor
    };
    let unity = e.two(FP32 | EQ, factor, c(1.0f32.to_bits() as i32));
    let scaled = -e.slot();
    e.emit(IF_FALSE, scaled, &[unity]);
    e.ret(arg(0));
    e.emit(MARK, scaled, &[]);
    if bias {
        let negative = e.two(FP32 | LT, factor, c(0));
        let positive = -e.slot();
        e.emit(IF_FALSE, positive, &[negative]);
        let magnitude = e.one(FP32 | NEG, factor);
        let input = e.one(TO_F32, arg(0));
        let scaled = e.two(FP32 | MUL, input, magnitude);
        let x = e.two(LOAD | INPUT, c(9), c(0));
        let y = e.two(LOAD | INPUT, c(9), c(1));
        let coord = e.select(arg(2), y, x);
        let offset = e.two(FP32 | MOD, coord, magnitude);
        let biased = e.two(FP32 | ADD, scaled, offset);
        let result = e.one(TO_S32, biased);
        e.ret(result);
        e.emit(MARK, positive, &[]);
    }
    let input = e.one(TO_F32, arg(0));
    let scaled = e.two(FP32 | if kind == SCALE { MUL } else { DIV }, input, factor);
    let result = e.one(TO_S32, scaled);
    e.ret(result);
    e
}

// The Metal SIMD-group rewrite consumes this exact scratch layout. Store
// A in words 0..128, transposed B in 128..192 and the accumulators in 192..256.
fn hmma(id: i32) -> Emitter {
    let mut e = Emitter::new(19, 1, true);
    let group = e.two(SHR, arg(0), c(2));
    let thread = e.two(AND, arg(0), c(3));
    let upper = e.two(ADD, group, c(8));
    for (i, (row, k)) in [
        (group, 0),
        (upper, 0),
        (group, 4),
        (upper, 4),
        (group, 0),
        (group, 4),
    ]
    .into_iter()
    .enumerate()
    {
        let start = e.two(SHL, row, c(3));
        let k = e.two(ADD, thread, c(k));
        let offset = e.two(ADD, start, k);
        let offset = e.two(ADD, arg(1), offset);
        let offset = if i >= 4 {
            e.two(ADD, c(128), offset)
        } else {
            offset
        };
        e.emit(STORE | SHARED, 0, &[c(id), offset, arg(i as i32 + 2)]);
    }
    for (i, row) in [group, upper].into_iter().enumerate() {
        let start = e.two(SHL, row, c(2));
        let offset = e.two(ADD, start, thread);
        let offset = e.two(ADD, c(192), offset);
        let offset = e.two(ADD, arg(1), offset);
        e.emit(STORE | SHARED, 0, &[c(id), offset, Ref(-(i as i32 + 9))]);
    }
    e.emit(SYNC, 0, &[]);
    let mut out = [c(0); 2];
    for (q, row) in [group, upper].into_iter().enumerate() {
        let cw = arg(q as i32 + 8);
        let mut acc = [e.one(UNPACK, cw), e.one(UNPACK | HIGH, cw)];
        let r = e.two(SHL, row, c(3));
        let r = e.two(ADD, arg(1), r);
        for (j, sum) in acc.iter_mut().enumerate() {
            let col = e.two(SHL, thread, c(1));
            let col = e.two(ADD, col, c(j as i32));
            let base = e.two(SHL, col, c(3));
            let base = e.two(ADD, c(128), base);
            let base = e.two(ADD, arg(1), base);
            for k in 0..8 {
                let a = e.two(ADD, r, c(k));
                let a = e.two(LOAD | SHARED, c(id), a);
                let b = e.two(ADD, base, c(k));
                let b = e.two(LOAD | SHARED, c(id), b);
                for half in [0, HIGH] {
                    let x = e.one(UNPACK | half, a);
                    let y = e.one(UNPACK | half, b);
                    *sum = e.value(FP32 | FMA, &[x, y, *sum]);
                }
                // Round through a packed half after the first eight products.
                if k == 3 {
                    let half = e.two(PACK, *sum, c(0));
                    let half = e.two(AND, half, c(0xffff));
                    *sum = e.one(UNPACK, half);
                }
            }
        }
        out[q] = e.two(PACK, acc[0], acc[1]);
    }
    e.emit(SYNC, 0, &[]);
    e.emit(COPY, 20, &[out[1]]);
    e.ret(out[0]);
    e
}

pub(crate) fn build(mode: i32, kind: i32, stage: i32, id: i32) -> Option<Vec<i32>> {
    let e = match (mode, kind) {
        (0, TO_FLOAT) => to_float(),
        (0, TO_DOUBLE) => to_double(),
        (0, FENCE) => {
            let mut e = Emitter::new(0, 0, false);
            e.emit(GROUP_FENCE, 0, &[]);
            e.emit(RETURN, 0, &[]);
            e
        }
        (0, SCALE | UNSCALE) => scale(kind, stage),
        (1, HMMA) => hmma(id),
        (1, ATOMIC_MAX..=STORE_16) => shared(kind, id),
        (2, INDEX..=BFLY) => shuffle(kind, id),
        _ => return None,
    };
    Some(e.finish())
}

/// Produce a complete helper. Returns -1 for unknown forms or -2 for an
/// invalid output buffer, leaving the destination untouched in either case.
///
/// # Safety
/// The caller pins a separate writable array of `capacity` i32s for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_helper(
    mode: i32,
    kind: i32,
    stage: i32,
    id: i32,
    words: *mut i32,
    capacity: i32,
) -> i32 {
    let Some(plan) = build(mode, kind, stage, id) else {
        return -1;
    };
    if words.is_null() || !words.is_aligned() || capacity < 0 || plan.len() > capacity as usize {
        return -2;
    }
    // SAFETY: the freshly allocated plan cannot alias the pinned caller buffer.
    unsafe { ptr::copy_nonoverlapping(plan.as_ptr(), words, plan.len()) };
    plan.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(mode: i32, kind: i32, stage: i32, id: i32) -> Vec<i32> {
        let capacity = if kind == HMMA { 2048 } else { 192 };
        let mut out = vec![0; capacity];
        // SAFETY: out has the same writable capacity as the managed bridge.
        let n = unsafe { feo_ryu_helper(mode, kind, stage, id, out.as_mut_ptr(), capacity as i32) };
        assert!(n >= 5 && n as usize <= capacity);
        out.truncate(n as usize);
        out
    }

    // Read the same record boundaries as the managed bridge. Check that every
    // operand reference is bound when replayed, including the CAS back edge.
    fn operations(words: &[i32]) -> Vec<(i32, i32, &[i32])> {
        let mut defined = vec![false; words[3] as usize + 1];
        defined[1..1 + (words[0] + words[1]) as usize].fill(true);
        let mut pos = 5;
        let mut ops = vec![];
        for _ in 0..words[4] {
            let code = words[pos];
            let dest = words[pos + 1];
            pos += 2;
            let start = pos;
            for _ in 0..code >> 20 {
                let source = words[pos];
                pos += 1;
                match source {
                    0 => pos += 1,
                    s if s < 0 => assert!(-s <= words[0]),
                    s => assert!(defined[s as usize]),
                }
            }
            defined[dest.unsigned_abs() as usize] = true;
            ops.push((code & 0xfffff, dest, &words[start..pos]));
        }
        assert_eq!(pos, words.len());
        ops
    }

    #[test]
    fn helper_signatures_and_body_sizes() {
        // Input/output counts, value-return flag and IR operation counts
        // measured against the pinned HelperFunctionManager.cs.
        for seed in 0_i32..256 {
            let stage = seed % 6;
            let id = seed.wrapping_mul(0x45d9f3b);
            let wide = i32::from(id > 32) * 4;
            let vertex = i32::from(stage == 1) * 2;
            let pixel = i32::from(stage == 5);
            for (mode, kind, signature, count) in [
                (0, TO_FLOAT, [2, 0, 1], 30),
                (0, TO_DOUBLE, [1, 2, 0], 26),
                (1, HMMA, [19, 1, 1], 411),
                (0, FENCE, [0, 0, 0], 2),
                (1, ATOMIC_MAX, [2, 0, 1], 9),
                (1, ATOMIC_MIN, [2, 0, 1], 9),
                (1, STORE_8, [2, 0, 0], 12),
                (1, STORE_16, [2, 0, 0], 12),
                (2, INDEX, [3, 1, 1], 17 + wide),
                (2, DOWN, [3, 1, 1], 15 + wide),
                (2, UP, [3, 1, 1], 11 + wide),
                (2, BFLY, [3, 1, 1], 15 + wide),
                (0, SCALE, [2 + pixel, 0, 1], 10 + vertex + 13 * pixel),
                (0, UNSCALE, [2, 0, 1], 11 + vertex),
            ] {
                let body = plan(mode, kind, stage, id);
                assert_eq!(&body[..3], &signature);
                let ops = operations(&body);
                assert_eq!(ops.len(), count as usize);
                assert_eq!(ops.last().unwrap().0, RETURN);
                for (code, _, sources) in ops {
                    if code & 0xff00 == SHARED {
                        assert_eq!(&sources[..2], &[0, id]);
                    }
                }
            }
        }
    }

    #[test]
    fn cas_retries_use_exchange_result_and_do_not_reload() {
        for kind in ATOMIC_MAX..=STORE_16 {
            let body = plan(1, kind, 0, 27);
            let ops = operations(&body);
            let mark = ops.iter().position(|x| x.0 == MARK).unwrap();
            let retry = &ops[mark..];
            let old = ops[mark - 1].1;
            assert_eq!(ops[mark - 2].0, LOAD | SHARED);
            assert_eq!(retry[2].0, CAS | SHARED);
            let exchanged = retry[2].1;
            assert_eq!(retry[3].2, &[exchanged, old]);
            assert_eq!(retry[4], (COPY, old, &[exchanged][..]));
            assert_eq!(retry[5], (IF_TRUE, retry[0].1, &[retry[3].1][..]));
        }
    }

    #[test]
    fn hmma_rounds_after_eight_products_per_accumulator() {
        let body = plan(1, HMMA, 0, 1);
        let ops = operations(&body);
        let mut products = 0;
        let mut boundaries = vec![];
        for (code, _, _) in ops {
            if code == FP32 | FMA {
                products += 1;
            } else if code == PACK || code == SYNC {
                boundaries.push((code, products));
            }
        }
        assert_eq!(
            boundaries,
            [
                (SYNC, 0),
                (PACK, 8),
                (PACK, 24),
                (PACK, 32),
                (PACK, 40),
                (PACK, 56),
                (PACK, 64),
                (SYNC, 64)
            ]
        );
    }

    #[test]
    fn rejected_calls_never_write_partial_bodies() {
        let mut buffer = [0x12345678; 192];
        let p = buffer.as_mut_ptr();
        // SAFETY: the buffer is valid and the null pointer has zero capacity.
        unsafe {
            assert_eq!(feo_ryu_helper(2, TO_FLOAT, 0, 0, p, 192), -1);
            assert_eq!(feo_ryu_helper(1, HMMA, 0, 0, p, 192), -2);
            assert_eq!(feo_ryu_helper(0, FENCE, 0, 0, ptr::null_mut(), 0), -2);
        }
        assert_eq!(buffer, [0x12345678; 192]);
    }
}
