// SPDX-License-Identifier: MIT
//! Lower Maxwell and Ampere memory operations into a shared IR stream.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit{Memory,Attribute}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

// The header names the returned operand (0 for no result). Slots 1..3
// are arguments supplied by the caller. Subsequent slots are word offsets
// plus three, making an instruction and its operands fit in one word.
// Register and literal definitions preserve identity when reused.
pub(crate) struct MemoryPlan<'a> {
    words: &'a mut Vec<i32>,
    start: usize,
}

pub(crate) const FP32: i32 = 1 << 16;
pub(crate) const ADD: i32 = 2;
pub(crate) const AND: i32 = 20;
pub(crate) const SHL: i32 = 104;
pub(crate) const ASR: i32 = 105;
pub(crate) const LSR: i32 = 106;
pub(crate) const COPY: i32 = 53;

impl<'a> MemoryPlan<'a> {
    pub(crate) fn new(words: &'a mut Vec<i32>) -> Self {
        let start = words.len();
        words.push(0);
        Self { words, start }
    }

    pub(crate) fn finish(self, result: i32) {
        self.words[self.start] = result;
    }

    // Positive IR instructions use the low seven bits with bit 7 for the
    // F32 variants used here. The remaining tags 160..188 denote operand,
    // binding, resource and stage actions consumed by ReplayMemory.
    pub(crate) fn op(&mut self, opcode: i32, a: i32, b: i32, c: i32) -> i32 {
        let tag = if opcode & FP32 != 0 {
            (opcode & 127) | 128
        } else {
            opcode
        };
        let id = (self.words.len() - self.start) as i32 + 3;
        self.words.push(tag | a << 8 | b << 16 | c << 24);
        id
    }

    // Plans distinguish GPR, uniform, predicate and uniform predicate.
    // Keep 16 bits for the index so the last vector may extend past RZ.
    pub(crate) fn reg(&mut self, index: i32, file: i32) -> i32 {
        let kind = match file {
            1 => 3, // uniform
            2 => 2, // predicate
            3 => 4, // uniform predicate
            _ => 1, // GPR
        };
        self.op(160, kind, index, 0)
    }

    pub(crate) fn imm(&mut self, value: i32) -> i32 {
        if (-0x800000..0x800000).contains(&value) {
            self.op(161, value, 0, 0)
        } else {
            self.extra(162, 0, 0, 0, value)
        }
    }

    pub(crate) fn extra(&mut self, tag: i32, a: i32, b: i32, c: i32, data: i32) -> i32 {
        let id = self.op(tag, a, b, c);
        self.words.push(data);
        id
    }

    pub(crate) fn copy(&mut self, dest: i32, value: i32) {
        self.op(163, dest, value, 0);
    }

    pub(crate) fn group(&mut self, kind: i32, width: i32, coherent: bool) {
        self.op(164, kind, width, coherent as i32);
    }

    pub(crate) fn load(&mut self, lo: i32, hi: i32) -> i32 {
        self.op(165, lo, hi, 0)
    }

    pub(crate) fn store(&mut self, lo: i32, hi: i32, value: i32) {
        self.op(165, lo, hi, value);
    }

    pub(crate) fn label(&mut self) -> i32 {
        self.op(166, 0, 0, 0)
    }

    pub(crate) fn mark(&mut self, label: i32) {
        self.op(167, label, 0, 0);
    }

    pub(crate) fn branch(&mut self, label: i32, test: i32, if_true: bool) {
        self.op(168, label, test, if_true as i32);
    }

    pub(crate) fn shared_id(&mut self) -> i32 {
        self.op(169, 0, 0, 0)
    }

    pub(crate) fn cas(&mut self, lo: i32, hi: i32, expected: i32, value: i32) -> i32 {
        self.extra(5, lo, hi, expected, value)
    }

    pub(crate) fn patch_store(&mut self, io: i32, a: i32, b: i32, value: i32) {
        self.extra(170, a, b, value, io);
    }

    // One conditional store per output location. The managed side expands
    // the compare and label pair to keep an entire patch inside one frame.
    pub(crate) fn patch_case(
        &mut self,
        location: i32,
        component: i32,
        value: i32,
        end: i32,
        index: i32,
    ) {
        self.extra(175, location, component, value, end | (index << 8));
    }
    pub(crate) fn user_input(&mut self, loc: i32, comp: i32) -> i32 {
        self.op(171, loc, comp, 0)
    }

    pub(crate) fn atomic(
        &mut self,
        kind: i32,
        lo: i32,
        hi: i32,
        value: i32,
        op: i32,
        size: i32,
    ) -> i32 {
        self.group(kind, 0, false);
        let instruction = match (op, size) {
            (0, 0 | 1) => 3, // add
            (0, 3 | 4) => return self.atomic_float(lo, hi, value, size == 4),
            (1, 1) => 6, // signed min
            (1, 0) => 7,
            (2, 1) => 8, // signed max
            (2, 0) => 9,
            (5, 0 | 1) => 4,  // and
            (6, 0 | 1) => 10, // or
            (7, 0 | 1) => 12, // xor
            (8, 0 | 1) => 11, // exchange
            (0..=2 | 5..=8, _) => return self.op(172, 0, size, 0),
            _ => return self.op(172, 1, op, 0),
        };
        self.op(instruction, lo, hi, value)
    }

    // Float add is a compare-and-swap loop. For half pairs, unpack the
    // addend before the loop, add each half in f32 and round on packing.
    fn atomic_float(&mut self, lo: i32, hi: i32, value: i32, pair: bool) -> i32 {
        let (a, b) = if pair {
            (self.op(173, value, 0, 0), self.op(173, value, 1, 0))
        } else {
            (value, 0)
        };
        let retry = self.label();
        self.mark(retry);
        let old = self.load(lo, hi);
        let sum = if pair {
            let x = self.op(173, old, 0, 0);
            let x = self.op(FP32 | ADD, x, a, 0);
            let y = self.op(173, old, 1, 0);
            let y = self.op(FP32 | ADD, y, b, 0);
            self.op(100, x, y, 0)
        } else {
            self.op(FP32 | ADD, old, value, 0)
        };
        let found = self.cas(lo, hi, old, sum);
        let changed = self.op(41, found, old, 0);
        self.branch(retry, changed, true);
        found
    }

    pub(crate) fn binary_imm(&mut self, op: i32, source: i32, imm: i32) -> i32 {
        let rhs = self.imm(imm);
        self.op(op, source, rhs, 0)
    }

    pub(crate) fn bit_offset(&mut self, address: i32) -> i32 {
        let byte = self.binary_imm(AND, address, 3);
        self.binary_imm(SHL, byte, 3)
    }

    pub(crate) fn extract(&mut self, size: i32, bit: i32, value: i32) -> i32 {
        if size >= 4 {
            return value;
        }
        let shifted = self.op(LSR, value, bit, 0);
        let width = if size < 2 { 8 } else { 16 };
        if size & 1 == 0 {
            self.binary_imm(AND, shifted, (1 << width) - 1)
        } else {
            let zero = self.imm(0);
            let bits = self.imm(width);
            self.op(16, shifted, zero, bits)
        }
    }

    pub(crate) fn local(
        &mut self,
        shared: bool,
        store: bool,
        size: i32,
        rd: i32,
        offset: i32,
        src: i32,
    ) {
        if size > 6 {
            self.op(172, if store { 3 } else { 2 }, size, 0);
            return;
        }
        let kind = match (shared, store, size) {
            (false, _, _) => 7,
            (true, true, 0 | 1) => 9,
            (true, true, 2 | 3) => 10,
            _ => 8,
        };
        let base = self.op(COPY, src, 0, 0);
        self.group(kind, 0, false);
        for (reg, disp) in lanes(rd, size, store, offset) {
            let data = self.reg(reg, 0);
            let address = self.binary_imm(ADD, base, disp);
            let word = self.binary_imm(LSR, address, 2);
            let bit = self.bit_offset(address);
            let id = self.op(174, shared as i32, 0, 0);
            if !store {
                let value = self.load(id, word);
                let value = self.extract(size, bit, value);
                self.copy(data, value);
            } else if shared || size >= 4 {
                self.store(id, if size < 4 { address } else { word }, data);
            } else {
                let old = self.load(id, word);
                let width = if size < 2 { 8 } else { 16 };
                let masked = self.binary_imm(AND, data, (1 << width) - 1);
                let width = self.imm(width);
                let new = self.extra(18, old, masked, bit, width);
                // Each managed load/store owns its binding operand.
                let id = self.op(174, 0, 0, 0);
                self.store(id, word, new);
            }
        }
    }
}

pub(crate) fn width(size: i32) -> i32 {
    match size {
        5 => 2,
        6 | 7 => 4,
        _ => 1,
    }
}

// Loads stop at RZ. A vector store repeats the initial source for every
// word whose register would hit or exceed RZ.
pub(crate) fn lanes(
    rd: i32,
    size: i32,
    store: bool,
    offset: i32,
) -> impl Iterator<Item = (i32, i32)> {
    let count = if store {
        width(size)
    } else {
        width(size).min(255 - rd)
    };
    (0..count).map(move |i| (if rd + i < 255 { rd + i } else { rd }, offset + 4 * i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_little_endian_slots_signed_immediates_and_full_constants() {
        let mut words = vec![71];
        let mut p = MemoryPlan::new(&mut words);
        let neg = p.imm(-8388608);
        let full = p.imm(8388608);
        let reg = p.reg(258, 0);
        let sum = p.op(ADD, neg, full, 0);
        p.copy(reg, sum);
        p.finish(sum);
        assert_eq!((neg, full, reg, sum), (4, 5, 7, 8));
        assert_eq!(
            words,
            [
                71,
                8,
                161 | i32::MIN,
                162,
                8388608,
                160 | 1 << 8 | 258 << 16,
                ADD | 4 << 8 | 5 << 16,
                163 | 7 << 8 | 8 << 16
            ]
        );
    }

    #[test]
    fn patch_store_commands_fit_the_managed_operand_frame() {
        let mut words = vec![];
        let mut p = MemoryPlan::new(&mut words);
        let end = p.label();
        let v = p.user_input(95, 3);
        p.patch_store(34, 1, 0, v);
        for index in 0..31 {
            p.patch_case(1, 2, v, end, index);
        }
        p.mark(end);
        p.finish(0);
        assert_eq!(words.len(), 68);
        assert_eq!(words[66], 30 << 8 | end);
        assert_eq!(words[67], 167 | end << 8);
    }
}
