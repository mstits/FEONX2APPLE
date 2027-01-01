// SPDX-License-Identifier: MIT
//! Maxwell and Ampere data movement, bit fields, funnel shifts and byte permutation.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit{Move,Shift,
//! Bitfield,Permute}.cs. Copyright (c) Ryujinx Team and Contributors,
//! Copyright (c) 2026 seedds.

// The low byte is a pinned Instruction, or a leaf / context action outside
// its range. The upper bytes name earlier results (one-based word offsets,
// zero for absent operands). High-bit references inline small constants.
// BFI carries its fourth source in the next word.
#[repr(u8)]
#[derive(Clone, Copy)]
pub(super) enum Op {
    Literal = 0,
    Add = 2,
    Ballot = 13,
    Count = 15,
    ExtractS = 16,
    ExtractU = 17,
    Insert = 18,
    Reverse = 19,
    And = 20,
    Not = 22,
    Or = 23,
    Equal = 32,
    GeU = 35,
    LtU = 40,
    Ne = 41,
    Select = 42,
    Copy = 53,
    Lsb = 64,
    MsbS = 65,
    MsbU = 66,
    Input = 79,
    MaxU = 90,
    MinU = 93,
    Multiply = 95,
    Shl = 104,
    ShrS = 105,
    ShrU = 106,
    Sub = 114,
    VoteAll = 123,
    VoteEqual = 124,
    VoteAny = 125,
    When = 230,
    Assign,
    QueryGroup,
    Definition,
    UniformPred,
    SetUniform,
    AmpereSources,
    InvalidVote,
    SelectInto,
    Gpr = 240,
    Cbuf,
    Pred,
    Flag,
    Lane,
    Pixel,
    BadPermute,
    SetZn,
    Literal32,
    StoreGpr,
}
use Op::*;

#[derive(Clone, Copy)]
pub(super) enum Value {
    Slot(i32),
    Imm(i32),
}
use Value::{Imm, Slot};

pub(super) struct Builder<'a> {
    words: &'a mut Vec<i32>,
    base: usize,
}

impl<'a> Builder<'a> {
    pub(super) fn new(words: &'a mut Vec<i32>) -> Self {
        Self {
            base: words.len(),
            words,
        }
    }

    // The managed context owns shader-stage and subgroup information.
    // Skip the enclosed IR without constructing any unused operands.
    pub(super) fn when<T>(&mut self, condition: i32, emit: impl FnOnce(&mut Self) -> T) -> T {
        let at = self.words.len();
        self.push(When, condition);
        let value = emit(self);
        let count = self.words.len() - at - 1;
        self.words[at] |= (count as i32) << 16;
        value
    }

    pub(super) fn store(&mut self, dst: i32, result: Value, uniform: bool) {
        let src = self.slot(result);
        self.push(
            if uniform { SetUniform } else { StoreGpr },
            dst | (src << 8),
        );
    }

    pub(super) fn push(&mut self, op: Op, payload: i32) -> Value {
        self.words.push((payload << 8) | op as i32);
        Slot((self.words.len() - self.base) as i32)
    }

    pub(super) fn payload(&mut self, word: i32) {
        self.words.push(word);
    }

    pub(super) fn literal(&mut self, x: i32) -> Value {
        if (x << 8) >> 8 == x {
            self.push(Literal, x)
        } else {
            let slot = self.push(Literal32, 0);
            self.words.push(x);
            slot
        }
    }

    pub(super) fn slot(&mut self, x: Value) -> i32 {
        match x {
            Slot(id) => id,
            // Most shift distances and field masks fit in an otherwise
            // unused reference. Re-create each constant at its point of use.
            Imm(k @ 0..=126) => 128 + k,
            Imm(255) => 255,
            Imm(k) => {
                let id = self.words.len() - self.base + 1;
                self.literal(k);
                id as i32
            }
        }
    }

    pub(super) fn op<const N: usize>(&mut self, op: Op, args: [Value; N]) -> Value {
        let mut sources = 0;
        for (i, v) in args.into_iter().enumerate() {
            sources |= self.slot(v) << (8 * i);
        }
        let result = self.push(op, sources);
        if N == 4 {
            self.words.push((sources as u32 >> 24) as i32);
        }
        result
    }

    fn test(&mut self, value: Value, mask: i32) -> Value {
        let bits = self.op(And, [value, Imm(mask)]);
        self.op(Ne, [bits, Imm(0)])
    }

    pub(super) fn register_to_predicates(
        &mut self,
        flags: bool,
        byte: i32,
        value: Value,
        mask: Value,
    ) {
        let (kind, count) = if flags { (Flag, 4) } else { (Pred, 7) };
        let shift = (byte & 3) * 8;
        for i in 0..count {
            let dst = self.push(kind, i);
            let write = self.test(mask, 1 << i);
            let next = self.test(value, 1 << (shift + i));
            let selected = self.op(Select, [write, next, dst]);
            self.op(Copy, [dst, selected]);
        }
    }

    fn shift(&mut self, row: u32, raw: u64, mut a: Value, mut b: Value) -> Value {
        let left = row <= 235;
        let signed = !left && bit(raw, 48);
        if !left && bit(raw, 40) {
            a = self.op(Reverse, [a]);
        }
        let mask = bit(raw, 39);
        if mask {
            b = self.op(And, [b, Imm(31)]);
        }
        let kind = if left {
            Shl
        } else if signed {
            ShrS
        } else {
            ShrU
        };
        let value = self.op(kind, [a, b]);
        if mask {
            return value;
        }
        let fill = if signed {
            self.op(ShrS, [a, Imm(31)])
        } else {
            Imm(0)
        };
        let valid = self.op(LtU, [b, Imm(32)]);
        self.op(Select, [valid, value, fill])
    }

    fn funnel(&mut self, row: u32, raw: u64, a: Value, mut b: Value, c: Value) -> Value {
        let left = matches!(row, 228 | 230);
        let mode = (raw >> 37) & 3;
        let width = if mode >= 2 { 64 } else { 32 };
        let mask = bit(raw, 50);
        if mask {
            b = self.op(And, [b, Imm(width - 1)]);
        }

        // Shift the pair {C,A}. Left returns the high word, right the low.
        let (near, far, first, second) = if left {
            (c, a, Shl, ShrU)
        } else {
            (a, c, ShrU, Shl)
        };
        let main = self.op(first, [near, b]);
        let distance = self.op(Sub, [Imm(32), b]);
        let carry = self.op(second, [far, distance]);
        let mut result = self.op(Or, [main, carry]);
        if width == 64 {
            let distance = self.op(Sub, [b, Imm(32)]);
            let shift = if !left && mode == 3 { ShrS } else { first };
            let other = self.op(shift, [far, distance]);
            let upper = self.op(GeU, [b, Imm(32)]);
            result = self.op(Select, [upper, other, result]);
        }
        if !mask {
            let valid = self.op(LtU, [b, Imm(width)]);
            result = self.op(Select, [valid, result, Imm(0)]);
        }
        result
    }

    fn sign_byte(&mut self, x: Value) -> Value {
        let high = self.op(Shl, [x, Imm(24)]);
        self.op(ShrS, [high, Imm(31)])
    }

    pub(super) fn permute(
        &mut self,
        mode: i32,
        low: Value,
        selector: Value,
        high: Value,
        constant: Option<i32>,
    ) -> Value {
        let mut result = self.literal(0);
        let select = if mode == 0 || constant.is_some() {
            selector
        } else {
            self.op(And, [selector, Imm(3)])
        };
        for i in 0..4 {
            let byte = if let Some(s) = constant {
                let k = byte_index(mode, s, i);
                let src = if k & 4 != 0 { high } else { low };
                let value = self.op(ExtractU, [src, Imm((k & 3) * 8), Imm(8)]);
                if k & 8 != 0 {
                    self.sign_byte(value)
                } else {
                    value
                }
            } else {
                let index = match mode {
                    0 => self.op(ExtractU, [selector, Imm(i * 4), Imm(4)]),
                    1 => self.op(Add, [select, Imm(i)]),
                    2 => {
                        let difference = self.op(Sub, [select, Imm(i)]);
                        self.op(And, [difference, Imm(7)])
                    }
                    3 => select,
                    4 => self.op(MaxU, [select, Imm(i)]),
                    5 => self.op(MinU, [select, Imm(i)]),
                    _ => {
                        let half = self.op(And, [select, Imm(1)]);
                        let pair = self.op(Shl, [half, Imm(1)]);
                        self.op(Add, [pair, Imm(i & 1)])
                    }
                };
                let use_high = self.test(index, 4);
                let source = self.op(Select, [use_high, high, low]);
                let position = self.op(And, [index, Imm(3)]);
                let shift = self.op(Shl, [position, Imm(3)]);
                let value = self.op(ExtractU, [source, shift, Imm(8)]);
                if mode == 0 {
                    let sign = self.sign_byte(value);
                    let replicate = self.test(index, 8);
                    self.op(Select, [replicate, sign, value])
                } else {
                    value
                }
            };
            let masked = self.op(And, [byte, Imm(255)]);
            let shifted = self.op(Shl, [masked, Imm(i * 8)]);
            result = self.op(Or, [result, shifted]);
        }
        result
    }
}

fn byte_index(mode: i32, selector: i32, i: i32) -> i32 {
    let s = selector & 3;
    match mode {
        0 => (selector >> (i * 4)) & 15,
        1 => s + i,
        2 => (s - i) & 7,
        3 => s,
        4 => s.max(i),
        5 => s.min(i),
        _ => (s & 1) * 2 + (i & 1),
    }
}

fn bit(raw: u64, index: u32) -> bool {
    raw & (1 << index) != 0
}

pub(crate) fn plan(row: u32, lo: u64, _hi: u64, words: &mut Vec<i32>) {
    let mut p = Builder::new(words);
    let reg = |shift: u32| ((lo >> shift) & 255) as i32;
    let imm = ((lo >> 20) & 0x7ffff | (lo >> 37) & 0x80000) as i32;
    let cbuf = ((lo >> 20) & 0x7ffff) as i32;
    let ra = reg(8);
    let rb = reg(20);
    let rc = reg(39);

    // Pinned Maxwell row numbers. Except MOV.I, the split 20-bit immediate
    // is sign-extended. In RC forms C is the register in the middle slot.
    let b = match row {
        10 | 13 | 73 | 183 | 200 | 204 | 211 | 223 | 228 | 229 | 233 | 236 => p.push(Gpr, rb),
        11 | 14 | 74 | 201 | 205 | 212 | 224 | 234 | 237 => p.literal((imm << 12) >> 12),
        12 | 15 | 75 | 185 | 202 | 206 | 213 | 225 | 235 | 238 => p.push(Cbuf, cbuf),
        16 | 207 => p.push(Gpr, rc),
        184 => p.literal(imm),
        186 => p.literal((lo >> 20) as i32),
        198 => {
            let mode = ((lo >> 31) & 7) as i32;
            let valid = ra == 255 && rb == 0 && ((lo >> 45) & 7) == 7;
            // The valid fragment forms read COVMASK[0] or MYINDEX.
            // Keep the original mode for logging unsupported encodings.
            let load = match (valid, mode) {
                (true, 1) => 1,
                (true, 5) => 2,
                _ => 0,
            };
            p.push(Pixel, mode | (load << 8) | (reg(0) << 16));
            return;
        }
        230 | 231 => p.literal(rb & 63),
        _ => return,
    };
    let dst = reg(0);
    let result = match row {
        10..=16 => {
            let mut a = p.push(Gpr, ra);
            if row <= 12 && bit(lo, 40) {
                a = p.op(Reverse, [a]);
            }
            let position = p.op(And, [b, Imm(255)]);
            let size = p.op(ExtractU, [b, Imm(8), Imm(8)]);
            if row <= 12 {
                let extract = if bit(lo, 48) { ExtractS } else { ExtractU };
                p.op(extract, [a, position, size])
            } else {
                let c = if row == 16 {
                    p.push(Cbuf, cbuf)
                } else {
                    p.push(Gpr, rc)
                };
                p.op(Insert, [c, a, position, size])
            }
        }
        73..=75 | 200..=202 => {
            let src = if bit(lo, 40) { p.op(Not, [b]) } else { b };
            if row >= 200 {
                p.op(Count, [src])
            } else if bit(lo, 41) {
                let reversed = p.op(Reverse, [src]);
                p.op(Lsb, [reversed])
            } else {
                p.op(if bit(lo, 48) { MsbS } else { MsbU }, [src])
            }
        }
        204..=207 => {
            let mode = ((lo >> 48) & 15) as i32;
            if mode > 6 {
                p.push(BadPermute, mode);
                return;
            }
            let low = p.push(Gpr, ra);
            let high = if row == 207 {
                p.push(Cbuf, cbuf)
            } else {
                p.push(Gpr, rc)
            };
            // Register zero is materialized as a constant by OperandHelper.
            let constant = match row {
                205 => Some(imm),
                204 if rb == 255 => Some(0),
                207 if rc == 255 => Some(0),
                _ => None,
            };
            p.permute(mode, low, b, high, constant)
        }
        211..=213 => {
            let value = p.push(Gpr, ra);
            p.register_to_predicates(bit(lo, 40), (lo >> 41) as i32, value, b);
            return;
        }
        223..=225 => {
            let a = p.push(Gpr, ra);
            let mut pred = p.push(Pred, rc & 7);
            if bit(lo, 42) {
                pred = p.op(Not, [pred]);
            }
            p.op(Select, [pred, a, b])
        }
        228..=231 => {
            let a = p.push(Gpr, ra);
            let c = p.push(Gpr, rc);
            p.funnel(row, lo, a, b, c)
        }
        233..=238 => {
            let a = p.push(Gpr, ra);
            p.shift(row, lo, a, b)
        }
        _ => b,
    };
    p.store(dst, result, false);
    if matches!(row, 228..=231) && bit(lo, 47) {
        p.op(SetZn, [result]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(row: u32, raw: u64) -> Vec<i32> {
        let mut words = vec![-1, -2];
        plan(row, raw, 0, &mut words);
        assert_eq!(words[..2], [-1, -2]);
        words.split_off(2)
    }

    #[test]
    fn moves_and_extracts_use_different_immediate_extensions() {
        let raw = (1 << 56) | (0x7ffff << 20) | (1 << 48) | (1 << 40) | 123;
        let mov = recipe(184, raw);
        assert_eq!(
            mov,
            [0xfffff << 8, (1 << 16) | (123 << 8) | StoreGpr as i32]
        );
        let extract = recipe(11, raw);
        assert_eq!(extract[0] >> 8, -1);
        assert_eq!(
            extract.iter().map(|x| *x as u8).collect::<Vec<_>>(),
            [Literal, Gpr, Reverse, And, ExtractU, ExtractS, StoreGpr].map(|x| x as u8)
        );
        let wide = recipe(186, 0x80000001 << 20);
        assert_eq!(wide[0], Literal32 as i32);
        assert_eq!(wide[1], i32::MIN + 1);
        assert_eq!(wide[2] >> 16, 1);
    }

    #[test]
    fn funnel_signs_only_the_second_word_and_updates_flags_last() {
        let raw = (3 << 37) | (1 << 47) | (63 << 20);
        let expected = [
            Literal, Gpr, Gpr, ShrU, Sub, Shl, Or, Sub, ShrS, GeU, Select, LtU, Select, StoreGpr,
            SetZn,
        ];
        let words = recipe(231, raw);
        assert_eq!(words[0] >> 8, 63);
        assert_eq!(
            words.iter().map(|x| *x as u8).collect::<Vec<_>>(),
            expected.map(|x| x as u8)
        );
        let wrapped = recipe(231, raw | (1 << 50));
        assert_eq!(wrapped[3] as u8, And as u8);
        assert_eq!(wrapped[3] >> 16, 128 + 63);
        assert!(!wrapped.iter().any(|x| *x as u8 == LtU as u8));
    }

    #[test]
    fn permutation_modes_include_register_zero_and_reject_reserved_values() {
        for (mode, selector, expected) in [
            (0, 0xc8ff, [15, 15, 8, 12]),
            (1, 3, [3, 4, 5, 6]),
            (2, 0, [0, 7, 6, 5]),
            (3, 1, [1, 1, 1, 1]),
            (4, 2, [2, 2, 2, 3]),
            (5, 2, [0, 1, 2, 2]),
            (6, 1, [2, 3, 2, 3]),
        ] {
            assert_eq!(
                [0, 1, 2, 3].map(|i| byte_index(mode, selector, i)),
                expected
            );
            let raw = (mode as u64) << 48;
            let zero = recipe(204, raw | (255 << 20));
            assert_eq!(&zero[1..], &recipe(205, raw)[1..]);
            assert!(zero.len() < recipe(204, raw).len());
        }
        for mode in 7..=15 {
            let words = recipe(207, mode << 48);
            assert_eq!(words[1], ((mode as i32) << 8) | BadPermute as i32);
        }
    }

    #[test]
    fn high_byte_masks_write_each_flag_or_predicate_back_to_itself() {
        for (ccpr, kind, count) in [(0, Pred, 7), (1, Flag, 4)] {
            let code = recipe(211, (3 << 41) | (ccpr << 40));
            let mut written = 0;
            for (i, &word) in code.iter().enumerate() {
                if word as u8 == Copy as u8 {
                    let dest = ((word >> 8) & 255) as usize;
                    assert_eq!(code[dest - 1], (written << 8) | kind as i32);
                    assert_eq!(code[i - 1] as u8, Select as u8);
                    assert_eq!(code[i - 1] >> 24, dest as i32);
                    assert!(
                        code[..i]
                            .windows(2)
                            .any(|pair| pair == [Literal32 as i32, 1 << (24 + written)])
                    );
                    written += 1;
                }
            }
            assert_eq!(written, count);
        }
    }

    #[test]
    fn batch_offsets_and_managed_inline_arrays_cover_all_rows() {
        let mut seed = 7u64;
        let mut words = Vec::new();
        for round in 0..256 {
            words.clear();
            let mut handled = 0;
            for row in 0..=295 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let raw = match round {
                    0 => 0,
                    1 => u64::MAX,
                    _ => seed,
                };
                let start = words.len();
                plan(row, raw, 0, &mut words);
                let code = &words[start..];
                if code.is_empty() {
                    continue;
                }
                handled += 1;
                let capacity = if matches!(row, 204..=207 | 211..=213) {
                    80
                } else {
                    16
                };
                assert!(code.len() < capacity, "row {row} exceeds InlineArray");
                assert_eq!(code, recipe(row, raw));
            }
            assert_eq!(handled, 38);
        }
    }
}
