// SPDX-License-Identifier: MIT
//! Ampere memory and texture lowering. Adapted from the nxnative Ryujinx
//! shader frontend, Instructions/InstEmitAmpereMem.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! Produce one operation's plan in the shared function buffer. Instructions
//! are decoded before execution, so unsupported forms must be recorded here
//! and diagnosed only if the corresponding emitter is reached.

use crate::amp_mem_more::{self, Action, Global};
use crate::{emit_memory, emit_texture, memory_more};

#[derive(Clone, Copy)]
struct Op(u128);

impl Op {
    fn bits(self, start: u32, end: u32) -> i32 {
        (self.0 >> start) as i32 & ((1u32 << (end - start)) - 1) as i32
    }

    fn bit(self, pos: u32) -> bool {
        self.0 >> pos & 1 != 0
    }

    fn code(self) -> i32 {
        self.bits(0, 12)
    }
    fn rd(self) -> i32 {
        self.bits(16, 24)
    }
    fn ra(self) -> i32 {
        self.bits(24, 32)
    }
    fn rb(self) -> i32 {
        self.bits(32, 40)
    }
    fn rc(self) -> i32 {
        self.bits(64, 72)
    }
    fn size(self) -> i32 {
        self.bits(73, 76)
    }
    fn offset(self) -> i32 {
        (self.0 as i64 >> 40) as i32
    }

    // The live compute constant layout may remap a bound bank and byte
    // offset. Preserve both for AMapC0 rather than resolving them too early.
    fn handle(self, bindless: bool) -> [i32; 2] {
        if bindless {
            [-1, 0]
        } else {
            [self.bits(54, 59), self.bits(40, 54) * 4]
        }
    }
}

const RZ: i32 = 255;
const URZ: i32 = 63;
const GLOBAL: i32 = 11;

const BINDLESS: i32 = 1;
const GATHER: i32 = 2;
const DERIVATIVES: i32 = 4;
const INT_COORDS: i32 = 8;
const BIAS: i32 = 16;
const LEVEL: i32 = 32;
const OFFSET: i32 = 64;
const OFFSETS: i32 = 128;
const WRAP: i32 = 512;
const ARRAY: i32 = 256;
const MULTISAMPLE: i32 = 512;
const SHADOW: i32 = 1024;

// Source selectors index the captured register sequence. Negative values
// encode constants by complement or the separately read uniform handle.
const ZERO: i32 = -1;
const UNIFORM_HANDLE: i32 = -5;
const MASK16: i32 = 1 << 16;
fn extract(slot: i32, bit: i32, width: i32) -> i32 {
    slot | (bit << 8) | (width << 16)
}

const TEX: i32 = 0;
const TLD4: i32 = 1;
const TLD: i32 = 2;
const TMML: i32 = 3;
const TXD: i32 = 4;
const TXQ: i32 = 5;

fn texture(x: Op, words: &mut Vec<i32>) {
    // Bound, uniform and GPR handles occupy three parallel opcode families.
    let code = x.code();
    let uniform = code >= 0xf60;
    let gpr = code < 0xb60;
    let bindless = uniform || gpr;
    let base = if uniform {
        0xf60
    } else if gpr {
        0x361
    } else {
        0xb60
    };
    let kind = (code - base) / 3;
    let query = kind == TXQ;
    let txd = kind == TXD;
    let dim = x.bits(61, 64);
    let coords = (dim & 3).min(2) + 1;
    let array = dim >= 4;
    let expand = dim & 3 == 0;
    let mut ty = if expand { 3 } else { (dim & 3) + 2 };
    if array {
        ty |= ARRAY;
    }
    let mask = x.bits(72, 76);
    let mut flags = if bindless { BINDLESS } else { 0 };
    let mut operation = if query {
        2 + x.bits(62, 64)
    } else {
        i32::from(kind == TMML)
    };
    let mut lod = 0;
    let mut offset = 0;
    let mut depth = false;
    let mut ms = false;
    let mut error = 0;
    if !query {
        if dim == 6 {
            operation = -1;
        } else if x.bits(81, 84) != 7 && kind != TMML {
            operation = -2;
        } else {
            match kind {
                TEX | TLD => {
                    lod = x.bits(87, 90);
                    offset = x.bits(76, 77);
                    depth = kind == TEX && x.bit(78);
                    ms = kind == TLD && x.bit(78);
                    if kind == TLD {
                        flags |= INT_COORDS;
                        if !matches!(lod, 1 | 3) {
                            operation = -4;
                            error = lod;
                        }
                    } else if lod > 3 {
                        operation = -3;
                        error = lod;
                    }
                }
                TLD4 => {
                    offset = x.bits(76, 78);
                    depth = x.bit(78);
                    flags |= GATHER;
                    if offset == 3 {
                        operation = -5;
                    }
                }
                TXD => {
                    offset = x.bits(76, 77);
                    flags |= DERIVATIVES;
                }
                _ => {}
            }
        }
    }
    // A uniform handle is read even when the instruction later fails.
    let ur = if uniform { x.bits(40, 46) } else { -1 };
    let [bank, byte_offset] = x.handle(bindless);
    if operation < 0 {
        words.extend([operation, ur, error]);
        return;
    }
    let explicit = matches!(kind, TEX | TLD) && lod >= 2;
    let (a, b) = if query {
        (1 + i32::from(gpr), 0)
    } else if txd {
        (
            coords + i32::from(array || offset != 0) + i32::from(gpr),
            2 * coords,
        )
    } else {
        (
            coords + i32::from(array),
            i32::from(explicit) + offset + i32::from(depth || ms) + i32::from(gpr),
        )
    };
    let total = a + b;
    // SCR redistributes the physical register reads, not the logical blocks.
    let first = if !query && x.bit(60) {
        if total > 4 {
            words.extend([-6, ur, bank, byte_offset]);
            return;
        }
        if total >= 3 { 2 } else { 1 }
    } else {
        a
    };

    let plain = kind == TLD && dim == 0 && lod == 1 && offset == 0 && !ms;
    if plain {
        flags |= WRAP;
    }
    if depth {
        ty |= SHADOW;
    }
    if ms {
        ty |= MULTISAMPLE;
    }
    if matches!(kind, TEX | TLD) && !ms && matches!(lod, 1 | 3) {
        flags |= LEVEL;
    }
    if kind == TEX && lod == 2 {
        flags |= BIAS;
    }
    if offset != 0 {
        flags |= if offset == 2 { OFFSETS } else { OFFSET };
    }

    let count = mask.count_ones() as i32;
    let half = !query && !txd && x.bit(79);
    let writes = if x.rd() == RZ {
        0
    } else if half {
        (count + 1) / 2
    } else {
        count
    };
    // Header, register reads, source expressions, per-component query
    // actions, then destination registers (complemented for packed halves).
    let start = words.len();
    words.extend([
        operation,
        ur,
        bank,
        byte_offset,
        ty,
        flags,
        mask,
        total,
        0,
        count,
        writes,
    ]);
    for slot in 0..total {
        let reg = if slot < first {
            x.ra() + slot
        } else {
            x.rb() + slot - first
        };
        words.push(reg.min(RZ));
    }
    let sources = words.len();
    if uniform {
        words.push(UNIFORM_HANDLE);
    }
    if query {
        words.extend(0..a);
    } else if txd {
        // TXD's handle heads block A. The index and offsets occupy a single
        // word after the coordinates. Block B interleaves dX and dY.
        words.extend(0..coords + i32::from(gpr));
        if expand {
            words.push(ZERO);
        }
        if array {
            words.push(MASK16 | (a - 1));
        }
        words.extend(a..total);
        if expand {
            words.extend([ZERO, ZERO]);
        }
        if offset != 0 {
            for i in 0..coords {
                words.push(extract(a - 1, 16 + i * 4, 4));
            }
            if expand {
                words.push(ZERO);
            }
        }
    } else {
        if gpr {
            words.push(a);
        }
        words.extend(i32::from(array)..a);
        if expand {
            words.push(ZERO);
        }
        if array {
            words.push(0);
        }
        let level = a + i32::from(gpr);
        let off = level + i32::from(explicit);
        if depth {
            words.push(off + offset);
        }
        if flags & LEVEL != 0 {
            words.push(if explicit { level } else { ZERO });
        }
        if offset != 0 {
            if kind == TLD4 {
                let texels = if offset == 2 { 4 } else { 1 };
                for i in 0..coords * texels {
                    words.push(extract(off + ((i >> 2) & 1), (i & 3) * 8, 6));
                }
            } else {
                for i in 0..coords {
                    words.push(extract(off, i * 4, 4));
                }
                if expand {
                    words.push(ZERO);
                }
            }
        }
        if flags & BIAS != 0 {
            words.push(level);
        }
        if ms {
            words.push(off + offset);
        }
        if kind == TLD4 && !depth {
            words.push(!x.bits(87, 89));
        }
    }
    words[start + 8] = (words.len() - sources) as i32;
    if operation != 0 {
        for comp in 0..4 {
            if mask & (1 << comp) != 0 {
                words.push(match operation {
                    1 if comp < 2 => comp ^ 1,
                    2 => comp,
                    3 if comp == 2 => 0,
                    _ => -1,
                });
            }
        }
    }
    for index in 0..writes {
        let split = if half { 1 } else { 2 };
        let target = if index >= split && x.rc() != RZ {
            x.rc() + index - split
        } else {
            x.rd() + index
        };
        words.push(if half { !target } else { target });
    }
}

// An address consists of the low/high GPR pair, optional low/high uniform
// pair, and signed byte displacement. The descriptor form uses UR for cache
// policy, so that register must never become part of the computed address.
fn address(x: Op, pair_bit: u32, ur_bit: u32, desc_bit: u32) -> [i32; 5] {
    let pair = x.bit(if x.bit(91) { pair_bit } else { 72 });
    let high = if pair && x.ra() < RZ { x.ra() + 1 } else { RZ };
    let ur = if x.bit(91) && !x.bit(desc_bit) {
        x.bits(ur_bit, ur_bit + 6)
    } else {
        URZ
    };
    let ur_hi = if x.bit(72) && ur < URZ { ur + 1 } else { URZ };
    [x.ra(), high, ur, ur_hi, x.offset()]
}

fn global(x: Op) -> Result<Global, [i32; 2]> {
    let uniform = x.code() == 0x8b8;
    let store = matches!(x.code(), 0x386 | 0x986);
    let size = x.size();
    if uniform && (!x.bit(91) || x.bits(64, 73) != 0 || x.bits(76, 87) != 0 || x.bits(92, 96) != 0)
    {
        return Err([-1, (x.0 >> 64) as i32]);
    }
    if store && size == 7 {
        return Err([-2, size]);
    }
    let count = memory_more::width(size);
    let kind = match size {
        0 => 14,
        1 => 12,
        2 => 15,
        3 => 13,
        _ => GLOBAL,
    };
    let coherent = !uniform && matches!(x.bits(77, 81), 7 | 10);
    let mut predicate = -1;
    let (reg, limit, address) = if uniform {
        let ra = x.ra() & 63;
        let pair = [ra, (ra + 1).min(URZ), URZ, URZ, (x.0 >> 32) as i32];
        let up = x.bits(87, 91);
        if up != 15 {
            predicate = up;
        }
        (x.rd() & 63, URZ, pair)
    } else {
        let pair = address(x, 90, if store { 64 } else { 32 }, 76);
        if x.code() == 0x981 {
            let p = x.bits(64, 68) ^ 7;
            if p != 7 {
                predicate = p;
            }
        }
        (if store { x.rb() } else { x.rd() }, RZ, pair)
    };
    // Load addresses are all captured before writing the first destination,
    // even if the last lanes run into RZ. Only complete loads form a vector.
    let live = if store { count } else { count.min(limit - reg) };
    Ok(Global {
        address,
        kind,
        count,
        live,
        coherent,
        predicate,
        reg,
        uniform,
        store,
    })
}

fn local_base(x: Op, ur_bit: u32) -> [i32; 3] {
    let stride = x.bits(78, 80);
    let shift = if x.ra() == RZ || stride == 0 {
        0
    } else {
        stride + 1
    };
    let ur = if x.bit(91) && x.code() != 0x38d {
        x.bits(ur_bit, ur_bit + 6)
    } else {
        URZ
    };
    [x.ra(), shift, ur]
}

fn local(x: Op, words: &mut Vec<i32>) {
    let store = !matches!(x.code(), 0x983 | 0x984);
    let shared = matches!(x.code(), 0x984 | 0x388 | 0x988);
    amp_mem_more::local(
        words,
        local_base(x, if store { 64 } else { 32 }),
        shared,
        store,
        x.size(),
        if store { x.rb() } else { x.rd() },
        x.offset(),
    );
}

fn action(x: Op, op: i32) -> Action {
    match x.code() {
        0x38d | 0x3a9 => Action::CompareSwap {
            predicate: x.code() == 0x38d && x.bit(87),
        },
        0xf8c => Action::AddOne,
        _ if op == 3 && x.size() & 3 <= 1 => Action::Increment,
        _ if op == 4 && x.size() & 3 <= 1 => Action::Decrement,
        _ => Action::Atomic(op),
    }
}

fn atomic(x: Op, words: &mut Vec<i32>) {
    let code = x.code();
    let shared = matches!(code, 0x38c | 0x38d | 0xf8c);
    let one = code == 0xf8c;
    let red = code == 0x98e;
    let op = x.bits(87, if red { 90 } else { 91 });
    if code == 0x3a9 && x.size() != 0 {
        words.extend([-3, x.size()]);
        return;
    }
    if (one && (op != 10 || !x.bit(91) || x.rd() != RZ)) || (code == 0x38c && x.bit(91)) {
        words.push(-4);
        return;
    }
    let base = if shared {
        let [ra, shift, ur] = local_base(x, 64);
        [ra, shift, ur, 0, x.offset()]
    } else {
        address(x, if red { 90 } else { 70 }, 64, 71)
    };
    let dest = if red || one { -1 } else { x.rd() };
    amp_mem_more::atomic(
        words,
        shared,
        base,
        action(x, op),
        x.size(),
        [dest, x.rb(), x.rc()],
    );
}

fn stage(x: Op, words: &mut Vec<i32>) {
    let store = x.code() == 0x927;
    let mode = x.bits(72, 80);
    let area = mode & !12;
    let width = mode & 12;
    let valid = width != 12 && matches!(area, 0xb0 | 0xf0);
    let slot = if store {
        match mode {
            0x88 if x.rb() == RZ && x.ra() == RZ && x.offset() == 3 => 4, // omitted startup store
            0x88 => 5, // big-endian primitive word
            0x80 => 3,
            _ if valid => 2,
            _ => -1,
        }
    } else if mode == 0x78 {
        0
    } else if area == 0x30 && width != 12 {
        1
    } else if valid {
        2
    } else {
        -1
    };
    let reg = if store { x.rb() } else { x.rd() };
    let base = if slot == 5 { 3 } else { slot };
    let displacement = if slot == 0 { 0 } else { x.offset() };
    words.extend([base, mode, x.ra(), reg, displacement]);
    if slot >= 0 && slot != 4 {
        amp_mem_more::stage(words, slot, store, x.ra(), reg, width >> 1);
    }
}

fn attribute(x: Op, words: &mut Vec<i32>) {
    let imm = x.bits(40, 50);
    let size = x.bits(74, 76);
    let patch = x.bit(76);
    let physical = x.bit(77);
    let indexed = !physical && x.ra() != RZ;
    match x.code() {
        0x326 | 0x526 => {
            let index = x.code() == 0x526;
            let offset = x.bits(76, 78) == 2;
            let addr = x.rc() * 4;
            words.extend([
                if index { x.ra() & 63 } else { -1 },
                addr,
                if offset { x.rb() } else { -1 },
            ]);
            emit_memory::ipa(
                words,
                index,
                addr,
                if x.bits(78, 80) == 1 { 2 } else { 0 },
                [RZ, x.rd()],
                false,
                offset,
            );
        }
        0x3ad => {
            let addr = x.rc() * 4;
            if !(0x80..0x280).contains(&addr) {
                words.extend([-5, addr]);
                return;
            }
            let c = x.bit(72);
            let count = if c { 1 } else { 2 };
            let loc = ((addr - 0x80) >> 4) * 3 + if c { 2 } else { 0 };
            amp_mem_more::tram(words, count.min(RZ - x.rd()), x.rd(), loc, x.rc() & 3);
        }
        0x321 if !indexed => {
            emit_memory::ald(
                words,
                [x.rd(), x.ra(), x.rb()],
                imm,
                size,
                patch,
                x.bit(79),
                physical,
            );
        }
        0x322 if !indexed => {
            emit_memory::ast(words, x.ra(), x.rb(), imm, size, patch, physical);
        }
        0x322 if patch => {
            words.extend([(size + 1).min(256 - x.rb()), x.ra(), x.rb(), imm]);
            amp_mem_more::patch(words);
        }
        0x321 => words.push(-6),
        _ => words.push(-7),
    }
}

fn surface(x: Op, words: &mut Vec<i32>) {
    let code = x.code();
    let bindless = matches!(
        code,
        0x394 | 0x396 | 0x3a0 | 0x998 | 0x99a | 0x99c | 0x99e | 0xf97 | 0xf9b
    );
    let [bank, offset] = x.handle(bindless);
    let error = match code {
        0x59f | 0x3a0
            if x.bits(59, 61) != 0
                || (!bindless && x.rc() != 0)
                || x.bit(72)
                || x.bit(76)
                || x.bits(81, 84) != 0
                || x.bits(90, 96) != 0
                || x.size() > 2 =>
        {
            1
        }
        0x593 | 0x394 if x.bits(81, 84) != 7 => 2,
        0x595 | 0x396 if x.bits(81, 84) != 7 => 3,
        _ => 0,
    };
    words.extend([bank, offset, error, (x.0 >> 64) as i32]);
    if error == 0 {
        emit_texture::ampere_surface(x.0 as u64, (x.0 >> 64) as u64, words);
    }
}

pub(crate) fn plan(row: u32, lo: u64, hi: u64, words: &mut Vec<i32>) {
    if row != 0 {
        return;
    }
    let x = Op((u128::from(hi) << 64) | u128::from(lo));
    match x.code() {
        0x326 | 0x526 | 0x3ad | 0x321 | 0x322 => attribute(x, words),
        0x923 | 0x927 => stage(x, words),
        // LEPC writes the low PC followed by a zero high word. AL2P only
        // writes a single physical attribute address. Neither writes RZ.
        0x34e => amp_mem_more::lepc(words, x.rd()),
        0x920 => amp_mem_more::al2p(words, x.rd(), x.ra(), x.bits(40, 50)),
        0xb1d => {
            let mode = x.bits(77, 80);
            words.push(if mode == 4 { 0 } else { mode });
        }
        // All eight ALU operand forms use the same OUT controls. OUTFINAL
        // passes the old handle through without emitting or cutting.
        code if code & 0x1ff == 0x124 => {
            words.extend([x.bits(78, 79), x.bits(79, 80), x.rd(), x.ra()])
        }
        0x381 | 0x981 | 0x8b8 | 0x386 | 0x986 => match global(x) {
            Ok(access) => access.emit(words),
            Err(error) => words.extend(error),
        },
        0x983 | 0x984 | 0x387 | 0x987 | 0x388 | 0x988 => local(x, words),
        0x98e | 0x9a8 | 0x3a8 | 0x3a9 | 0x38c | 0xf8c | 0x38d => atomic(x, words),
        0xb97 | 0xf97 | 0xb99 | 0xb9b | 0xf9b | 0xb9d | 0x593 | 0x595 | 0x59f | 0x998 | 0x99a
        | 0x99c | 0x99e | 0x394 | 0x396 | 0x3a0 => surface(x, words),
        0xb60 | 0xb63 | 0xb66 | 0xb69 | 0xb6c | 0xb6f | 0xf60 | 0xf63 | 0xf66 | 0xf69 | 0xf6c
        | 0xf6f | 0x361 | 0x364 | 0x367 | 0x36a | 0x36d | 0x370 => {
            let start = words.len();
            texture(x, words);
            emit_texture::ampere_texture(start, words);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(lo: u64, hi: u64) -> Vec<i32> {
        let mut words = Vec::new();
        plan(0, lo, hi, &mut words);
        words
    }

    fn texture_layout(lo: u64, hi: u64) -> Vec<i32> {
        let mut words = Vec::new();
        texture(Op(u128::from(lo) | (u128::from(hi) << 64)), &mut words);
        words
    }

    #[test]
    fn plain_fetch_keeps_descriptor_dependent_trailing_zeros() {
        // TLD.1D.LZ R12, R4, c[2][0xc], xyzw, split at R31.
        let lo = 0xb66 | (12 << 16) | (4 << 24) | (3 << 40) | (2 << 54);
        let hi = 31 | (15 << 8) | (7 << 17) | (1 << 23);
        assert_eq!(
            texture_layout(lo, hi),
            [
                0,
                -1,
                2,
                12,
                3,
                INT_COORDS | LEVEL | WRAP,
                15,
                1,
                3,
                4,
                4,
                4,
                0,
                ZERO,
                ZERO,
                12,
                13,
                31,
                32
            ]
        );
        let packed = texture_layout(lo, hi | (1 << 15));
        assert_eq!(&packed[9..], &[4, 2, 4, 0, ZERO, ZERO, !12, !31]);
        let bindless = texture_layout((lo & !4095) | 0xf66, hi);
        assert_eq!(&bindless[1..4], &[3, -1, 0]);
        assert_eq!(&bindless[12..16], &[UNIFORM_HANDLE, 0, ZERO, ZERO]);
    }

    #[test]
    fn derivatives_and_offsets_use_logical_blocks_after_scrambling() {
        // TXD.1D with offset. One coordinate and one packed offset in A,
        // two derivatives in B. Expanding 1D adds zero derivatives too.
        let lo = 0xb6c | (8 << 24) | (30 << 32) | (1 << 60);
        let hi = (7 << 17) | (1 << 12);
        let p = texture_layout(lo, hi);
        assert_eq!(p[5], DERIVATIVES | OFFSET);
        assert_eq!(&p[11..15], &[8, 9, 30, 31]);
        assert_eq!(
            &p[15..],
            &[0, ZERO, 2, 3, ZERO, ZERO, extract(1, 16, 4), ZERO]
        );
        // A second coordinate would exceed the four physical SCR registers.
        assert_eq!(texture_layout(lo | (1 << 61), hi), [-6, -1, 0, 0]);
        assert_eq!(texture_layout(lo | (6 << 61), 0), [-1, -1, 0]);
    }

    #[test]
    fn address_and_vector_metadata_preserve_register_hazards() {
        for size in 0..8 {
            let lanes = [1, 1, 1, 1, 1, 2, 4, 4][size];
            for rd in 0..=255 {
                let lo: u64 = 0x981 | (rd << 16) | (rd << 24) | (0xffffff << 40);
                let hi = (size as u64) << 9 | (1 << 8) | (10 << 13);
                let p = global(Op(u128::from(lo) | (u128::from(hi) << 64))).unwrap();
                let reg = rd as i32;
                let live = lanes.min(RZ - reg);
                assert_eq!(p.address, [reg, (reg + 1).min(RZ), URZ, URZ, -1]);
                let group = if live == lanes && live > 1 { live } else { 0 };
                assert_eq!(
                    (p.count, p.live, p.vector_width(), p.predicate, p.reg),
                    (lanes, live, group, -1, reg)
                );
                assert!(p.coherent && !p.uniform && !p.store);

                let uniform =
                    global(Op(u128::from((lo & !4095) | 0x8b8)
                        | (((size as u128) << 9 | (31 << 23)) << 64)))
                    .unwrap();
                let ur = reg & 63;
                let live = lanes.min(URZ - ur);
                let group = if live == lanes && live > 1 { live } else { 0 };
                assert_eq!(uniform.address, [ur, (ur + 1).min(URZ), URZ, URZ, -256]);
                assert_eq!(
                    (
                        uniform.count,
                        uniform.live,
                        uniform.vector_width(),
                        uniform.predicate,
                        uniform.reg
                    ),
                    (lanes, live, group, -1, ur)
                );
                assert!(!uniform.coherent && uniform.uniform && !uniform.store);
            }
        }
        assert_eq!(one(0x986, 7 << 9), [-2, 7]);
        assert_eq!(one(0x8b8, 0), [-1, 0]);
    }

    #[test]
    fn geometry_handles_and_barrier_modes() {
        for form in 0..8 {
            let op = (form << 9) | 0x124 | (254 << 16) | (90 << 24);
            for mode in 0..4 {
                let flags = mode as i32;
                assert_eq!(one(op, mode << 14), [flags & 1, flags >> 1, 254, 90]);
            }
        }
        assert_eq!(one(0x34e | (253 << 16), 0).len(), 6);
        assert_eq!(one(0x34e | (254 << 16), 0).len(), 3);
        assert_eq!(one(0x34e | (255 << 16), 0), [0]);
        assert_eq!(one(0xb1d, 4 << 13), [0]);
        assert_eq!(one(0xb1d, 7 << 13), [7]);
    }

    #[test]
    fn atomic_modes_and_stage_special_cases() {
        assert_eq!(one(0x3a9, 2 << 9), [-3, 2]);
        assert_eq!(one(0x38c, 1 << 27), [-4]);
        assert_eq!(
            action(Op(0x38d | 1 << 87), 1),
            Action::CompareSwap { predicate: true }
        );
        assert_eq!(
            action(Op(0x38d), 0),
            Action::CompareSwap { predicate: false }
        );
        assert_eq!(action(Op(0x3a8), 3), Action::Increment);
        assert_eq!(action(Op(0x98e), 4), Action::Decrement);
        assert_eq!(action(Op(0xf8c), 10), Action::AddOne);
        let startup = 0x927 | (0xffff << 24) | (3 << 40);
        assert_eq!(one(startup, 0x8800), [4, 0x88, RZ, RZ, 3]);
        assert_eq!(&one(0x927, 0x8800)[..5], &[3, 0x88, 0, 0, 0]);
        assert_eq!(one(0x923, 0x3c00), [-1, 0x3c, 0, 0, 0]);
    }

    #[test]
    fn texture_plans_are_bounded_and_append_only() {
        let mut words = vec![23, -31];
        plan(1, 0xb60, 0, &mut words);
        plan(0, 0, 0, &mut words);
        assert_eq!(words, [23, -31]);
        for base in [0xb60, 0xf60, 0x361] {
            for kind in 0..6 {
                for dim in 0..8 {
                    for sample in 0..256 {
                        let lo: u64 = (base + kind * 3) | (254 << 24) | (62 << 32) | (dim << 61);
                        let hi: u64 = (sample << 8) | (7 << 17) | ((sample & 3) << 23);
                        words.truncate(2);
                        texture(Op(u128::from(lo) | u128::from(hi) << 64), &mut words);
                        assert_eq!(&words[..2], &[23, -31]);
                        let p = &words[2..];
                        if p[0] < 0 {
                            assert_eq!(p.len(), 3);
                            continue;
                        }
                        let reads = p[7] as usize;
                        let end = 11 + reads + p[8] as usize;
                        assert!(reads <= 11);
                        assert!(p[11..11 + reads].iter().all(|&r| (0..=RZ).contains(&r)));
                        for &s in &p[11 + reads..end] {
                            assert!(s < 0 || (s & 255) < p[7]);
                        }
                        let queries = if p[0] == 0 { 0 } else { p[9] as usize };
                        assert_eq!(end + queries + p[10] as usize, p.len());
                    }
                }
            }
        }
    }
}
