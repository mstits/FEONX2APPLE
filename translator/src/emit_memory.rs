// SPDX-License-Identifier: MIT
//! Maxwell memory and attribute lowering, shared with Ampere after decoding.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit{Memory,Attribute}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::memory_more::{ADD, AND, ASR, COPY, FP32, LSR, MemoryPlan, SHL, lanes, width};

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

// Host-dependent operations in the shared replay format.
const DIAGNOSTIC: i32 = 172;
const RAW_GPR: i32 = 176;
const LOAD_CONSTANT: i32 = 177;
const REQUIRE_COMPUTE: i32 = 178;
const INVALID_CAS: i32 = 179;
const READ_ISBE: i32 = 180;
const PRIMITIVE_VERTEX: i32 = 181;
const INPUT_VECTOR: i32 = 182;
const OUTPUT_VECTOR: i32 = 183;
const STORE_VECTOR: i32 = 184;
const READ_ATTRIBUTE: i32 = 185;
const WRITE_ATTRIBUTE: i32 = 186;
const IPA_LOAD: i32 = 187;
const IPA_ADJUST: i32 = 188;

const GLOBAL: i32 = 11;
const SHARED: i32 = 8;

// The signed displacement contributes a high word of -1 before carry.
// The offset operand is reused by the low add and the unsigned comparison.
fn address(p: &mut MemoryPlan<'_>, ra: i32, offset: i32, extended: bool) -> (i32, i32) {
    let base = p.reg(ra, 0);
    let disp = p.imm(offset);
    let lo = p.op(ADD, base, disp, 0);
    let mut hi = if extended && ra != RZ {
        p.reg(ra + 1, 0)
    } else {
        p.imm(0)
    };
    if extended {
        let carry = p.op(40, lo, disp, 0);
        let addend = offset >> 31;
        let yes = p.imm(addend + 1);
        let no = p.imm(addend);
        let delta = p.op(42, carry, yes, no);
        hi = p.op(ADD, hi, delta, 0);
    }
    (lo, hi)
}

fn global(
    p: &mut MemoryPlan<'_>,
    store: bool,
    size: i32,
    rd: i32,
    ra: i32,
    offset: i32,
    extended: bool,
) {
    if store && size == 7 {
        p.op(DIAGNOSTIC, 3, size, 0);
        return;
    }
    let kind = match size {
        0 => 14,
        1 => 12,
        2 => 15,
        3 => 13,
        _ => GLOBAL,
    };
    let count = width(size);
    let vector = count > 1 && (store || rd + count <= RZ);
    let (_, hi) = address(p, ra, offset, extended);
    // Global load/store copies the raw register, even for index 255.
    let raw = p.op(RAW_GPR, ra, 0, 0);
    let base = p.op(COPY, raw, 0, 0);
    p.group(kind, if vector { count } else { 0 }, false);
    for (reg, disp) in lanes(rd, size, store, offset) {
        let data = p.reg(reg, 0);
        let lo = p.binary_imm(ADD, base, disp);
        if store {
            p.store(lo, hi, data);
        } else {
            let value = p.load(lo, hi);
            p.copy(data, value);
        }
    }
}

fn constant(p: &mut MemoryPlan<'_>, lo: u64, rd: i32, ra: i32, size: i32) {
    if size > 5 {
        p.op(DIAGNOSTIC, 4, size, 0);
        return;
    }
    let mut slot = p.imm((lo >> 36) as i32 & 31);
    let mut base = p.reg(ra, 0);
    if lo >> 45 & 1 != 0 {
        let high = p.imm(16);
        let length = p.imm(16);
        let index = p.op(17, base, high, length);
        slot = p.op(ADD, slot, index, 0);
        base = p.binary_imm(AND, base, 0xffff);
    }
    // Standalone addresses are unsigned. Displacements with a register
    // base are signed, also when the slot is selected at run time.
    let offset = (lo >> 20) as u16;
    let disp = if ra == RZ {
        offset as i32
    } else {
        offset as i16 as i32
    };
    let addr = p.binary_imm(ADD, base, disp);
    let word = p.binary_imm(LSR, addr, 2);
    for i in 0..width(size).min(RZ - rd) {
        let at = p.binary_imm(ADD, word, i);
        let mut data = p.op(LOAD_CONSTANT, slot, at, 0);
        if size < 4 {
            let bit = p.bit_offset(addr);
            data = p.extract(size, bit, data);
        }
        let dest = p.reg(rd + i, 0);
        p.copy(dest, data);
    }
}

fn atomic(p: &mut MemoryPlan<'_>, row: u32, lo: u64, rd: i32, ra: i32, rb: i32) {
    let op = (lo >> 52) as i32 & 15;
    if row == CAS && ((lo >> 49) & 7 != 0 || rb & 1 != 0) {
        p.op(INVALID_CAS, 0, 0, 0);
        return;
    }
    let result = if row == ATOMS {
        p.op(REQUIRE_COMPUTE, 0, 0, 0);
        let base = p.reg(ra, 0);
        let word = p.binary_imm(LSR, base, 2);
        let addr = p.binary_imm(ADD, word, (lo >> 20) as i32 >> 10);
        let id = p.shared_id();
        let value = p.reg(rb, 0);
        let ty = match (lo >> 28) as i32 & 3 {
            3 => 5,
            x => x,
        };
        p.atomic(SHARED, id, addr, value, op, ty)
    } else {
        let (low, high) = address(p, ra, (lo >> 16) as i32 >> 12, lo >> 48 & 1 != 0);
        let value = p.reg(if row == RED { rd } else { rb }, 0);
        match row {
            CAS => {
                let replacement = p.reg(rb + 1, 0);
                p.group(GLOBAL, 0, false);
                p.cas(low, high, value, replacement)
            }
            RED => p.atomic(
                GLOBAL,
                low,
                high,
                value,
                (lo >> 23) as i32 & 7,
                (lo >> 20) as i32 & 7,
            ),
            _ => p.atomic(GLOBAL, low, high, value, op, (lo >> 49) as i32 & 7),
        }
    };
    if row != RED {
        let dest = p.reg(rd, 0);
        p.copy(dest, result);
    }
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

// Each physical lane recomputes its address. A previous lane may have
// overwritten the address register.
fn physical_index(p: &mut MemoryPlan<'_>, address: i32) -> (i32, i32) {
    let relative = p.binary_imm(114, address, 0x80);
    let vector = p.binary_imm(LSR, relative, 4);
    let word = p.binary_imm(LSR, relative, 2);
    let element = p.binary_imm(AND, word, 3);
    (vector, element)
}

const LOAD_OUTPUT: i32 = 1;
const SCALE_VERTEX: i32 = 2;
const HALVE_PRIMITIVE: i32 = 4;
const VULKAN_INSTANCE: i32 = 8;
const VULKAN_VERTEX: i32 = 16;
const PATCH: i32 = 32;
const OUTPUT: i32 = 64;

pub(crate) fn ald(
    words: &mut Vec<i32>,
    [dest, src_a, src_b]: [i32; 3],
    imm11: i32,
    al_size: i32,
    patch: bool,
    output: bool,
    physical: bool,
) {
    let mut p = MemoryPlan::new(words);
    let vertex = if !patch && !output && (physical || !matches!(imm11, 0x60 | 0x2f0 | 0x2f4)) {
        let reg = p.reg(src_b, 0);
        p.op(PRIMITIVE_VERTEX, reg, 0, 0)
    } else {
        0
    };
    for i in 0..(al_size + 1).min(RZ - dest) {
        let reg = p.reg(dest + i, 0);
        let result = if physical {
            let addr = p.reg(src_a, 0);
            let (vector, element) = physical_index(&mut p, addr);
            p.op(
                if output { OUTPUT_VECTOR } else { INPUT_VECTOR },
                vertex,
                vector,
                element,
            )
        } else {
            let attr = imm11 + i * 4;
            let mapping = slot(attr);
            let out = output && !matches!(attr, 0x2f0 | 0x2f4);
            let mut flags = if out { LOAD_OUTPUT } else { 0 };
            if patch {
                flags |= PATCH;
            }
            if output {
                flags |= OUTPUT;
            }
            if src_b == RZ || patch {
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
            p.extra(READ_ATTRIBUTE, vertex, flags, mapping, attr)
        };
        p.copy(reg, result);
    }
    p.finish(0);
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
    let mut p = MemoryPlan::new(words);
    // AST can store RZ as a final zero-valued lane.
    for i in 0..(al_size + 1).min(RZ + 1 - data) {
        let value = p.reg(data + i, 0);
        if physical {
            let addr = p.reg(src_a, 0);
            let (vector, element) = physical_index(&mut p, addr);
            p.op(STORE_VECTOR, vector, element, value);
        } else {
            let attr = imm11 + 4 * i;
            p.extra(WRITE_ATTRIBUTE, value, patch as i32, slot(attr), attr);
        }
    }
    p.finish(0);
}

// Ampere sample offsets are signed sixteenths of a pixel. Use the screen
// derivatives of the center value to evaluate the interpolant at that sample.
fn adjust_sample(p: &mut MemoryPlan<'_>, res: i32) -> i32 {
    let offset = |p: &mut MemoryPlan<'_>, shift| {
        let v = p.binary_imm(SHL, 2, shift);
        let v = p.binary_imm(ASR, v, 28);
        let v = p.op(49, v, 0, 0);
        p.binary_imm(FP32 | 95, v, (1.0_f32 / 16.0).to_bits() as i32)
    };
    let ox = offset(p, 20);
    let oy = offset(p, 4);
    let dx = p.op(55, res, 0, 0);
    let dy = p.op(56, res, 0, 0);
    let dx = p.op(FP32 | 95, dx, ox, 0);
    let dy = p.op(FP32 | 95, dy, oy, 0);
    let sum = p.op(FP32 | ADD, dx, dy, 0);
    p.op(FP32 | ADD, res, sum, 0)
}

pub(crate) fn ipa(
    words: &mut Vec<i32>,
    indexed: bool,
    attr: i32,
    ipa_op: i32,
    [src_b, dest]: [i32; 2],
    sat: bool,
    has_offset: bool,
) {
    let mut p = MemoryPlan::new(words);
    let fixed = if indexed || attr == 0x64 {
        UNMAPPED
    } else {
        slot(attr)
    };
    let mut value = if indexed {
        let (vector, element) = physical_index(&mut p, 1);
        p.op(INPUT_VECTOR, 0, vector, element)
    } else if (0x2a0..0x2c0).contains(&attr) {
        p.imm(if attr & 12 == 12 {
            1f32.to_bits() as i32
        } else {
            0
        })
    } else {
        p.extra(IPA_LOAD, 0, fixed + 1, 0, attr)
    };
    let (adjust, index) = match attr {
        _ if indexed => (1, 0),
        0x3b4 | 0x3b8 | 0x3bc => (1, 0),
        0x80..0x280 => (2, (attr - 0x80) >> 4),
        0x74 => (3, 0),
        0x60 => (4, 0),
        0x3fc => (5, 0),
        _ => (0, 0),
    };
    if adjust != 0 {
        value = p.op(IPA_ADJUST, value, adjust, index);
    }
    if has_offset && ipa_op != 2 && (indexed || matches!(attr, 0x70..0x3a0 | 0x3a8..0x3c0)) {
        value = adjust_sample(&mut p, value);
    }
    if ipa_op == 1 && fixed == UNMAPPED {
        let factor = p.reg(src_b, 0);
        value = p.op(FP32 | 95, value, factor, 0);
    }
    if sat {
        let zero = p.imm(0);
        let one = p.imm(1f32.to_bits() as i32);
        value = p.op(FP32 | 29, value, zero, one);
    }
    let reg = p.reg(dest, 0);
    p.copy(reg, value);
    p.finish(0);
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
        ATOM | CAS | ATOMS | RED | LDC | LDG | STG | LDL | LDS | STL | STS | AL2P | ISBERD => {
            let mut p = MemoryPlan::new(words);
            match row {
                ATOM | CAS | ATOMS | RED => atomic(&mut p, row, lo, rd, ra, rb),
                LDC => constant(&mut p, lo, rd, ra, size),
                LDG | STG => global(&mut p, row == STG, size, rd, ra, imm24, bits(45, 1) != 0),
                AL2P | ISBERD => {
                    let src = p.reg(ra, 0);
                    let value = if row == AL2P {
                        p.binary_imm(ADD, src, attr)
                    } else if bits(32, 1) != 0 {
                        p.op(READ_ISBE, src, 0, 0)
                    } else {
                        src
                    };
                    let dest = p.reg(rd, 0);
                    p.copy(dest, value);
                }
                _ => {
                    let shared = matches!(row, LDS | STS);
                    let store = matches!(row, STL | STS);
                    if shared {
                        p.op(REQUIRE_COMPUTE, if store { 2 } else { 1 }, 0, 0);
                    }
                    let src = p.reg(ra, 0);
                    p.local(shared, store, size, rd, imm24, src);
                }
            }
            p.finish(0);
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

    // Walk definitions, skipping full-width immediates and fourth operands.
    fn select(program: &[i32], tag: i32) -> Vec<i32> {
        let mut at = 1;
        let mut result = vec![];
        while at < program.len() {
            let word = program[at];
            if word & 255 == tag {
                result.push(word >> 8);
            }
            at += if matches!(word & 255, 5 | 18 | 162 | 170 | 175 | 185..=187) {
                2
            } else {
                1
            };
        }
        assert_eq!(at, program.len());
        result
    }

    #[test]
    fn global_vectors_group_complete_loads_and_repeat_out_of_range_store_sources() {
        let raw = 6 << 48 | 1 << 45 | 0xff_fff8 << 20 | 8 << 8;
        let load = lower(LDG, raw | 251);
        assert_eq!(select(&load, 164), [GLOBAL | 4 << 8]);
        assert_eq!(select(&load, 161), [-8, 0, -1, -8, -4, 0, 4]);
        assert_eq!(select(&load, 165).len(), 4);
        let partial = lower(LDG, raw | 253);
        assert_eq!(select(&partial, 164), [GLOBAL]);
        assert_eq!(select(&partial, 165).len(), 2);
        let store = lower(STG, raw | 253);
        assert_eq!(select(&store, 164), [GLOBAL | 4 << 8]);
        let regs = select(&store, 160)
            .into_iter()
            .map(|x| x >> 8)
            .collect::<Vec<_>>();
        assert_eq!(regs, [8, 9, 253, 254, 253, 253]);
        assert_eq!(select(&lower(STG, 7 << 48), 172), [3 | 7 << 8]);
        assert_eq!(select(&lower(LDG, 7 << 48), 165).len(), 4);
    }

    #[test]
    fn cbuf_address_is_signed_only_with_a_base_register() {
        let raw = 5 << 48 | 1 << 45 | 14 << 36 | 0xfffc << 20 | 254;
        let plan = lower(LDC, raw);
        assert_eq!(select(&plan, 161), [14, 16, 16, 65535, -4, 2, 0]);
        assert_eq!(select(&plan, 177).len(), 1);
        assert_eq!(select(&lower(LDC, raw | 0xff00), 161)[4], 65532);
        assert_eq!(select(&lower(LDC, 6 << 48), 172), [4 | 6 << 8]);
    }

    #[test]
    fn shared_writes_address_bytes_and_local_writes_merge_subwords() {
        for size in 0..4 {
            let raw = size << 48 | 0x800000 << 20;
            let shared = lower(STS, raw);
            assert_eq!(select(&shared, 164), [if size < 2 { 9 } else { 10 }]);
            assert!(select(&shared, 18).is_empty());
            let local = lower(STL, raw);
            assert_eq!(select(&local, 18).len(), 1);
            assert_eq!(
                select(&local, 161).last(),
                Some(if size < 2 { &8 } else { &16 })
            );
            let load = lower(LDS, raw);
            assert_eq!(select(&load, 16).len(), (size & 1) as usize);
        }
        let invalid = lower(LDS, 7 << 48);
        assert_eq!(invalid[1] & 255, 178);
        assert_eq!(select(&invalid, 172), [2 | 7 << 8]);
    }

    #[test]
    fn atomics_select_signedness_retry_loops_and_deferred_errors() {
        let red = lower(RED, 1 << 48 | 0xfffff << 28 | 4 << 20 | 3);
        assert_eq!(select(&red, 173).len(), 4);
        assert_eq!(select(&red, 128 | ADD).len(), 2);
        assert_eq!(select(&red, 5).len(), 1);
        assert_eq!(select(&red, 168).len(), 1);
        assert!(select(&red, 163).is_empty());
        assert_eq!(select(&lower(ATOM, 3 << 49), 128 | ADD).len(), 1);
        assert_eq!(select(&lower(ATOM, 1 << 52 | 1 << 49), 6).len(), 1);
        assert_eq!(select(&lower(ATOM, 2 << 52), 9).len(), 1);
        assert_eq!(select(&lower(ATOMS, 3 << 28), 172), [5 << 8]);
        assert_eq!(select(&lower(ATOMS, 10 << 52), 172), [1 | 10 << 8]);
        assert_eq!(select(&lower(ATOMS, 0x200000 << 30), 161), [2, -2097152]);
        for bit in [20, 49, 50, 51] {
            assert_eq!(lower(CAS, 1 << bit), [0, 179]);
        }
        assert_eq!(select(&lower(CAS, 254 << 20), 5).len(), 1);
    }

    #[test]
    fn attribute_lanes_distinguish_primitive_vertex_and_index_conversions() {
        let ids = lower(ALD, 3 << 47 | 255 << 39 | 0x2f0 << 20);
        assert!(select(&ids, 181).is_empty());
        let flags = select(&ids, 185)
            .into_iter()
            .map(|x| x >> 8 & 255)
            .collect::<Vec<_>>();
        assert_eq!(flags, [0, 0, VULKAN_INSTANCE, VULKAN_VERTEX]);
        let packed = 3 << 47 | 255 << 39 | 0x280 << 20 | 254;
        assert_eq!(select(&lower(ALD, packed), 185)[0] >> 8, 256 | SCALE_VERTEX);
        assert_eq!(select(&lower(AST, packed), 186).len(), 2);
        assert_eq!(select(&lower(AST, 255), 184).len(), 1);
        assert!(select(&lower(ALD, 255), 182).is_empty());
        assert_eq!(select(&lower(ALD, 8 << 8), 182).len(), 1);
        assert_eq!(select(&lower(ALD, 8 << 8 | 1 << 31), 185).len(), 1);
    }

    #[test]
    fn interpolation_respects_fixed_colors_and_ampere_sample_offsets() {
        let color = lower(IPA, 1 << 54 | 0x2ac << 28 | 9 << 20);
        assert_eq!(color[3], 1f32.to_bits() as i32);
        assert!(select(&color[1..], 128 | 95).is_empty());
        for attr in 0..1024 {
            let mut p = vec![];
            ipa(&mut p, false, attr, 0, [RZ, 3], false, true);
            let interpolated = (112..928).contains(&attr) || (936..960).contains(&attr);
            assert_eq!(!select(&p, 55).is_empty(), interpolated);
        }
        let mut indexed = vec![];
        ipa(&mut indexed, true, 0x2ac, 2, [RZ, 5], false, true);
        assert_eq!(select(&indexed, 182).len(), 1);
        assert!(select(&indexed, 55).is_empty());
    }

    #[test]
    fn maxwell_batch_records_are_bounded_and_skip_unrelated_rows() {
        for row in 0..=295 {
            let owned = matches!(row,1..=6|147..=148|164..=167|189..=191|215|241..=242|244);
            for raw in [
                0,
                u64::MAX,
                3 << 47 | 0x80 << 20,
                6 << 48,
                3 << 47,
                0x7fffff << 20 | 6 << 48,
            ] {
                let fields = lower(row, raw);
                assert_eq!(!fields.is_empty(), owned);
                assert!(fields.len() <= 64);
            }
        }
    }
}
