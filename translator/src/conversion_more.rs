// SPDX-License-Identifier: MIT
//! Ampere lowering adapted from Ryujinx.Graphics.Shader's InstEmitConversion,
//! InstEmitPredicate and InstEmitAmpereAlu. Copyright (c) Ryujinx Team and
//! Contributors and copyright (c) 2026 seedds.
//!
//! The ALU planner resolves the opcode form, checks widths and emits sources
//! first. Continue in its one-based slot namespace so later rounding fixes
//! can still refer to the original operand and its assignment links.

use crate::emit_amp_alu::{Alu, READ_PRED, SET_DOUBLE, SOURCE_MODIFIERS};

// Pinned IntermediateRepresentation/Instruction.cs.
const EXTRACT_S: i32 = 16;
const EXTRACT_U: i32 = 17;
const AND: i32 = 20;
const NOT: i32 = 22;
const OR: i32 = 23;
const CEIL: i32 = 28;
const CLAMP_S: i32 = 29;
const CLAMP_U: i32 = 30;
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
const PACK_DOUBLE: i32 = 99;
const PACK_HALF: i32 = 100;
const ROUND: i32 = 103;
const SHL: i32 = 104;
const TRUNC: i32 = 119;
const FP32: i32 = 1 << 16;
const FP64: i32 = 1 << 17;

fn write_float(alu: &Alu<'_>, value: i32, dst: i32) {
    match dst {
        1 => alu.set(alu.bin(PACK_HALF, value, alu.c(0))),
        2 => alu.set(value),
        _ => {
            // SET_DOUBLE writes both halves using the opcode's Rd and Rd|1.
            alu.emit(SET_DOUBLE, value);
        }
    }
}

pub(crate) fn f2f(alu: &Alu<'_>, mut value: i32, src: i32, dst: i32, modifiers: bool) {
    // A half was unpacked to single precision by the caller. A double's
    // modifiers were already applied by the double source reader.
    if modifiers {
        value = alu.emit(SOURCE_MODIFIERS, value);
    }
    value = match (src, dst) {
        (2, 3) => alu.emit(F32_F64, value),
        (3, 2) => alu.emit(F64_F32, value),
        _ => value,
    };
    write_float(alu, value, dst);
}

pub(crate) fn f2i(alu: &Alu<'_>, mut value: i32, src: i32, dst: i32, rounding: i32) {
    let double = src == 3;
    let signed = dst & 4 != 0;
    let fp = if double { FP64 } else { FP32 };
    if !double {
        value = alu.emit(SOURCE_MODIFIERS, value);
    }
    let op = match rounding {
        0 => ROUND,
        1 => FLOOR,
        2 => CEIL,
        _ => TRUNC,
    };
    value = alu.emit(fp | op, value);
    if !signed {
        // Prevent an undefined negative-to-unsigned cast. Even identical
        // constant words must remain distinct IR operands in the double.
        let zero = if double {
            alu.bin(PACK_DOUBLE, alu.c(0), alu.c(0))
        } else {
            alu.c(0)
        };
        value = alu.bin(fp | MAX, value, zero);
    }
    let cast = match (double, signed) {
        (false, false) => F32_U32,
        (false, true) => F32_S32,
        (true, false) => F64_U32,
        (true, true) => F64_S32,
    };
    value = alu.emit(cast, value);
    // The ALU handles 64-bit results separately. Byte results undergo
    // the halfword clamp here and a second byte clamp at the call site.
    value = match dst {
        1 => alu.ternary(CLAMP_U, value, alu.c(0), alu.c(65535)),
        5 => alu.ternary(CLAMP_S, value, alu.c(-32768), alu.c(32767)),
        _ => value,
    };
    alu.set(value);
}

pub(crate) fn i2f(alu: &Alu<'_>, mut value: i32, src: i32, dst: i32, byte: i32) {
    let signed = src & 4 != 0;
    let size = src & 3;
    if size < 2 {
        let extract = if signed { EXTRACT_S } else { EXTRACT_U };
        value = alu.ternary(extract, value, alu.c(byte << 3), alu.c(8 << size));
    }
    let cast = match (signed, dst == 3) {
        (false, false) => U32_F32,
        (false, true) => U32_F64,
        (true, false) => S32_F32,
        (true, true) => S32_F64,
    };
    write_float(alu, alu.emit(cast, value), dst);
}

pub(crate) fn p2r(alu: &Alu<'_>, source: i32, mask: i32, byte: i32) {
    let shift = (byte & 3) << 3;
    let mask = alu.bin(AND, mask, alu.c(255));
    let mut insert = alu.c(0);
    for i in 0..7 {
        let bit = alu.select(alu.emit(READ_PRED, i), alu.c(1 << (shift + i)), alu.c(0));
        insert = alu.bin(OR, insert, bit);
    }
    let mask = alu.bin(SHL, mask, alu.c(shift));
    let preserved = alu.bin(AND, source, alu.emit(NOT, mask));
    let merged = alu.bin(OR, preserved, alu.bin(AND, insert, mask));
    alu.set(merged);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(build: impl FnOnce(&Alu<'_>)) -> Vec<[i32; 2]> {
        let mut words = vec![91, 22, -7];
        build(&Alu::with_flags(12 << 16, 0, 0, &mut words));
        assert_eq!(words[..4], [91, 22, -7, 0]);
        let (ops, tail) = words[4..].as_chunks::<2>();
        assert!(tail.is_empty());
        assert!(ops.len() < 160);
        ops.to_vec()
    }

    #[test]
    fn rounding_and_unsigned_double_clamp_preserve_distinct_zero_words() {
        for (mode, op) in [ROUND, FLOOR, CEIL, TRUNC].into_iter().enumerate() {
            let ir = packet(|a| f2i(a, a.c(5), 3, 1, mode as i32));
            assert_eq!(ir[1], [FP64 | op, 1]);
            assert_eq!(ir[2..4], [[-1, 0], [-1, 0]]);
            assert_eq!(ir[4], [PACK_DOUBLE, 3 | 4 << 8]);
            assert_eq!(ir[5], [FP64 | MAX, 2 | 5 << 8]);
            assert_eq!(ir[6], [F64_U32, 6]);
            assert_eq!(ir[9], [CLAMP_U, 7 | 8 << 8 | 9 << 16]);
            assert_eq!(ir[10], [-8, 10 | 12 << 8]);
        }
    }

    #[test]
    fn halfword_selection_and_float_destinations() {
        for byte in [0, 2, 4, 6] {
            let ir = packet(|a| i2f(a, a.c(9), 5, 3, byte));
            assert_eq!(ir[1..3], [[-1, byte * 8], [-1, 16]]);
            assert_eq!(ir[3], [EXTRACT_S, 1 | 2 << 8 | 3 << 16]);
            assert_eq!(ir[4..], [[S32_F64, 4], [SET_DOUBLE, 5]]);
        }
        let ir = packet(|a| f2f(a, a.c(7), 2, 1, true));
        assert_eq!(ir[1], [SOURCE_MODIFIERS, 1]);
        assert_eq!(ir[3], [PACK_HALF, 2 | 3 << 8]);
        let ir = packet(|a| f2f(a, a.c(7), 3, 2, false));
        assert_eq!(ir[1..], [[F64_F32, 1], [-8, 2 | 12 << 8]]);
    }

    #[test]
    fn predicate_insert_respects_all_masks_and_byte_positions() {
        let source = 0x5ca7_39e1_u32;
        for byte in 0..4 {
            for mask in 0..=255 {
                let predicates = (mask * 53 + 3) & 127;
                let ir = packet(|a| p2r(a, a.c(source as i32), a.c(mask | 0x100), byte));
                let mut values = [0_u32; 160];
                let mut result = None;
                for (index, [op, arg]) in ir.into_iter().enumerate() {
                    let [a, b, c, _] = arg.to_le_bytes().map(usize::from);
                    values[index + 1] = match op {
                        -1 => arg as u32,
                        READ_PRED => (predicates >> a) as u32 & 1,
                        AND => values[a] & values[b],
                        OR => values[a] | values[b],
                        NOT => !values[a],
                        SHL => values[a] << values[b],
                        42 => values[if values[a] != 0 { b } else { c }],
                        -8 => {
                            result = Some(values[a]);
                            0
                        }
                        _ => panic!("unexpected P2R operation {op}"),
                    };
                }
                let shift = byte * 8;
                let expected =
                    source & !((mask as u32) << shift) | ((predicates & mask) as u32) << shift;
                assert_eq!(result, Some(expected));
            }
        }
    }
}
