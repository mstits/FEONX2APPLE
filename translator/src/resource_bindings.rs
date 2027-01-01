// SPDX-License-Identifier: MIT
//! Binding metadata, texture declarations and shader memory allocation plans.
//! Adapted from Ryujinx.Graphics.Shader's ResourceManager, SamplerType,
//! TextureFormat and TextureHandle. Copyright (c) Ryujinx Team and
//! Contributors and nxnative contributors.

use std::fmt::Write;

// The bridge loads all combinations once. Accessors in instruction emitters
// can then index immutable data without crossing the native boundary.
pub(crate) const KINDS: usize = 6;
pub(crate) const HANDLE_TYPES: usize = 16;
pub(crate) const INSTRUCTIONS: usize = 119;
pub(crate) const BANKS: usize = 28;
const UNIFORM_SLOTS: usize = 14;
const COMPUTE_BASE: usize = 528 / 4;
const COMPUTE_STRIDE: usize = 16 / 4;
const COMPUTE_SLOTS: usize = 16;
const COMPUTE_WORDS: usize = COMPUTE_BASE + (COMPUTE_SLOTS - 1) * COMPUTE_STRIDE + 1;
pub(crate) const RULES: usize = KINDS + HANDLE_TYPES + INSTRUCTIONS * 8 + BANKS * 2 + COMPUTE_WORDS;
const IMAGE_LOAD: usize = 75;
const IMAGE_STORE: usize = 76;
const IMAGE_ATOMIC: usize = 77;
const LOD: usize = 80;
const QUERY_SAMPLES: usize = 117;
const QUERY_SIZE: usize = 118;

// Bits 0..3 match the pinned TextureUsageFlags. The high bits identify
// the binding table and whether this instruction knows its texture type.
const SCALE_UNSUPPORTED: u8 = 1;
const NEEDS_SCALE: u8 = 2;
const STORE: u8 = 4;
const COHERENT: u8 = 8;
const IMAGE: u8 = 16;
const ACCURATE: u8 = 32;

pub(crate) fn texture_rule(instruction: usize, flags: usize) -> u8 {
    let image = matches!(instruction, IMAGE_LOAD | IMAGE_STORE | IMAGE_ATOMIC);
    let write = matches!(instruction, IMAGE_STORE | IMAGE_ATOMIC);
    let query = matches!(instruction, LOD | QUERY_SAMPLES | QUERY_SIZE);
    let mut rule = if image { IMAGE } else { 0 };
    if !query {
        rule |= ACCURATE;
    }
    if write {
        rule |= STORE;
    }
    if flags & 2 != 0 {
        rule |= COHERENT;
    }
    if image || flags & 1 != 0 || instruction == QUERY_SIZE {
        rule |= NEEDS_SCALE;
        if write || flags & 4 == 0 {
            rule |= SCALE_UNSUPPORTED;
        }
    }
    rule
}

pub(crate) fn binding_rules(rules: &mut [u8]) {
    let (dimensions, rest) = rules.split_at_mut(KINDS);
    dimensions.copy_from_slice(&[0, 1, 1, 2, 3, 3]);
    let (modes, rest) = rest.split_at_mut(HANDLE_TYPES);
    let (table, buffers) = rest.split_at_mut(INSTRUCTIONS * 8);
    // A combined handle needs no second word. Otherwise bits 0..4 hold
    // the sampler shift and bit 5 selects an inline sampler ID. Direct
    // and unknown modes OR an unshifted sampler word from the buffer.
    modes.fill(0);
    modes[..4].copy_from_slice(&[255, 0, 20, 32 | 20]);
    // Uniform slot and compute-word lookups store index + 1 so that a
    // zero byte denotes any hole, including unaligned descriptor addresses.
    buffers.fill(0);
    let (uniform, rest) = buffers.split_at_mut(BANKS);
    let (vectors, compute) = rest.split_at_mut(BANKS);
    for i in 0..UNIFORM_SLOTS {
        uniform[3 + i] = (i + 1) as u8;
    }
    // Each std140 vector packs four entries. The storage length table also
    // contains one uint4 of sparse metadata after the two words per slot.
    vectors[25] = UNIFORM_SLOTS.div_ceil(4) as u8;
    vectors[27] = 32 * 6 / 4;
    for i in 0..COMPUTE_SLOTS {
        compute[COMPUTE_BASE + i * COMPUTE_STRIDE] = (i + 1) as u8;
    }

    for (instruction, variants) in table.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        for (flags, value) in variants.iter_mut().enumerate() {
            *value = texture_rule(instruction, flags);
        }
    }
}

pub(crate) const MEMORY_NAMES: [&str; 31] = [
    "local_memory",
    "shared_memory",
    "hmma_scratch",
    "dm_stage_in",
    "local_vertex_data",
    "local_vertex_index_vr",
    "local_vertex_index_ir",
    "local_topology_remap",
    "local_geometry_output_vertex",
    "local_geometry_output_index",
    "local_geometry_primitive_open",
    "gmem_lo",
    "gmem_hi",
    "gmem_span",
    "gmem_dlo",
    "gmem_dhi",
    "gmem_idx",
    "gmem2_lo",
    "gmem2_hi",
    "gmem2_span",
    "gmem2_dlo",
    "gmem2_dhi",
    "gmem2_idx",
    "gmem_h0lo",
    "gmem_h0hi",
    "gmem_h1lo",
    "gmem_h1hi",
    "gmem_split",
    "gmem_r1",
    "gmem_vec",
    "ttu_state",
];

// Six names per (modifiers, kind) pair. Only sampler names include the
// shadow suffix. The image names also encode the integer component type.
pub(crate) fn names() -> String {
    let mut out = String::with_capacity(6144);
    let kinds = [
        ("", ""),
        ("1d", "1D"),
        ("b", "Buffer"),
        ("2d", "2D"),
        ("3d", "3D"),
        ("cube", "Cube"),
    ];
    for bits in 0..8 {
        let (array, a) = if bits & 1 != 0 {
            ("Array", "a")
        } else {
            ("", "")
        };
        let (multi, m) = if bits & 2 != 0 {
            ("MS", "ms")
        } else {
            ("", "")
        };
        let (shadow, s) = if bits & 4 != 0 {
            ("Shadow", "s")
        } else {
            ("", "")
        };
        for (short, glsl) in kinds {
            let _ = write!(
                out,
                "{short}{m}{a}{s}\0sampler{glsl}{multi}{array}{shadow}\0"
            );
            for prefix in ["texture", "image", "iimage", "uimage"] {
                let _ = write!(out, "{prefix}{glsl}{multi}{array}\0");
            }
        }
    }

    // TextureFormat.Unknown is empty. The other formats in each component
    // group use the same numeric suffixes, except for the three packed forms.
    out.push('\0');
    for channels in ["r", "rg", "rgba"] {
        for suffix in [
            "8", "8_snorm", "8ui", "8i", "16f", "16", "16_snorm", "16ui", "16i", "32f", "32ui",
            "32i",
        ] {
            let _ = write!(out, "{channels}{suffix}\0");
        }
    }
    out.push_str("rgb10_a2\0rgb10_a2ui\0r11f_g11f_b10f\0");
    for name in MEMORY_NAMES {
        out.push_str(name);
        out.push('\0');
    }
    out
}

/// Populate immutable policies and a NUL-separated ASCII name pool.
/// Returns bytes written to the name pool, or -1 on an ABI mismatch.
///
/// # Safety
/// The caller pins disjoint, writable buffers of the specified sizes
/// throughout this call. The policy bytes must also be initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_binding_rules(
    data: *mut u8,
    bytes: i32,
    pool: *mut u8,
    capacity: i32,
) -> i32 {
    if data.is_null() || pool.is_null() || bytes as usize != RULES || capacity <= 0 {
        return -1;
    }
    let labels = names();
    if labels.len() > capacity as usize {
        return -1;
    }
    // SAFETY: Both extents have been checked against the caller's buffers.
    unsafe {
        binding_rules(std::slice::from_raw_parts_mut(data, RULES));
        std::ptr::copy_nonoverlapping(labels.as_ptr(), pool, labels.len());
    }
    labels.len() as i32
}

// An input row is a descriptor's array length. Return its stable position
// with a complemented index for arrays, which alone may carry C2-slot proof.
fn positions(rows: &mut [i32]) {
    let mut single = 0;
    let mut array = rows.iter().filter(|&&length| length <= 1).count() as i32;
    for length in rows {
        if *length > 1 {
            *length = !array;
            array += 1;
        } else {
            *length = single;
            single += 1;
        }
    }
}

/// Assign positions to a complete shader texture or image descriptor table.
///
/// # Safety
/// For a positive count, the caller must pin that many initialized i32s
/// with exclusive access for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_texture_positions(data: *mut i32, count: i32) -> i32 {
    if data.is_null() || count <= 0 {
        return -1;
    }
    // SAFETY: The bridge lends its contiguous array of descriptor lengths.
    positions(unsafe { std::slice::from_raw_parts_mut(data, count as usize) });
    0
}

// AggregateType values and memory flags used in (name, type, words, flags).
const U32: i32 = 6;
const U32_ARRAY: i32 = 1024 | U32;
const F32_ARRAY: i32 = 1024 | 3;
const SHARED: i32 = 1;
const ZERO: i32 = 2;
const GROUP_MAX: usize = 6;
type Memory = [i32; 4];

pub(crate) fn memories(
    rows: &mut [Memory; GROUP_MAX],
    group: i32,
    value: i32,
    vertices: i32,
    stage: i32,
) -> i32 {
    match group {
        0 | 1 => {
            // Local and shared fallback sizes are in bytes. DivRoundUp<int>
            // uses unchecked addition followed by signed division.
            let fallback = if group == 0 { 128 } else { 4096 };
            let bytes = if value <= 0 { fallback } else { value };
            rows[0] = [group, U32_ARRAY, bytes.wrapping_add(3) / 4, group];
        }
        2 => rows[0] = [2, U32_ARRAY, value.wrapping_mul(256), SHARED],
        3 => rows[0] = [3, U32_ARRAY, value, SHARED],
        4 => {
            rows[0] = [4, F32_ARRAY, value, 0];
            match stage & 255 {
                1 => {
                    rows[1] = [5, U32, 1, 0];
                    rows[2] = [6, U32, 1, 0];
                    return 3;
                }
                4 => {
                    rows[1] = [7, U32_ARRAY, vertices, 0];
                    rows[2] = [8, U32, 1, 0];
                    rows[3] = [9, U32, 1, 0];
                    // Independent geometry input also tracks an open primitive.
                    if stage & 256 == 0 {
                        return 4;
                    }
                    rows[4] = [10, U32, 1, 0];
                    return 5;
                }
                _ => {}
            }
        }
        5..=7 => {
            // The two register caches need an initial zero span. Their last
            // word is a write-log index. The two-span base helper always
            // returns all six words and defines them before any use.
            let base = 11 + (group - 5) * 6;
            let flags = if group == 7 { 0 } else { ZERO };
            let count = if group == 7 || value != 0 { 6 } else { 5 };
            for (i, row) in rows[..count].iter_mut().enumerate() {
                *row = [base + i as i32, U32, 1, flags];
            }
            return count as i32;
        }
        8 => rows[0] = [29, U32_ARRAY, 3, 0],
        9 => rows[0] = [30, U32_ARRAY, 48, ZERO],
        _ => return -1,
    }
    1
}

/// Plan one group of stage memories. Cache groups are allocated lazily,
/// only on first use, and individual IR operations reuse the assigned IDs.
///
/// # Safety
/// The caller must pin an exclusive, initialized span of exactly six rows
/// of four i32s when passing a capacity of six.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_memory_plan(
    data: *mut i32,
    capacity: i32,
    group: i32,
    value: i32,
    vertices: i32,
    stage: i32,
) -> i32 {
    if data.is_null() || capacity as usize != GROUP_MAX {
        return -1;
    }
    // SAFETY: The supplied 24-word span has the same alignment as i32.
    let rows = unsafe { &mut *data.cast::<[Memory; GROUP_MAX]>() };
    memories(rows, group, value, vertices, stage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn names_and_rules_are_synchronized_with_the_bridge() {
        let mut data = [0xaa; RULES];
        let mut pool = [0; 8192];
        // SAFETY: Disjoint output buffers span the declared byte counts.
        let used = unsafe {
            feo_ryu_binding_rules(
                data.as_mut_ptr(),
                RULES as i32,
                pool.as_mut_ptr(),
                pool.len() as i32,
            )
        };
        assert!(used > 0);
        let strings: Vec<_> = std::str::from_utf8(&pool[..used as usize])
            .unwrap()
            .split_terminator('\0')
            .collect();
        assert_eq!(strings.len(), 6 * 8 * 6 + 40 + 31);
        assert_eq!(strings[1], "sampler");
        let i = (7 * 6 + 3) * 6;
        assert_eq!(
            strings[i..i + 6],
            [
                "2dmsas",
                "sampler2DMSArrayShadow",
                "texture2DMSArray",
                "image2DMSArray",
                "iimage2DMSArray",
                "uimage2DMSArray"
            ]
        );
        assert_eq!(strings[288], "");
        assert_eq!(strings[288 + 22], "rg32f");
        assert_eq!(strings[288 + 30], "rgba16");
        assert_eq!(strings[288 + 39], "r11f_g11f_b10f");
        assert_eq!(strings[328..], MEMORY_NAMES);
        assert_eq!(data[..6], [0, 1, 1, 2, 3, 3]);
        assert_eq!(data[6..10], [255, 0, 20, 52]);
        assert_eq!(data[10..22], [0; 12]);
        assert!(!data.contains(&0xaa));
    }

    #[test]
    fn all_texture_operations_have_the_expected_binding_and_usage() {
        let mut rules = [0; RULES];
        binding_rules(&mut rules);
        for inst in 0..119 {
            for flags in 0..8 {
                let mut expected = match inst {
                    75 => IMAGE | ACCURATE | NEEDS_SCALE,
                    76 | 77 => IMAGE | ACCURATE | STORE | NEEDS_SCALE,
                    80 | 117 => 0,
                    118 => NEEDS_SCALE,
                    _ => ACCURATE,
                };
                if flags & 1 != 0 {
                    expected |= NEEDS_SCALE;
                }
                if flags & 2 != 0 {
                    expected |= COHERENT;
                }
                if expected & NEEDS_SCALE != 0 && (flags & 4 == 0 || expected & STORE != 0) {
                    expected |= SCALE_UNSUPPORTED;
                }
                assert_eq!(
                    rules[22 + inst * 8 + flags],
                    expected,
                    "inst {inst}, flags {flags}"
                );
            }
        }
    }

    #[test]
    fn compute_words_and_stage_uniform_slots_do_not_alias_padding() {
        let mut rules = [0; RULES];
        binding_rules(&mut rules);
        let base = KINDS + HANDLE_TYPES + INSTRUCTIONS * 8;
        for slot in 0..28 {
            let uniform = if (3..17).contains(&slot) {
                (slot - 2) as u8
            } else {
                0
            };
            assert_eq!(rules[base + slot], uniform);
            let vectors = match slot {
                25 => 4,
                27 => 48,
                _ => 0,
            };
            assert_eq!(rules[base + 28 + slot], vectors);
        }
        for (word, &entry) in rules[base + 56..].iter().enumerate() {
            let expected = if (132..=192).contains(&word) && word % 4 == 0 {
                (1 + (word - 132) / 4) as u8
            } else {
                0
            };
            assert_eq!(entry, expected);
        }
    }

    #[test]
    fn descriptor_permutation_preserves_both_insertion_orders() {
        for n in 1..513usize {
            let mut lengths: Vec<_> = (0..n)
                .map(|i| ((i * i + 3 * n + i * n) % 9) as i32 - 2)
                .collect();
            let mut ids: Vec<_> = (0..n).collect();
            ids.sort_by_key(|&i| lengths[i] > 1);
            let input = lengths.clone();
            // SAFETY: lengths is a mutable initialized buffer of n words.
            assert_eq!(
                unsafe { feo_ryu_texture_positions(lengths.as_mut_ptr(), n as i32) },
                0
            );
            for (position, index) in ids.into_iter().enumerate() {
                let target = position as i32;
                assert_eq!(
                    lengths[index],
                    if input[index] > 1 { !target } else { target }
                );
            }
        }
    }

    fn memory(group: i32, value: i32, vertices: i32, stage: i32) -> Vec<Memory> {
        let mut rows = [[-1; 4]; GROUP_MAX];
        // SAFETY: Six exclusive, initialized records back this call.
        let n = unsafe {
            feo_ryu_memory_plan(
                rows.as_mut_ptr().cast(),
                GROUP_MAX as i32,
                group,
                value,
                vertices,
                stage,
            )
        };
        assert!((1..=6).contains(&n));
        rows[..n as usize].to_vec()
    }

    #[test]
    fn shared_and_local_rounding_are_signed_and_unchecked() {
        assert_eq!(memory(0, -5, 0, 0), [[0, U32_ARRAY, 32, 0]]);
        assert_eq!(memory(1, 0, 0, 0), [[1, U32_ARRAY, 1024, SHARED]]);
        assert_eq!(memory(0, i32::MAX, 0, 0)[0][2], -536870911);
        for bytes in 1..=1024 {
            assert_eq!(memory(0, bytes, 0, 0)[0][2], (bytes + 3) / 4);
            assert_eq!(memory(1, bytes, 0, 0)[0][2], (bytes + 3) / 4);
        }
        assert_eq!(memory(2, 7, 0, 0), [[2, U32_ARRAY, 1792, SHARED]]);
        assert_eq!(memory(3, 999, 0, 0), [[3, U32_ARRAY, 999, SHARED]]);
    }

    #[test]
    fn vertex_geometry_and_raw_cache_memory_groups() {
        assert_eq!(
            memory(4, 12, 2, 1),
            [[4, F32_ARRAY, 12, 0], [5, U32, 1, 0], [6, U32, 1, 0]]
        );
        let geometry = memory(4, 17, 6, 4);
        assert_eq!(
            geometry,
            [
                [4, F32_ARRAY, 17, 0],
                [7, U32_ARRAY, 6, 0],
                [8, U32, 1, 0],
                [9, U32, 1, 0]
            ]
        );
        let fixed = memory(4, 17, 6, 260);
        assert_eq!(fixed[..4], geometry);
        assert_eq!(fixed[4], [10, U32, 1, 0]);
        for (kind, base) in [(5, 11), (6, 17), (7, 23)] {
            for indexed in [false, true] {
                let cache = memory(kind, indexed.into(), 0, 0);
                assert_eq!(cache.len(), if indexed || kind == 7 { 6 } else { 5 });
                for (i, row) in cache.iter().enumerate() {
                    assert_eq!(
                        *row,
                        [base + i as i32, U32, 1, if kind == 7 { 0 } else { ZERO }]
                    );
                }
            }
        }
        assert_eq!(memory(8, 0, 0, 0), [[29, U32_ARRAY, 3, 0]]);
        assert_eq!(memory(9, 0, 0, 0), [[30, U32_ARRAY, 48, ZERO]]);
    }

    #[test]
    fn malformed_calls_fail_without_partial_writes() {
        let mut data = [123; RULES];
        let mut tiny = [0u8; 4];
        let mut rows = [[8; 4]; GROUP_MAX];
        // SAFETY: All slices are distinct initialized buffers. The null
        // descriptor pointer must be rejected before constructing a slice.
        unsafe {
            assert_eq!(
                feo_ryu_binding_rules(data.as_mut_ptr(), RULES as i32, tiny.as_mut_ptr(), 4),
                -1
            );
            assert_eq!(feo_ryu_texture_positions(ptr::null_mut(), 1), -1);
            assert_eq!(
                feo_ryu_memory_plan(rows.as_mut_ptr().cast(), 5, 0, 0, 0, 0),
                -1
            );
            assert_eq!(
                feo_ryu_memory_plan(rows.as_mut_ptr().cast(), 6, 10, 0, 0, 0),
                -1
            );
        }
        assert_eq!(tiny, [0; 4]);
        assert_eq!(data, [123; RULES]);
        assert_eq!(rows, [[8; 4]; GROUP_MAX]);
    }
}
