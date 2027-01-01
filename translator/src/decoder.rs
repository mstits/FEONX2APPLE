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
pub(super) struct PatchSet {
    mask: u32,
    order: [u8; 32],
}

impl PatchSet {
    pub(super) fn locations(&self) -> &[u8] {
        &self.order[..self.mask.count_ones() as usize]
    }

    fn add(&mut self, index: u32) {
        let bit = 1 << index;
        if self.mask & bit == 0 {
            self.order[self.mask.count_ones() as usize] = index as u8;
            self.mask |= bit;
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Usage {
    pub inputs: [u64; 2],
    pub outputs: u32,
    pub features: u32,
    pub patch_inputs: PatchSet,
    pub patch_outputs: PatchSet,
    pub clip: u8,
    pub indexed: u8,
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

    pub(super) fn maxwell(&mut self, stage: u32, [op, meta]: [u64; 2], outputs: &[i32]) {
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
    // The low word contains FeatureFlags. Keep the ordered patch lists
    // separate from the sorted component and output masks.
    pub(super) fn write(&self, out: &mut Vec<u64>) {
        out.push(self.features as u64 | (self.clip as u64) << 32 | (self.indexed as u64) << 40);
        for mut bits in [
            self.inputs[0] as u128 | (self.inputs[1] as u128) << 64,
            self.outputs as u128,
        ] {
            out.push(bits.count_ones() as u64);
            while bits != 0 {
                out.push(bits.trailing_zeros() as u64);
                bits &= bits - 1;
            }
        }
        for patch in [&self.patch_inputs, &self.patch_outputs] {
            let locations = patch.locations();
            out.push(locations.len() as u64);
            out.extend(locations.iter().copied().map(u64::from));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn append(usage: &mut Usage, stage: u32, ampere: bool, pairs: &[[u64; 2]], words: &[i32]) {
        for &pair in pairs {
            if ampere {
                usage.ampere(stage, pair);
            } else {
                usage.maxwell(stage, pair, words);
            }
        }
    }

    #[test]
    fn export_orders_sparse_masks_and_keeps_first_patch_encounters() {
        let mut usage = Usage {
            inputs: [5, 1 << 63],
            outputs: (1 << 31) | 2,
            features: STORE,
            indexed: 3,
            clip: 0x81,
            ..Usage::default()
        };
        for i in [30, 1, 4, 30] {
            usage.patch_inputs.add(i);
        }
        usage.patch_outputs.add(7);
        let mut out = vec![];
        usage.write(&mut out);
        assert_eq!(
            out,
            [0x0381_0000_1000, 3, 0, 2, 127, 2, 1, 31, 3, 30, 1, 4, 1, 7]
        );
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
    fn patch_order_survives_repeated_access_and_indexing() {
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
