// SPDX-License-Identifier: MIT
//! Scalar and atomic instruction selection for Ryujinx's SPIR-V back end.
//! Derived from CodeGen/Spirv/Instructions.cs and SpirvDelegates.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//! Instruction and AggregateType use the pinned ordinals, as do the
//! Khronos SPIR-V and GLSL.std.450 assignments used below.

const COUNT: usize = 142;
const BOOL: u8 = 2;
const F32: u8 = 3;
const F64: u8 = 4;
const S32: u8 = 5;
const U32: u8 = 6;
const EXT_INST: u8 = 12;
pub(crate) const PRECISE: u8 = 1;
pub(crate) const FIRST_BEFORE_TYPE: u8 = 2;
pub(crate) const ATOMIC: u8 = 4;

// Each rule fits in eight consecutive bytes. A zero
// input type ends the source list. Core opcodes in this subset fit in u8.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Rule {
    pub(crate) opcode: u8,
    pub(crate) glsl: u8,
    pub(crate) flags: u8,
    pub(crate) result: u8,
    pub(crate) inputs: [u8; 4],
}

const fn core(opcode: u8, result: u8, inputs: [u8; 4]) -> Rule {
    Rule {
        opcode,
        glsl: 0,
        flags: 0,
        result,
        inputs,
    }
}

const fn unary(opcode: u8, result: u8, a: u8) -> Rule {
    core(opcode, result, [a, 0, 0, 0])
}

const fn binary(opcode: u8, result: u8, arg: u8) -> Rule {
    core(opcode, result, [arg, arg, 0, 0])
}

const fn glsl(number: u8, result: u8, inputs: [u8; 4]) -> Rule {
    Rule {
        glsl: number,
        ..core(EXT_INST, result, inputs)
    }
}

const fn atomic(opcode: u8) -> Rule {
    // Storage determines both the pointer and result type.
    Rule {
        flags: ATOMIC,
        ..core(opcode, 0, [0; 4])
    }
}

const NONE: Rule = core(0, 0, [0; 4]);

const fn select(ir: usize, ty: u8) -> Rule {
    let fp = ty != S32;
    // A missing integer delegate must still evaluate its operands before
    // throwing. Use opcode zero with a nonzero result to represent this.
    let mut rule = match ir {
        1 => glsl(if fp { 4 } else { 5 }, ty, [ty, 0, 0, 0]), // FAbs / SAbs
        2 => binary(if fp { 129 } else { 128 }, ty, ty),      // FAdd / IAdd
        3 => atomic(234),                                     // IAdd
        4 => atomic(240),                                     // And
        // Compare-and-swap takes a sixth operand and has its own emitter.
        6 => atomic(236),                                          // SMin
        7 => atomic(237),                                          // UMin
        8 => atomic(238),                                          // SMax
        9 => atomic(239),                                          // UMax
        10 => atomic(241),                                         // Or
        11 => atomic(229),                                         // Exchange
        12 => atomic(242),                                         // Xor
        15 => unary(205, S32, S32),                                // BitCount
        16 => core(202, S32, [S32, U32, U32, 0]),                  // BitFieldSExtract
        17 => core(203, U32, [U32, U32, U32, 0]),                  // BitFieldUExtract
        18 => core(201, U32, [U32; 4]),                            // BitFieldInsert
        19 => unary(204, S32, S32),                                // BitReverse
        20 => binary(199, S32, S32),                               // BitwiseAnd
        21 => binary(198, S32, S32),                               // BitwiseXor
        22 => unary(200, S32, S32),                                // Not
        23 => binary(197, S32, S32),                               // BitwiseOr
        29 => glsl(if fp { 43 } else { 45 }, ty, [ty, ty, ty, 0]), // FClamp / SClamp
        30 => glsl(44, U32, [U32, U32, U32, 0]),                   // UClamp
        32 => binary(if fp { 180 } else { 170 }, BOOL, ty),        // Equal
        33 => binary(if fp { 186 } else { 173 }, BOOL, ty),        // Greater
        34 => binary(if fp { 190 } else { 175 }, BOOL, ty),        // GreaterOrEqual
        35 => binary(174, BOOL, U32),
        36 => binary(172, BOOL, U32),
        37 => binary(if fp { 184 } else { 177 }, BOOL, ty), // Less
        38 => binary(if fp { 188 } else { 179 }, BOOL, ty), // LessOrEqual
        39 => binary(178, BOOL, U32),
        40 => binary(176, BOOL, U32),
        41 => binary(if fp { 182 } else { 171 }, BOOL, ty), // NotEqual
        42 => core(169, ty, [BOOL, ty, ty, 0]),             // Select
        43 => unary(115, F64, F32),                         // FConvert
        44 => unary(115, F32, F64),
        45 => unary(110, S32, F32), // ConvertFToS
        46 => unary(109, U32, F32), // ConvertFToU
        47 => unary(110, S32, F64),
        48 => unary(109, U32, F64),
        49 => unary(111, F32, S32), // ConvertSToF
        50 => unary(111, F64, S32),
        51 => unary(112, F32, U32), // ConvertUToF
        52 => unary(112, F64, U32),
        55 => unary(207, F32, F32),                       // DPdx
        56 => unary(208, F32, F32),                       // DPdy
        58 => binary(if fp { 136 } else { 135 }, ty, ty), // FDiv / SDiv
        64 => glsl(73, U32, [U32, 0, 0, 0]),              // FindILsb
        65 => glsl(74, U32, [S32, 0, 0, 0]),              // FindSMsb
        66 => glsl(75, U32, [U32, 0, 0, 0]),              // FindUMsb
        68 if fp => glsl(50, ty, [ty, ty, ty, 0]),        // Fma
        68 => core(0, ty, [ty, ty, ty, 0]),
        78 => unary(156, BOOL, if ty == F64 { F64 } else { F32 }), // IsNan
        82 => binary(167, BOOL, BOOL),                             // LogicalAnd
        83 => binary(165, BOOL, BOOL),                             // LogicalNotEqual
        84 => unary(168, BOOL, BOOL),                              // LogicalNot
        85 => binary(166, BOOL, BOOL),                             // LogicalOr
        89 => glsl(if fp { 40 } else { 42 }, ty, [ty, ty, 0, 0]),  // FMax / SMax
        90 => glsl(41, U32, [U32, U32, 0, 0]),                     // UMax
        92 => glsl(if fp { 37 } else { 39 }, ty, [ty, ty, 0, 0]),  // FMin / SMin
        93 => glsl(38, U32, [U32, U32, 0, 0]),                     // UMin
        94 => binary(if fp { 141 } else { 0 }, ty, ty),            // FMod
        95 => binary(if fp { 133 } else { 132 }, ty, ty),          // FMul / IMul
        98 => unary(if fp { 127 } else { 126 }, ty, ty),           // FNegate / SNegate
        104 => binary(196, S32, S32),                              // ShiftLeftLogical
        105 => binary(195, S32, S32),                              // ShiftRightArithmetic
        106 => binary(194, S32, S32),                              // ShiftRightLogical
        114 => binary(if fp { 131 } else { 130 }, ty, ty),         // FSub / ISub
        _ => {
            let number = match ir {
                28 => 9,   // Ceil
                54 => 14,  // Cos
                61 => 29,  // Exp2
                67 => 8,   // Floor
                81 => 30,  // Log2
                101 => 32, // InverseSqrt
                103 => 2,  // RoundEven
                111 => 13, // Sin
                112 => 31, // Sqrt
                119 => 3,  // Trunc
                133 => 21, // Tanh
                _ => return NONE,
            };
            if fp {
                glsl(number, ty, [ty, 0, 0, 0])
            } else {
                unary(0, ty, ty)
            }
        }
    };

    // The pinned helpers evaluate the condition or scan operand before
    // requesting the result type. This ordering affects SPIR-V bound IDs.
    if matches!(ir, 42 | 64..=66) {
        rule.flags |= FIRST_BEFORE_TYPE;
    }
    if fp && matches!(ir, 2 | 29 | 58 | 68 | 89 | 92 | 94 | 95 | 114) {
        rule.flags |= PRECISE;
    }
    rule
}

const fn rules() -> [[Rule; 4]; COUNT] {
    let mut table = [[NONE; 4]; COUNT];
    let mut ir = 0;
    while ir < COUNT {
        // Index with Instruction.FP32 and FP64 shifted down 16 bits.
        // HasFlag(FP64) is checked first when both flags are set.
        let double = select(ir, F64);
        table[ir] = [select(ir, S32), select(ir, F32), double, double];
        ir += 1;
    }
    table
}

pub(crate) static TABLE: [[Rule; 4]; COUNT] = rules();

/// Export all four precision variants for ABI consumers.
///
/// # Safety
/// A non-null destination with matching size must be writable for the
/// duration of this call and must not overlap the static source table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_dispatch(dest: *mut u8, bytes: i32) -> i32 {
    let size = size_of_val(&TABLE);
    if dest.is_null() || bytes != size as i32 {
        return -1;
    }
    // SAFETY: Rule contains eight byte fields without padding. The caller
    // provides a disjoint writable byte buffer of exactly the checked size.
    unsafe { std::ptr::copy_nonoverlapping(TABLE.as_ptr().cast::<u8>(), dest, size) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_bytes_match_pinned_emitters() {
        let size = size_of_val(&TABLE) as i32;
        assert_eq!(size_of::<Rule>(), 8);
        assert_eq!(size, 4544);
        let mut storage = [0xa5; 4546];
        let dest = storage[1..].as_mut_ptr();
        // SAFETY: A full byte buffer with a guard on each side. Rejected
        // sizes and null pointers must not touch any part of the buffer.
        unsafe {
            assert_eq!(feo_ryu_spv_dispatch(std::ptr::null_mut(), size), -1);
            for n in (0..size).chain([i32::MIN, -1, size + 1, i32::MAX]) {
                assert_eq!(feo_ryu_spv_dispatch(dest, n), -1);
            }
            assert!(storage.iter().all(|&b| b == 0xa5));
            assert_eq!(feo_ryu_spv_dispatch(dest, size), 0);
        }
        assert_eq!([storage[0], storage[4545]], [0xa5; 2]);
        // FNV-1a of the 142 x 4 pinned C# rows. Each selected operation was
        // emitted on constant sources, with ReducedPrecision off. Opcode,
        // GLSL number and NoContraction come from the serialized SPIR-V.
        // CodeGenContext.Get records source types and whether its first call
        // precedes allocation of any ID. Missing integer delegates leave the
        // opcode zero. Storage-typed atomics carry only the opcode and flag.
        let hash = storage[1..4545]
            .iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
        assert_eq!(hash, 0x1c46_b814_690c_a1cc);
    }

    #[test]
    fn precision_order_and_source_types() {
        for (variant, ty) in [S32, F32, F64, F64].into_iter().enumerate() {
            let rows = TABLE.map(|row| row[variant]);
            assert_eq!(rows.iter().filter(|&&r| r != NONE).count(), 77);
            assert_eq!(rows.iter().filter(|r| r.flags == ATOMIC).count(), 9);
            assert_eq!(rows[5], NONE); // compare-and-swap has a separate emitter
            assert_eq!(rows[16].inputs, [S32, U32, U32, 0]);
            assert_eq!(rows[32].inputs, [ty, ty, 0, 0]);
            assert_eq!(rows[32].result, BOOL);
            assert_eq!(rows[42].inputs, [BOOL, ty, ty, 0]);
            assert_eq!(rows[42].flags, FIRST_BEFORE_TYPE);
            assert_eq!(rows[78].inputs[0], if ty == F64 { F64 } else { F32 });
            let mut invalid = 0;
            for r in rows {
                if r == NONE || r.flags == ATOMIC {
                    continue;
                }
                assert_eq!(r.opcode == EXT_INST, r.glsl != 0);
                let count = r.inputs.iter().take_while(|&&input| input != 0).count();
                assert!(count > 0 && r.inputs[count..].iter().all(|&x| x == 0));
                if r.opcode == 0 {
                    invalid += 1;
                    assert_eq!(r.result, S32);
                }
                if r.flags & PRECISE != 0 {
                    assert!(count >= 2 && matches!(r.result, F32 | F64));
                }
            }
            assert_eq!(invalid, if ty == S32 { 13 } else { 0 });
        }
    }
}
