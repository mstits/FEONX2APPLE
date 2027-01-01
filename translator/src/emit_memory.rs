// SPDX-License-Identifier: MIT
//! Maxwell memory and attribute lowering, shared with Ampere after decoding.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit{Memory,Attribute}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

const RZ: i32 = 255;
// Row numbers in the pinned Maxwell instruction table.
const AL2P: u32 = 1;
const ALD: u32 = 2;
const AST: u32 = 3;
const ATOM: u32 = 4;
const CAS: u32 = 5;
const ATOMS: u32 = 6;
const IPA: u32 = 147;
const ISBERD: u32 = 148;
const LDC: u32 = 164;
const LDG: u32 = 165;
const LDL: u32 = 166;
const LDS: u32 = 167;
const OUT_R: u32 = 189;
const OUT_C: u32 = 191;
const RED: u32 = 215;
const STG: u32 = 241;
const STL: u32 = 242;
const STS: u32 = 244;

// StorageKind values. Shared subword stores have byte addresses, whereas
// shared word stores and all local accesses use word addresses.
const LOCAL: i32 = 7;
const SHARED: i32 = 8;
const SHARED8: i32 = 9;
const SHARED16: i32 = 10;
const GLOBAL: i32 = 11;

// Positive values are Instruction.cs atomic instructions. The float cases
// need a retry loop. Keep the original enum payload on diagnostics.
const ADD_FLOAT: i32 = -1;
const ADD_HALF_PAIR: i32 = -2;
const INVALID_TYPE: i32 = -3;
const INVALID_OP: i32 = -4;
const INVALID_CAS: i32 = -5;
const COMPARE_SWAP: i32 = 5;

pub(crate) fn atomic(words: &mut Vec<i32>, op: i32, size: i32) {
    let instruction = match (op, size) {
        (0, 0 | 1) => 3, // add
        (0, 3) => ADD_FLOAT,
        (0, 4) => ADD_HALF_PAIR,
        (1, 1) => 6, // signed min
        (1, 0) => 7,
        (2, 1) => 8, // signed max
        (2, 0) => 9,
        (5, 0 | 1) => 4,  // and
        (6, 0 | 1) => 10, // or
        (7, 0 | 1) => 12, // xor
        (8, 0 | 1) => 11, // exchange
        (0..=2 | 5..=8, _) => INVALID_TYPE,
        _ => INVALID_OP,
    };
    words.extend([
        instruction,
        if instruction == INVALID_OP { op } else { size },
    ]);
}

// Store the low register, signed displacement, optional high register, and
// high-word addend before carry. A negative displacement borrows a word.
// The sentinel 1 omits the carry computation for non-extended addressing.
fn address(words: &mut Vec<i32>, ra: i32, offset: i32, extended: bool) {
    let hi = if extended && ra != RZ { ra + 1 } else { -1 };
    words.extend([ra, offset, hi, if extended { offset >> 31 } else { 1 }]);
}

fn count(size: i32) -> i32 {
    match size {
        5 => 2,
        6 | 7 => 4,
        _ => 1,
    }
}

// Loads stop at RZ. Stores continue through the full transfer, substituting
// the first source register for every register at or beyond RZ.
fn lanes(words: &mut Vec<i32>, rd: i32, size: i32, store: bool, offset: i32) {
    let n = if store {
        count(size)
    } else {
        count(size).min(RZ - rd)
    };
    words.push(n);
    for lane in 0..n {
        let r = if rd + lane < RZ { rd + lane } else { rd };
        words.extend([r, offset + 4 * lane]);
    }
}

// Kind, load/store, extension size (or -1), insertion width, then lanes.
// Emit failure at the original point, after checking the compute stage.
pub(crate) fn local(
    words: &mut Vec<i32>,
    is_shared: bool,
    is_store: bool,
    size: i32,
    rd: i32,
    offset: i32,
) {
    if size > 6 {
        words.extend([-1, is_store as i32, size]);
        return;
    }
    let kind = match (is_shared, is_store, size) {
        (false, _, _) => LOCAL,
        (true, true, 0 | 1) => SHARED8,
        (true, true, 2 | 3) => SHARED16,
        _ => SHARED,
    };
    let extract = if !is_store && size < 4 { size } else { -1 };
    let insert = match (is_store && !is_shared, size) {
        (true, 0 | 1) => 8,
        (true, 2 | 3) => 16,
        _ => 0,
    };
    words.extend([kind, is_store as i32, extract, insert]);
    lanes(words, rd, size, is_store, offset);
}

// The host ranks free user attributes at emission time. Plan the fixed
// function slot relative to that ranking. Layer may reserve its first slot.
const UNMAPPED: i32 = -1;
const LAYER: i32 = -2;
fn slot(attr: i32) -> i32 {
    match attr {
        0x64 => LAYER,
        0x2e8 => 0,                                // fog
        0x280..0x2c0 => 1 + ((attr - 0x280) >> 4), // front and back colors
        0x300..0x3a0 => 5 + ((attr - 0x300) >> 4), // texture coordinates
        _ => UNMAPPED,
    }
}

// ALD and AST share a header: physical address register (-1 for direct),
// patch, lane count, base register and byte offset. ALD also gives the
// optional primitive vertex and output flag. Keep direct ALD to 15 words
// even for a full vec4. Physical lanes need no mapping records.
const LOAD_OUTPUT: i32 = 1;
const SCALE_VERTEX: i32 = 2;
const HALVE_PRIMITIVE: i32 = 4;
const VULKAN_INSTANCE: i32 = 8;
const VULKAN_VERTEX: i32 = 16;
pub(crate) fn ald(
    words: &mut Vec<i32>,
    [dest, src_a, src_b]: [i32; 3],
    imm11: i32,
    al_size: i32,
    patch: bool,
    output: bool,
    physical: bool,
) {
    let n = (al_size + 1).min(RZ - dest);
    let vertex = !patch && (physical || !matches!(imm11, 0x60 | 0x2f0 | 0x2f4));
    let convert = src_b == RZ || patch;
    words.extend([
        if physical { src_a } else { -1 },
        patch as i32,
        n,
        dest,
        imm11,
        if vertex { src_b } else { -1 },
        output as i32,
    ]);
    if physical {
        return;
    }
    for index in 0..n {
        let attr = imm11 + index * 4;
        let mapping = slot(attr);
        let out = output && !matches!(attr, 0x2f0 | 0x2f4);
        let mut flags = if out { LOAD_OUTPUT } else { 0 };
        if convert {
            flags |= match attr {
                0x2f8 if !patch && !out => VULKAN_INSTANCE,
                0x2fc if !patch && !out => VULKAN_VERTEX,
                0x60 => HALVE_PRIMITIVE,
                _ if !output && ((0x80..0x280).contains(&attr) || mapping != UNMAPPED) => {
                    SCALE_VERTEX
                }
                _ => 0,
            };
        }
        words.extend([mapping, flags]);
    }
}

pub(crate) fn ast(
    words: &mut Vec<i32>,
    src_a: i32,
    data: i32,
    imm11: i32,
    al_size: i32,
    patch: bool,
    physical: bool,
) {
    // Unlike ALD, the RZ lane is a valid zero-valued source.
    let n = (al_size + 1).min(RZ + 1 - data);
    words.extend([
        if physical { src_a } else { -1 },
        patch as i32,
        n,
        data,
        imm11,
    ]);
    if !physical {
        for index in 0..n {
            words.push(slot(imm11 + index * 4));
        }
    }
}

pub(crate) fn ipa(
    words: &mut Vec<i32>,
    indexed: bool,
    imm10: i32,
    ipa_op: i32,
    [src_b, dest]: [i32; 2],
    sat: bool,
    has_offset: bool,
) {
    let fixed = if indexed || imm10 == 0x64 {
        UNMAPPED
    } else {
        slot(imm10)
    };
    let back_color = !indexed && (0x2a0..0x2c0).contains(&imm10);
    let literal = if back_color {
        i32::from(imm10 & 12 == 12)
    } else {
        -1
    };
    let adjust = match imm10 {
        _ if indexed => 1,
        0x3b4 | 0x3b8 | 0x3bc => 1, // barycentric: multiply by reciprocal W
        0x80..0x280 => 2,           // consult the pixel interpolation map
        0x74 => 3,                  // viewport Y
        0x60 => 4,                  // primitive ID
        0x3fc => 5,                 // front facing
        _ => 0,
    };
    let interpolated = indexed || matches!(imm10, 0x70..0x3a0 | 0x3a8..0x3c0);
    let derivatives = has_offset && ipa_op != 2 && interpolated;
    let multiplier = if ipa_op == 1 && fixed == UNMAPPED {
        src_b
    } else {
        -1
    };
    words.extend([
        imm10,
        fixed,
        literal,
        adjust,
        derivatives as i32,
        multiplier,
        sat as i32,
        dest,
    ]);
}

pub(crate) fn plan(row: u32, lo: u64, _hi: u64, words: &mut Vec<i32>) {
    let bits = |start: u32, mask: i32| (lo >> start) as i32 & mask;
    let rd = bits(0, 255);
    let ra = bits(8, 255);
    let rb = bits(20, 255);
    let size = bits(48, 7);
    let imm24 = (lo >> 12) as i32 >> 8;
    let attr = bits(20, 0x7ff);
    match row {
        AL2P => words.extend([rd, ra, attr]),
        ALD | AST => {
            let patch = bits(31, 1) != 0;
            let physical = !patch && attr == 0 && ra != RZ;
            let n = bits(47, 3);
            if row == ALD {
                ald(
                    words,
                    [rd, ra, bits(39, 255)],
                    attr,
                    n,
                    patch,
                    bits(32, 1) != 0,
                    physical,
                );
            } else {
                ast(words, ra, rd, attr, n, patch, physical);
            }
        }
        ISBERD => words.extend([rd, ra, bits(32, 1)]),
        OUT_R..=OUT_C => words.extend([bits(39, 1), bits(40, 1)]),
        IPA => {
            let indexed = bits(38, 1) != 0;
            words.push(if indexed { ra } else { -1 });
            ipa(
                words,
                indexed,
                bits(28, 1023),
                bits(54, 3),
                [rb, rd],
                bits(51, 1) != 0,
                false,
            );
        }
        ATOM | CAS | ATOMS | RED => {
            words.extend([
                if row == RED { -1 } else { rd },
                if row == RED { rd } else { rb },
            ]);
            if row == ATOMS {
                words.extend([SHARED, ra, (lo >> 20) as i32 >> 10, 0, 0]);
                let ty = match bits(28, 3) {
                    3 => 5,
                    size => size,
                };
                atomic(words, bits(52, 15), ty);
            } else {
                words.push(GLOBAL);
                address(words, ra, (lo >> 16) as i32 >> 12, bits(48, 1) != 0);
                match row {
                    CAS if bits(49, 7) != 0 || rb & 1 != 0 => words.push(INVALID_CAS),
                    CAS => words.extend([COMPARE_SWAP, rb + 1]),
                    RED => atomic(words, bits(23, 7), bits(20, 7)),
                    _ => atomic(words, bits(52, 15), bits(49, 7)),
                }
            }
        }
        LDC => {
            if size > 5 {
                words.extend([-1, size]);
                return;
            }
            // A standalone address is unsigned. With a base register it
            // represents a signed displacement, including in indexed slots.
            let offset = bits(20, 0xffff);
            let imm = if ra == RZ {
                offset
            } else {
                offset as i16 as i32
            };
            words.extend([
                ra,
                imm,
                bits(36, 31),
                bits(45, 1),
                if size < 4 { size } else { -1 },
                count(size).min(RZ - rd),
                rd,
            ]);
        }
        LDG | STG => {
            let store = row == STG;
            if store && size == 7 {
                words.extend([-1, size]);
                return;
            }
            let kind = match size {
                0 => 14,
                1 => 12,
                2 => 15,
                3 => 13,
                _ => GLOBAL,
            };
            let width = count(size);
            let grouped = width > 1 && (store || rd + width <= RZ);
            words.extend([kind, store as i32, if grouped { width } else { 0 }]);
            address(words, ra, imm24, bits(45, 1) != 0);
            lanes(words, rd, size, store, imm24);
        }
        LDL | LDS | STL | STS => {
            let shared = matches!(row, LDS | STS);
            words.extend([ra, if shared { SHARED } else { LOCAL }]);
            local(words, shared, matches!(row, STL | STS), size, rd, imm24);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lower(row: u32, raw: u64) -> Vec<i32> {
        let mut result = vec![99];
        plan(row, raw, 0, &mut result);
        assert_eq!(result.remove(0), 99);
        result
    }

    #[test]
    fn global_vectors_group_complete_loads_and_repeat_out_of_range_store_sources() {
        let raw = 6 << 48 | 1 << 45 | 0xff_fff8 << 20 | 8 << 8;
        let load = lower(LDG, raw | 251);
        assert_eq!(&load[..8], &[GLOBAL, 0, 4, 8, -8, 9, -1, 4]);
        assert_eq!(&load[8..], &[251, -8, 252, -4, 253, 0, 254, 4]);
        let partial = lower(LDG, raw | 253);
        assert_eq!(partial[2], 0);
        assert_eq!(&partial[7..], &[2, 253, -8, 254, -4]);
        let store = lower(STG, raw | 253);
        assert_eq!(store[2], 4);
        assert_eq!(&store[7..], &[4, 253, -8, 254, -4, 253, 0, 253, 4]);
        assert_eq!(lower(STG, 7 << 48), [-1, 7]);
        assert_eq!(lower(LDG, 7 << 48)[2], 4);
    }

    #[test]
    fn cbuf_address_is_signed_only_with_a_base_register() {
        let raw = 5 << 48 | 1 << 45 | 14 << 36 | 0xfffc << 20 | 254;
        assert_eq!(lower(LDC, raw), [0, -4, 14, 1, -1, 1, 254]);
        assert_eq!(lower(LDC, raw | 0xff00), [RZ, 65532, 14, 1, -1, 1, 254]);
        assert_eq!(lower(LDC, 6 << 48), [-1, 6]);
    }

    #[test]
    fn shared_writes_address_bytes_and_local_writes_merge_subwords() {
        for size in 0..4 {
            let raw = size << 48 | 0x800000 << 20;
            let kind = if size < 2 { SHARED8 } else { SHARED16 };
            assert_eq!(&lower(STS, raw)[2..], &[kind, 1, -1, 0, 1, 0, -8388608]);
            assert_eq!(lower(STL, raw)[5], if size < 2 { 8 } else { 16 });
            assert_eq!(lower(LDS, raw)[4], size as i32);
        }
        assert_eq!(lower(LDS, 7 << 48), [0, SHARED, -1, 0, 7]);
        assert_eq!(lower(STL, 7 << 48), [0, LOCAL, -1, 1, 7]);
    }

    #[test]
    fn atomics_select_signedness_retry_loops_and_deferred_errors() {
        let red = lower(RED, 1 << 48 | 0xfffff << 28 | 4 << 20 | 3);
        assert_eq!(red, [-1, 3, GLOBAL, 0, -1, 1, -1, ADD_HALF_PAIR, 4]);
        assert_eq!(lower(ATOM, 3 << 49)[7], ADD_FLOAT);
        assert_eq!(lower(ATOM, 1 << 52 | 1 << 49)[7], 6);
        assert_eq!(lower(ATOM, 2 << 52)[7], 9);
        assert_eq!(&lower(ATOMS, 3 << 28)[7..], &[INVALID_TYPE, 5]);
        assert_eq!(&lower(ATOMS, 10 << 52)[7..], &[INVALID_OP, 10]);
        assert_eq!(lower(ATOMS, 0x200000 << 30)[4], -2097152);
        for bit in [20, 49, 50, 51] {
            assert_eq!(lower(CAS, 1 << bit)[7], INVALID_CAS);
        }
        assert_eq!(&lower(CAS, 254 << 20)[7..], &[COMPARE_SWAP, RZ]);
    }

    #[test]
    fn attribute_lanes_distinguish_primitive_vertex_and_index_conversions() {
        let ids = lower(ALD, 3 << 47 | 255 << 39 | 0x2f0 << 20);
        assert_eq!(ids[5], -1);
        assert_eq!(
            &ids[8..],
            &[0, -1, 0, -1, VULKAN_INSTANCE, -1, VULKAN_VERTEX]
        );
        let packed = 3 << 47 | 255 << 39 | 0x280 << 20 | 254;
        assert_eq!(&lower(ALD, packed)[7..], &[1, SCALE_VERTEX]);
        assert_eq!(&lower(AST, packed)[5..], &[1, 1]);
        assert_eq!(lower(AST, 255)[2], 1);
        assert_eq!(lower(ALD, 255)[2], 0);
        assert_eq!(lower(ALD, 8 << 8)[0], 8);
        assert_eq!(lower(ALD, 8 << 8 | 1 << 31)[0], -1);
    }

    #[test]
    fn interpolation_respects_fixed_colors_and_ampere_sample_offsets() {
        let color = lower(IPA, 1 << 54 | 0x2ac << 28 | 9 << 20);
        assert_eq!(color[3], 1);
        assert_eq!(color[6], -1);
        for attr in 0..1024 {
            let mut p = Vec::new();
            ipa(&mut p, false, attr, 0, [RZ, 3], false, true);
            let interpolated = (112..928).contains(&attr) || (936..960).contains(&attr);
            assert_eq!(p[4] != 0, interpolated);
        }
        let mut indexed = vec![];
        ipa(&mut indexed, true, 0x2ac, 2, [RZ, 5], false, true);
        assert_eq!(indexed, [0x2ac, UNMAPPED, -1, 1, 0, -1, 0, 5]);
    }

    #[test]
    fn maxwell_batch_records_are_bounded_and_skip_unrelated_rows() {
        for row in 0..=295 {
            let owned =
                matches!(row, 1..=6 | 147..=148 | 164..=167 | 189..=191 | 215 | 241..=242 | 244);
            for raw in [0, u64::MAX, 3 << 47 | 0x80 << 20, 6 << 48] {
                let fields = lower(row, raw);
                assert_eq!(!fields.is_empty(), owned);
                assert!(fields.len() <= 16);
            }
        }
    }
}
