// SPDX-License-Identifier: MIT
//! Structured shader IR types from Ryujinx.Graphics.Shader/StructuredIr/
//! {InstructionInfo,OperandInfo,AstOperation}.cs, including nxnative additions.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! Resolve polymorphic types at compile time. The translator imports one
//! immutable block at class initialization and indexes it directly thereafter.

const SCALAR: i16 = 0;
const VOID: i16 = 1;
const BOOL: i16 = 2;
const F32: i16 = 3;
const F64: i16 = 4;
const S32: i16 = 5;
const U32: i16 = 6;
const V2: i16 = 1 << 8;
const V3: i16 = 2 << 8;
const V4: i16 = 3 << 8;
const COUNT: usize = 142;

// A missing registration has a zero destination (Scalar) and a null source
// array. An empty array instead raises an index error for a source lookup.
#[derive(Clone, Copy)]
enum Sources {
    Missing,
    Copy,
    RayQuery,
    Fixed(&'static [i16]),
    Atomic(&'static [i16]),
    Variadic(i16),
}

use Sources::*;

// Indexed exactly as IntermediateRepresentation/Instruction.cs, including
// the unused opcode zero and instructions lowered before structuring.
const SIGNATURES: [(i16, Sources); COUNT] = [
    (SCALAR, Missing),                          // Unused
    (SCALAR, Fixed(&[SCALAR])),                 // Absolute
    (SCALAR, Fixed(&[SCALAR, SCALAR])),         // Add
    (U32, Atomic(&[S32, S32, U32])),            // AtomicAdd
    (U32, Atomic(&[S32, S32, U32])),            // AtomicAnd
    (U32, Atomic(&[S32, S32, U32, U32])),       // AtomicCompareAndSwap
    (S32, Atomic(&[S32, S32, S32])),            // AtomicMinS32
    (U32, Atomic(&[S32, S32, U32])),            // AtomicMinU32
    (S32, Atomic(&[S32, S32, S32])),            // AtomicMaxS32
    (U32, Atomic(&[S32, S32, U32])),            // AtomicMaxU32
    (U32, Atomic(&[S32, S32, U32])),            // AtomicOr
    (U32, Atomic(&[S32, S32, U32])),            // AtomicSwap
    (U32, Atomic(&[S32, S32, U32])),            // AtomicXor
    (U32, Fixed(&[BOOL])),                      // Ballot
    (SCALAR, Missing),                          // Barrier
    (S32, Fixed(&[S32])),                       // BitCount
    (S32, Fixed(&[S32, S32, S32])),             // BitfieldExtractS32
    (U32, Fixed(&[U32, S32, S32])),             // BitfieldExtractU32
    (S32, Fixed(&[S32, S32, S32, S32])),        // BitfieldInsert
    (S32, Fixed(&[S32])),                       // BitfieldReverse
    (S32, Fixed(&[S32, S32])),                  // BitwiseAnd
    (S32, Fixed(&[S32, S32])),                  // BitwiseExclusiveOr
    (S32, Fixed(&[S32])),                       // BitwiseNot
    (S32, Fixed(&[S32, S32])),                  // BitwiseOr
    (SCALAR, Missing),                          // Branch
    (VOID, Fixed(&[BOOL])),                     // BranchIfFalse
    (VOID, Fixed(&[BOOL])),                     // BranchIfTrue
    (SCALAR, Variadic(S32)),                    // Call
    (SCALAR, Fixed(&[SCALAR, SCALAR])),         // Ceiling
    (SCALAR, Fixed(&[SCALAR, SCALAR, SCALAR])), // Clamp
    (U32, Fixed(&[U32, U32, U32])),             // ClampU32
    (SCALAR, Missing),                          // Comment
    (BOOL, Fixed(&[SCALAR, SCALAR])),           // CompareEqual
    (BOOL, Fixed(&[SCALAR, SCALAR])),           // CompareGreater
    (BOOL, Fixed(&[SCALAR, SCALAR])),           // CompareGreaterOrEqual
    (BOOL, Fixed(&[U32, U32])),                 // CompareGreaterOrEqualU32
    (BOOL, Fixed(&[U32, U32])),                 // CompareGreaterU32
    (BOOL, Fixed(&[SCALAR, SCALAR])),           // CompareLess
    (BOOL, Fixed(&[SCALAR, SCALAR])),           // CompareLessOrEqual
    (BOOL, Fixed(&[U32, U32])),                 // CompareLessOrEqualU32
    (BOOL, Fixed(&[U32, U32])),                 // CompareLessU32
    (BOOL, Fixed(&[SCALAR, SCALAR])),           // CompareNotEqual
    (SCALAR, Fixed(&[BOOL, SCALAR, SCALAR])),   // ConditionalSelect
    (F64, Fixed(&[F32])),                       // ConvertFP32ToFP64
    (F32, Fixed(&[F64])),                       // ConvertFP64ToFP32
    (S32, Fixed(&[F32])),                       // ConvertFP32ToS32
    (U32, Fixed(&[F32])),                       // ConvertFP32ToU32
    (S32, Fixed(&[F64])),                       // ConvertFP64ToS32
    (U32, Fixed(&[F64])),                       // ConvertFP64ToU32
    (F32, Fixed(&[S32])),                       // ConvertS32ToFP32
    (F64, Fixed(&[S32])),                       // ConvertS32ToFP64
    (F32, Fixed(&[U32])),                       // ConvertU32ToFP32
    (F64, Fixed(&[U32])),                       // ConvertU32ToFP64
    (SCALAR, Copy),                             // Copy
    (SCALAR, Fixed(&[SCALAR])),                 // Cosine
    (F32, Fixed(&[F32])),                       // Ddx
    (F32, Fixed(&[F32])),                       // Ddy
    (SCALAR, Missing),                          // Discard
    (SCALAR, Fixed(&[SCALAR, SCALAR])),         // Divide
    (SCALAR, Missing),                          // EmitVertex
    (SCALAR, Missing),                          // EndPrimitive
    (SCALAR, Fixed(&[SCALAR])),                 // ExponentB2
    (SCALAR, Missing),                          // FSIBegin
    (SCALAR, Missing),                          // FSIEnd
    (S32, Fixed(&[S32])),                       // FindLSB
    (S32, Fixed(&[S32])),                       // FindMSBS32
    (S32, Fixed(&[U32])),                       // FindMSBU32
    (SCALAR, Fixed(&[SCALAR])),                 // Floor
    (SCALAR, Fixed(&[SCALAR, SCALAR, SCALAR])), // FusedMultiplyAdd
    (F32, Fixed(&[F32, F32, F32])),             // HalfFusedMultiplyAdd
    (U32, Fixed(&[U32, U32, U32])),             // Half2Add
    (U32, Fixed(&[U32, U32, U32])),             // Half2Mul
    (U32, Fixed(&[U32, U32, U32, U32])),        // Half2Fma
    (U32, Fixed(&[U32, U32, BOOL, U32])),       // Half2MinMax
    (SCALAR, Missing),                          // GroupMemoryBarrier
    (F32, Variadic(F32)),                       // ImageLoad
    (VOID, Variadic(F32)),                      // ImageStore
    (S32, Variadic(F32)),                       // ImageAtomic
    (BOOL, Fixed(&[SCALAR])),                   // IsNan
    (F32, Variadic(S32)),                       // Load
    (F32, Variadic(F32)),                       // Lod
    (SCALAR, Fixed(&[SCALAR])),                 // LogarithmB2
    (BOOL, Fixed(&[BOOL, BOOL])),               // LogicalAnd
    (BOOL, Fixed(&[BOOL, BOOL])),               // LogicalExclusiveOr
    (BOOL, Fixed(&[BOOL])),                     // LogicalNot
    (BOOL, Fixed(&[BOOL, BOOL])),               // LogicalOr
    (SCALAR, Missing),                          // LoopBreak
    (SCALAR, Missing),                          // LoopContinue
    (SCALAR, Missing),                          // MarkLabel
    (SCALAR, Fixed(&[SCALAR, SCALAR])),         // Maximum
    (U32, Fixed(&[U32, U32])),                  // MaximumU32
    (SCALAR, Missing),                          // MemoryBarrier
    (SCALAR, Fixed(&[SCALAR, SCALAR])),         // Minimum
    (U32, Fixed(&[U32, U32])),                  // MinimumU32
    (SCALAR, Fixed(&[SCALAR, SCALAR])),         // Modulo
    (SCALAR, Fixed(&[SCALAR, SCALAR])),         // Multiply
    (S32, Fixed(&[S32, S32])),                  // MultiplyHighS32
    (U32, Fixed(&[U32, U32])),                  // MultiplyHighU32
    (SCALAR, Fixed(&[SCALAR])),                 // Negate
    (F64, Fixed(&[U32, U32])),                  // PackDouble2x32
    (U32, Fixed(&[F32, F32])),                  // PackHalf2x16
    (SCALAR, Fixed(&[SCALAR])),                 // ReciprocalSquareRoot
    (VOID, Fixed(&[U32])),                      // Return
    (SCALAR, Fixed(&[SCALAR])),                 // Round
    (S32, Fixed(&[S32, S32])),                  // ShiftLeft
    (S32, Fixed(&[S32, S32])),                  // ShiftRightS32
    (U32, Fixed(&[U32, S32])),                  // ShiftRightU32
    (F32, Fixed(&[F32, U32])),                  // Shuffle
    (F32, Fixed(&[F32, U32])),                  // ShuffleDown
    (F32, Fixed(&[F32, U32])),                  // ShuffleUp
    (F32, Fixed(&[F32, U32])),                  // ShuffleXor
    (SCALAR, Fixed(&[SCALAR])),                 // Sine
    (SCALAR, Fixed(&[SCALAR])),                 // SquareRoot
    (VOID, Variadic(S32)),                      // Store
    (SCALAR, Fixed(&[SCALAR, SCALAR])),         // Subtract
    (F32, Fixed(&[F32, F32, S32])),             // SwizzleAdd
    (F32, Variadic(F32)),                       // TextureSample
    (S32, Fixed(&[S32])),                       // TextureQuerySamples
    (S32, Fixed(&[S32, S32])),                  // TextureQuerySize
    (SCALAR, Fixed(&[SCALAR])),                 // Truncate
    (U32, Fixed(&[F64])),                       // UnpackDouble2x32
    (F32, Fixed(&[U32])),                       // UnpackHalf2x16
    (SCALAR, Fixed(&[V4, S32])),                // VectorExtract
    (BOOL, Fixed(&[BOOL])),                     // VoteAll
    (BOOL, Fixed(&[BOOL])),                     // VoteAllEqual
    (BOOL, Fixed(&[BOOL])),                     // VoteAny
    (SCALAR, Missing),                          // MatrixMultiplyAdd
    (SCALAR, Missing),                          // SubgroupBarrier
    (SCALAR, Missing),                          // MatrixLoad
    (SCALAR, Missing),                          // MatrixMove
    (SCALAR, RayQuery),                         // RayQueryTrace
    (SCALAR, Missing),                          // Sam
    (SCALAR, Missing),                          // Ram
    (SCALAR, Fixed(&[SCALAR])),                 // HyperbolicTangent
    (F32, Fixed(&[F32, U32])),                  // QuadBroadcast
    (F32, Fixed(&[F32, U32])),                  // QuadSwap
    (SCALAR, RayQuery),                         // TtuStep
    (SCALAR, RayQuery),                         // RayQueryInit
    (SCALAR, RayQuery),                         // RayQueryProceed
    (SCALAR, RayQuery),                         // RayQueryReadHit
    (SCALAR, RayQuery),                         // RayQueryConfirm
    (SCALAR, RayQuery),                         // RayQueryTerminate
];

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    dest: i16,
    sources: [i16; 4],
    uniform: i16, // Nonzero applies to every source index.
    count: i16,   // -1 for a null source array.
    unary: i16,   // -1 for null, otherwise 0 or 1.
}

const fn resolve(ty: i16, flags: u16) -> i16 {
    if ty != SCALAR {
        ty
    } else if flags & 1 != 0 {
        F32
    } else if flags & 2 != 0 {
        F64
    } else {
        S32
    }
}

const fn row((dest, sources): (i16, Sources), flags: u16) -> Row {
    let mut row = Row {
        dest: resolve(dest, flags),
        sources: [0; 4],
        uniform: 0,
        count: -1,
        unary: -1,
    };
    // IsAtomic masks off flags. Other special cases in GetSrcVarType and
    // IsUnary compare the entire instruction, including its flags.
    let args = match sources {
        Missing => return row,
        Copy => {
            if flags == 0 {
                row.unary = 1;
            }
            return row;
        }
        RayQuery => {
            if flags == 0 {
                row.uniform = S32;
            }
            return row;
        }
        Fixed(args) => args,
        Atomic(args) => {
            row.uniform = S32;
            args
        }
        Variadic(ty) => {
            if flags == 0 {
                row.uniform = ty;
            }
            &[]
        }
    };
    row.count = args.len() as i16;
    row.unary = (args.len() == 1) as i16;
    let mut i = 0;
    while i < args.len() {
        row.sources[i] = resolve(args[i], flags);
        i += 1;
    }
    row
}

// The unflagged bank is followed by four banks indexed by the low two
// bits of a nonzero flag word. This also preserves unknown high bits.
const FLAGS: [u16; 5] = [0, 4, 1, 2, 3];

const fn bank(flags: u16) -> [Row; COUNT] {
    let mut rows = [row(SIGNATURES[0], flags); COUNT];
    let mut i = 1;
    while i < COUNT {
        rows[i] = row(SIGNATURES[i], flags);
        i += 1;
    }
    rows
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tables {
    instructions: [[Row; COUNT]; FLAGS.len()],
    operands: [i16; 7],
    vectors: [i16; 33],
}

const TABLES: Tables = Tables {
    instructions: [
        bank(FLAGS[0]),
        bank(FLAGS[1]),
        bank(FLAGS[2]),
        bank(FLAGS[3]),
        bank(FLAGS[4]),
    ],
    // Argument, Constant, ConstantBuffer, Label, LocalVariable, Register,
    // Undefined. A local's type is available only from the AST operand.
    operands: [S32, S32, 0, 0, 0, 0, S32],
    vectors: {
        let mut v = [0; 33];
        v[2] = V2;
        v[3] = V3;
        v[4] = V4;
        v
    },
};

/// Export the complete inline array layout or leave the destination unchanged.
///
/// # Safety
/// A non-null output with the exact byte count must be writable for that many
/// bytes. No pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_structured(output: *mut Tables, bytes: i32) -> i32 {
    if output.is_null() || bytes != size_of::<Tables>() as i32 {
        return -1;
    }
    // SAFETY: The size check and caller contract guarantee space for Tables.
    unsafe { output.write_unaligned(TABLES) };
    0
}

// AstOptimizer uses the same instruction arity as the managed type table.
pub(super) fn unary(inst: u32) -> Option<i16> {
    let flags = inst >> 16;
    let bank = if flags == 0 {
        0
    } else {
        1 + (flags & 3) as usize
    };
    Some(
        TABLES.instructions[bank]
            .get((inst & 0xffff) as usize)?
            .unary,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_abi_and_rejected_buffers() {
        const BYTES: usize = size_of::<Tables>();
        assert_eq!(size_of::<Row>(), 16);
        assert_eq!(BYTES, 11_440);
        let size = BYTES as i32;
        let mut buf = [0xa5_u8; BYTES + 2];
        let dst = buf[1..].as_mut_ptr().cast::<Tables>();
        // SAFETY: One full, deliberately unaligned payload with guard bytes.
        unsafe {
            assert_eq!(feo_ryu_structured(std::ptr::null_mut(), size), -1);
            for n in (0..size).chain([i32::MIN, -1, size + 1, i32::MAX]) {
                assert_eq!(feo_ryu_structured(dst, n), -1);
            }
            assert!(buf.iter().all(|&b| b == 0xa5));
            assert_eq!(feo_ryu_structured(dst, size), 0);
            assert_eq!(dst.read_unaligned(), TABLES);
        }
        assert_eq!([buf[0], buf[BYTES + 1]], [0xa5; 2]);

        // FNV-1a over the pinned C# oracle's little-endian i16 values.
        // For every opcode in each FLAGS bank: destination (Void on error),
        // four resolved sources (declared types for masked atomics), source
        // at int.MaxValue or 0, array length or -1, IsUnary or -1. Finally,
        // all operand kinds (0 on error) and vector widths for 0..=32 bits.
        let hash = buf[1..=BYTES]
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
        assert_eq!(hash, 0xd3ba_9877_6d5f_5d08);
    }

    #[test]
    fn registered_types_and_exceptions() {
        for (bank, scalar) in TABLES.instructions.iter().zip([S32, S32, F32, F64, F32]) {
            assert_eq!(bank.iter().filter(|r| r.count >= 0).count(), 114);
            assert_eq!(bank[2].dest, scalar); // Add
            assert_eq!(bank[2].sources, [scalar, scalar, 0, 0]);
            assert_eq!(bank[25].dest, VOID); // BranchIfFalse
            assert_eq!(bank[42].sources, [BOOL, scalar, scalar, 0]);
            assert_eq!(bank[73].sources, [U32, U32, BOOL, U32]); // Half2MinMax
            assert_eq!(bank[122].sources, [V4, S32, 0, 0]); // VectorExtract
            assert_eq!(bank[134].sources, [F32, U32, 0, 0]); // QuadBroadcast
            for atomic in &bank[3..=12] {
                assert_eq!(atomic.uniform, S32);
                assert_eq!(atomic.unary, 0);
            }
            for r in bank {
                let n = r.count.max(0) as usize;
                assert!(r.sources[..n].iter().all(|&s| s > VOID));
                assert!(r.sources[n..].iter().all(|&s| s == 0));
            }
        }
        let plain = &TABLES.instructions[0];
        assert_eq!(plain[53].unary, 1); // Copy has no registered sources.
        assert_eq!(plain[53].count, -1);
        assert_eq!(plain[116].uniform, F32); // TextureSample
        assert_eq!(plain[141].uniform, S32); // RayQueryTerminate
        for flagged in &TABLES.instructions[1..] {
            assert_eq!(flagged[53].unary, -1);
            assert_eq!(flagged[116].uniform, 0);
            assert_eq!(flagged[116].count, 0);
            assert_eq!(flagged[141].uniform, 0);
            assert_eq!(flagged[141].count, -1);
        }
    }
}
