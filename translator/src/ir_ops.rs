// SPDX-License-Identifier: MIT
//! Shader IR operation lowering and operand encoding from Ryujinx.Graphics.Shader/
//! IntermediateRepresentation/{Operation,Operand,OperandHelper}.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

// Instruction.cs distinguishes flagged arithmetic from explicit conversion
// opcodes. Only a pure FP64 flag can be narrowed. The instruction traits
// table calls this at compile time, avoiding a native call per operation.
pub(crate) const fn lower_double(op: i32) -> i32 {
    const MASK: i32 = 0xffff;
    const FP32: i32 = 1 << 16;
    const FP64: i32 = 1 << 17;
    if op & !MASK == FP64 {
        return (op & MASK) | FP32;
    }
    match op {
        43 | 44 => 53, // FP32 ↔ FP64 becomes Copy
        47 => 45,      // FP64 to S32
        48 => 46,      // FP64 to U32
        50 => 49,      // S32 to FP64
        52 => 51,      // U32 to FP64
        _ => op,
    }
}

// Low word = Operand.Value, high word = OperandType. Preserve the raw
// register constructor used by the emitters, even for reserved registers.
// Only OperandHelper.Register folds reads of RZ, URZ, PT and UPT.
#[unsafe(no_mangle)]
pub extern "C" fn feo_ryu_ir_register(index: i32, kind: i32, fold: i32) -> i64 {
    const CONSTANT: i64 = 1 << 32;
    const REGISTER: i64 = 5 << 32;
    const GPR: i32 = 1;
    const PREDICATE: i32 = 2;
    const UNIFORM: i32 = 3;
    const UNIFORM_PREDICATE: i32 = 4;
    if fold != 0 {
        match (kind, index) {
            (GPR, 255) | (UNIFORM, 63) => return CONSTANT,
            (PREDICATE | UNIFORM_PREDICATE, 7) => return CONSTANT | i64::from(u32::MAX),
            _ => {}
        }
    }
    // The pinned encoder ORs the full index, including out-of-range bits.
    REGISTER | i64::from(((kind << 24) | index) as u32)
}

// All 32 bits of a valid constant buffer operand may be set. Widen before
// testing the error sentinel so c31[134217727] remains a legal operand.
#[unsafe(no_mangle)]
pub extern "C" fn feo_ryu_ir_cbuf(slot: i32, offset: i32) -> i64 {
    if slot as u32 > 31 || offset as u32 >= 1 << 27 {
        return -1;
    }
    i64::from(((slot as u32) << 27) | offset as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrowing_distinguishes_flagged_ops_and_conversions() {
        for op in 0..=0xffff {
            let lowered = match op {
                43 | 44 => 53,
                47 | 48 => op - 2,
                50 | 52 => op - 1,
                _ => op,
            };
            assert_eq!(lower_double(op), lowered);
            assert_eq!(lower_double(0x20000 | op), 0x10000 | op);
            for flags in [0x10000, 0x30000, 0x60000, i32::MIN] {
                assert_eq!(lower_double(flags | op), flags | op);
            }
        }
    }

    #[test]
    fn register_reads_do_not_alias_high_bits_or_unknown_banks() {
        for bank in -1..=6 {
            for index in -1..=256 {
                let raw = feo_ryu_ir_register(index, bank, 0);
                assert_eq!(raw >> 32, 5);
                assert_eq!(raw as i32, bank << 24 | index);
                let folded = feo_ryu_ir_register(index, bank, 1);
                match (bank, index) {
                    (1, 255) | (3, 63) => assert_eq!(folded, 0x1_0000_0000),
                    (2 | 4, 7) => assert_eq!(folded, 0x1_ffff_ffff),
                    _ => assert_eq!(folded, raw),
                }
            }
        }
        assert_eq!(feo_ryu_ir_register(0x10000ff, 1, 1), 0x5_0100_00ff);
        assert_eq!(feo_ryu_ir_register(7, 258, 1), 0x5_0200_0007);
    }

    #[test]
    fn constant_buffer_rejects_overflow_without_losing_the_last_word() {
        let limit = 1 << 27;
        for slot in 0..32 {
            for word in [0, 1, 255, limit - 1] {
                let packed = feo_ryu_ir_cbuf(slot, word);
                assert_eq!(packed >> 27, i64::from(slot));
                assert_eq!(packed as i32 & (limit - 1), word);
            }
            for word in [-1, limit, i32::MIN, i32::MAX] {
                assert_eq!(feo_ryu_ir_cbuf(slot, word), -1);
            }
        }
        for slot in [-1, 32, i32::MIN, i32::MAX] {
            assert_eq!(feo_ryu_ir_cbuf(slot, 0), -1);
        }
    }
}
