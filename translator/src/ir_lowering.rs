// SPDX-License-Identifier: MIT
//! StructuredIr/StructuredProgram.cs instruction lowering.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! Compile the opcode-dependent decisions once into the IR trait table.
//! Unlike masked instruction traits, lowering matches the full instruction:
//! the managed table lookup returns the all-zero plan for any flag bits.

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Statement,
    LeaveBlock,
    ByReference,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Operation,
    Forward,
    Comment,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResultType {
    Signature,
    Uses,
    TypedSelect,
    ImageFormat,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Width {
    Scalar,
    ComponentMask,
    GlobalWords,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    None,
    Read,
    Write,
}

/// Each row specifies how to lower one instruction. The managed side supplies
/// the actual object references, source types, storage and destination count.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    logical: u8,
    flow: Flow,
    source: Source,
    result: ResultType,
    width: Width,
    access: Access,
    helpers: u16,
}

const PLAIN: Plan = Plan {
    logical: 0,
    flow: Flow::Statement,
    source: Source::Operation,
    result: ResultType::Signature,
    width: Width::Scalar,
    access: Access::None,
    helpers: 0,
};

pub(super) const fn plan(code: usize) -> Plan {
    let mut row = PLAIN;
    match code {
        // Bitwise And, ExclusiveOr, Not and Or become their logical
        // equivalents when every source is a boolean AST operand.
        20..=23 => row.logical = (82 + code - 20) as u8,
        24..=26 => row.flow = Flow::LeaveBlock,
        27 => row.flow = Flow::ByReference,
        31 => row.source = Source::Comment,
        42 => row.result = ResultType::TypedSelect,
        53 => {
            row.source = Source::Forward;
            row.result = ResultType::Uses;
        }
        62 | 63 => row.helpers = 1 << 11, // FSI begin/end share one helper
        75 => {
            row.result = ResultType::ImageFormat;
            row.width = Width::ComponentMask;
        }
        79 => {
            row.access = Access::Read;
            row.width = Width::GlobalWords;
        }
        96 => row.helpers = 1 << 2, // MultiplyHighS32
        97 => row.helpers = 1 << 3, // MultiplyHighU32
        113 => row.access = Access::Write,
        115 => row.helpers = 1 << 10, // SwizzleAdd
        116 => row.width = Width::ComponentMask,
        _ => {}
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_plans() {
        // FNV-1a of the managed oracle in Instruction enum order. The last
        // two bytes of each row are the helper mask after emitting that
        // instruction into a fresh StructuredProgramContext.
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for code in 0..142 {
            let row = plan(code);
            let [low, high] = row.helpers.to_le_bytes();
            for byte in [
                row.logical,
                row.flow as u8,
                row.source as u8,
                row.result as u8,
                row.width as u8,
                row.access as u8,
                low,
                high,
            ] {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        assert_eq!(hash, 0x48dc_2753_eca5_5430);
    }

    #[test]
    fn result_modes_and_exact_opcode_matching() {
        assert_eq!(plan(53).source, Source::Forward);
        assert_eq!(plan(53).result, ResultType::Uses);
        assert_eq!(plan(42).result, ResultType::TypedSelect);
        assert_eq!(plan(75).width, plan(116).width);
        assert_eq!(plan(75).result, ResultType::ImageFormat);
        assert_eq!(plan(116).result, ResultType::Signature);
        assert_eq!(plan(79).width, Width::GlobalWords);
        assert_eq!(plan(113).width, Width::Scalar);
        for flags in [1, 2, 3, 0x8000, 0xffff] {
            for op in 0..142 {
                assert_eq!(plan(op | flags << 16), PLAIN);
            }
        }
    }
}
