// SPDX-License-Identifier: MIT
//! Ryujinx shader input and output selection, adapted from
//! Instructions/AttributeMap.cs and Translation/AttributeUsage.cs, including
//! nxnative's barycentric coordinates.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

// ShaderStage masks, in ABI order. No compute stage can access these words.
const VERTEX: u8 = 2;
const CONTROL: u8 = 4;
const EVALUATION: u8 = 8;
const GEOMETRY: u8 = 16;
const FRAGMENT: u8 = 32;
const VTG: u8 = VERTEX | CONTROL | EVALUATION | GEOMETRY;
const TGF: u8 = CONTROL | EVALUATION | GEOMETRY | FRAGMENT;
const GRAPHICS: u8 = VTG | FRAGMENT;

// The pinned IoVariable values cross into the managed operation constructor.
#[derive(Clone, Copy)]
#[repr(u8)]
enum Io {
    BackColorDiffuse = 1,
    BackColorSpecular = 2,
    ClipDistance = 5,
    FogCoord = 8,
    FragmentCoord = 9,
    FrontColorDiffuse = 12,
    FrontColorSpecular = 13,
    FrontFacing = 14,
    InstanceId = 16,
    Layer = 19,
    PointCoord = 21,
    PointSize = 22,
    Position = 23,
    PrimitiveId = 24,
    TessellationCoord = 32,
    TessellationLevelInner = 33,
    TessellationLevelOuter = 34,
    TextureCoord = 35,
    UserDefined = 38,
    VertexId = 39,
    ViewportIndex = 41,
    ViewportMask = 42,
    BaryCoord = 44,
    BaryCoordNoPersp = 45,
}

const PATCH: usize = 0x400;
const WORDS: usize = (PATCH + 0x200) / 4;
const STAGES: usize = 6;
const ROWS: usize = STAGES * 2 * WORDS;
const ABSENT: u8 = 255;

// One scalar, a vector, or an array of scalar/vector words. Only user
// attributes have both a location and a component. The final per-patch
// vec4 stops at the end of the 512-byte patch, after its second lane.
const RANGES: &[(usize, usize, Io, u8, u8)] = {
    use Io::*;
    &[
        (0x060, 1, PrimitiveId, TGF, GEOMETRY),
        (0x064, 1, Layer, FRAGMENT, VTG),
        (0x068, 1, ViewportIndex, FRAGMENT, VTG),
        (0x06c, 1, PointSize, 0, VTG),
        (0x070, 4, Position, TGF, VTG),
        (0x080, 128, UserDefined, GRAPHICS, VTG),
        (0x280, 4, FrontColorDiffuse, TGF, VTG),
        (0x290, 4, FrontColorSpecular, TGF, VTG),
        (0x2a0, 4, BackColorDiffuse, TGF, VTG),
        (0x2b0, 4, BackColorSpecular, TGF, VTG),
        (0x2c0, 8, ClipDistance, TGF, VTG),
        (0x2e0, 2, PointCoord, FRAGMENT, 0),
        (0x2e8, 1, FogCoord, TGF, VTG),
        (0x2f0, 2, TessellationCoord, EVALUATION, 0),
        (0x2f8, 1, InstanceId, VERTEX, 0),
        (0x2fc, 1, VertexId, VERTEX, 0),
        (0x300, 4, TextureCoord, TGF, VTG),
        (0x3a0, 1, ViewportMask, FRAGMENT, VTG),
        (0x3a8, 3, BaryCoordNoPersp, FRAGMENT, 0),
        (0x3b4, 3, BaryCoord, FRAGMENT, 0),
        (0x3fc, 1, FrontFacing, FRAGMENT, 0),
        (PATCH, 4, TessellationLevelOuter, EVALUATION, CONTROL),
        (PATCH + 0x10, 2, TessellationLevelInner, EVALUATION, CONTROL),
        (PATCH + 0x18, 122, UserDefined, EVALUATION, CONTROL),
    ]
};

// A hole has no variable. A known word with invalid direction or stage
// keeps the original variable for diagnostics and has StorageKind.None.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub(crate) variable: u8,
    pub(crate) storage: u8,
    host_check: u8,
    pub(crate) shape: u8,
    pub(crate) location: u8,
    pub(crate) index: u8,
}

const EMPTY: Entry = Entry {
    variable: 0,
    storage: 0,
    host_check: 0,
    shape: 0,
    location: ABSENT,
    index: ABSENT,
};

const fn build() -> [Entry; ROWS] {
    let mut rows = [EMPTY; ROWS];
    let mut group = 0;
    while group < STAGES * 2 {
        let stage = 1 << (group / 2);
        let output = group % 2 != 0;
        let mut range = 0;
        while range < RANGES.len() {
            let (start, count, io, inputs, outputs) = RANGES[range];
            let patch = start >= PATCH;
            let mask = if output { outputs } else { inputs };
            let mut word = 0;
            while word < count {
                let at = group * WORDS + start / 4 + word;
                assert!(at < (group + 1) * WORDS && rows[at].variable == 0);
                let mut entry = Entry {
                    variable: io as u8,
                    ..EMPTY
                };
                if mask & stage != 0 {
                    // StorageKind: Input, InputPerPatch, Output, OutputPerPatch.
                    entry.storage = 1 + 2 * output as u8 + patch as u8;
                    // The low bit requests an invocation operand. Bits 1..2
                    // count fixed operands (variable, location, component).
                    // Bit 3 marks stages with per-vertex input indexing.
                    let invocation = (stage == CONTROL && output && !patch) as u8;
                    let primitive =
                        (!output && stage & (CONTROL | EVALUATION | GEOMETRY) != 0) as u8;
                    entry.shape = invocation | (primitive << 3);
                    match io {
                        Io::Position if stage == FRAGMENT => {
                            entry.variable = Io::FragmentCoord as u8
                        }
                        Io::ViewportIndex if stage & (GEOMETRY | FRAGMENT) == 0 => {
                            entry.host_check = 1
                        }
                        Io::ViewportMask => entry.host_check = 2,
                        _ => {}
                    }
                    if matches!(io, Io::UserDefined) {
                        entry.location = (word / 4) as u8;
                        entry.index = (word % 4) as u8;
                    } else if count > 1 || matches!(io, Io::ViewportMask) {
                        // ViewportMask is an array even when only word zero exists.
                        entry.index = word as u8;
                    }
                    let args = 1 + (entry.location != ABSENT) as u8 + (entry.index != ABSENT) as u8;
                    entry.shape |= args << 1;
                }
                rows[at] = entry;
                word += 1;
            }
            range += 1;
        }
        group += 1;
    }
    rows
}

static TABLE: [Entry; ROWS] = build();

/// Select a stage and direction before indexing the ordinary or patch words.
/// An unknown stage has the same empty access mask as compute.
pub(crate) fn lookup(stage: i32, offset: i32, output: bool, patch: bool) -> Entry {
    let offset = offset as usize;
    let limit = if patch { WORDS * 4 - PATCH } else { PATCH };
    if offset >= limit || !offset.is_multiple_of(4) {
        return EMPTY;
    }
    let group = if (stage as usize) < STAGES {
        stage as usize * 2 + usize::from(output)
    } else {
        0
    };
    let base = if patch { PATCH } else { 0 };
    TABLE[group * WORDS + (base + offset) / 4]
}

/// Initialize the managed attribute table once. Each stage has an input
/// and an output group, each containing ordinary words then patch words.
///
/// # Safety
/// A non-null pointer with matching byte length must be writable for the
/// full table, disjoint from TABLE. No pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_attributes(dest: *mut u8, bytes: i32) -> i32 {
    if dest.is_null() || bytes != size_of_val(&TABLE) as i32 {
        return -1;
    }
    // SAFETY: Entry consists entirely of bytes, and the caller pins a
    // matching destination for the duration of this one-time copy.
    unsafe { dest.copy_from_nonoverlapping(TABLE.as_ptr().cast(), bytes as usize) };
    0
}

// AttributeUsage maps fixed-function attributes to free user locations.
// Patch locations also use free slots, in the managed set's insertion order.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Layout {
    outputs: u32,
    passthrough: u32,
    input_slots: [i8; 32],
    output_slots: [i8; 32],
    patch_slots: [i8; 32],
}

pub(crate) fn slots(used: u32, fixed: bool) -> [i8; 32] {
    let mut free = !used;
    let mut last = -1;
    std::array::from_fn(|_| {
        if free != 0 {
            last = free.trailing_zeros() as i8;
            free &= free - 1;
            last
        } else if fixed {
            // GetFreeUserAttribute returns the last free bit when its
            // loop runs out of bits, and -1 if the mask started full.
            last
        } else {
            -1
        }
    })
}

/// Link adjacent shader stages and rank free locations in one call.
/// Explicit input accesses and indexed reads have different masks. The
/// former control fixed-function input slots, the latter also participate
/// in the preceding stage's output mask.
///
/// # Safety
/// A non-null output with matching byte size must be writable for one
/// Layout. No pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_attribute_layout(
    outputs: u32,
    previous_passthrough: u32,
    explicit_inputs: u32,
    next_inputs: u32,
    gp_passthrough: i32,
    layout: *mut Layout,
    bytes: i32,
) -> i32 {
    if layout.is_null() || bytes != size_of::<Layout>() as i32 || !matches!(gp_passthrough, 0 | 1) {
        return -1;
    }
    let (outputs, passthrough) = if gp_passthrough == 1 {
        (outputs, next_inputs & !outputs)
    } else {
        (outputs | next_inputs, previous_passthrough)
    };
    let result = Layout {
        outputs,
        passthrough,
        input_slots: slots(explicit_inputs, true),
        output_slots: slots(next_inputs, true),
        patch_slots: slots(outputs, false),
    };
    // SAFETY: The checked byte size covers this padding-free result.
    unsafe { layout.write_unaligned(result) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_bad_layouts_without_writing() {
        let mut buf = vec![0xa5; 27650];
        // SAFETY: Even a matching size has enough writable space. Null
        // pointers and all other sizes must be rejected before writing.
        unsafe {
            assert_eq!(feo_ryu_attributes(std::ptr::null_mut(), 27648), -1);
            for size in [-1, 0, 27647, 27649, i32::MAX] {
                assert_eq!(feo_ryu_attributes(buf.as_mut_ptr(), size), -1);
            }
            let p = buf.as_mut_ptr().cast();
            for size in [-1, 0, 103, 105, i32::MAX] {
                assert_eq!(feo_ryu_attribute_layout(0, 0, 0, 0, 0, p, size), -1);
            }
            assert_eq!(feo_ryu_attribute_layout(0, 0, 0, 0, 2, p, 104), -1);
            assert_eq!(
                feo_ryu_attribute_layout(0, 0, 0, 0, 1, std::ptr::null_mut(), 104),
                -1
            );
        }
        assert!(buf.iter().all(|&b| b == 0xa5));
    }

    // Check the original mapper by stage, independently of the per-variable
    // mask expansion. Offsets 0x400..0x600 are the separate per-patch map.
    fn allowed(stage: usize, write: bool, offset: usize) -> bool {
        if offset >= 0x400 {
            return matches!((stage, write), (2, true) | (3, false));
        }
        match (stage, write) {
            (1..=4, true) => {
                matches!(offset, 0x064..=0x2dc | 0x2e8 | 0x300..=0x30c | 0x3a0)
                    || (stage == 4 && offset == 0x060)
            }
            (1, false) => matches!(offset, 0x080..=0x27c | 0x2f8 | 0x2fc),
            (2..=4, false) => {
                matches!(offset, 0x060 | 0x070..=0x2dc | 0x2e8 | 0x300..=0x30c)
                    || (stage == 3 && matches!(offset, 0x2f0 | 0x2f4))
            }
            (5, false) => matches!(
                offset, 0x060..=0x068 | 0x070..=0x2e8 | 0x300..=0x30c | 0x3a0 | 0x3a8..=0x3bc | 0x3fc
            ),
            _ => false,
        }
    }

    #[test]
    fn all_4608_attribute_records_match_the_managed_abi() {
        let mut buf = vec![0xa5; 27650];
        // SAFETY: This byte buffer covers 4608 six-byte rows and two guards.
        assert_eq!(
            unsafe { feo_ryu_attributes(buf[1..].as_mut_ptr(), 27648) },
            0
        );
        assert_eq!([buf[0], buf[27649]], [0xa5; 2]);
        for (row, actual) in buf[1..27649].as_chunks::<6>().0.iter().enumerate() {
            let stage = row / 768;
            let write = row % 768 >= 384;
            let off = row % 384 * 4;
            let valid = allowed(stage, write, off);
            let word = off / 4;
            let lane = (word % 4) as u8;
            let (io, index) = match off {
                0x060..=0x06c => ([24, 19, 41, 22][word % 4], 255),
                0x070..=0x07c => (if stage == 5 && valid { 9 } else { 23 }, lane),
                0x080..=0x27c => (38, lane),
                0x280..=0x2bc => ([12, 13, 1, 2][word / 4 - 40], lane),
                0x2c0..=0x2dc => (5, (word % 8) as u8),
                0x2e0 | 0x2e4 => (21, lane),
                0x2e8 => (8, 255),
                0x2f0 | 0x2f4 => (32, lane),
                0x2f8 => (16, 255),
                0x2fc => (39, 255),
                0x300..=0x30c => (35, lane),
                0x3a0 => (42, 0),
                0x3a8..=0x3b0 => (45, (word - 234) as u8),
                0x3b4..=0x3bc => (44, (word - 237) as u8),
                0x3fc => (14, 255),
                0x400..=0x40c => (34, lane),
                0x410 | 0x414 => (33, lane),
                0x418..=0x5fc => (38, (word - 262) as u8 % 4),
                _ => (0, 255),
            };
            let expected = if valid {
                let storage = match (write, off >= 0x400) {
                    (false, false) => 1,
                    (false, true) => 2,
                    (true, false) => 3,
                    (true, true) => 4,
                };
                let query = match (off, stage) {
                    (0x068, 1..=3) => 1,
                    (0x3a0, _) => 2,
                    _ => 0,
                };
                let invocation = u8::from(stage == 2 && storage == 3);
                let location = match off {
                    0x080..=0x27c => (off / 16 - 8) as u8,
                    0x418..=0x5fc => ((off - 0x418) / 16) as u8,
                    _ => 255,
                };
                let count = if io == 38 {
                    3
                } else if index == 255 {
                    1
                } else {
                    2
                };
                let primitive = u8::from((2..=4).contains(&stage) && !write);
                let shape = invocation | (count << 1) | (primitive << 3);
                [io, storage, query, shape, location, index]
            } else {
                [io, 0, 0, 0, 255, 255]
            };
            assert_eq!(
                *actual, expected,
                "stage {stage}, output {write}, offset {off:#x}"
            );
        }
    }

    #[test]
    fn stage_links_match_ordered_free_lists() {
        let mut seed = 0u32;
        for case in 0..512 {
            let writes = seed;
            let next = !seed.rotate_left(case % 32);
            let inputs = seed.swap_bytes();
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            for pass in [0, 1] {
                let mut buf = [0xa5u8; 106];
                // SAFETY: The byte buffer has 104 writable bytes between guards.
                let status = unsafe {
                    feo_ryu_attribute_layout(
                        writes,
                        seed,
                        inputs,
                        next,
                        pass,
                        buf[1..].as_mut_ptr().cast(),
                        104,
                    )
                };
                assert_eq!(status, 0);
                assert_eq!([buf[0], buf[105]], [0xa5; 2]);
                let outputs = if pass == 1 { writes } else { writes | next };
                let forwarded = if pass == 1 { next & !writes } else { seed };
                assert_eq!(buf[1..5], outputs.to_ne_bytes());
                assert_eq!(buf[5..9], forwarded.to_ne_bytes());
                for (group, mask) in [inputs, next, outputs].into_iter().enumerate() {
                    let free: Vec<u8> = (0..32).filter(|&i| mask & (1 << i) == 0).collect();
                    for i in 0..32 {
                        let fallback = if group == 2 { None } else { free.last() };
                        let slot = free.get(i).or(fallback).copied().unwrap_or(255);
                        assert_eq!(buf[9 + 32 * group + i], slot, "case {case}, group {group}");
                    }
                }
            }
        }
    }
}
