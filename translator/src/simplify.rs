// SPDX-License-Identifier: MIT
//! IR simplifications from Ryujinx.Graphics.Shader
//! Translation/Optimizations/Simplification.cs, including nxnative's ordered
//! self-comparisons. Copyright (c) Ryujinx Team and Contributors.
//!
//! Folding, dead-code elimination and propagation can all change the next
//! operation. Compile the rules once, then let the IR walker index them
//! with the current operand facts. No speculative reads or per-op FFI.

// Instruction.cs is pinned by the installer. Integer, FP32 and FP64 opcodes
// occupy separate banks. No rule uses a base opcode above 127.
const BASES: usize = 128;
const WIDTH: usize = 64;
const SIZE: usize = 3 * BASES * WIDTH;
const ADD: usize = 2;
const AND: usize = 20;
const XOR: usize = 21;
const NOT: usize = 22;
const OR: usize = 23;
const EQ: usize = 32;
const GT: usize = 33;
const GE: usize = 34;
const LT: usize = 37;
const LE: usize = 38;
const NE: usize = 41;
const SELECT: usize = 42;
const DIVIDE: usize = 58;
const MULTIPLY: usize = 95;
const SHIFT_LEFT: usize = 104;
const SHIFT_RIGHT_S32: usize = 105;
const SHIFT_RIGHT_U32: usize = 106;
const SUBTRACT: usize = 114;

// First byte specifies which inputs to read, avoiding graph walks for
// ordinary arithmetic. Remaining bytes select a rewrite by fact index.
#[repr(u8)]
enum Probe {
    Pair = 1,
    Condition,
    Complement,
    BooleanPair,
    XorPair,
    SameFloat,
}

#[repr(u8)]
enum Action {
    Keep,
    CopyX,
    CopyY,
    CopyZ,
    Zero,
    Ones,
    CopyInner,
    Swap,
    OrderedFalse,
    NotNan,
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Input {
    Other,
    Ones,
    Zero,
    One,
    Literal,
    Boolean,
}
const INPUTS: [Input; 6] = [
    Input::Other,
    Input::Ones,
    Input::Zero,
    Input::One,
    Input::Literal,
    Input::Boolean,
];

fn binary(inst: usize, x: Input, y: Input) -> Action {
    use Action::{CopyX, CopyY, Keep};
    use Input::{Boolean, One, Ones, Zero};
    match inst {
        // Preserve the original identity tests before the absorbing value:
        // copying an existing operand differs from synthesizing a constant.
        AND if x == Ones => CopyY,
        AND if y == Ones => CopyX,
        AND if x == Zero || y == Zero => Action::Zero,
        ADD | XOR | OR if x == Zero => CopyY,
        ADD | XOR | OR | SHIFT_LEFT | SHIFT_RIGHT_S32 | SHIFT_RIGHT_U32 | SUBTRACT if y == Zero => {
            CopyX
        }
        OR if x == Ones || y == Ones => Action::Ones,
        MULTIPLY if x == One => CopyY,
        MULTIPLY | DIVIDE if y == One => CopyX,
        NE if x == Boolean && y == Zero => CopyX,
        NE if x == Zero && y == Boolean => CopyY,
        _ => Keep,
    }
}

pub(crate) fn compile(bank: usize, inst: usize, row: &mut [u8; WIDTH]) {
    use Action::{CopyInner, CopyY, CopyZ, Keep, NotNan, OrderedFalse, Swap};
    if bank != 0 {
        let action = match inst {
            NE | LT | GT => OrderedFalse,
            EQ | LE | GE => NotNan,
            _ => return,
        };
        row[0] = Probe::SameFloat as u8;
        row[2] = action as u8;
        return;
    }
    let probe = match inst {
        ADD | AND | OR | DIVIDE | MULTIPLY | SHIFT_LEFT | SHIFT_RIGHT_S32 | SHIFT_RIGHT_U32
        | SUBTRACT => Probe::Pair,
        SELECT => {
            row[0] = Probe::Condition as u8;
            for x in INPUTS {
                let action = match x {
                    Input::Zero => CopyZ,
                    Input::One | Input::Ones | Input::Literal => CopyY,
                    _ => Keep,
                };
                row[1 + x as usize] = action as u8;
            }
            return;
        }
        NOT => {
            row[0] = Probe::Complement as u8;
            row[2] = CopyInner as u8;
            return;
        }
        NE => Probe::BooleanPair,
        XOR => Probe::XorPair,
        _ => return,
    };
    row[0] = probe as u8;
    // For XOR the ordinary five input categories use keys 0..=24.
    // Two XOR producers instead supply four independent SSA facts.
    let n = if inst == NE { 6 } else { 5 };
    for &x in &INPUTS[..n] {
        for &y in &INPUTS[..n] {
            row[1 + x as usize * n + y as usize] = binary(inst, x, y) as u8;
        }
    }
    if inst == XOR {
        const DISTINCT: usize = 1;
        const READS_TEMP: usize = 2;
        const SAME_RHS: usize = 4;
        const TWO_USES: usize = 8;
        row[1 + 32 + (DISTINCT | READS_TEMP | SAME_RHS | TWO_USES)] = Swap as u8;
    }
}

/// Initialize the immutable shader simplification table once per translator.
///
/// # Safety
/// For the exact table size, a non-null `table` must point to `capacity`
/// initialized bytes exclusively borrowed until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_simplify_table(table: *mut u8, capacity: i32) -> i32 {
    if table.is_null() || capacity != SIZE as i32 {
        return -1;
    }
    // SAFETY: The bridge pins a dedicated byte array for initialization.
    let table = unsafe { std::slice::from_raw_parts_mut(table, SIZE) };
    table.fill(0);
    for (index, row) in table.as_chunks_mut::<WIDTH>().0.iter_mut().enumerate() {
        compile(index / BASES, index % BASES, row);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(table: &mut [u8]) -> i32 {
        // SAFETY: The caller exclusively borrows this initialized slice.
        unsafe { feo_ryu_simplify_table(table.as_mut_ptr(), table.len() as i32) }
    }

    #[test]
    fn managed_instruction_stream() {
        let mut table = vec![0xff; SIZE];
        assert_eq!(build(&mut table), 0);

        // Recorded from the pinned Simplification.RunPass on arm64. For
        // each opcode map the observed graph edits to action bytes by
        // source identity, inserted IsNan, producer edits and return flag.
        // Inputs 0..7: local, 0, 1, -1, other constant, comparison,
        // bitwise complement, constant-buffer word. Bit 6 aliases FP
        // operands. Bit 7 varies constants and producer instructions.
        let expected = [0x343c2955, 0xe413bce5, 0xe413bce5, 0x6589ddc5];
        for (bank, digest) in expected.into_iter().enumerate() {
            let mut result = 2166136261u32;
            for code in 0..144 {
                for seed in 0..256 {
                    let x = seed & 7;
                    let y = (seed >> 3) & 7;
                    let kind = |i: usize| [0, 2, 3, 1, 4, 0, 0, 0][i];
                    let boolean = |i| if i == 5 { i } else { kind(i) };
                    let action = if code >= BASES || bank >= 3 {
                        0
                    } else {
                        let offset = (bank * BASES + code) * WIDTH;
                        let row = &table[offset..offset + WIDTH];
                        let key = match row[0] {
                            0 => 0,
                            1 | 5 => kind(x) * 5 + kind(y),
                            2 => kind(x),
                            3 => usize::from(x == 6),
                            4 => boolean(x) * 6 + boolean(y),
                            6 => usize::from(seed & 64 != 0 || (x == y && matches!(x, 1..=4 | 7))),
                            _ => panic!("unknown simplification probe"),
                        };
                        row[1 + key]
                    };
                    result = (result ^ u32::from(action)).wrapping_mul(16777619);
                }
            }
            assert_eq!(result, digest, "bank {bank}");
        }
    }

    #[test]
    fn xor_swap_requires_all_four_ssa_facts() {
        let mut table = vec![0xff; SIZE];
        assert_eq!(build(&mut table), 0);
        for facts in 0..16 {
            let edit = table[XOR * WIDTH + 1 + 32 + facts];
            assert_eq!(edit, if facts == 15 { 7 } else { 0 });
        }
    }

    #[test]
    fn rejects_wrong_size_without_touching_output() {
        let mut table = vec![0x55; SIZE + 1];
        assert_eq!(build(&mut table), -1);
        assert_eq!(build(&mut table[..SIZE - 1]), -1);
        assert_eq!(build(&mut []), -1);
        // SAFETY: Null is rejected before any memory access.
        assert_eq!(
            unsafe { feo_ryu_simplify_table(std::ptr::null_mut(), SIZE as i32) },
            -1
        );
        assert!(table.iter().all(|&byte| byte == 0x55));
    }
}
