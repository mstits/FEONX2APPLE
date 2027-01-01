// SPDX-License-Identifier: MIT
//! Maxwell integer emitters adapted from Ryujinx.Graphics.Shader/Instructions/
//! InstEmitInteger{Arithmetic,Logical,MinMax}.cs and InstEmitAluHelper.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.
//!
//! Produce the same pre-optimization IR, including repeated constants and
//! discarded intermediate values. Slots are assigned in operand creation order.
//! A regular IR word packs (Instruction, source 1, source 2, source 3) as
//! little-endian bytes, with zero for absent sources. Special words construct
//! operands, write registers or defer diagnostics until the emitter runs.

const ADD: i32 = 2;
const EXTRACT_S: i32 = 16;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const EQ: i32 = 32;
const LT: i32 = 37;
const LT_U: i32 = 40;
const NE: i32 = 41;
const SELECT: i32 = 42;
const MAX: i32 = 89;
const MAX_U: i32 = 90;
const MIN: i32 = 92;
const MIN_U: i32 = 93;
const MUL: i32 = 95;
const MUL_HI: i32 = 96;
const MUL_HI_U: i32 = 97;
const NEG: i32 = 98;
const SHL: i32 = 104;
const SAR: i32 = 105;
const SHR: i32 = 106;
const SUB: i32 = 114;

const REGISTER: i32 = 240;
const CONSTANT: i32 = 241;
const WIDE: i32 = 242;
const CBUF: i32 = 243;
const WRITE: i32 = 244;
const LOP3: i32 = 245;
const BAD_PART: i32 = 246;
const BAD_XMAD: i32 = 247;

const FLAG: i32 = 0;
const GPR: i32 = 1;
const PREDICATE: i32 = 2;
const RZ: i32 = 255;
const PT: i32 = 7;
const ZF: i32 = 0;
const NF: i32 = 1;
const CF: i32 = 2;
const VF: i32 = 3;
const NEG_B: i32 = 1;
const NEG_A: i32 = 2;

#[derive(Clone, Copy)]
struct Bits(u64);

impl Bits {
    fn get(self, pos: u32, width: u32) -> i32 {
        ((self.0 >> pos) as i32) & ((1 << width) - 1)
    }
    fn bit(self, pos: u32) -> bool {
        self.0 & (1 << pos) != 0
    }
}

type Slot = i32;

struct Builder<'a> {
    words: &'a mut Vec<i32>,
    last: Slot,
}

impl Builder<'_> {
    fn value(&mut self, word: i32) -> Slot {
        self.words.push(word);
        self.last += 1;
        self.last
    }

    fn reg(&mut self, kind: i32, index: i32) -> Slot {
        match (kind, index) {
            (GPR, RZ) => self.constant(0),
            (PREDICATE, PT) => self.constant(-1),
            _ => self.value(REGISTER | index << 8 | kind << 16),
        }
    }

    fn cbuf(&mut self, bits: Bits) -> Slot {
        // The offset is in words (14 bits), followed by the 5-bit slot.
        self.value(CBUF | bits.get(20, 19) << 8)
    }

    fn constant(&mut self, n: i32) -> Slot {
        if (-0x80_0000..0x80_0000).contains(&n) {
            self.value(CONSTANT | n << 8)
        } else {
            let id = self.value(WIDE);
            self.words.push(n);
            id
        }
    }

    fn unary(&mut self, op: i32, x: Slot) -> Slot {
        self.value(op | x << 8)
    }

    fn binary(&mut self, op: i32, x: Slot, y: Slot) -> Slot {
        self.value(op | x << 8 | y << 16)
    }

    fn immediate(&mut self, op: i32, x: Slot, n: i32) -> Slot {
        let y = self.constant(n);
        self.binary(op, x, y)
    }

    fn negate(&mut self, x: Slot, negate: bool) -> Slot {
        if negate { self.unary(NEG, x) } else { x }
    }

    fn write(&mut self, kind: i32, index: i32, x: Slot) {
        self.words.push(WRITE | x << 8 | index << 16 | kind << 24);
    }

    fn carry_in(&mut self, value: Slot) -> Slot {
        let cf = self.reg(FLAG, CF);
        let carry = self.immediate(AND, cf, 1);
        self.binary(ADD, value, carry)
    }

    fn zn(&mut self, result: Slot, extended: bool) {
        // When adding a long word, all preceding words must also be zero.
        let zero = if extended {
            let prior = self.reg(FLAG, ZF);
            let zero = self.immediate(EQ, result, 0);
            self.binary(AND, zero, prior)
        } else {
            self.immediate(EQ, result, 0)
        };
        self.write(FLAG, ZF, zero);
        let negative = self.immediate(LT, result, 0);
        self.write(FLAG, NF, negative);
    }

    fn add_flags(&mut self, result: Slot, a: Slot, b: Slot, extended: bool) {
        let carry = if extended {
            let equal = self.binary(EQ, result, a);
            let less = self.binary(LT_U, result, a);
            let prior = self.reg(FLAG, CF);
            let propagated = self.binary(AND, equal, prior);
            self.binary(OR, propagated, less)
        } else {
            self.binary(LT_U, result, a)
        };
        self.write(FLAG, CF, carry);

        // Overflow if the input signs agree and the output sign differs.
        let changed = self.binary(XOR, result, a);
        let different = self.binary(XOR, a, b);
        let same = self.unary(NOT, different);
        let signs = self.binary(AND, changed, same);
        let overflow = self.immediate(LT, signs, 0);
        self.write(FLAG, VF, overflow);
        self.zn(result, extended);
    }

    fn add(&mut self, row: u32, bits: Bits, a: Slot, b: Slot) -> Slot {
        // ISCADD shifts before negation. The LEA family has only NegA.
        let a = match row {
            149..=151 | 168..=170 => self.immediate(SHL, a, bits.get(39, 5)),
            152 => self.immediate(SHL, a, bits.get(53, 5)),
            _ => a,
        };
        let (mode, extended, flags) = match row {
            120 => (bits.get(55, 2), bits.bit(53), bits.bit(52)),
            149..=151 => (bits.get(48, 2), false, bits.bit(47)),
            152 => (0, false, bits.bit(52)),
            168..=170 => (if bits.bit(45) { NEG_A } else { 0 }, false, false),
            _ => (bits.get(48, 2), bits.bit(43), bits.bit(47)),
        };
        let a = self.negate(a, mode == NEG_A);
        let b = self.negate(b, mode == NEG_B);
        let mut result = self.binary(ADD, a, b);
        if extended {
            result = self.carry_in(result);
        }
        if flags {
            self.add_flags(result, a, b, extended);
        }
        result
    }

    fn add3(&mut self, row: u32, bits: Bits, mut args: [Slot; 3]) -> Slot {
        for (i, arg) in args.iter_mut().enumerate() {
            let index = i as u32;
            if row == 121 {
                match bits.get(35 - 2 * index, 2) {
                    1 => *arg = self.immediate(AND, *arg, 0xffff),
                    2 => *arg = self.immediate(SHR, *arg, 16),
                    3 => self.words.push(BAD_PART | 3 << 8),
                    _ => {}
                }
            }
            *arg = self.negate(*arg, bits.bit(51 - index));
        }
        let [a, b, c] = args;
        let mut sum = self.binary(ADD, a, b);
        if row == 121 {
            sum = match bits.get(37, 2) {
                1 => self.immediate(SHR, sum, 16),
                2 => self.immediate(SHL, sum, 16),
                _ => sum,
            };
        }
        self.binary(ADD, sum, c)
    }

    fn multiply(&mut self, row: u32, bits: Bits, a: Slot, b: Slot) -> Slot {
        // IMUL omits C. IMAD32I reads back the destination, while IMAD.RC
        // has its multiplier in Rc and its addend in the constant bank.
        let (mode, signed_a, signed_b, high) = match row {
            135 => (bits.get(55, 2), bits.bit(54), bits.bit(57), bits.bit(53)),
            143..=145 => (0, bits.bit(40), bits.bit(41), bits.bit(39)),
            146 => (0, bits.bit(54), bits.bit(55), bits.bit(53)),
            _ => (bits.get(51, 2), bits.bit(48), bits.bit(53), bits.bit(54)),
        };
        let c = match row {
            134 => Some(self.cbuf(bits)),
            131..=133 | 135 => {
                let index = bits.get(if row == 135 { 0 } else { 39 }, 8);
                // An explicit negate of RZ still produces an IR local.
                (index != RZ || mode == NEG_B).then(|| self.reg(GPR, index))
            }
            _ => None,
        };
        let b = self.negate(b, mode == NEG_A);
        let c = c.map(|x| self.negate(x, mode == NEG_B));
        let product = if !high {
            self.binary(MUL, a, b)
        } else if signed_a && signed_b {
            self.binary(MUL_HI, a, b)
        } else {
            let upper = self.binary(MUL_HI_U, a, b);
            if signed_a || signed_b {
                let (signed, other) = if signed_a { (a, b) } else { (b, a) };
                let sign = self.immediate(SAR, signed, 31);
                let correction = self.binary(MUL, other, sign);
                self.binary(ADD, upper, correction)
            } else {
                upper
            }
        };
        match c {
            Some(c) => self.binary(ADD, product, c),
            None => product,
        }
    }

    fn min_max(&mut self, bits: Bits, a: Slot, b: Slot) -> Slot {
        let mut pred = self.reg(PREDICATE, bits.get(39, 3));
        if bits.bit(42) {
            pred = self.unary(NOT, pred);
        }
        let (min, max) = if bits.bit(48) {
            (MIN, MAX)
        } else {
            (MIN_U, MAX_U)
        };
        let low = self.binary(min, a, b);
        let high = self.binary(max, a, b);
        self.value(SELECT | pred << 8 | low << 16 | high << 24)
    }

    fn lea_high(&mut self, row: u32, bits: Bits, [a, b, c]: [Slot; 3]) -> Slot {
        let (shift, neg) = if row == 171 {
            (bits.get(28, 5), bits.bit(37))
        } else {
            (bits.get(51, 5), bits.bit(56))
        };
        let low = self.immediate(SHL, a, shift);
        let spill = if shift == 0 {
            self.constant(0)
        } else {
            self.immediate(SHR, a, 32 - shift)
        };
        let upper = self.immediate(SHL, c, shift);
        let mut high = self.binary(OR, spill, upper);
        if neg {
            // Two-word two's complement, carrying the low increment into high.
            let inv = self.unary(NOT, low);
            high = self.unary(NOT, high);
            let inc = self.immediate(ADD, inv, 1);
            let overflow = self.binary(LT_U, inc, inv);
            let carry = self.unary(NEG, overflow);
            high = self.binary(ADD, high, carry);
        }
        self.binary(ADD, high, b)
    }

    fn logic(&mut self, row: u32, bits: Bits, mut a: Slot, mut b: Slot) -> Slot {
        let result = if matches!(row, 178..=180) {
            // Slots 1..3 feed the existing Rust LOP3 truth table. Replaying
            // the shared table avoids expanding long expressions in a batch.
            self.reg(GPR, bits.get(39, 8));
            let table = bits.get(if row == 178 { 28 } else { 48 }, 8);
            self.value(LOP3 | table << 8)
        } else {
            let (selector, invert) = if row == 181 { (53, 55) } else { (41, 39) };
            if bits.bit(invert) {
                a = self.unary(NOT, a);
            }
            if bits.bit(invert + 1) {
                b = self.unary(NOT, b);
            }
            match bits.get(selector, 2) {
                0 => self.binary(AND, a, b),
                1 => self.binary(OR, a, b),
                2 => self.binary(XOR, a, b),
                _ => b,
            }
        };
        let dest = bits.get(48, 3);
        if row <= 178 && dest != PT {
            let pred = match bits.get(if row == 178 { 36 } else { 44 }, 2) {
                0 => self.constant(0),
                1 => self.constant(-1),
                2 => self.immediate(EQ, result, 0),
                _ => self.immediate(NE, result, 0),
            };
            self.write(PREDICATE, dest, pred);
        }
        result
    }

    fn extend16(&mut self, x: Slot, high: bool, signed: bool) -> Slot {
        match (high, signed) {
            (true, true) => self.immediate(SAR, x, 16),
            (true, false) => self.immediate(SHR, x, 16),
            (false, false) => self.immediate(AND, x, 0xffff),
            (false, true) => {
                let offset = self.constant(0);
                let width = self.constant(16);
                self.value(EXTRACT_S | x << 8 | offset << 16 | width << 24)
            }
        }
    }

    fn sign_adjust(&mut self, x: Slot) -> Slot {
        let sign = self.immediate(SHR, x, 31);
        self.immediate(SHL, sign, 16)
    }

    fn xmad(&mut self, row: u32, bits: Bits, [a, original_b, c]: [Slot; 3]) -> Option<Slot> {
        let bank = row >= 293;
        let high_b = match row {
            291 => bits.bit(35),
            292 => false,
            _ => bits.bit(52),
        };
        let mode = bits.get(50, if bank { 2 } else { 3 });
        let extended = bits.bit(if bank { 54 } else { 38 });
        let a = self.extend16(a, bits.bit(53), bits.bit(48));
        let b = self.extend16(original_b, high_b, bits.bit(49));
        let mut product = self.binary(MUL, a, b);
        if row != 294 && bits.bit(if bank { 55 } else { 36 }) {
            product = self.immediate(SHL, product, 16);
        }
        let addend = match mode {
            0 => c,
            1 => self.extend16(c, false, false),
            2 => self.extend16(c, true, false),
            3 => {
                let adj_a = self.sign_adjust(a);
                let adj_b = self.sign_adjust(b);
                let adjustment = self.binary(ADD, adj_a, adj_b);
                self.binary(SUB, c, adjustment)
            }
            4 => {
                let shifted = self.immediate(SHL, original_b, 16);
                self.binary(ADD, c, shifted)
            }
            _ => {
                // The original emitter already produced the product here.
                self.words.push(BAD_XMAD | mode << 8);
                return None;
            }
        };
        // Extended XMAD adds only the carry to the product. Its overflow
        // flag still uses the adjusted addend, matching the pinned emitter.
        let mut result = if extended {
            self.carry_in(product)
        } else {
            self.binary(ADD, product, addend)
        };
        if bits.bit(47) {
            self.add_flags(result, product, addend, extended);
        }
        if row != 294 && bits.bit(if bank { 56 } else { 37 }) {
            let low = self.immediate(AND, result, 0xffff);
            let high = self.immediate(SHL, original_b, 16);
            result = self.binary(OR, low, high);
        }
        Some(result)
    }
}

pub(crate) fn plan(row: u32, lo: u64, _hi: u64, words: &mut Vec<i32>) {
    // Stable row numbers from the installed Maxwell instruction table.
    let bits = Bits(lo);
    enum Source {
        Reg(i32),
        Imm(i32),
        Bank,
    }
    let source = match row {
        117 | 121 | 131 | 140 | 143 | 149 | 168 | 171 | 175 | 178 | 291 => {
            Source::Reg(bits.get(20, 8))
        }
        118 | 122 | 132 | 141 | 144 | 150 | 169 | 176 | 179 => {
            // Split signed immediate with bit 19 at bit 56 of the encoding.
            Source::Imm(bits.get(20, 19) - (bits.get(56, 1) << 19))
        }
        119 | 123 | 133 | 142 | 145 | 151 | 170 | 172 | 177 | 180 | 293 => Source::Bank,
        120 | 135 | 146 | 152 | 181 => Source::Imm((lo >> 20) as i32),
        134 | 294 => Source::Reg(bits.get(39, 8)),
        292 => Source::Imm(bits.get(20, 16)),
        _ => return,
    };
    let mut ir = Builder { words, last: 0 };
    let a = ir.reg(GPR, bits.get(8, 8));
    let b = match source {
        Source::Reg(index) => ir.reg(GPR, index),
        Source::Imm(n) => ir.constant(n),
        Source::Bank => ir.cbuf(bits),
    };
    let result = match row {
        117..=120 | 149..=152 | 168..=170 => ir.add(row, bits, a, b),
        121..=123 => {
            let c = ir.reg(GPR, bits.get(39, 8));
            ir.add3(row, bits, [a, b, c])
        }
        131..=135 | 143..=146 => ir.multiply(row, bits, a, b),
        140..=142 => ir.min_max(bits, a, b),
        171 | 172 => {
            let c = ir.reg(GPR, bits.get(39, 8));
            ir.lea_high(row, bits, [a, b, c])
        }
        175..=181 => ir.logic(row, bits, a, b),
        291..=294 => {
            let c = if row == 294 {
                ir.cbuf(bits)
            } else {
                ir.reg(GPR, bits.get(39, 8))
            };
            let Some(result) = ir.xmad(row, bits, [a, b, c]) else {
                return;
            };
            result
        }
        _ => return,
    };
    // Discard writes to RZ without losing a preceding predicate or flag update.
    let dest = bits.get(0, 8);
    if dest != RZ {
        ir.write(GPR, dest, result);
    }
    // Logical and min/max instructions update flags after register writeback.
    let extended = match row {
        175..=177 => bits.bit(43),
        178 => bits.bit(38),
        181 => bits.bit(57),
        _ => false,
    };
    if matches!(row, 140..=142 | 175..=181) && bits.bit(if row == 181 { 52 } else { 47 }) {
        ir.zn(result, extended);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(row: u32, lo: u64) -> Vec<i32> {
        let mut result = Vec::new();
        plan(row, lo, 0, &mut result);
        result
    }

    // Check all source references and the fixed-size managed operand array.
    fn check(program: &[i32]) -> usize {
        let mut slots = 0;
        let mut words = program.iter().copied();
        while let Some(word) = words.next() {
            let [code, x, y, z] = word.to_le_bytes().map(i32::from);
            let valid = |id| (1..=slots).contains(&id);
            match code {
                CONSTANT | CBUF => {}
                REGISTER => assert!(matches!(y, FLAG | GPR | PREDICATE)),
                WIDE => assert!(words.next().is_some()),
                WRITE => {
                    assert!(valid(x));
                    assert!(matches!(z, FLAG | GPR | PREDICATE));
                    assert!((z, y) != (GPR, RZ) && (z, y) != (PREDICATE, PT));
                    continue;
                }
                LOP3 => assert_eq!(slots, 3),
                BAD_PART | BAD_XMAD => continue,
                NEG | NOT => assert!(valid(x) && y == 0 && z == 0),
                EXTRACT_S | SELECT => assert!(valid(x) && valid(y) && valid(z)),
                ADD | AND | XOR | OR | EQ | LT | LT_U | NE | MAX | MAX_U | MIN | MIN_U | MUL
                | MUL_HI | MUL_HI_U | SHL | SAR | SHR | SUB => {
                    assert!(valid(x) && valid(y) && z == 0)
                }
                _ => panic!("Unknown integer plan word {word:#x}"),
            }
            slots += 1;
        }
        slots as usize
    }

    #[test]
    fn bounded_batch_appends_only_for_integer_rows() {
        let mut state = 0x81af_1de9_be20_0104_u64;
        let mut stream = vec![-19, 12];
        for row in (0..=295).chain([u32::MAX]) {
            let handled =
                matches!(row,117..=123|131..=135|140..=146|149..=152|168..=172|175..=181|291..=294);
            for round in 0..512 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let raw = match round {
                    0 => 0,
                    1 => u64::MAX,
                    _ => state,
                };
                stream.truncate(2);
                plan(row, raw, !raw, &mut stream);
                assert_eq!(stream[..2], [-19, 12]);
                assert_eq!(stream.len() > 2, handled);
                assert!(stream.len() <= 2 + 53);
                assert!(check(&stream[2..]) <= 48);
            }
        }
        // Signed low halves, CSFU, shifted product, carry, flags and merge.
        let worst = words(291, (7 << 36) | (1 << 47) | (3 << 48) | (3 << 50));
        assert_eq!((worst.len(), check(&worst)), (53, 48));
    }

    #[test]
    fn literal_bank_and_reversed_operand_forms() {
        let split = words(118, (1 << 56) | (1 << 20));
        assert_eq!(split[1] >> 8, -524287);
        for n in [i32::MIN, -8388609, -8388608, 8388607, 8388608, i32::MAX] {
            let p = words(120, (n as u32 as u64) << 20);
            if (-8388608..=8388607).contains(&n) {
                assert_eq!(p[1] >> 8, n);
            } else {
                assert_eq!(p[1..3], [WIDE, n]);
            }
        }
        let rc = words(134, (37 << 39) | (23 << 34) | (1234 << 20));
        assert_eq!(rc[1], REGISTER | 37 << 8 | GPR << 16);
        assert_eq!(rc[2], CBUF | 1234 << 8 | 23 << 22);
        for table in 0..256 {
            for (row, shift) in [(178, 28), (179, 48), (180, 48)] {
                assert_eq!(words(row, (table as u64) << shift)[3], LOP3 | table << 8);
            }
        }
    }

    // Execute the arithmetic subset used below independently of the C# bridge.
    fn evaluate(row: u32, lo: u64, inputs: [u32; 3], mut flags: [u32; 4]) -> (u32, [u32; 4]) {
        let mut slots = [0_u32; 49];
        let mut next = 1;
        let mut result = None;
        let boolean = |b: bool| 0u32.wrapping_sub(u32::from(b));
        for word in words(row, lo) {
            let [code, x, y, z] = word.to_le_bytes().map(usize::from);
            let a = slots[x];
            let b = slots[y];
            slots[next] = match code as i32 {
                REGISTER if y == FLAG as usize => flags[x],
                REGISTER => inputs[x],
                CONSTANT => (word >> 8) as u32,
                WRITE => {
                    if z == FLAG as usize {
                        flags[y] = a;
                    } else {
                        result = Some(a);
                    }
                    continue;
                }
                ADD => a.wrapping_add(b),
                NEG => a.wrapping_neg(),
                AND => a & b,
                OR => a | b,
                XOR => a ^ b,
                NOT => !a,
                SHL => a << b,
                SHR => a >> b,
                SAR => ((a as i32) >> b) as u32,
                EQ => boolean(a == b),
                LT => boolean((a as i32) < (b as i32)),
                LT_U => boolean(a < b),
                MUL => a.wrapping_mul(b),
                MUL_HI => (((a as i32 as i64) * (b as i32 as i64)) >> 32) as u32,
                MUL_HI_U => (((a as u64) * (b as u64)) >> 32) as u32,
                _ => panic!("Unexpected arithmetic word {word:#x}"),
            };
            next += 1;
        }
        (result.unwrap(), flags)
    }

    #[test]
    fn extended_addition_preserves_long_word_flags() {
        let mut state = 0x8fa3_u32;
        for n in 0..1024 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let a = state;
            let b = match n % 5 {
                0 => !a,
                1 => 0,
                2 => a,
                _ => a.rotate_left(9),
            };
            let old_z = n & 1 != 0;
            let old_c = n & 2 != 0;
            let raw = (1 << 20) | (1 << 43) | (1 << 47);
            let mask = |set: bool| 0u32.wrapping_sub(u32::from(set));
            let (value, flags) = evaluate(117, raw, [a, b, 0], [mask(old_z), 0, mask(old_c), 0]);
            let sum = a as u64 + b as u64 + u64::from(old_c);
            let signed = a as i32 as i64 + b as i32 as i64 + i64::from(old_c);
            assert_eq!(value, sum as u32);
            assert_eq!(
                flags,
                [
                    mask(old_z && value == 0),
                    mask(value >> 31 != 0),
                    mask(sum >> 32 != 0),
                    mask(i32::try_from(signed).is_err())
                ]
            );
        }
    }

    #[test]
    fn multiply_high_and_negated_address_carries() {
        for a in [0, 1, 0x80000000, 0x7fffffff, u32::MAX] {
            for b in [0, 1, 0x80000000, 0x7fffffff, u32::MAX] {
                let inputs = [a, b, !a];
                for signs in 0..4 {
                    let raw = (1 << 20) | (1 << 39) | (signs << 40);
                    let left = if signs & 1 != 0 {
                        a as i32 as i128
                    } else {
                        a as i128
                    };
                    let right = if signs & 2 != 0 {
                        b as i32 as i128
                    } else {
                        b as i128
                    };
                    assert_eq!(
                        evaluate(143, raw, inputs, [0; 4]).0,
                        ((left * right) >> 32) as u32
                    );
                }
                for shift in 0..32 {
                    let raw = (1 << 20) | (shift << 28) | (1 << 37) | (2 << 39);
                    let address = (((!a as u64) << 32) | a as u64) << shift;
                    let upper = (address.wrapping_neg() >> 32) as u32;
                    assert_eq!(evaluate(171, raw, inputs, [0; 4]).0, upper.wrapping_add(b));
                }
            }
        }
    }

    #[test]
    fn warnings_keep_their_original_emission_points() {
        let bad = words(121, 0x3f << 31);
        assert_eq!(bad[3..6], [BAD_PART | 3 << 8; 3]);
        for mode in 5..8 {
            let bad = words(291, (mode as u64) << 50);
            assert_eq!(bad[bad.len() - 2] & 255, MUL);
            assert_eq!(bad.last(), Some(&(BAD_XMAD | mode << 8)));
        }
    }
}
