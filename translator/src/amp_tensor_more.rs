// SPDX-License-Identifier: MIT
//! Packed comparisons and matrix lanes from InstEmitAmpereTensor.cs.
//! Copyright (c) Ryujinx Team and Contributors and 2026 seedds.
//! Half operations use the ordinary Ampere ALU packet format. Matrix lane
//! programs are independent of the instruction bits and can also be replayed
//! by TensorPass after its cross-block HMMA analysis.

use crate::emit_amp_alu::{Alu, half_mods};

const ADD: i32 = 2;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const GT_U: i32 = 36;
const LT: i32 = 37;
const HALF2_MIN_MAX: i32 = 73;
const NAN_F32: i32 = (1 << 16) | 78;
const MUL: i32 = 95;
const PACK: i32 = 100;
const SHL: i32 = 104;
const ASR: i32 = 105;
const LSR: i32 = 106;

const MIN_MAX: i32 = -22;
const COMPARE: i32 = -25;
const DECODE_SOURCES: i32 = -51;

fn unpack(ir: &Alu<'_>, mods: [i32; 2], bf16: bool) -> [[i32; 2]; 2] {
    let format = i32::from(bf16) << 4;
    let pairs = [
        ir.half_lanes(0, mods[0] | format),
        ir.half_lanes(ir.second(), mods[1] | format),
    ];
    // Unpack both sources before flushing either one.
    if ir.bit(80) {
        pairs.map(|pair| ir.half_flush(pair))
    } else {
        pairs
    }
}

fn compare(ir: &Alu<'_>, mods: [i32; 2], predicates: bool) {
    let [a, b] = unpack(ir, mods, false);
    let cond = crate::compare_more::ampere(ir.field(76, 4));
    let cmp = |i: usize| ir.ternary(COMPARE, a[i], b[i], cond);
    let combine = |value, p| match ir.field(69, 2) {
        0 => ir.bin(AND, value, p),
        1 => ir.bin(OR, value, p),
        2 => ir.bin(XOR, value, p),
        _ => value,
    };
    if predicates {
        let (mut lo, mut hi) = (cmp(0), cmp(1));
        if ir.bit(71) {
            lo = ir.bin(AND, lo, hi);
            hi = ir.emit(NOT, lo);
        }
        let p = ir.pred(87, false);
        ir.set_pred(81, combine(lo, p));
        ir.set_pred(84, combine(hi, p));
    } else {
        let p = ir.pred(87, false);
        let bits = if ir.bit(71) { 0x3c00 } else { 0xffff };
        let mut result = ir.c(0);
        for i in 0..2 {
            let v = ir.select(combine(cmp(i), p), ir.c(bits), ir.c(0));
            let lane = if i == 0 { v } else { ir.bin(SHL, v, ir.c(16)) };
            result = ir.bin(OR, result, lane);
        }
        ir.set(result);
    }
}

// BF16 values occupy the high 16 bits. Reflect negative magnitudes to
// compare signed keys without flushing subnormals or merging -0 and +0.
fn bf16_lane(ir: &Alu<'_>, a: i32, b: i32, pred: i32, nan_wins: bool) -> i32 {
    let key = |v| ir.bin(XOR, v, ir.bin(LSR, ir.bin(ASR, v, ir.c(31)), ir.c(1)));
    let less = ir.bin(LT, key(a), key(b));
    let take_a = if ir.field(87, 4) == 7 {
        // Only unnegated PT is a literal. A negated source has a NOT node.
        less
    } else {
        ir.bin(XOR, less, ir.emit(NOT, pred))
    };
    let pick = ir.select(take_a, a, b);
    let is_nan = |v| ir.bin(GT_U, ir.bin(AND, v, ir.c(i32::MAX)), ir.c(0x7f80_0000));
    let (na, nb) = (is_nan(a), is_nan(b));
    let canonical = ir.c(0x7fff_0000);
    if nan_wins {
        ir.select(ir.bin(OR, na, nb), canonical, pick)
    } else {
        let finite = ir.select(na, b, ir.select(nb, a, pick));
        ir.select(ir.bin(AND, na, nb), canonical, finite)
    }
}

fn min_max(ir: &Alu<'_>, mods: [i32; 2]) {
    let nan = ir.bit(81);
    let bf16 = ir.bit(85);
    if ir.bit(78) || ir.bit(82) {
        return ir.before_sources(41);
    }
    if bf16 && ir.bit(80) {
        return ir.before_sources(42);
    }
    // The predicate is read before a bad ALU form or cbuf can fail.
    let p = ir.pred(87, false);
    ir.emit(DECODE_SOURCES, 0);
    if bf16 {
        let [a, b] = unpack(ir, mods, true);
        let [lo, hi] = [0, 1].map(|i| bf16_lane(ir, a[i], b[i], p, nan));
        return ir.set(ir.bin(
            OR,
            ir.bin(LSR, lo, ir.c(16)),
            ir.bin(AND, hi, ir.c(!0xffff)),
        ));
    }
    let constants = ir.field(24, 8) == 255 && ir.constant32();
    if !ir.bit(80) && mods.iter().all(|m| m & 3 != 1) && !constants {
        let flags = mods[0] | mods[1] << 4 | i32::from(nan) << 15;
        return ir.set(ir.four(
            HALF2_MIN_MAX,
            ir.get(0),
            ir.get(ir.second()),
            p,
            ir.c(flags),
        ));
    }
    let [a, b] = unpack(ir, mods, false);
    let [lo, hi] = [0, 1].map(|i| ir.ternary(MIN_MAX, p, a[i], b[i]));
    let mut value = ir.bin(PACK, lo, hi);
    if nan {
        // Pack first so conversion cannot canonicalize 0x7fff to 0x7e00.
        for i in 0..2 {
            let any = ir.bin(OR, ir.emit(NAN_F32, a[i]), ir.emit(NAN_F32, b[i]));
            let keep = ir.c(if i == 0 { !0xffff } else { 0xffff });
            let replacement = ir.bin(OR, ir.bin(AND, value, keep), ir.c(0x7fff << (16 * i)));
            value = ir.select(any, replacement, value);
        }
    }
    ir.set(value);
}

pub(crate) fn plan(row: u32, lo: u64, hi: u64, words: &mut Vec<i32>) {
    if row != 0 {
        return;
    }
    let opcode = lo & 0xfff;
    match opcode {
        0x83b => {
            let count = 1 << ((hi >> 8) & 3);
            let mode = ((hi >> 14) & 3) as i32;
            if count > 4 || mode > 1 {
                words.extend([-count, mode]);
                return;
            }
            let rd = (lo >> 16) as u8 as i32;
            let ra = (lo >> 24) as u8 as i32;
            let ur = if hi & (1 << 27) != 0 {
                ((lo >> 32) & 63) as i32
            } else {
                63
            };
            let offset = (lo as i64 >> 40) as i32;
            words.extend([count.min(255 - rd), mode, rd, ra, ur, offset]);
        }
        0x23a => {
            let rd = (lo >> 16) as u8 as i32;
            words.extend([
                ((hi >> 14) & 3) as i32,
                (lo >> 24) as u8 as i32,
                if rd == 255 { -1 } else { rd },
            ]);
        }
        _ if matches!(opcode & 511, 0x033 | 0x034 | 0x040) => {
            let (a, b, _) = half_mods(lo, hi);
            let mods = [i32::from(a), i32::from(b)];
            if opcode & 511 == 0x040 {
                min_max(&Alu::with_flags(lo, hi, 0, words), mods);
            } else {
                compare(&Alu::new(lo, hi, words), mods, opcode & 511 == 0x034);
            }
        }
        _ => {}
    }
}

// One byte each for instruction and three operand IDs. The first three
// slots are live inputs (row/lane, column, address/source). High IDs name
// small immediates or values supplied at replay time.
const GROUP: u8 = 1;
const THREAD: u8 = 2;
const SOURCE: u8 = 3;
const MATRIX_BASE: u8 = 255;
const SIZE_X: u8 = 254;
const SIZE_XY: u8 = 253;
const LOAD: i32 = 79;
const SHUFFLE: i32 = 107;
const EXTRACT_U: i32 = 17;
const THREAD_ID: i32 = 240;

const fn lit(value: u8) -> u8 {
    128 + value
}

struct Programs {
    words: [i32; 80],
    end: usize,
    start: usize,
}

impl Programs {
    const fn begin(&mut self, program: usize) {
        self.start = self.end;
        self.words[program] = self.start as i32;
    }

    const fn op(&mut self, opcode: i32, a: u8, b: u8, c: u8) -> u8 {
        let slot = self.end - self.start + 4;
        assert!(slot < 32);
        self.words[self.end] = i32::from_le_bytes([opcode as u8, a, b, c]);
        self.end += 1;
        slot as u8
    }

    const fn two(&mut self, opcode: i32, a: u8, b: u8) -> u8 {
        self.op(opcode, a, b, 0)
    }

    const fn pack(&mut self, halves: [u8; 2]) {
        let high = self.two(SHL, halves[1], lit(16));
        self.two(OR, halves[0], high);
    }

    // Load one row from the lane supplying its address. The transposed
    // form reads two rows, selecting the half at column GROUP in each.
    const fn load(&mut self, transpose: bool) {
        let mut halves = [0; 2];
        let mut j = 0;
        while j < 2 {
            let row = if transpose {
                let base = self.two(SHL, THREAD, lit(1));
                self.two(ADD, base, lit(j))
            } else {
                GROUP
            };
            let index = self.two(ADD, row, MATRIX_BASE);
            let row_addr = self.two(SHUFFLE, SOURCE, index);
            let col = if transpose {
                self.two(SHL, GROUP, lit(1))
            } else {
                self.two(SHL, THREAD, lit(2))
            };
            let bytes = self.two(ADD, row_addr, col);
            let offset = self.two(LSR, bytes, lit(2));
            let word = self.op(LOAD, offset, 0, 0);
            if !transpose {
                return;
            }
            let byte = self.two(AND, bytes, lit(2));
            let shift = self.two(SHL, byte, lit(3));
            halves[j as usize] = self.op(EXTRACT_U, word, shift, lit(16));
            j += 1;
        }
        self.pack(halves);
    }

    // Transpose an 8x8 packed matrix within one 32-lane subgroup.
    const fn transpose(&mut self) {
        let r = self.two(LSR, GROUP, lit(2));
        let t = self.two(AND, GROUP, lit(3));
        let mut halves = [0; 2];
        let mut j = 0;
        while j < 2 {
            let twice = self.two(SHL, t, lit(1));
            let c = self.two(ADD, twice, lit(j));
            let base = self.two(SHL, c, lit(2));
            let offset = self.two(LSR, r, lit(1));
            let index = self.two(ADD, base, offset);
            let v = self.two(SHUFFLE, SOURCE, index);
            let half = self.two(AND, r, lit(1));
            let shift = self.two(SHL, half, lit(4));
            halves[j as usize] = self.op(EXTRACT_U, v, shift, lit(16));
            j += 1;
        }
        self.pack(halves);
    }

    // Compute HMMA needs 256 scratch words per subgroup. Preserve the
    // original evaluation order when flattening workgroup coordinates.
    const fn subgroup_block(&mut self) {
        let x = self.op(THREAD_ID, lit(0), 0, 0);
        let y = self.op(THREAD_ID, lit(1), 0, 0);
        let z = self.op(THREAD_ID, lit(2), 0, 0);
        let row = self.two(MUL, y, SIZE_X);
        let plane = self.two(MUL, z, SIZE_XY);
        let offset = self.two(ADD, row, plane);
        let flat = self.two(ADD, x, offset);
        let group = self.two(LSR, flat, lit(5));
        self.two(SHL, group, lit(8));
    }

    const fn build() -> Self {
        let mut data = Self {
            words: [0; 80],
            start: 5,
            end: 5,
        };
        data.begin(0);
        data.load(false);
        data.begin(1);
        data.load(true);
        data.begin(2);
        data.transpose();
        data.begin(3);
        data.subgroup_block();
        data.begin(4);
        data
    }
}

static PROGRAMS: Programs = Programs::build();

/// Replay one lane program directly from its immutable compiled words.
pub(crate) fn lane_program(index: usize) -> &'static [i32] {
    let p = &PROGRAMS.words;
    &p[p[index] as usize..p[index + 1] as usize]
}

/// Copy all four precomputed programs at the first managed lane replay.
///
/// # Safety
/// For positive capacity the caller supplies a writable aligned array of
/// that many i32s, disjoint from the static program table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_tensor_lanes(output: *mut i32, capacity: i32) -> i32 {
    let count = PROGRAMS.end;
    if capacity < count as i32 || output.is_null() || !output.is_aligned() {
        return -1;
    }
    // SAFETY: checked size and alignment. The managed buffer is pinned.
    unsafe { std::ptr::copy_nonoverlapping(PROGRAMS.words.as_ptr(), output, count) };
    count as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matrix_word(index: u32) -> u32 {
        // Distinct halves prevent a wrong lane or column passing unnoticed.
        (2 * index + 1001) | ((2 * index + 1002) << 16)
    }

    fn run_lane(program: usize, lane: u32, matrix: u32, size: [u32; 2], tid: [u32; 3]) -> u32 {
        let table = &PROGRAMS.words;
        let steps = &table[table[program] as usize..table[program + 1] as usize];
        let mut v = [0; 32];
        v[1] = if program == 2 { lane } else { lane / 4 };
        v[2] = lane % 4;
        for (i, op) in steps.iter().enumerate() {
            let resolve = |id: u8| match id {
                MATRIX_BASE => 8 * matrix,
                SIZE_X => size[0],
                SIZE_XY => size[0] * size[1],
                128.. => u32::from(id - 128),
                _ => {
                    assert!(usize::from(id) < i + 4);
                    v[usize::from(id)]
                }
            };
            let [code, a, b, c] = op.to_le_bytes();
            let (x, y, z) = (resolve(a), resolve(b), resolve(c));
            v[i + 4] = match i32::from(code) {
                ADD => x + y,
                AND => x & y,
                OR => x | y,
                SHL => x << y,
                LSR => x >> y,
                EXTRACT_U => (x >> y) & ((1 << z) - 1),
                SHUFFLE if program == 2 => matrix_word(y),
                SHUFFLE => y * 16,
                LOAD => matrix_word(x),
                THREAD_ID => tid[x as usize],
                MUL => x * y,
                _ => panic!("unexpected lane instruction"),
            };
        }
        v[steps.len() + 3]
    }

    #[test]
    fn packed_matrix_loads_and_register_transposition() {
        for m in 0..4 {
            for lane in 0..32 {
                let low = 64 * m + 8 * (lane % 4 * 2) + lane / 4 + 1001;
                let expected = low | ((low + 8) << 16);
                assert_eq!(
                    run_lane(0, lane, m, [0; 2], [0; 3]),
                    matrix_word(m * 32 + lane)
                );
                assert_eq!(run_lane(1, lane, m, [0; 2], [0; 3]), expected);
                if m == 0 {
                    assert_eq!(run_lane(2, lane, m, [0; 2], [0; 3]), expected);
                }
            }
        }
        for seed in 0..1024 {
            let [x, y] = [1 + seed % 64, 1 + (seed / 8) % 16];
            let id = seed % (x * y * 4);
            let tid = [id % x, id / x % y, id / (x * y)];
            assert_eq!(run_lane(3, 0, 0, [x, y], tid), id / 32 * 256);
        }
    }

    #[test]
    fn transfer_is_atomic_for_small_or_invalid_spans() {
        let mut dst = [-1; 80];
        let count = PROGRAMS.end as i32;
        // SAFETY: dst has 80 writable entries, and null is rejected.
        unsafe {
            assert_eq!(feo_ryu_tensor_lanes(std::ptr::null_mut(), count), -1);
            assert_eq!(feo_ryu_tensor_lanes(dst.as_mut_ptr(), count - 1), -1);
            assert_eq!(dst, [-1; 80]);
            assert_eq!(feo_ryu_tensor_lanes(dst.as_mut_ptr(), count), count);
        }
        assert_eq!(dst[..PROGRAMS.end], PROGRAMS.words[..PROGRAMS.end]);
        assert!(dst[PROGRAMS.end..].iter().all(|&word| word == -1));
    }

    #[test]
    fn signed_offset_uniform_field_and_destination_clipping() {
        let mut words = vec![77];
        plan(1, 0x83b, 0, &mut words);
        plan(0, 0x03b, 0, &mut words);
        assert_eq!(words, [77]);
        for k in 0..1024 {
            let rd = 249 + k % 7;
            let offset = ((k * 21313) & 0xffffff) - 0x800000;
            let lo = 0x83b | (rd as u64) << 16 | 12 << 24 | 9 << 32 | (offset as u64) << 40;
            let hi = (k as u64 % 4) << 8 | ((k as u64 / 4) % 4) << 14 | ((k as u64 / 16) % 2) << 27;
            let mode = k / 4 % 4;
            let count = 1 << (k % 4);
            words.truncate(1);
            plan(0, lo, hi, &mut words);
            if mode > 1 || count > 4 {
                assert_eq!(words[1..], [-count, mode]);
            } else {
                let ur = if k / 16 % 2 == 1 { 9 } else { 63 };
                assert_eq!(words[1..], [count.min(255 - rd), mode, rd, 12, ur, offset]);
            }
        }
    }

    fn bf16_result(a: i32, b: i32, pick_min: bool, nan_wins: bool) -> i32 {
        let mut plan = Vec::new();
        let ir = Alu::new(0, 0, &mut plan);
        let slot = bf16_lane(&ir, ir.c(a), ir.c(b), ir.c(-i32::from(pick_min)), nan_wins);
        let mut values = [0i32; 64];
        for (i, &[op, args]) in plan[1..].as_chunks::<2>().0.iter().enumerate() {
            let [x, y, z, _] = args.to_le_bytes().map(|v| v as usize);
            values[i + 1] = match op {
                -1 => args,
                ASR => values[x] >> values[y],
                LSR => ((values[x] as u32) >> values[y]) as i32,
                AND => values[x] & values[y],
                OR => values[x] | values[y],
                XOR => values[x] ^ values[y],
                NOT => !values[x],
                LT => -i32::from(values[x] < values[y]),
                GT_U => -i32::from((values[x] as u32) > (values[y] as u32)),
                42 => {
                    if values[x] != 0 {
                        values[y]
                    } else {
                        values[z]
                    }
                }
                _ => panic!("unexpected BF16 instruction"),
            };
        }
        values[slot as usize]
    }

    #[test]
    fn bf16_signed_zeros_subnormals_and_nan_precedence() {
        let bits = [
            0u16, 0x8000, 1, 0x8001, 0x7f80, 0xff80, 0x3f80, 0xbf80, 0x7f81, 0xffc1,
        ];
        for a in bits {
            for b in bits {
                let (a, b) = (i32::from(a) << 16, i32::from(b) << 16);
                let [x, y] = [a, b].map(|v| f32::from_bits(v as u32));
                for pick_min in [false, true] {
                    for nan_wins in [false, true] {
                        let expected = match (x.is_nan(), y.is_nan()) {
                            (true, true) => 0x7fff0000,
                            (true, false) | (false, true) if nan_wins => 0x7fff0000,
                            (true, false) => b,
                            (false, true) => a,
                            _ if x.total_cmp(&y).is_lt() == pick_min => a,
                            _ => b,
                        };
                        assert_eq!(bf16_result(a, b, pick_min, nan_wins), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn half_variants_stay_within_the_shared_alu_slots() {
        let mut words = Vec::new();
        for seed in 0..2048u64 {
            for op in [0x033, 0x034, 0x040] {
                words.clear();
                let lo = (seed % 8) << 9 | op | seed.rotate_right(4) & !0xfff;
                let hi = seed.wrapping_mul(0x9e37_79b9);
                plan(0, lo, hi, &mut words);
                assert!(words.len() > 1 && words.len() / 2 < 160);
                assert_eq!(words.len() % 2, 1);
            }
        }
    }
}
