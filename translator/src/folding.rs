// SPDX-License-Identifier: MIT
//! Shader constant folding, adapted from Ryujinx.Graphics.Shader
//! Translation/Optimizations/ConstantFolding.cs and Ryujinx.Common
//! Utilities/BitfieldExtensions.cs. Copyright (c) Ryujinx Team and Contributors.

// Instruction.cs numbers are pinned by the installer. The fourth operand
// holds the lane index except for a constant-buffer load.
const FP32: i32 = 1 << 16;
const ADD: i32 = 2;
const BIT_COUNT: i32 = 15;
const BITFIELD_EXTRACT_S32: i32 = 16;
const BITFIELD_EXTRACT_U32: i32 = 17;
const BITWISE_AND: i32 = 20;
const BITWISE_EXCLUSIVE_OR: i32 = 21;
const BITWISE_NOT: i32 = 22;
const BITWISE_OR: i32 = 23;
const CLAMP: i32 = 29;
const CLAMP_U32: i32 = 30;
const COMPARE_EQUAL: i32 = 32;
const COMPARE_GREATER: i32 = 33;
const COMPARE_GREATER_OR_EQUAL: i32 = 34;
const COMPARE_GREATER_OR_EQUAL_U32: i32 = 35;
const COMPARE_GREATER_U32: i32 = 36;
const COMPARE_LESS: i32 = 37;
const COMPARE_LESS_OR_EQUAL: i32 = 38;
const COMPARE_LESS_OR_EQUAL_U32: i32 = 39;
const COMPARE_LESS_U32: i32 = 40;
const COMPARE_NOT_EQUAL: i32 = 41;
const DIVIDE: i32 = 58;
const IS_NAN: i32 = 78;
const LOAD: i32 = 79;
const MAXIMUM: i32 = 89;
const MAXIMUM_U32: i32 = 90;
const MINIMUM: i32 = 92;
const MINIMUM_U32: i32 = 93;
const MULTIPLY: i32 = 95;
const NEGATE: i32 = 98;
const SHIFT_LEFT: i32 = 104;
const SHIFT_RIGHT_S32: i32 = 105;
const SHIFT_RIGHT_U32: i32 = 106;
const SUBTRACT: i32 = 114;
const UNPACK_HALF2X16: i32 = 121;

const MAX_ROWS: usize = 16;
const OVERFLOW: i32 = -1;
const INVALID_BOUNDS: i32 = -2;
const UNSUPPORTED: i32 = -3;

#[repr(C)]
pub struct Row {
    inst: i32,
    args: [i32; 4],
    // One bit per argument that names an earlier row. Overwritten by status.
    links: i32,
    result: i32,
}

fn boolean(value: bool) -> i32 {
    -i32::from(value)
}

// Widen exactly, preserving negative zero and quieting signaling NaNs as
// (float)BitConverter.UInt16BitsToHalf does.
pub(crate) fn half(bits: u16) -> i32 {
    let sign = (u32::from(bits) & 0x8000) << 16;
    let mantissa = u32::from(bits & 1023);
    let value = match bits >> 10 & 31 {
        0 => ((mantissa as f32) * (1.0 / 16777216.0)).to_bits(),
        31 => 0x7f80_0000 | (mantissa << 13) | (u32::from(mantissa != 0) << 22),
        exp => ((u32::from(exp) + 112) << 23) | (mantissa << 13),
    };
    (sign | value) as i32
}

// Rust permits multiple NaN representations for the same arithmetic
// operation. Match arm64's default payload choice even if the compiler
// swaps commutative inputs or the tests run on a different architecture.
fn arithmetic_nan(x: i32, y: i32) -> i32 {
    const QUIET: i32 = 1 << 22;
    for bits in [x, y] {
        if bits & QUIET == 0 && f32::from_bits(bits as u32).is_nan() {
            return bits | QUIET;
        }
    }
    for bits in [x, y] {
        if f32::from_bits(bits as u32).is_nan() {
            return bits;
        }
    }
    0x7fc0_0000
}

fn float(inst: i32, [x, y, z, _]: [i32; 4]) -> Result<i32, i32> {
    let [a, b, c] = [x, y, z].map(|v| f32::from_bits(v as u32));
    let value = match inst {
        ADD => a + b,
        // Math.Clamp compares bounds, then the value against each bound.
        // min/max would change NaN and signed zero behavior.
        CLAMP if b > c => return Err(INVALID_BOUNDS),
        CLAMP if a < b => b,
        CLAMP if a > c => c,
        CLAMP => a,
        COMPARE_EQUAL => return Ok(boolean(a == b)),
        COMPARE_GREATER => return Ok(boolean(a > b)),
        COMPARE_GREATER_OR_EQUAL => return Ok(boolean(a >= b)),
        COMPARE_LESS => return Ok(boolean(a < b)),
        COMPARE_LESS_OR_EQUAL => return Ok(boolean(a <= b)),
        COMPARE_NOT_EQUAL => return Ok(boolean(a != b)),
        DIVIDE => a / b,
        IS_NAN => return Ok(boolean(a.is_nan())),
        MULTIPLY => a * b,
        NEGATE => -a,
        SUBTRACT => a - b,
        _ => return Err(UNSUPPORTED),
    };
    if value.is_nan() && matches!(inst, ADD | SUBTRACT | MULTIPLY | DIVIDE) {
        return Ok(arithmetic_nan(x, y));
    }
    Ok(value.to_bits() as i32)
}

pub(crate) fn evaluate(inst: i32, args: [i32; 4]) -> Result<i32, i32> {
    if inst & FP32 != 0 || inst == IS_NAN {
        return float(inst & !FP32, args);
    }
    let [x, y, z, index] = args;
    let (a, b, c) = (x as u32, y as u32, z as u32);
    Ok(match inst {
        ADD => x.wrapping_add(y),
        BIT_COUNT => a.count_ones() as i32,
        BITFIELD_EXTRACT_S32 | BITFIELD_EXTRACT_U32 => {
            // Both shifts mask the count, including length 0 and 32.
            let shift = 32u32.wrapping_sub(c);
            let bits = (a.wrapping_shr(b) & u32::MAX.wrapping_shr(shift)) as i32;
            if inst == BITFIELD_EXTRACT_S32 {
                bits.wrapping_shl(shift).wrapping_shr(shift)
            } else {
                bits
            }
        }
        BITWISE_AND => x & y,
        BITWISE_EXCLUSIVE_OR => x ^ y,
        BITWISE_NOT => !x,
        BITWISE_OR => x | y,
        CLAMP if y > z => return Err(INVALID_BOUNDS),
        CLAMP => x.clamp(y, z),
        CLAMP_U32 if b > c => return Err(INVALID_BOUNDS),
        CLAMP_U32 => a.clamp(b, c) as i32,
        COMPARE_EQUAL => boolean(x == y),
        COMPARE_GREATER => boolean(x > y),
        COMPARE_GREATER_OR_EQUAL => boolean(x >= y),
        COMPARE_GREATER_OR_EQUAL_U32 => boolean(a >= b),
        COMPARE_GREATER_U32 => boolean(a > b),
        COMPARE_LESS => boolean(x < y),
        COMPARE_LESS_OR_EQUAL => boolean(x <= y),
        COMPARE_LESS_OR_EQUAL_U32 => boolean(a <= b),
        COMPARE_LESS_U32 => boolean(a < b),
        COMPARE_NOT_EQUAL => boolean(x != y),
        DIVIDE if y == 0 => 0,
        DIVIDE => x.checked_div(y).ok_or(OVERFLOW)?,
        LOAD => {
            // Offset in words. Outside the 64 KiB bank a bound load
            // reads literal zero. Never let a carry change the slot.
            let offset = u64::from(c) * 4 + u64::from(index as u32);
            if offset < 0x4000 { offset as i32 } else { -1 }
        }
        MAXIMUM => x.max(y),
        MAXIMUM_U32 => a.max(b) as i32,
        MINIMUM => x.min(y),
        MINIMUM_U32 => a.min(b) as i32,
        MULTIPLY => x.wrapping_mul(y),
        NEGATE => x.wrapping_neg(),
        SHIFT_LEFT => x.wrapping_shl(b),
        SHIFT_RIGHT_S32 => x.wrapping_shr(b),
        SHIFT_RIGHT_U32 => a.wrapping_shr(b) as i32,
        SUBTRACT => x.wrapping_sub(y),
        UNPACK_HALF2X16 => half((a >> ((index & 1) * 16)) as u16),
        _ => return Err(UNSUPPORTED),
    })
}

/// Evaluate a short SSA window in place. Write back the resolved arguments
/// as well as results so the caller can validate predictions after propagation.
/// Arithmetic errors are returned on the individual row. An unused operation
/// must never raise an exception simply because it was in the window.
///
/// # Safety
/// `rows` points to `count` initialized aligned records exclusively borrowed
/// for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_fold_constants(rows: *mut Row, count: i32) -> i32 {
    if rows.is_null() || !(1..=MAX_ROWS as i32).contains(&count) {
        return -1;
    }
    // SAFETY: The bridge passes a pinned inline array for this call.
    let rows = unsafe { std::slice::from_raw_parts_mut(rows, count as usize) };
    for i in 0..rows.len() {
        let (earlier, remaining) = rows.split_at_mut(i);
        let row = &mut remaining[0];
        if !(0..16).contains(&row.links) {
            return -1;
        }
        if row.links != 0 {
            for (bit, value) in row.args.iter_mut().enumerate() {
                if row.links & (1 << bit) != 0 {
                    let Some(source) = earlier.get(*value as usize) else {
                        return -1;
                    };
                    *value = source.result;
                }
            }
        }
        match evaluate(row.inst, row.args) {
            Ok(value) => {
                row.result = value;
                row.links = 0;
            }
            Err(status @ (OVERFLOW | INVALID_BOUNDS)) => {
                row.links = status;
                row.result = 0;
            }
            Err(_) => return -1,
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    // For each pinned instruction, run 4096 mixed random/edge input tuples.
    // Fold the result words in order, using the digest recorded by running
    // ConstantFolding.RunPass on the identical stream on Apple silicon.
    const EXPECTED: [(i32, u32); 47] = [
        (2, 0x0455229e),     // Add
        (15, 0xf8e6e9c4),    // BitCount
        (20, 0x012ee7f0),    // BitwiseAnd
        (21, 0x6d4396b4),    // BitwiseExclusiveOr
        (22, 0xcc050230),    // BitwiseNot
        (23, 0xda1eb495),    // BitwiseOr
        (16, 0x6a0ac023),    // BitfieldExtractS32
        (17, 0x2eac547d),    // BitfieldExtractU32
        (29, 0x403d185d),    // Clamp
        (30, 0xb8427dce),    // ClampU32
        (32, 0xce79d1ee),    // CompareEqual
        (33, 0x2a04d189),    // CompareGreater
        (34, 0x050dc4b2),    // CompareGreaterOrEqual
        (35, 0x701eedf3),    // CompareGreaterOrEqualU32
        (36, 0x9a7a8f38),    // CompareGreaterU32
        (37, 0xcae860da),    // CompareLess
        (38, 0x998230e1),    // CompareLessOrEqual
        (39, 0xbf97c310),    // CompareLessOrEqualU32
        (40, 0x29075d93),    // CompareLessU32
        (41, 0x8028afc6),    // CompareNotEqual
        (58, 0x9e1820a2),    // Divide
        (65538, 0xa434f15d), // Add, FP32
        (65565, 0x5e6be1a7), // Clamp, FP32
        (65568, 0x19708b6d), // CompareEqual, FP32
        (65569, 0x7076474c), // CompareGreater, FP32
        (65570, 0xfd46cb40), // CompareGreaterOrEqual, FP32
        (65573, 0xe299249a), // CompareLess, FP32
        (65574, 0xd6c12a16), // CompareLessOrEqual, FP32
        (65577, 0x169f6201), // CompareNotEqual, FP32
        (65594, 0x78433eb6), // Divide, FP32
        (65631, 0xe6e22cd4), // Multiply, FP32
        (65634, 0xeaf9116c), // Negate, FP32
        (65650, 0x680d554d), // Subtract, FP32
        (78, 0x747c15e7),    // IsNan
        (65614, 0x747c15e7), // IsNan, FP32
        (79, 0x4e1fa932),    // Load
        (89, 0x3388a80d),    // Maximum
        (90, 0xdb25cce3),    // MaximumU32
        (92, 0x98c83cec),    // Minimum
        (93, 0xccc07ef6),    // MinimumU32
        (95, 0x61f6afe6),    // Multiply
        (98, 0x0102465e),    // Negate
        (104, 0x7db3e272),   // ShiftLeft
        (105, 0x395ef62d),   // ShiftRightS32
        (106, 0x5439c82f),   // ShiftRightU32
        (114, 0x445e00a2),   // Subtract
        (121, 0xba81ddc5),   // UnpackHalf2x16
    ];

    fn next(state: &mut u32) -> i32 {
        const EDGE: [u32; 24] = [
            0,
            1,
            31,
            32,
            33,
            u32::MAX,
            0x8000_0000,
            0x7fff_ffff,
            0x3f80_0000,
            0x7f80_0000,
            0xff80_0000,
            0x7f80_0001,
            0xff80_0001,
            0x7fc0_cafe,
            0xffc0_beef,
            1,
            0x007f_ffff,
            0x7f7f_ffff,
            0x3fff,
            4096,
            4095,
            0x4000,
            0xffff_ffe0,
            42,
        ];
        *state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        if *state & 0x10000 != 0 {
            EDGE[(*state as usize >> 17) % EDGE.len()] as i32
        } else {
            *state as i32
        }
    }

    fn run(rows: &mut [Row]) -> i32 {
        // SAFETY: The test borrows a unique slice for this synchronous call.
        unsafe { feo_ryu_fold_constants(rows.as_mut_ptr(), rows.len() as i32) }
    }

    #[test]
    fn matches_arm64_managed_result_words() {
        assert_eq!(size_of::<Row>(), 28);
        assert_eq!(align_of::<Row>(), 4);
        for (inst, expected) in EXPECTED {
            let mut state = 0x12345678;
            let mut digest = 2166136261u32;
            for _ in 0..256 {
                let mut rows: [Row; 16] = std::array::from_fn(|_| Row {
                    inst,
                    args: {
                        let mut args = std::array::from_fn(|_| next(&mut state));
                        if inst == LOAD {
                            args[0] = 42; // bound slot
                            args[1] = 0;
                        }
                        args
                    },
                    links: 0,
                    result: 0,
                });
                assert_eq!(run(&mut rows), 0);
                for row in rows {
                    let value = match row.links {
                        OVERFLOW => 0xdeadc0de,
                        INVALID_BOUNDS => 0xcafebabe,
                        0 => row.result as u32,
                        _ => panic!("invalid row status"),
                    };
                    digest = (digest ^ value).wrapping_mul(16777619);
                }
            }
            assert_eq!(digest, expected, "instruction {inst}");
        }
    }

    fn row(inst: i32, args: [i32; 4], links: i32) -> Row {
        Row {
            inst,
            args,
            links,
            result: 0,
        }
    }

    #[test]
    fn linked_operands_are_revalidated_by_value() {
        for seed in -128i32..128 {
            let mut rows = [
                row(ADD, [seed, 31, 0, 0], 0),
                row(MULTIPLY, [0, 0, 0, 0], 3),
                row(SUBTRACT, [1, 0, 0, 0], 3),
                row(LOAD, [0, 0, 2, 1], 13),
                row(DIVIDE, [i32::MIN, -1, 0, 0], 0),
                row(CLAMP, [0, 1, -1, 0], 0),
                row(CLAMP_U32, [0, -1, 1, 0], 0),
                row(DIVIDE, [1, 0, 0, 0], 0),
            ];
            assert_eq!(run(&mut rows), 0);
            let a = seed + 31;
            assert_eq!(rows[1].args, [a, a, 0, 0]);
            assert_eq!(rows[2].args, [a * a, a, 0, 0]);
            let diff = a * a - a;
            assert_eq!(rows[3].args, [a, 0, diff, a * a]);
            let offset = 4 * diff + a * a;
            assert_eq!(rows[3].result, if offset < 16384 { offset } else { -1 });
            assert_eq!(rows[4].links, OVERFLOW);
            assert_eq!(rows[5].links, INVALID_BOUNDS);
            assert_eq!(rows[6].links, INVALID_BOUNDS);
            assert_eq!(rows[7].result, 0);
        }
    }

    #[test]
    fn reject_invalid_abi_inputs() {
        assert_eq!(run(&mut []), -1);
        assert_eq!(run(&mut [row(ADD, [0; 4], 1)]), -1);
        assert_eq!(run(&mut [row(ADD, [0; 4], 16)]), -1);
        assert_eq!(run(&mut [row(0, [0; 4], 0)]), -1);
        assert_eq!(run(&mut [row(ADD, [0; 4], 0), row(ADD, [-1; 4], 1)]), -1);
        let mut large: [Row; 17] = std::array::from_fn(|_| row(ADD, [0; 4], 0));
        assert_eq!(run(&mut large), -1);
    }
}
