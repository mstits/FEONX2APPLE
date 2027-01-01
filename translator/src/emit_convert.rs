// SPDX-License-Identifier: MIT
//! Maxwell conversion, predicate and video IR. Adapted from
//! Ryujinx.Graphics.Shader/Instructions/InstEmit{Conversion,Predicate,
//! VideoArithmetic,VideoMinMax,AluHelper,Helper}.cs.
//! Copyright (c) Ryujinx Team and Contributors.

// Opcode numbers from the pinned IntermediateRepresentation/Instruction.cs.
const ABS: i32 = 1;
const ADD: i32 = 2;
const EXTRACT: i32 = 16;
const EXTRACT_U: i32 = 17;
const INSERT: i32 = 18;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const CEIL: i32 = 28;
const CLAMP: i32 = 29;
const CLAMP_U: i32 = 30;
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
const F32_F64: i32 = 43;
const F64_F32: i32 = 44;
const F32_S32: i32 = 45;
const F32_U32: i32 = 46;
const F64_S32: i32 = 47;
const F64_U32: i32 = 48;
const S32_F32: i32 = 49;
const S32_F64: i32 = 50;
const U32_F32: i32 = 51;
const U32_F64: i32 = 52;
const FLOOR: i32 = 67;
const MAX: i32 = 89;
const MAX_U: i32 = 90;
const MIN: i32 = 92;
const MIN_U: i32 = 93;
const MUL: i32 = 95;
const MUL_HI: i32 = 96;
const MUL_HI_U: i32 = 97;
const NEG: i32 = 98;
const PACK_DOUBLE: i32 = 99;
const PACK_HALF: i32 = 100;
const ROUND: i32 = 103;
const SHL: i32 = 104;
const SHR: i32 = 105;
const SHR_U: i32 = 106;
const TRUNC: i32 = 119;
const UNPACK_DOUBLE: i32 = 120;
const UNPACK_HALF: i32 = 121;
const FP32: i32 = 1 << 16;
const FP64: i32 = 1 << 17;
const HIGH: i32 = 1 << 20;

// Each two-word record defines at most one operand. A reference is the
// record index relative to this instruction, preserving shared operands.
// Negative tags denote leaves, register writes and deferred diagnostics.
const LITERAL: i32 = -1;
const REGISTER: i32 = -2;
const CBUF: i32 = -3;
const WRITE: i32 = -4;
const INVALID_FLOAT: i32 = -5;
const INVALID_I2I: i32 = -6;
const UNSUPPORTED_F2I: i32 = -7;
const FLAG: i32 = 0;
const GPR: i32 = 1 << 8;
const PRED: i32 = 2 << 8;

type Value = i32;
struct Ir<'a> {
    raw: u64,
    base: usize,
    words: &'a mut Vec<i32>,
}

pub(crate) fn plan(row: u32, lo: u64, _hi: u64, words: &mut Vec<i32>) {
    let mut ir = Ir {
        raw: lo,
        base: words.len(),
        words,
    };
    match row {
        51..=56 | 111..=116 => ir.convert(row),
        192..=194 => ir.p2r(row),
        208 | 209 => ir.pset(row == 209),
        283 | 284 | 288 => ir.video(row),
        _ => {}
    }
}

impl Ir<'_> {
    fn field(&self, offset: u32, mask: i32) -> i32 {
        (self.raw >> offset) as i32 & mask
    }

    fn bit(&self, offset: u32) -> bool {
        self.field(offset, 1) != 0
    }

    fn push(&mut self, tag: i32, payload: i32) -> Value {
        let id = (self.words.len() - self.base) / 2;
        self.words.extend([tag, payload]);
        id as Value
    }

    // The arity lives above the opcode and unpack lane. Each source
    // occupies one byte, including the four operands of bitfield insert.
    fn op<const N: usize>(&mut self, inst: i32, args: [Value; N]) -> Value {
        const { assert!(N >= 1 && N <= 4) };
        let mut ids = [0; 4];
        for (id, arg) in ids.iter_mut().zip(args) {
            *id = arg as u8;
        }
        self.push(inst | (N as i32) << 24, i32::from_le_bytes(ids))
    }

    fn lit(&mut self, value: i32) -> Value {
        self.push(LITERAL, value)
    }

    fn binary_imm(&mut self, opcode: i32, a: Value, literal: i32) -> Value {
        let b = self.lit(literal);
        self.op(opcode, [a, b])
    }

    fn two_immediates(&mut self, opcode: i32, a: Value, lo: i32, hi: i32) -> Value {
        let b = self.lit(lo);
        let c = self.lit(hi);
        self.op(opcode, [a, b, c])
    }

    fn gpr(&mut self, offset: u32) -> Value {
        self.push(REGISTER, GPR | self.field(offset, 255))
    }

    fn write(&mut self, dest: i32, value: Value) {
        self.push(WRITE, dest | value << 16);
    }

    fn result(&mut self, value: Value) {
        self.write(GPR | self.field(0, 255), value);
    }

    // Source B in register / split immediate / constant bank forms.
    fn source(&mut self, row: u32, double: bool) -> Value {
        let pair = match row {
            51 | 54 | 111 | 114 | 192 => {
                let reg = GPR | self.field(20, 255);
                let low = self.push(REGISTER, reg);
                if !double {
                    return low;
                }
                [low, self.push(REGISTER, reg | 1)]
            }
            52 | 55 | 112 | 115 | 193 => {
                let value = self.field(20, 0x7ffff) | self.field(37, 0x80000);
                let imm = match row {
                    52 | 55 => value << 12,
                    193 => value,
                    _ => (value << 12) >> 12,
                };
                if !double {
                    return self.lit(imm);
                }
                [self.lit(0), self.lit(imm)]
            }
            _ => {
                let bank = self.field(34, 31) << 16;
                let index = self.field(20, 0x3fff);
                let low = self.push(CBUF, bank | index);
                if !double {
                    return low;
                }
                [low, self.push(CBUF, bank | (index + 1))]
            }
        };
        self.op(PACK_DOUBLE, pair)
    }

    fn fp_const(&mut self, double: bool, value: f32) -> Value {
        if double {
            let bits = f64::from(value).to_bits();
            let low = self.lit(bits as i32);
            self.binary_imm(PACK_DOUBLE, low, (bits >> 32) as i32)
        } else {
            self.lit(value.to_bits() as i32)
        }
    }

    fn modify(&mut self, mut v: Value, ty: i32) -> Value {
        if self.bit(49) {
            v = self.op(ty | ABS, [v]);
        }
        if self.bit(45) {
            v = self.op(ty | NEG, [v]);
        }
        v
    }

    fn convert(&mut self, row: u32) {
        let float_in = row < 111;
        let float_out = matches!(row, 51..=53 | 111..=113);
        let src = self.field(10, 3);
        let dst = self.field(8, 3);
        if float_in && src == 0 {
            self.push(INVALID_FLOAT, 0);
            return;
        }
        if !float_in && !float_out && (src == 3 || dst == 3) {
            self.push(INVALID_I2I, 0);
            return;
        }
        let input = self.source(row, float_in && src == 3);
        let mut v = if float_in {
            self.convert_float(input, src, dst, float_out)
        } else {
            self.convert_integer(input, src, dst, float_out)
        };

        if float_out {
            match dst {
                1 => {
                    let half = self.binary_imm(PACK_HALF, v, 0);
                    self.result(half);
                }
                2 => self.result(v),
                _ => {
                    let low = self.op(UNPACK_DOUBLE, [v]);
                    self.result(low);
                    let high = self.op(UNPACK_DOUBLE | HIGH, [v]);
                    self.write(GPR | self.field(0, 255) | 1, high);
                }
            }
        } else {
            let saturate = if float_in { dst == 1 } else { self.bit(50) };
            if saturate {
                let bits = 8 << dst;
                v = if self.bit(12) {
                    self.two_immediates(CLAMP, v, i32::MIN >> (32 - bits), i32::MAX >> (32 - bits))
                } else {
                    self.two_immediates(CLAMP_U, v, 0, (u32::MAX >> (32 - bits)) as i32)
                };
            }
            self.result(v);
            if !float_in && self.bit(47) {
                let zero = self.binary_imm(EQ, v, 0);
                self.write(FLAG, zero);
                let negative = self.binary_imm(LT, v, 0);
                self.write(FLAG | 1, negative);
            }
        }
    }

    fn convert_float(&mut self, mut v: Value, src: i32, dst: i32, float_out: bool) -> Value {
        // IDstFmt has signed 16/32/64-bit encodings only.
        let signed_out = self.bit(12) && dst != 0;
        let fp = if src == 3 { FP64 } else { FP32 };
        if src == 1 {
            // The pinned IR unpacks both halves in order.
            let low = self.op(UNPACK_HALF, [v]);
            let high = self.op(UNPACK_HALF | HIGH, [v]);
            v = if self.bit(41) { high } else { low };
        }
        if !float_out && dst == 3 && !signed_out {
            self.push(UNSUPPORTED_F2I, 0);
        }
        v = self.modify(v, fp);
        if !float_out || (src == dst && self.bit(42)) {
            let rounding = [ROUND, FLOOR, CEIL, TRUNC][self.field(39, 3) as usize];
            v = self.op(fp | rounding, [v]);
        }
        if float_out {
            // Half arithmetic is represented by single precision.
            v = match (src, dst) {
                (2, 3) => self.op(F32_F64, [v]),
                (3, 2) => self.op(F64_F32, [v]),
                _ => v,
            };
            if self.bit(50) {
                let zero = self.fp_const(dst == 3, 0.0);
                let one = self.fp_const(dst == 3, 1.0);
                let ty = if dst == 3 { FP64 } else { FP32 };
                v = self.op(ty | CLAMP, [v, zero, one]);
            }
        } else {
            // Negative floats must be clamped before unsigned conversion.
            if !signed_out {
                let zero = self.fp_const(src == 3, 0.0);
                v = self.op(fp | MAX, [v, zero]);
            }
            let cast = match (src == 3, signed_out) {
                (false, false) => F32_U32,
                (false, true) => F32_S32,
                (true, false) => F64_U32,
                (true, true) => F64_S32,
            };
            v = self.op(cast, [v]);
        }
        v
    }

    fn convert_integer(&mut self, mut v: Value, src: i32, dst: i32, float_out: bool) -> Value {
        let signed_in = self.bit(13);
        // I2F negates before extraction, I2I afterwards.
        if float_out {
            v = self.modify(v, 0);
        }
        if src < 2 {
            let extract = if signed_in { EXTRACT } else { EXTRACT_U };
            v = self.two_immediates(extract, v, self.field(41, 3) * 8, 8 << src);
        }
        if float_out {
            let cast = match (signed_in, dst == 3) {
                (false, false) => U32_F32,
                (false, true) => U32_F64,
                (true, false) => S32_F32,
                (true, true) => S32_F64,
            };
            v = self.op(cast, [v]);
        } else {
            v = self.modify(v, 0);
        }
        v
    }

    fn predicate(&mut self, start: u32) -> Value {
        let p = self.push(REGISTER, PRED | self.field(start, 7));
        if self.bit(start + 3) {
            self.op(NOT, [p])
        } else {
            p
        }
    }

    fn logic(&mut self, offset: u32, a: Value, b: Value) -> Value {
        match self.field(offset, 3) {
            0 => self.op(AND, [a, b]),
            1 => self.op(OR, [a, b]),
            2 => self.op(XOR, [a, b]),
            _ => a,
        }
    }

    fn pred_pair(&mut self, v: Value) {
        let inverted = self.op(NOT, [v]);
        let p = self.predicate(39);
        let a = self.logic(45, v, p);
        let b = self.logic(45, inverted, p);
        self.write(PRED | self.field(3, 7), a);
        self.write(PRED | self.field(0, 7), b);
    }

    fn pset(&mut self, pair: bool) {
        let a = self.predicate(12);
        let b = self.predicate(29);
        if pair {
            let v = self.logic(24, a, b);
            self.pred_pair(v);
        } else {
            let c = self.predicate(39);
            let ab = self.logic(24, a, b);
            let mut v = self.logic(45, ab, c);
            if self.bit(44) {
                v = self.two_immediates(SELECT, v, 1_f32.to_bits() as i32, 0);
            }
            self.result(v);
        }
    }

    fn p2r(&mut self, row: u32) {
        let a = self.gpr(8);
        let mask = self.source(row, false);
        let mask = self.binary_imm(AND, mask, 255);
        let (kind, count) = if self.bit(40) { (FLAG, 4) } else { (PRED, 7) };
        let shift = self.field(41, 3) * 8;
        let mut insert = self.lit(0);
        for i in 0..count {
            let p = self.push(REGISTER, kind | i);
            let bit = self.two_immediates(SELECT, p, 1 << (i + shift), 0);
            insert = self.op(OR, [insert, bit]);
        }
        let shifted = self.binary_imm(SHL, mask, shift);
        let keep = self.op(NOT, [shifted]);
        let masked = self.op(AND, [a, keep]);
        let insert = self.op(AND, [insert, shifted]);
        let result = self.op(OR, [masked, insert]);
        self.result(result);
    }

    fn video_source(&mut self, offset: u32, lane: i32, signed: bool) -> Value {
        let reg = self.gpr(offset);
        let (shift, width) = match lane {
            0..=3 => (8 * lane, 8),
            4..=5 => (16 * (lane - 4), 16),
            _ => return reg,
        };
        let shifted = self.binary_imm(SHR_U, reg, shift);
        if signed {
            self.two_immediates(EXTRACT, shifted, 0, width)
        } else {
            self.binary_imm(AND, shifted, (1 << width) - 1)
        }
    }

    fn video(&mut self, row: u32) {
        let a_signed = self.bit(48);
        let b_signed = self.bit(49);
        let a = self.video_source(8, self.field(36, 7), a_signed);
        let mut c = if row == 288 { 0 } else { self.gpr(39) };
        if row == 283 && self.field(53, 3) == 1 {
            c = self.op(NEG, [c]);
        }
        let b = if self.bit(50) {
            self.video_source(20, self.field(28, 7), b_signed)
        } else {
            let imm = self.field(20, 0xffff);
            self.lit(if b_signed { imm as i16 as i32 } else { imm })
        };
        match row {
            283 => self.vmad(a, b, c),
            284 => self.vmnmx(a, b, c),
            _ => self.vsetp(a, b),
        }
    }

    fn add_long(&mut self, low: Value, high: Value, rhs: Value) -> (Value, Value) {
        let sum = self.op(ADD, [low, rhs]);
        let wrapped = self.op(LT_U, [sum, low]);
        let carry = self.op(NEG, [wrapped]);
        (sum, self.op(ADD, [high, carry]))
    }

    fn vmad(&mut self, a: Value, b: Value, c: Value) {
        let mode = self.field(53, 3);
        let mut low = self.op(MUL, [a, b]);
        let mut high = match (self.bit(48), self.bit(49)) {
            (true, true) => self.op(MUL_HI, [a, b]),
            (false, false) => self.op(MUL_HI_U, [a, b]),
            (a_signed, _) => {
                let (s, u) = if a_signed { (a, b) } else { (b, a) };
                let sign = self.binary_imm(SHR, s, 31);
                let fixup = self.op(MUL, [u, sign]);
                let high = self.op(MUL_HI_U, [a, b]);
                self.op(ADD, [fixup, high])
            }
        };
        if mode == 2 {
            low = self.op(NOT, [low]);
            high = self.op(NOT, [high]);
            let one = self.lit(1);
            (low, high) = self.add_long(low, high, one);
        }
        (low, high) = self.add_long(low, high, c);
        if mode == 3 {
            let one = self.lit(1);
            (low, high) = self.add_long(low, high, one);
        }
        let signed = (self.bit(48) && self.field(36, 7) == 6)
            || (self.bit(49) && self.field(28, 7) == 6)
            || matches!(mode, 1 | 2);
        let shift = match self.field(51, 3) {
            1 => 7,
            2 => 15,
            _ => 0,
        };
        if shift != 0 {
            low = self.binary_imm(SHR_U, low, shift);
            let carry = self.binary_imm(SHL, high, 32 - shift);
            low = self.op(OR, [low, carry]);
            high = self.binary_imm(if signed { SHR } else { SHR_U }, high, shift);
        }
        if self.bit(55) {
            let sign = self.binary_imm(SHR, high, 31);
            let (overflow, limit) = if signed {
                let low_sign = self.binary_imm(SHR, low, 31);
                let overflow = self.op(NE, [high, low_sign]);
                (
                    overflow,
                    self.two_immediates(SELECT, sign, i32::MIN, i32::MAX),
                )
            } else {
                (self.binary_imm(NE, high, 0), self.op(NOT, [sign]))
            };
            low = self.op(SELECT, [overflow, limit, low]);
        }
        self.result(low);
    }

    fn vmnmx(&mut self, a: Value, b: Value, c: Value) {
        let mixed = self.bit(48) != self.bit(49);
        let maximum = self.bit(56);
        let signed = if mixed { !maximum } else { self.bit(48) };
        let dest_signed = self.bit(54);
        let mut v = self.op(minmax(maximum, signed), [a, b]);
        if mixed {
            // Preserve the original high-bit override on the unsigned source.
            let u = if self.bit(48) { b } else { a };
            let high = self.binary_imm(LT, u, 0);
            v = self.op(SELECT, [high, u, v]);
        }
        if self.bit(55) && signed != dest_signed {
            v = if dest_signed {
                self.binary_imm(MIN_U, v, i32::MAX)
            } else {
                self.binary_imm(MAX, v, 0)
            };
        }
        v = match self.field(51, 7) {
            mode @ 0..=3 => {
                let offset = self.lit(if mode == 0 || mode == 3 { 16 } else { 0 });
                let size = self.lit(if mode < 2 { 16 } else { 8 });
                self.op(INSERT, [c, v, offset, size])
            }
            4 => self.op(ADD, [v, c]),
            mode @ 5..=6 => self.op(minmax(mode == 6, dest_signed), [v, c]),
            _ => v,
        };
        self.result(v);
    }

    fn vsetp(&mut self, a: Value, b: Value) {
        let mixed = self.bit(48) != self.bit(49);
        let full_width = self.field(36, 7) == 6 || self.field(28, 7) == 6;
        let cond = self.field(45, 4) | self.field(43, 3);
        let v = if cond == 0 || (mixed && full_width) {
            // The pinned emitter leaves mixed-sign full-width compares false.
            self.lit(0)
        } else if cond == 7 {
            self.lit(-1)
        } else {
            let table = if mixed || self.bit(48) {
                [LT, EQ, LE, GT, NE, GE]
            } else {
                [LT_U, EQ, LE_U, GT_U, NE, GE_U]
            };
            self.op(table[(cond - 1) as usize], [a, b])
        };
        self.pred_pair(v);
    }
}

fn minmax(maximum: bool, signed: bool) -> i32 {
    match (maximum, signed) {
        (false, false) => MIN_U,
        (false, true) => MIN,
        (true, false) => MAX_U,
        (true, true) => MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(row: u32, lo: u64) -> Vec<(i32, i32)> {
        let mut words = vec![43, -11, 5];
        plan(row, lo, 0, &mut words);
        assert_eq!(&words[..3], [43, -11, 5]);
        assert_eq!(words.len() % 2, 1);
        let ops: Vec<_> = words[3..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|r| (r[0], r[1]))
            .collect();
        assert!(ops.len() <= 64);
        for (i, &(op, payload)) in ops.iter().enumerate() {
            let check = |source: usize| {
                assert!(source < i);
                assert!(ops[source].0 >= CBUF);
            };
            if op == WRITE {
                check((payload >> 16) as usize);
            } else if op > 0 {
                let arity = (op >> 24) as usize;
                assert!((1..=4).contains(&arity));
                for id in &payload.to_le_bytes()[..arity] {
                    check(*id as usize);
                }
            }
        }
        ops
    }

    fn instructions(row: u32, raw: u64) -> Vec<i32> {
        records(row, raw)
            .into_iter()
            .filter_map(|(op, _)| (op > 0).then_some(op & 0xffffff))
            .collect()
    }

    #[test]
    fn bounded_local_references_across_mixed_batches() {
        for row in 0..=295 {
            let handled =
                matches!(row, 51..=56 | 111..=116 | 192..=194 | 208..=209 | 283..=284 | 288);
            let mut state = u64::MAX;
            for _ in 0..if handled { 512 } else { 1 } {
                assert_eq!(records(row, state).is_empty(), !handled);
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            }
        }
    }

    #[test]
    fn convert_order_sign_extension_and_diagnostics() {
        // Signed byte in lane 3, negative split immediate, negate modifier.
        let input = (1 << 13) | (2 << 8) | (3 << 41) | (1 << 45) | (1 << 56);
        assert_eq!(instructions(112, input), [NEG, EXTRACT, S32_F32]);
        assert_eq!(instructions(115, input | (1 << 47)), [EXTRACT, NEG, EQ, LT]);
        assert_eq!(
            records(115, input)[..3],
            [(LITERAL, -524288), (LITERAL, 24), (LITERAL, 8)]
        );
        assert_eq!(records(51, 0), [(INVALID_FLOAT, 0)]);
        assert_eq!(records(114, 3 << 8), [(INVALID_I2I, 0)]);
        // F64 bank access can cross the last addressable 14-bit offset.
        let bank = (0x3fff << 20) | (3 << 10) | (1 << 8) | (2 << 39);
        assert_eq!(records(56, bank)[..2], [(CBUF, 16383), (CBUF, 16384)]);
        assert_eq!(
            instructions(56, bank),
            [
                PACK_DOUBLE,
                FP64 | CEIL,
                PACK_DOUBLE,
                FP64 | MAX,
                F64_U32,
                CLAMP_U
            ]
        );
    }

    #[test]
    fn predicates_and_video_preserve_lane_and_sign_rules() {
        for (cc, count) in [(0, 7), (1, 4)] {
            let v = instructions(193, (cc << 40) | (3 << 41));
            assert_eq!(v.iter().filter(|&&op| op == SELECT).count(), count);
            assert_eq!(&v[v.len() - 5..], [SHL, NOT, AND, AND, OR]);
        }
        let mixed = (1 << 48) | (6 << 36) | (6 << 28) | (1 << 50);
        assert_eq!(
            instructions(284, mixed | (1 << 56)),
            [MAX_U, LT, SELECT, INSERT]
        );
        // A full-width mixed comparison falls back to false before predicate logic.
        assert_eq!(instructions(288, mixed | (1 << 43)), [NOT, AND, AND]);
        let v = instructions(283, mixed | (1 << 51) | (2 << 53) | (1 << 55));
        assert_eq!(&v[..5], [MUL, SHR, MUL, MUL_HI_U, ADD]);
        assert_eq!(v.iter().filter(|&&op| op == LT_U).count(), 2);
        assert_eq!(&v[v.len() - 5..], [SHR, SHR, NE, SELECT, SELECT]);
    }
}
