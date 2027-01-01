// SPDX-License-Identifier: MIT
//! Shader resource layout and descriptor finalization, adapted from Ryujinx
//! Translation/ResourceReservations.cs and Translation/ResourceManager.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use std::collections::HashMap;

// The fixed and compact maps both fit 16 system words plus 32 float4s.
// Each occupied word stores (IoVariable, location, component) as three bytes.
// Zero denotes the hole in the independent geometry-stage input layout.
const HEADER: usize = 14;
const MAP: usize = 16 + 32 * 4;
const FULL: usize = HEADER + 2 * MAP;
const CLIP_DISTANCE: i32 = 5;
const LAYER: i32 = 19;
const POINT_SIZE: i32 = 22;
const POSITION: i32 = 23;
const USER: i32 = 38;
const VIEWPORT_INDEX: i32 = 41;
const VIEWPORT_MASK: i32 = 42;

fn offsets(dst: &mut [i32], usage: [i32; 3], fixed: bool) -> i32 {
    // Fixed inputs always expose all clips, layer and viewport index. Word
    // 15 is padding, even on hosts that support the viewport mask.
    let [features, clips, locations] = if fixed { [3, 255, -1] } else { usage };
    for (component, entry) in dst[..4].iter_mut().enumerate() {
        *entry = POSITION | (component as i32) << 16;
    }
    dst[4] = POINT_SIZE;
    let mut next = 5;
    let mut clips = clips as u8;
    while clips != 0 {
        dst[next] = CLIP_DISTANCE | (clips.trailing_zeros() as i32) << 16;
        next += 1;
        clips &= clips - 1;
    }
    for (bit, variable) in [(1, LAYER), (2, VIEWPORT_INDEX), (4, VIEWPORT_MASK)] {
        if features & bit != 0 {
            dst[next] = variable;
            next += 1;
        }
    }
    if fixed {
        dst[next] = 0;
        next += 1;
    }
    let mut locations = locations as u32;
    while locations != 0 {
        let base = USER | (locations.trailing_zeros() as i32) << 8;
        for component in 0..4 {
            dst[next] = base | component << 16;
            next += 1;
        }
        locations &= locations - 1;
    }
    next as i32
}

pub(crate) fn reservations(data: &mut [i32]) -> Option<()> {
    let (header, maps) = data.split_first_chunk_mut::<HEADER>()?;
    let [tfe, vertex, input_mode, ..] = *header;
    let input_usage = [header[3], header[4], header[5]];
    let output_usage = [header[6], header[7], header[8]];
    if !matches!(tfe, 0 | 1)
        || !matches!(vertex, 0 | 1)
        || !matches!(input_mode, 0..=2)
        || (maps.is_empty() && input_mode != 0)
        || (!maps.is_empty() && (vertex == 0 || maps.len() != 2 * MAP))
    {
        return None;
    }
    // The support buffer always owns constant slot zero. Transform feedback
    // consumes four storage slots before the three vertex-as-compute outputs.
    let storage = 4 * tfe;
    *header = [
        // Reserved constant buffers, storage buffers, textures and images.
        1 + vertex,
        storage + 3 * vertex,
        (2 + 32) * vertex,
        0,
        // Vertex state and the three output buffers.
        vertex,
        storage * vertex,
        (storage + 1) * vertex,
        (storage + 2) * vertex,
        // Index, remap, transform feedback and vertex texture base bindings.
        0,
        vertex,
        0,
        2 * vertex,
        // Input and output strides in words, filled below.
        0,
        0,
    ];
    if !maps.is_empty() {
        let (input, output) = maps.split_at_mut(MAP);
        if input_mode != 0 {
            header[12] = offsets(input, input_usage, input_mode == 2);
        }
        header[13] = offsets(output, output_usage, false);
    }
    Some(())
}

/// Reserve bindings and optionally generate both vertex-as-compute maps.
/// Header input: transform feedback, vertex-as-compute, input mode (absent,
/// compact or fixed), and two (features, clip mask, user mask) triples.
///
/// # Safety
/// For an accepted word count, `data` must point to that many exclusive,
/// initialized i32s pinned for this synchronous call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_reservations(data: *mut i32, words: i32) -> i32 {
    if data.is_null() || !matches!(words as usize, HEADER | FULL) {
        return -1;
    }
    // SAFETY: The caller supplies the checked span described above.
    let plan = unsafe { std::slice::from_raw_parts_mut(data, words as usize) };
    if reservations(plan).is_some() { 0 } else { -1 }
}

// Pinned SamplerType, TextureFlags and Instruction values.
const KIND: i32 = 0xff;
const TEX_1D: i32 = 1;
const TEX_2D: i32 = 3;
const ARRAY: i32 = 1 << 8;
const MULTISAMPLE: i32 = 1 << 9;
const BINDLESS: i32 = 1;
const IMAGE_LOAD: i32 = 75;
const IMAGE_ATOMIC: i32 = 77;
const SAMPLE: i32 = 116;
type Row = [i32; 6];

#[derive(Default)]
struct Uses {
    kind: i32,
    array: bool,
    incompatible: bool,
}

// Inspect all functions together. A descriptor array already consumes its
// first operand as an index. Only a single texture can acquire a layer here.
pub(crate) fn unify(rows: &mut [Row]) {
    let mut groups: HashMap<(i32, i32), Uses> = HashMap::new();
    for row in rows.iter_mut() {
        let [set, binding, ty, inst, flags, length] = *row;
        if length != 1
            || ty == 0
            || flags & BINDLESS != 0
            || matches!(inst & 0xffff, IMAGE_LOAD..=IMAGE_ATOMIC)
        {
            row[5] = 0;
            continue;
        }
        let group = groups.entry((set, binding)).or_default();
        let kind = ty & KIND;
        group.incompatible |= !matches!(kind, TEX_1D | TEX_2D)
            || ty & MULTISAMPLE != 0
            || (group.kind != 0 && group.kind != kind);
        group.kind = kind;
        group.array |= ty & ARRAY != 0;
    }

    for row in rows {
        let [set, binding, ty, inst, _, eligible] = *row;
        row[5] = 0;
        if eligible == 0 || ty & ARRAY != 0 {
            continue;
        }
        let Some(group) = groups.get(&(set, binding)) else {
            continue;
        };
        if !group.incompatible && group.array {
            // A non-sample only changes type. Insert layer zero immediately
            // after the coordinates for a sample, before any optional args.
            row[5] = match (inst, group.kind) {
                (SAMPLE, TEX_1D) => 1,
                (SAMPLE, TEX_2D) => 2,
                _ => -1,
            };
        }
    }
}

/// Input rows hold (set, binding, sampler type, instruction, texture flags,
/// declaration length). Replace the length with 0 (unchanged), -1 (promote
/// type only), or the source index at which to insert layer zero.
///
/// # Safety
/// The caller must pin exclusive, initialized rows of six i32s for the
/// supplied positive count until the function returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_unify_arrays(data: *mut i32, count: i32) -> i32 {
    if data.is_null() || count <= 0 {
        return -1;
    }
    // SAFETY: The managed span is contiguous and Row has i32 alignment.
    unify(unsafe { std::slice::from_raw_parts_mut(data.cast::<Row>(), count as usize) });
    0
}

pub(crate) fn descriptors(rows: &mut [Row], storage: bool, written: u32, bounded: u32) -> i32 {
    let mut count = 0;
    for index in 0..rows.len() {
        let [set, binding, slot, key, used, _] = rows[index];
        if binding < 0 || (!storage && used == 0) {
            continue;
        }
        rows[count] = if storage {
            let mask = 1u32.wrapping_shl(slot as u32);
            let flags = i32::from(written & mask != 0) | (i32::from(bounded & mask != 0) << 1);
            [set, binding, slot, (key >> 16) & 255, key & 0xffff, flags]
        } else {
            [set, binding, slot, 0, 0, key.wrapping_mul(4)]
        };
        count += 1;
    }
    count as i32
}

/// Compact one buffer table in place, retaining iteration order. Storage
/// rows carry packed CB keys. Uniform rows carry fixed word counts and use bits.
///
/// # Safety
/// The caller must pin exclusive, initialized rows of six i32s for the
/// supplied positive count until the function returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_buffer_descriptors(
    data: *mut i32,
    count: i32,
    storage: i32,
    written: u32,
    bounded: u32,
) -> i32 {
    if data.is_null() || count <= 0 || !matches!(storage, 0 | 1) {
        return -1;
    }
    // SAFETY: The managed span is contiguous and Row has i32 alignment.
    let rows = unsafe { std::slice::from_raw_parts_mut(data.cast::<Row>(), count as usize) };
    descriptors(rows, storage != 0, written, bounded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(words: &mut [i32]) -> i32 {
        // SAFETY: The slice owns the declared number of initialized words.
        unsafe { feo_ryu_reservations(words.as_mut_ptr(), words.len() as i32) }
    }

    #[test]
    fn reservation_counts_and_first_bindings() {
        for (tfe, vertex, expected) in [
            (0, 0, [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            (1, 0, [1, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            (0, 1, [2, 3, 34, 0, 1, 0, 1, 2, 0, 1, 0, 2, 0, 0]),
            (1, 1, [2, 7, 34, 0, 1, 4, 5, 6, 0, 1, 0, 2, 0, 0]),
        ] {
            let mut plan = [0; HEADER];
            plan[..2].copy_from_slice(&[tfe, vertex]);
            assert_eq!(layout(&mut plan), 0);
            assert_eq!(plan, expected);
        }
    }

    #[test]
    fn fixed_geometry_has_a_hole_where_full_output_has_viewport_mask() {
        let mut plan = [0; FULL];
        plan[..9].copy_from_slice(&[0, 1, 2, 0, 0, 0, 7, 255, -1]);
        assert_eq!(layout(&mut plan), 0);
        assert_eq!(plan[12..14], [144, 144]);
        let (input, output) = plan[HEADER..].split_at(MAP);
        assert_eq!(input[..15], output[..15]);
        assert_eq!(input[15], 0);
        assert_eq!(output[15], VIEWPORT_MASK);
        assert_eq!(input[16..], output[16..]);
        assert_eq!(input[143], USER | 31 << 8 | 3 << 16);
    }

    #[test]
    fn sparse_locations_and_clips_pack_in_increasing_order() {
        for seed in 0..1024i32 {
            let features = seed % 8;
            let clips = seed & 255;
            let locations = seed.wrapping_mul(0x62a9_d9ed);
            let mut plan = [0; FULL];
            plan[1] = 1;
            plan[6..9].copy_from_slice(&[features, clips, locations]);
            assert_eq!(layout(&mut plan), 0);
            assert_eq!(plan[12], 0);
            let mut expected = vec![
                POSITION,
                POSITION | 1 << 16,
                POSITION | 2 << 16,
                POSITION | 3 << 16,
                POINT_SIZE,
            ];
            for n in 0..8 {
                if clips & (1 << n) != 0 {
                    expected.push(CLIP_DISTANCE | (n << 16));
                }
            }
            for (n, kind) in [LAYER, VIEWPORT_INDEX, VIEWPORT_MASK]
                .into_iter()
                .enumerate()
            {
                if features & (1 << n) != 0 {
                    expected.push(kind);
                }
            }
            for n in 0..32 {
                if locations & (1 << n) != 0 {
                    expected.extend((0..4).map(|c| USER | (n << 8) | (c << 16)));
                }
            }
            let first = HEADER + MAP;
            assert_eq!(plan[first..first + plan[13] as usize], expected);
        }
    }

    #[test]
    fn only_mixed_single_textures_gain_a_layer() {
        for (kind, layer) in [
            (1, 1),
            (2, 0),
            (3, 2),
            (4, 0),
            (5, 0),
            (TEX_2D | MULTISAMPLE, 0),
        ] {
            let mut rows = [
                [2, 7, kind, SAMPLE, 0, 1],
                [2, 7, kind | ARRAY, SAMPLE, 0, 1],
                [2, 7, kind, 118, 0, 1],
                [2, 7, 5, IMAGE_ATOMIC | 1 << 16, 0, 1],
                [2, 7, 4, SAMPLE, BINDLESS, 1],
                [3, 7, kind, SAMPLE, 0, 1],
                [3, 8, kind, SAMPLE, 0, 4],
                [3, 8, kind | ARRAY, SAMPLE, 0, 4],
                [2, 9, kind, SAMPLE, 0, 1],
                [2, 9, kind | ARRAY | MULTISAMPLE, SAMPLE, 0, 1],
            ];
            // SAFETY: Every six-word row is initialized and uniquely borrowed.
            let result =
                unsafe { feo_ryu_unify_arrays(rows.as_mut_ptr().cast(), rows.len() as i32) };
            assert_eq!(result, 0);
            let query = if layer == 0 { 0 } else { -1 };
            assert_eq!(
                rows.map(|row| row[5]),
                [layer, 0, query, 0, 0, 0, 0, 0, 0, 0]
            );
        }
    }

    #[test]
    fn descriptor_compaction_keeps_original_slots_and_masks() {
        let mut storage = [
            [3, -1, 2, 0, 0, 0],
            [2, 37, 31, 0xff_ffff, 0, 0],
            [1, 38, 1, 0x03_4567, 0, 0],
            [1, 39, 0, 0, 0, 0],
        ];
        // SAFETY: The exclusive span covers all four six-word records.
        let n = unsafe {
            feo_ryu_buffer_descriptors(storage.as_mut_ptr().cast(), 4, 1, 0x8000_0001, 0x8000_0002)
        };
        assert_eq!(n, 3);
        assert_eq!(
            storage[..3],
            [
                [2, 37, 31, 255, 65535, 3],
                [1, 38, 1, 3, 0x4567, 2],
                [1, 39, 0, 0, 0, 1]
            ]
        );
        let mut uniforms = [
            [0, 1, 2, 40, 0, 0],
            [0, 9, 3, i32::MAX, 1, 0],
            [0, 10, 4, 7, 1, 0],
        ];
        assert_eq!(descriptors(&mut uniforms, false, 0, 0), 2);
        assert_eq!(uniforms[..2], [[0, 9, 3, 0, 0, -4], [0, 10, 4, 0, 0, 28]]);
    }

    #[test]
    fn malformed_layouts_and_missing_tables_are_rejected() {
        assert_eq!(layout(&mut [0; HEADER - 1]), -1);
        assert_eq!(layout(&mut [0; FULL]), -1);
        let mut bad = [0; HEADER];
        bad[0] = 2;
        assert_eq!(layout(&mut bad), -1);
        // SAFETY: Both functions reject null pointers before accessing rows.
        unsafe {
            assert_eq!(feo_ryu_unify_arrays(std::ptr::null_mut(), 1), -1);
            assert_eq!(
                feo_ryu_buffer_descriptors(std::ptr::null_mut(), 1, 0, 0, 0),
                -1
            );
        }
    }
}
