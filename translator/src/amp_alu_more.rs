// SPDX-License-Identifier: MIT
//! Ampere moves, predicates and constant loads derived from
//! InstEmitAmpereAlu.cs, copyright (c) Ryujinx Team and Contributors
//! and copyright (c) 2026 seedds. Runtime-only layout and binding
//! information is resolved by the shared ALU reader at emission time.

use super::{ADD, AND, Alu, EXTRACT_S, LSR, SECOND_RESULT, SET_REG, SHL, UNIFORM};

const LOGICAL_MOVE: i32 = -36;
const CHECK_STAGE: i32 = -37;
const PIXEL_INPUT: i32 = -38;
const UNIFORM_REG: i32 = -39;
const REMAP_BANK: i32 = -40;
const RUNTIME_BANKS: i32 = -41;
const LOAD_WORD: i32 = -42;
const LOAD_BINDLESS: i32 = -43;
const DECODE_SOURCES: i32 = -51;

const BAD_SIZE: i32 = 27;
const BAD_BINDLESS: i32 = 28;
const BAD_ADDRESS_MODE: i32 = 29;
const BAD_GUARD: i32 = 30;
const BAD_PIXEL: i32 = 31;

const RZ: i32 = 255;
const URZ: i32 = 63;

pub(super) fn plan(op: i32, lo: u64, hi: u64, words: &mut Vec<i32>) {
    let flags = match op {
        0x882 | 0xc82 | 0xab9 | 0xabb => UNIFORM,
        0x203 | 0x803 | 0x80d | 0x925 | 0x582 | 0xb82 => 0,
        _ if op & 0x1ff == 2 => 0,
        _ => return,
    };
    let a = Alu::with_flags(lo, hi, flags, words);
    match op {
        0x203 | 0x803 => {
            let src = a.reg(a.field(24, 8));
            let mask = if op == 0x803 {
                a.c(a.field(32, 32))
            } else {
                a.reg(a.field(32, 8))
            };
            crate::conversion_more::p2r(&a, src, mask, a.field(76, 2));
        }
        0x80d => a.guard_cull(),
        0x925 => a.covered_pixel(),
        0x582 | 0xb82 | 0xab9 | 0xabb => a.load_constant(op),
        _ => {
            // A logical or rodata move short circuits even an invalid source
            // form. Delay decoding the ordinary fallback until that lookup.
            a.emit(LOGICAL_MOVE, a.rd());
            let src = match op {
                0x882 => a.c(a.field(32, 32)),
                0xc82 => a.emit(UNIFORM_REG, a.field(32, 6)),
                _ => {
                    a.emit(DECODE_SOURCES, 0);
                    a.get(1)
                }
            };
            a.set(src);
        }
    }
}

impl Alu<'_> {
    fn guard_cull(&self) {
        if self.field(84, 6) != 63 {
            return self.fail(BAD_GUARD);
        }
        if self.field(81, 3) == 7 {
            return;
        }
        if self.field(32, 32) != i32::MIN || self.field(76, 3) != 6 {
            return self.fail(BAD_GUARD);
        }
        // Leave clipping to the host. This inferred instruction only applies
        // to vertex shaders, so check the live stage before writing anything.
        self.emit(CHECK_STAGE, BAD_GUARD);
        self.set_pred(81, self.c(0));
    }

    fn covered_pixel(&self) {
        let form = self.field(78, 3);
        if !matches!(form, 1 | 3) || self.field(81, 3) != 7 || self.field(24, 24) != 0 {
            return self.fail(BAD_PIXEL);
        }
        self.emit(CHECK_STAGE, BAD_PIXEL);
        let input = self.emit(PIXEL_INPUT, form);
        self.set(if form == 3 {
            input
        } else {
            self.select(input, self.c(0), self.c(1))
        });
    }

    fn small_int(&self, size: i32, bit: i32, value: i32) -> i32 {
        let value = self.bin(LSR, value, bit);
        let width = if size < 2 { 8 } else { 16 };
        if size & 1 == 0 {
            self.bin(AND, value, self.c((1 << width) - 1))
        } else {
            self.ternary(EXTRACT_S, value, self.c(0), self.c(width))
        }
    }

    fn subword(&self, size: i32, addr: i32, value: i32) -> i32 {
        if size >= 4 {
            return value;
        }
        let bit = self.bin(SHL, self.bin(AND, addr, self.c(3)), self.c(3));
        self.small_int(size, bit, value)
    }

    fn bindless(&self, index: i32, offset: i32) -> i32 {
        // The adjusted offset needs 17 signed bits when the second word
        // crosses 32767. Leave 18, reserving 6 for URa and 8 for the slot.
        self.emit(LOAD_BINDLESS, index | self.field(24, 6) << 8 | offset << 14)
    }

    fn uniform_bindless(&self, size: i32, offset: i32) {
        if size > 5 {
            return self.fail(BAD_SIZE);
        }
        let rd = self.rd();
        if rd == URZ {
            return;
        }
        // Capture both words before writing either. A destination can
        // overlap the uniform register pair that holds the buffer handle.
        let mut low = self.bindless(self.c(0), offset & !3);
        let high = (size == 5 && rd + 1 < URZ).then(|| self.bindless(self.c(0), (offset & !3) + 4));
        if size < 4 {
            low = self.small_int(size, self.c((offset & 3) * 8), low);
        }
        self.set(low);
        if let Some(high) = high {
            self.bin(SET_REG, high, rd + 1);
        }
    }

    fn indexed_bindless(&self, size: i32, offset: i32) {
        if !self.bit(91) || size > 5 {
            return self.fail(BAD_BINDLESS);
        }
        let addr = self.bin(ADD, self.reg(self.field(64, 8)), self.c(offset));
        let word = self.bin(AND, addr, self.c(!3));
        for k in 0..self.word_count(size) {
            let value = self.bindless(self.bin(ADD, word, self.c(4 * k)), 0);
            self.bin(SET_REG, self.subword(size, addr, value), self.rd() + k);
        }
    }

    fn word_count(&self, size: i32) -> i32 {
        let zero = if self.uniform { URZ } else { RZ };
        (zero - self.rd()).min(if size == 5 { 2 } else { 1 })
    }

    fn load_constant(&self, op: i32) {
        let size = self.field(73, 3);
        let offset = self.field(38, 16);
        let signed = i32::from(offset as i16);
        if op == 0x582 {
            return self.indexed_bindless(size, signed);
        }
        if op == 0xab9 && self.bit(91) {
            return self.uniform_bindless(size, signed);
        }
        let mode = self.field(78, 2);
        if op == 0xb82 && (self.bit(91) || mode == 1) {
            return self.fail(BAD_ADDRESS_MODE);
        }
        let bank = self.field(54, 5);
        let ra = self.field(24, 8);
        let (slot, index, displacement) = if op == 0xb82 && mode != 0 {
            // IS / ISL split the source into the bank increment and a
            // byte offset. Restrict dynamic selection to reachable banks.
            let src = self.reg(ra);
            let slot = self.bin(ADD, self.c(bank), self.bin(LSR, src, self.c(16)));
            let index = self.bin(AND, src, self.c(65535));
            self.emit(RUNTIME_BANKS, bank);
            (slot, index, self.c(signed))
        } else if op == 0xab9 || (op == 0xb82 && ra == RZ) {
            // A fixed address is unsigned and may depend on the live c0 layout.
            let slot = self.emit(REMAP_BANK, bank << 16 | offset);
            (slot, self.c(0), self.emit(SECOND_RESULT, 0))
        } else {
            // Indexed addressing uses a signed displacement. Each extra
            // push block occupies another 256 bytes of bank 24.
            let index = if self.uniform {
                self.emit(UNIFORM_REG, ra & 63)
            } else {
                self.reg(ra)
            };
            let offset = signed + (bank - 24).max(0) * 256;
            (self.c(bank.min(24)), index, self.c(offset))
        };
        if size > 5 {
            return self.fail(BAD_SIZE);
        }
        let addr = self.bin(ADD, index, displacement);
        let word = self.bin(LSR, addr, self.c(2));
        for k in 0..self.word_count(size) {
            let value = self.bin(LOAD_WORD, slot, self.bin(ADD, word, self.c(k)));
            self.bin(SET_REG, self.subword(size, addr, value), self.rd() + k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit_amp_alu::{FAIL, GPR, IMMEDIATE, SET_PRED, SOURCE};

    fn ops(lo: u64, hi: u64) -> Vec<[i32; 2]> {
        let mut words = vec![];
        plan((lo & 4095) as i32, lo, hi, &mut words);
        words[1..].as_chunks::<2>().0.to_vec()
    }

    #[test]
    fn bindless_uniform_loads_capture_both_words_before_assigning_an_alias() {
        for rd in 0..64u64 {
            for offset in [-32768i16, -128, -5, -1, 0, 4, 32764, 32767] {
                let lo = 0xab9 | (rd << 16) | (rd << 24) | (u64::from(offset as u16) << 38);
                let ir = ops(lo, (5 << 9) | (1 << 27));
                let reads: Vec<_> = ir.iter().filter(|op| op[0] == LOAD_BINDLESS).collect();
                let writes: Vec<_> = ir.iter().filter(|op| op[0] == SET_REG).collect();
                assert_eq!(reads.len(), (63 - rd).min(2) as usize);
                assert_eq!(writes.len(), reads.len());
                for (k, (load, store)) in reads.iter().zip(writes).enumerate() {
                    assert_eq!(load[1] >> 14, (i32::from(offset) & !3) + 4 * k as i32);
                    assert_eq!((load[1] >> 8) & 63, rd as i32);
                    assert_eq!(store[1] >> 8, rd as i32 + k as i32);
                }
                if let Some(first) = ir.iter().position(|op| op[0] == SET_REG) {
                    assert!(ir[first..].iter().all(|op| op[0] == SET_REG));
                }
            }
        }
    }

    #[test]
    fn immediate_addresses_are_unsigned_and_indexed_offsets_sign_extend() {
        for bank in 0..32u64 {
            for offset in [0, 1, 3, 4, 255, 0x7fff, 0x8000, 0xffff] {
                let lo = 0xb82 | (bank << 54) | (offset << 38);
                let fixed = ops(lo | (255 << 24), 4 << 9);
                assert_eq!(fixed[0], [REMAP_BANK, ((bank << 16) | offset) as i32]);
                let indexed = ops(lo | (7 << 24), 4 << 9);
                assert_eq!(indexed[0], [GPR, 7]);
                assert_eq!(indexed[1], [IMMEDIATE, bank.min(24) as i32]);
                let displacement = i32::from(offset as i16) + bank.saturating_sub(24) as i32 * 256;
                assert_eq!(indexed[2], [IMMEDIATE, displacement]);
                let dynamic = ops(lo, (4 << 9) | (2 << 14));
                assert!(dynamic.contains(&[RUNTIME_BANKS, bank as i32]));
                assert!(dynamic.contains(&[IMMEDIATE, i32::from(offset as i16)]));
            }
        }
    }

    #[test]
    fn subword_reads_extract_signed_and_unsigned_values() {
        for size in 0..4 {
            for offset in 0..4 {
                let ir = ops(0xab9 | offset << 38, (size << 9) | (1 << 27));
                for i in 0..256u32 {
                    let word = i.wrapping_mul(0x7399_26dd);
                    let mut values = [0u32; 20];
                    let mut out = None;
                    for (idx, [op, arg]) in ir.iter().copied().enumerate() {
                        let [a, b, c, _] = arg.to_le_bytes().map(usize::from);
                        values[idx + 1] = match op {
                            IMMEDIATE => arg as u32,
                            LOAD_BINDLESS => word,
                            LSR => values[a] >> values[b],
                            AND => values[a] & values[b],
                            EXTRACT_S => {
                                let shift = 32 - values[c];
                                (((values[a] >> values[b]) << shift) as i32 >> shift) as u32
                            }
                            SET_REG => {
                                out = Some(values[a]);
                                0
                            }
                            _ => panic!("unexpected operation {op}"),
                        };
                    }
                    let slice = word >> (8 * offset);
                    let expected = match size {
                        0 => u32::from(slice as u8),
                        1 => i32::from(slice as i8) as u32,
                        2 => u32::from(slice as u16),
                        _ => i32::from(slice as i16) as u32,
                    };
                    assert_eq!(out, Some(expected));
                }
            }
        }
    }

    #[test]
    fn move_metadata_precedes_decoding_and_stage_checks_precede_outputs() {
        for rd in 0..256 {
            let ir = ops(0x002 | (rd << 16), 0);
            assert_eq!(
                &ir[..3],
                &[[LOGICAL_MOVE, rd as i32], [DECODE_SOURCES, 0], [SOURCE, 1]]
            );
            let invalid = ops(0x925 | (rd << 16), 0);
            assert_eq!(invalid, [[FAIL, BAD_PIXEL]]);
            let valid = ops(0x925 | (rd << 16), (7 << 17) | (3 << 14));
            assert_eq!(&valid[..2], &[[CHECK_STAGE, BAD_PIXEL], [PIXEL_INPUT, 3]]);
            let guard = ops(0x80d | (1 << 63), (63 << 20) | ((rd & 7) << 17) | (6 << 12));
            if rd & 7 == 7 {
                assert!(guard.is_empty());
            } else {
                assert_eq!(guard[0], [CHECK_STAGE, BAD_GUARD]);
                assert_eq!(guard[2][0], SET_PRED);
            }
        }
    }
}
