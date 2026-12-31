// SPDX-License-Identifier: MIT
//! Decoder feature and attribute discovery for Maxwell and Ampere, adapted
//! from Ryujinx.Graphics.Shader/Decoders/{Decoder,DecoderAmpere}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

const COMPUTE: u32 = 0;
const VERTEX: u32 = 1;
const HULL: u32 = 2;
const GEOMETRY: u32 = 4;
const FRAGMENT: u32 = 5;

// Translation/FeatureFlags.cs
const FRAG_XY: u32 = 1 << 1;
const BINDLESS: u32 = 1 << 2;
const INSTANCE_ID: u32 = 1 << 3;
const RT_LAYER: u32 = 1 << 5;
const SHUFFLE: u32 = 1 << 6;
const VIEWPORT_INDEX: u32 = 1 << 7;
const VIEWPORT_MASK: u32 = 1 << 8;
const FIXED_FUNC: u32 = 1 << 9;
const LOCAL: u32 = 1 << 10;
const SHARED: u32 = 1 << 11;
const STORE: u32 = 1 << 12;
const DIRECT_CBE: u32 = 1 << 14;
const SAMPLE_MASK: u32 = 1 << 15;

const PATCH_START: u32 = 0x18;
const PATCH_END: u32 = 0x200;
const USER_START: u32 = 0x80;
const USER_END: u32 = 0x280;

// The next stage assigns free locations in HashSet insertion order.
#[derive(Default, Debug, PartialEq, Eq)]
#[repr(C)]
struct PatchSet {
    mask: u32,
    order: [u8; 32],
}

impl PatchSet {
    fn add(&mut self, index: u32) {
        let bit = 1 << index;
        if self.mask & bit == 0 {
            self.order[self.mask.count_ones() as usize] = index as u8;
            self.mask |= bit;
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Usage {
    inputs: [u64; 2],
    outputs: u32,
    features: u32,
    patch_inputs: PatchSet,
    patch_outputs: PatchSet,
    clip: u8,
    pub(super) indexed: u8,
}

impl Usage {
    // Indexed accesses mark all 16 hardware slots. Keep the 32 explicitly
    // addressed slots separate for AttributeUsage.GetFreeUserAttribute.
    fn index(&mut self, store: bool) {
        self.indexed |= if store { 2 } else { 1 };
    }

    fn attribute(&mut self, stage: u32, attr: u32, store: bool, patch: bool) {
        if patch {
            if (PATCH_START..PATCH_END).contains(&attr) {
                let index = (attr - PATCH_START) / 16;
                if store {
                    self.patch_outputs.add(index);
                } else {
                    self.patch_inputs.add(index);
                }
            }
        } else if (USER_START..USER_END).contains(&attr) {
            let component = (attr - USER_START) / 4;
            if store {
                self.outputs |= 1 << (component / 4);
            } else {
                self.inputs[(component / 64) as usize] |= 1 << (component % 64);
            }
        }

        // System attributes can overlap the patch space. Check both.
        if store {
            match attr {
                0x64 if !matches!(stage, COMPUTE | FRAGMENT) => self.features |= RT_LAYER,
                0x68 if stage != FRAGMENT => self.features |= VIEWPORT_INDEX,
                0x3a0 if stage != FRAGMENT => self.features |= VIEWPORT_MASK,
                0x2c0..=0x2dc if attr & 3 == 0 && (VERTEX..=GEOMETRY).contains(&stage) => {
                    self.clip |= 1 << ((attr - 0x2c0) / 4);
                }
                _ => {}
            }
        } else {
            self.features |= match attr {
                0x280..0x2c0 | 0x2e8 | 0x300..0x3a0 => FIXED_FUNC,
                0x70 | 0x74 if stage == FRAGMENT => FRAG_XY,
                0x2f8 if stage == VERTEX => INSTANCE_ID,
                _ => 0,
            };
        }
    }

    fn maxwell(&mut self, stage: u32, [op, meta]: [u64; 2], outputs: &[i32]) {
        // The low byte is the pinned InstName. TexB is bit 13 of InstProps.
        if meta & (1 << 13) != 0 {
            self.features |= BINDLESS;
        }
        let name = meta as u8;
        match name {
            2 | 3 => {
                // ALD / AST
                let offset = (op >> 20) as u32 & 0x7ff;
                let patch = op & (1 << 31) != 0;
                let store = name == 3 || op & (1 << 32) != 0;
                if !patch && offset == 0 && (op >> 8) as u8 != 255 {
                    self.index(store);
                } else {
                    for i in 0..=((op >> 47) as u32 & 3) {
                        self.attribute(stage, offset + i * 4, store, patch);
                    }
                }
            }
            70 => {
                // IPA
                if op & (1 << 38) != 0 {
                    self.index(false);
                } else {
                    self.attribute(stage, (op >> 28) as u32 & 0x3ff, false, false);
                }
            }
            116 if stage == HULL
                && matches!((op >> 20) as u8, 21 | 22)
                && self.features & DIRECT_CBE == 0 =>
            {
                // S2R of either direct circular buffer address register.
                self.features |= DIRECT_CBE;
                for &attr in outputs {
                    self.attribute(stage, attr as u32, true, false);
                }
            }
            125 => self.features |= SHUFFLE,
            111 | 117 => self.features |= SAMPLE_MASK, // RAM, SAM
            83 | 131 => self.features |= LOCAL,        // LDL, STL
            6 | 7 | 84 | 133 => self.features |= SHARED, // ATOMS, ATOMSCAS, LDS, STS
            // ATOM, ATOMCAS, RED, STG and the SUATOM, SURED, SUST families.
            4 | 5 | 112 | 130 | 134..=138 | 143..=148 => self.features |= STORE,
            _ => {}
        }
    }

    pub(super) fn ampere(&mut self, stage: u32, [lo, hi]: [u64; 2]) {
        let opcode = lo & 0xfff;
        match opcode {
            0x326 => self.attribute(stage, (hi as u8 as u32) << 2, false, false),
            0x526 => self.index(false),
            0x321 | 0x322 => {
                let store = opcode == 0x322 || hi & (1 << 15) != 0;
                let patch = hi & (1 << 12) != 0;
                let indexed = (lo >> 24) as u8 != 255;
                if indexed && opcode == 0x322 && patch && hi & (1 << 13) == 0 {
                    // AST.P with a register index can target every patch word,
                    // including the ones overlapping Layer and ViewportIndex.
                    for attr in (PATCH_START..PATCH_END).step_by(4) {
                        self.attribute(stage, attr, true, true);
                    }
                } else if indexed {
                    self.index(store);
                } else {
                    let offset = (lo >> 40) as u32 & 0x3ff;
                    for i in 0..=((hi >> 10) as u32 & 3) {
                        self.attribute(stage, offset + i * 4, store, patch);
                    }
                }
            }
            0x389 | 0x589 | 0x989 | 0xf89 => self.features |= SHUFFLE,
            0x983 | 0x387 | 0x987 => self.features |= LOCAL,
            0x927 | 0x984 | 0x388 | 0x988 | 0x98c | 0x38c | 0xf8c => self.features |= SHARED,
            0x986 | 0x386 | 0x98e | 0x9a8 | 0x3a8 | 0x9a9 | 0x59f | 0xb9b | 0x99b | 0x99d
            | 0x9a0 | 0x9a2 => self.features |= STORE,
            _ => {}
        }
    }
}

/// Append a decoder batch to this shader's usage record. No allocation or
/// retained pointers. An empty batch is valid.
///
/// # Safety
/// The caller pins count instruction pairs, output_count SPH words, and a
/// separate zero-initialized (or previously updated) Usage for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_decoder_usage(
    stage: u32,
    ampere: u32,
    pairs: *const [u64; 2],
    count: i32,
    outputs: *const i32,
    output_count: i32,
    usage: *mut Usage,
    size: i32,
) -> i32 {
    if ampere > 1
        || count < 0
        || output_count < 0
        || size != size_of::<Usage>() as i32
        || usage.is_null()
        || !usage.is_aligned()
        || (count != 0 && (pairs.is_null() || !pairs.is_aligned()))
        || (output_count != 0 && (outputs.is_null() || !outputs.is_aligned()))
    {
        return -1;
    }
    if count == 0 {
        return 0;
    }
    // SAFETY: Nonempty inputs and the disjoint state are pinned by the
    // caller. Signed 32-bit lengths fit in isize bytes on the arm64 target.
    let (usage, pairs) = unsafe {
        (
            &mut *usage,
            std::slice::from_raw_parts(pairs, count as usize),
        )
    };
    if ampere != 0 {
        for &pair in pairs {
            usage.ampere(stage, pair);
        }
    } else {
        let words = if output_count == 0 {
            &[]
        } else {
            // SAFETY: Nonempty pinned SPH words as above.
            unsafe { std::slice::from_raw_parts(outputs, output_count as usize) }
        };
        for &pair in pairs {
            usage.maxwell(stage, pair, words);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{mem::offset_of, ptr::null};

    fn append(usage: &mut Usage, stage: u32, ampere: bool, pairs: &[[u64; 2]], words: &[i32]) {
        // SAFETY: The two input slices and exclusive usage belong to the test.
        let result = unsafe {
            feo_ryu_decoder_usage(
                stage,
                ampere.into(),
                pairs.as_ptr(),
                pairs.len() as i32,
                words.as_ptr(),
                words.len() as i32,
                usage,
                104,
            )
        };
        assert_eq!(result, 0);
    }

    #[test]
    fn managed_layout_and_rejected_batches() {
        assert_eq!(size_of::<Usage>(), 104);
        assert_eq!(offset_of!(Usage, outputs), 16);
        assert_eq!(offset_of!(Usage, features), 20);
        assert_eq!(offset_of!(Usage, patch_inputs), 24);
        assert_eq!(offset_of!(Usage, patch_outputs), 60);
        assert_eq!(offset_of!(Usage, clip), 96);
        assert_eq!(offset_of!(Usage, indexed), 97);
        let mut usage = Usage::default();
        for (mode, len, words, bytes, result) in [
            (0, 0, 0, 104, 0),
            (1, 0, 0, 104, 0),
            (2, 0, 0, 104, -1),
            (0, -1, 0, 104, -1),
            (0, 0, -1, 104, -1),
            (1, 1, 0, 104, -1),
            (0, 0, 1, 104, -1),
            (0, 0, 0, 103, -1),
        ] {
            // SAFETY: The ABI checks for null before constructing either slice.
            let status = unsafe {
                feo_ryu_decoder_usage(0, mode, null(), len, null(), words, &mut usage, bytes)
            };
            assert_eq!(status, result);
            assert_eq!(usage, Usage::default());
        }
    }

    #[test]
    fn all_attribute_components_and_vector_widths() {
        for component in 0..128 {
            let offset = 0x80 + component * 4;
            for width in 1..=4 {
                let mut expected = Usage::default();
                for i in component..component + width {
                    if i >= 128 {
                        expected.features |= FIXED_FUNC;
                    } else {
                        expected.inputs[(i / 64) as usize] |= 1 << (i % 64);
                        expected.outputs |= 1 << (i / 4);
                    }
                }
                let maxwell = (offset << 20) | ((width - 1) << 47);
                let ampere = (offset << 40) | (255 << 24);
                let hi = (width - 1) << 10;
                for (mode, pairs) in [
                    (false, [[maxwell, 2], [maxwell, 3]]),
                    (false, [[maxwell, 2], [maxwell | (1 << 32), 2]]),
                    (true, [[ampere | 0x321, hi], [ampere | 0x322, hi]]),
                    (
                        true,
                        [[ampere | 0x321, hi], [ampere | 0x321, hi | (1 << 15)]],
                    ),
                ] {
                    let mut usage = Usage::default();
                    append(&mut usage, VERTEX, mode, &pairs, &[]);
                    assert_eq!(usage, expected, "component {component}, width {width}");
                }
            }
        }
    }

    #[test]
    fn patch_order_survives_batch_flush_and_indexing() {
        let patch = |index: u64| [0x322 | (255 << 24) | ((0x18 + 16 * index) << 40), 1 << 12];
        let mut usage = Usage::default();
        append(
            &mut usage,
            HULL,
            true,
            &[patch(30), patch(2), patch(30)],
            &[],
        );
        append(&mut usage, HULL, true, &[[0x322, 1 << 12]], &[]);
        assert_eq!(usage.patch_outputs.mask, 0x7fff_ffff);
        let order: Vec<_> = [30, 2].into_iter().chain([0, 1]).chain(3..30).collect();
        assert_eq!(&usage.patch_outputs.order[..31], order);
        assert_eq!(usage.features, RT_LAYER | VIEWPORT_INDEX);
        assert_eq!(usage.indexed, 0);
        append(&mut usage, HULL, true, &[[0x322, 3 << 12], [0x526, 0]], &[]);
        assert_eq!(usage.indexed, 3);
        assert_eq!(usage.outputs, 0);
        assert_eq!(usage.inputs, [0, 0]);
    }

    #[test]
    fn direct_buffer_and_stage_specific_features() {
        let output_words = [0x64, 0x68, 0x80, 0x27c, 0x2c0, 0x2dc, 0x3a0];
        for stage in COMPUTE..=FRAGMENT {
            let mut usage = Usage::default();
            append(&mut usage, stage, false, &[[21 << 20, 116]], &output_words);
            append(&mut usage, stage, false, &[[22 << 20, 116]], &[0x90]);
            if stage == HULL {
                assert_eq!(usage.outputs, 0x8000_0001);
                assert_eq!(usage.clip, 0x81);
                assert_eq!(
                    usage.features,
                    DIRECT_CBE | RT_LAYER | VIEWPORT_INDEX | VIEWPORT_MASK
                );
            } else {
                assert_eq!(usage, Usage::default());
            }

            let mut usage = Usage::default();
            append(
                &mut usage,
                stage,
                false,
                &[
                    [0x70 << 28, 70],
                    [0x2f8 << 28, 70],
                    [0x2c1 << 20, 3],
                    [0x2dc << 20, 3],
                ],
                &[],
            );
            assert_eq!(usage.clip, if (1..=4).contains(&stage) { 128 } else { 0 });
            assert_eq!(
                usage.features,
                [0, INSTANCE_ID, 0, 0, 0, FRAG_XY][stage as usize]
            );
        }
    }
}
