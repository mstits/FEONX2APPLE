// SPDX-License-Identifier: MIT
//! Ryujinx SPIR-V declaration tables, including the nxnative I/O extensions.
//! Derived from CodeGen/Spirv/{IoMap,Declarations,EnumConversion}.cs and
//! TextureFormat.cs. Copyright (c) Ryujinx Team and Contributors and
//! Copyright (c) 2026 seedds. SPIR-V values follow the pinned Khronos header.
//! The AOT translator imports the entire table once, before its first use.

const BOOL: i32 = 2;
const F32: i32 = 3;
const S32: i32 = 5;
const U32: i32 = 6;
const V2: i32 = 1 << 8;
const V3: i32 = 2 << 8;
const V4: i32 = 3 << 8;
const ARRAY: i32 = 1 << 10;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tables {
    // ShaderStage -> ExecutionModel and per-vertex array flags (input, output).
    pub(crate) stages: [[i32; 3]; 6],
    // SamplerType masked to its low byte, excluding None.
    dimensions: [i32; 5],
    // TextureFormat -> ImageFormat and scalar AggregateType.
    images: [[i32; 2]; 40],
    // IoVariable -> BuiltIn, AggregateType, length, per-vertex, struct field.
    pub(crate) io: [[i32; 5]; 51],
}

pub(super) const fn images() -> [[i32; 2]; 40] {
    // Unknown, then R, RG and RGBA groups (8/16/32 bits) and packed formats.
    // SPIR-V encodes signed and unsigned integer formats in contiguous runs.
    let formats = [
        0, 15, 20, 39, 29, 9, 14, 19, 38, 28, 3, 33, 24, 13, 18, 37, 27, 7, 12, 17, 36, 26, 6, 35,
        25, 4, 5, 32, 23, 2, 10, 16, 31, 22, 1, 30, 21, 11, 34, 8,
    ];
    let mut rows = [[0; 2]; 40];
    let mut i = 0;
    while i < rows.len() {
        let format = formats[i];
        let component = match format {
            21..=29 => S32,
            30..=39 => U32,
            _ => F32,
        };
        rows[i] = [format, component];
        i += 1;
    }
    rows
}

const fn io() -> [[i32; 5]; 51] {
    // Position has BuiltIn zero. An invalid mapping is distinguished by its
    // aggregate type. UserDefined participates in per-vertex inputs without
    // having a BuiltIn, and only three inputs belong to the per-vertex struct.
    let mut rows = [[0, 0, 1, 0, -1]; 51];
    rows[3] = [4425, S32, 1, 0, -1]; // BaseInstance
    rows[4] = [4424, S32, 1, 0, -1]; // BaseVertex
    rows[5] = [3, ARRAY | F32, 8, 1, 2]; // ClipDistance
    rows[6] = [26, V3 | U32, 1, 0, -1]; // CtaId
    rows[7] = [4426, S32, 1, 0, -1]; // DrawIndex
    rows[9] = [15, V4 | F32, 1, 0, -1]; // FragmentCoord
    rows[11] = [22, F32, 1, 0, -1]; // FragmentOutputDepth
    rows[14] = [17, BOOL, 1, 0, -1]; // FrontFacing
    rows[15] = [28, V3 | U32, 1, 0, -1]; // GlobalId
    rows[16] = [6, S32, 1, 0, -1]; // InstanceId
    rows[17] = [43, S32, 1, 0, -1]; // InstanceIndex
    rows[18] = [8, S32, 1, 0, -1]; // InvocationId
    rows[19] = [9, S32, 1, 1, -1]; // Layer
    rows[20] = [14, S32, 1, 0, -1]; // PatchVertices
    rows[21] = [16, V2 | F32, 1, 1, -1]; // PointCoord
    rows[22] = [1, F32, 1, 1, 1]; // PointSize
    rows[23] = [0, V4 | F32, 1, 1, 0]; // Position
    rows[24] = [7, S32, 1, 0, -1]; // PrimitiveId
    rows[25] = [18, S32, 1, 0, -1]; // SampleId
    rows[26] = [4416, V4 | U32, 1, 0, -1]; // SubgroupEqMask
    rows[27] = [4417, V4 | U32, 1, 0, -1]; // SubgroupGeMask
    rows[28] = [4418, V4 | U32, 1, 0, -1]; // SubgroupGtMask
    rows[29] = [41, U32, 1, 0, -1]; // SubgroupLaneId
    rows[30] = [4419, V4 | U32, 1, 0, -1]; // SubgroupLeMask
    rows[31] = [4420, V4 | U32, 1, 0, -1]; // SubgroupLtMask
    rows[32] = [13, V3 | F32, 1, 0, -1]; // TessellationCoord
    rows[33] = [12, ARRAY | F32, 2, 0, -1]; // TessellationLevelInner
    rows[34] = [11, ARRAY | F32, 4, 0, -1]; // TessellationLevelOuter
    rows[36] = [27, V3 | U32, 1, 0, -1]; // ThreadId
    rows[37] = [23, BOOL, 1, 0, -1]; // ThreadKill
    rows[38] = [0, 0, 16, 1, -1]; // UserDefined
    rows[39] = [5, S32, 1, 0, -1]; // VertexId
    rows[40] = [42, S32, 1, 0, -1]; // VertexIndex
    rows[41] = [10, S32, 1, 1, -1]; // ViewportIndex
    rows[42] = [5253, ARRAY | S32, 1, 1, -1]; // ViewportMask
    rows[43] = [23, BOOL, 1, 0, -1]; // HelperInvocation
    rows[44] = [5286, V3 | F32, 1, 0, -1]; // BaryCoord
    rows[45] = [5287, V3 | F32, 1, 0, -1]; // BaryCoordNoPersp
    rows[50] = [20, ARRAY | S32, 1, 0, -1]; // SampleMaskIn
    rows
}

pub(crate) const TABLES: Tables = Tables {
    stages: [
        [5, 0, 0], // compute
        [0, 0, 0], // vertex
        [1, 1, 1], // tessellation control
        [2, 1, 0], // tessellation evaluation
        [3, 1, 0], // geometry
        [4, 0, 0], // fragment
    ],
    dimensions: [0, 5, 1, 2, 3], // 1D, buffer, 2D, 3D, cube
    images: images(),
    io: io(),
};

/// Copy the immutable tables into the translator's static storage once.
/// Reject mismatched managed layouts without touching the destination.
///
/// # Safety
/// A non-null output with the expected byte count must be writable for that
/// many bytes for the duration of this call. No address is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spirv_types(output: *mut Tables, bytes: i32) -> i32 {
    if output.is_null() || bytes != size_of::<Tables>() as i32 {
        return -1;
    }
    // SAFETY: A matching caller provides storage for the whole blittable table.
    unsafe { output.write_unaligned(TABLES) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_size_and_partial_destinations() {
        let size = size_of::<Tables>() as i32;
        assert_eq!(size, 1432);
        let mut output = [0xa5u8; 1434];
        let dest = output[1..].as_mut_ptr().cast::<Tables>();
        // SAFETY: This buffer contains the full payload with a guard on each side.
        unsafe {
            assert_eq!(feo_ryu_spirv_types(std::ptr::null_mut(), size), -1);
            for bytes in -1..size {
                assert_eq!(feo_ryu_spirv_types(dest, bytes), -1);
            }
            assert_eq!(feo_ryu_spirv_types(dest, size + 1), -1);
            assert!(output.iter().all(|&x| x == 0xa5));
            assert_eq!(feo_ryu_spirv_types(dest, size), 0);
            assert_eq!(dest.read_unaligned(), TABLES);
        }
        assert_eq!([output[0], output[1433]], [0xa5; 2]);
        // FNV-1a of 358 little-endian words emitted by the pinned C# methods
        // in Tables order. The per-vertex bit uses a geometry input and absent
        // struct fields use -1. This also catches any change in ABI field order.
        let hash = output[1..1433]
            .iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
        assert_eq!(hash, 0x4926_c5b8_1ec7_7906);
    }

    #[test]
    fn complete_formats_and_io() {
        let mut formats = TABLES.images.map(|row| row[0]);
        formats.sort_unstable();
        assert_eq!(formats, std::array::from_fn(|i| i as i32));
        for (kind, count) in [(S32, 9), (U32, 10), (F32, 21)] {
            assert_eq!(TABLES.images.iter().filter(|r| r[1] == kind).count(), count);
        }
        assert_eq!(TABLES.io.iter().filter(|r| r[1] != 0).count(), 38);
        assert_eq!(TABLES.io.iter().filter(|r| r[3] != 0).count(), 8);
        for (index, variable) in [23, 22, 5].into_iter().enumerate() {
            assert_eq!(TABLES.io[variable][4], index as i32);
        }
        assert_eq!(TABLES.io[38], [0, 0, 16, 1, -1]);
        assert_eq!(TABLES.io[37], TABLES.io[43]);
    }
}
