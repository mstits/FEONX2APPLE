// SPDX-License-Identifier: MIT
//! Emit Ampere IR into the shared memory instruction stream. Adapted from
//! Ryujinx.Graphics.Shader/Instructions/InstEmitAmpereMem.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use crate::memory_more::{ADD, AND, COPY, LSR, MemoryPlan, SHL};

const RZ: i32 = 255;
const URZ: i32 = 63;
const GPR: i32 = 0;
const UR: i32 = 1;
const SHARED: i32 = 8;
const GLOBAL: i32 = 11;

// IntermediateRepresentation/Instruction.cs
const NOT: i32 = 22;
const OR: i32 = 23;
const EQ: i32 = 32;
const GE: i32 = 35;
const GT: i32 = 36;
const LT: i32 = 40;
const SELECT: i32 = 42;
const SUB: i32 = 114;

#[derive(Clone, Copy)]
pub(crate) struct Global {
    pub address: [i32; 5],
    pub kind: i32,
    pub count: i32,
    pub live: i32,
    pub coherent: bool,
    pub predicate: i32,
    pub reg: i32,
    pub uniform: bool,
    pub store: bool,
}

// The order of the carry, high-half and final low-half operations is part
// of the pattern recognized by the later GlobalToStorage pass.
fn address(
    p: &mut MemoryPlan<'_>,
    [ra, high, ur, ur_hi, displacement]: [i32; 5],
    uniform: Option<(i32, i32)>,
    lane: i32,
) -> (i32, i32) {
    let (mut lo, mut hi) = uniform.unwrap_or_else(|| (p.reg(ra, GPR), p.reg(high, GPR)));
    if ur != URZ {
        let low = p.reg(ur, UR);
        let sum = p.op(ADD, low, lo, 0);
        let overflow = p.op(LT, sum, low, 0);
        let one = p.imm(1);
        let zero = p.imm(0);
        let carry = p.op(SELECT, overflow, one, zero);
        let upper = p.reg(ur_hi, UR);
        hi = p.op(ADD, upper, hi, 0);
        hi = p.op(ADD, hi, carry, 0);
        lo = sum;
    }
    let offset = displacement.wrapping_add(4 * lane);
    if offset != 0 {
        let sum = p.binary_imm(ADD, lo, offset);
        let overflow = p.op(if offset > 0 { LT } else { GT }, sum, lo, 0);
        let sign = p.imm(offset.signum());
        let zero = p.imm(0);
        let carry = p.op(SELECT, overflow, sign, zero);
        hi = p.op(ADD, hi, carry, 0);
        lo = sum;
    }
    (lo, hi)
}

impl Global {
    pub(crate) fn vector_width(self) -> i32 {
        if self.count > 1 && self.count == self.live {
            self.count
        } else {
            0
        }
    }

    fn predicate(self, p: &mut MemoryPlan<'_>) -> i32 {
        if self.predicate < 0 {
            return 0;
        }
        let pred = p.reg(self.predicate & 7, if self.uniform { 3 } else { 2 });
        if self.predicate & 8 != 0 {
            p.op(NOT, pred, 0, 0)
        } else {
            pred
        }
    }

    pub(crate) fn emit(self, words: &mut Vec<i32>) {
        let mut p = MemoryPlan::new(words);
        let width = self.vector_width();
        if self.store {
            p.group(self.kind, width, self.coherent);
            for lane in 0..self.count {
                let value = p.reg((self.reg + lane).min(RZ), GPR);
                let (lo, hi) = address(&mut p, self.address, None, lane);
                p.store(lo, hi, value);
            }
            return;
        }

        // ULDG uses a single pair of uniform operands across all lanes.
        // Snapshot every computed address before any overlapping write,
        // including predicated zero writes and lanes discarded into RZ.
        let pair = self
            .uniform
            .then(|| (p.reg(self.address[0], UR), p.reg(self.address[1], UR)));
        let mut pred = if self.uniform {
            0
        } else {
            self.predicate(&mut p)
        };
        let mut lanes = [(0, 0); 4];
        for (lane, saved) in lanes.iter_mut().enumerate().take(self.count as usize) {
            let (lo, hi) = address(&mut p, self.address, pair, lane as i32);
            *saved = (p.op(COPY, lo, 0, 0), p.op(COPY, hi, 0, 0));
        }
        if self.uniform {
            pred = self.predicate(&mut p);
        }
        let file = if self.uniform { UR } else { GPR };
        let skip = if pred == 0 {
            0
        } else {
            for i in 0..self.live {
                let dst = p.reg(self.reg + i, file);
                let zero = p.imm(0);
                p.copy(dst, zero);
            }
            let label = p.label();
            p.branch(label, pred, self.uniform);
            label
        };
        p.group(self.kind, width, self.coherent);
        for (lane, (lo, hi)) in lanes.into_iter().enumerate().take(self.live as usize) {
            let value = p.load(lo, hi);
            let dst = p.reg(self.reg + lane as i32, file);
            p.copy(dst, value);
        }
        if skip != 0 {
            p.mark(skip);
        }
    }
}

fn scaled(p: &mut MemoryPlan<'_>, [ra, shift, ur]: [i32; 3]) -> i32 {
    let mut addr = p.reg(ra, GPR);
    if shift != 0 {
        addr = p.binary_imm(SHL, addr, shift);
    }
    if ur != URZ {
        let addend = p.reg(ur, UR);
        addr = p.op(ADD, addr, addend, 0);
    }
    addr
}

pub(crate) fn local(
    words: &mut Vec<i32>,
    base: [i32; 3],
    shared: bool,
    store: bool,
    size: i32,
    reg: i32,
    offset: i32,
) {
    let mut p = MemoryPlan::new(words);
    let src = scaled(&mut p, base);
    p.local(shared, store, size, reg, offset, src);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Atomic(i32),
    Increment,
    Decrement,
    CompareSwap { predicate: bool },
    AddOne,
}

fn retry(p: &mut MemoryPlan<'_>, lo: i32, hi: i32, bound: i32, increment: bool) -> i32 {
    let again = p.label();
    p.mark(again);
    let old = p.load(lo, hi);
    let next = if increment {
        let reset = p.op(GE, old, bound, 0);
        let zero = p.imm(0);
        let added = p.binary_imm(ADD, old, 1);
        p.op(SELECT, reset, zero, added)
    } else {
        let zero = p.binary_imm(EQ, old, 0);
        let above = p.op(GT, old, bound, 0);
        let reset = p.op(OR, zero, above, 0);
        let sub = p.binary_imm(ADD, old, -1);
        p.op(SELECT, reset, bound, sub)
    };
    let previous = p.cas(lo, hi, old, next);
    let success = p.op(EQ, previous, old, 0);
    p.branch(again, success, false);
    old
}

pub(crate) fn atomic(
    words: &mut Vec<i32>,
    shared: bool,
    base: [i32; 5],
    action: Action,
    size: i32,
    [rd, rb, rc]: [i32; 3],
) {
    let mut p = MemoryPlan::new(words);
    let (kind, lo, hi) = if shared {
        let addr = scaled(&mut p, [base[0], base[1], base[2]]);
        let byte = p.binary_imm(ADD, addr, base[4]);
        let word = p.binary_imm(LSR, byte, 2);
        (SHARED, p.shared_id(), word)
    } else {
        let (lo, hi) = address(&mut p, base, None, 0);
        (GLOBAL, lo, hi)
    };
    let value = if action == Action::AddOne {
        p.imm(1)
    } else {
        p.reg(rb, GPR)
    };
    let result = match action {
        Action::Increment | Action::Decrement => {
            p.group(kind, 0, false);
            retry(&mut p, lo, hi, value, action == Action::Increment)
        }
        Action::CompareSwap { predicate } => {
            p.group(kind, 0, false);
            let expected = p.op(COPY, value, 0, 0);
            let swap = p.reg(rc, GPR);
            let old = p.cas(lo, hi, expected, swap);
            if predicate {
                let equal = p.op(EQ, old, expected, 0);
                let one = p.imm(1);
                let zero = p.imm(0);
                p.op(SELECT, equal, one, zero)
            } else {
                old
            }
        }
        Action::AddOne => p.atomic(kind, lo, hi, value, 0, size),
        Action::Atomic(op) => p.atomic(kind, lo, hi, value, op, size),
    };
    if rd >= 0 {
        let dest = p.reg(rd, GPR);
        p.copy(dest, result);
    }
}

// Argument 1 is the runtime stage memory base plus the byte displacement.
// Primitive words in the special output area are stored big-endian.
pub(crate) fn stage(words: &mut Vec<i32>, slot: i32, store: bool, ra: i32, reg: i32, size: i32) {
    let mut p = MemoryPlan::new(words);
    let addr = if slot == 0 {
        1
    } else {
        let src = p.reg(ra, GPR);
        p.op(ADD, src, 1, 0)
    };
    if slot != 5 {
        p.local(true, store, size, reg, 0, addr);
        return;
    }
    let index = p.binary_imm(LSR, addr, 2);
    let src = p.reg(reg, GPR);
    let b0 = p.binary_imm(LSR, src, 24);
    let b0 = p.binary_imm(AND, b0, 0xff);
    let b1 = p.binary_imm(LSR, src, 8);
    let b1 = p.binary_imm(AND, b1, 0xff00);
    let b2 = p.binary_imm(SHL, src, 8);
    let b2 = p.binary_imm(AND, b2, 0xff0000);
    let b3 = p.binary_imm(SHL, src, 24);
    let low = p.op(OR, b0, b1, 0);
    let high = p.op(OR, b2, b3, 0);
    let value = p.op(OR, low, high, 0);
    p.group(SHARED, 0, false);
    let id = p.shared_id();
    p.store(id, index, value);
}

pub(crate) fn tram(words: &mut Vec<i32>, count: i32, rd: i32, loc: i32, component: i32) {
    let mut p = MemoryPlan::new(words);
    for i in 0..count {
        let value = p.user_input(loc + i, component);
        let dest = p.reg(rd + i, GPR);
        p.copy(dest, value);
    }
}

// Each indexed AST lane reuses this plan with a different address (arg 1)
// and value (arg 2). The first six words are tessellation levels. SPIR-V
// needs a distinct constant location for every remaining patch vector.
pub(crate) fn patch(words: &mut Vec<i32>) {
    const BASE: i32 = 0x18;
    const END: i32 = 0x200;
    const OUTER: i32 = 34;
    const INNER: i32 = 33;
    let mut p = MemoryPlan::new(words);
    let end = p.label();
    let inner = p.label();
    let user = p.label();
    let word = p.binary_imm(LSR, 1, 2);
    let is_outer = p.binary_imm(LT, word, 4);
    p.branch(inner, is_outer, false);
    p.patch_store(OUTER, word, 0, 2);
    p.branch(end, 0, false);
    p.mark(inner);
    let is_inner = p.binary_imm(LT, word, 6);
    p.branch(user, is_inner, false);
    let index = p.binary_imm(SUB, word, 4);
    p.patch_store(INNER, index, 0, 2);
    p.branch(end, 0, false);
    p.mark(user);
    let outside = p.binary_imm(GE, 1, END);
    p.branch(end, outside, true);
    let relative = p.binary_imm(SUB, 1, BASE);
    let location = p.binary_imm(LSR, relative, 4);
    let component = p.binary_imm(LSR, relative, 2);
    let component = p.binary_imm(AND, component, 3);
    for i in 0..(END - BASE + 15) / 16 {
        p.patch_case(location, component, 2, end, i);
    }
    p.mark(end);
}

// The current PC is supplied by the replay context as argument 1.
pub(crate) fn lepc(words: &mut Vec<i32>, rd: i32) {
    let mut p = MemoryPlan::new(words);
    for lane in 0..(RZ - rd).min(2) {
        let reg = p.reg(rd + lane, GPR);
        let value = if lane == 0 { 1 } else { p.imm(0) };
        p.copy(reg, value);
    }
}

pub(crate) fn al2p(words: &mut Vec<i32>, rd: i32, ra: i32, offset: i32) {
    let mut p = MemoryPlan::new(words);
    if rd < RZ {
        let src = p.reg(ra, GPR);
        let addr = p.binary_imm(ADD, src, offset);
        let dest = p.reg(rd, GPR);
        p.copy(dest, addr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Interpret the small arithmetic subset used for 64-bit address
    // construction and compare it with independent native-width arithmetic.
    fn evaluate(words: &[i32], result: (i32, i32), base: u64, uniform: u64) -> u64 {
        let mut values = [0u32; 256];
        let mut i = 1;
        while i < words.len() {
            let id = i + 3;
            let word = words[i];
            let a = ((word >> 8) & 255) as usize;
            let b = ((word >> 16) & 255) as usize;
            let c = (word as u32 >> 24) as usize;
            values[id] = match word & 255 {
                160 => {
                    let pair = if a == 1 { base } else { uniform };
                    (pair >> (32 * b)) as u32
                }
                161 => (word >> 8) as u32,
                162 => {
                    i += 1;
                    words[i] as u32
                }
                ADD => values[a].wrapping_add(values[b]),
                LT => u32::from(values[a] < values[b]),
                GT => u32::from(values[a] > values[b]),
                SELECT => values[if values[a] != 0 { b } else { c }],
                other => panic!("unexpected address instruction {other}"),
            };
            i += 1;
        }
        u64::from(values[result.0 as usize]) | (u64::from(values[result.1 as usize]) << 32)
    }

    #[test]
    fn lane_displacements_wrap_before_sign_extension() {
        let mut words = Vec::new();
        let pairs = [
            0,
            1,
            0xffff_ffff,
            0xffff_ffff_ffff_fffe,
            0x8000_0000_0000_0001,
        ];
        for displacement in [i32::MIN, -0x800001, -12, -4, 0, 4, 0x800000, i32::MAX] {
            for lane in 0..4 {
                words.clear();
                let mut p = MemoryPlan::new(&mut words);
                let ids = address(&mut p, [0, 1, 0, 1, displacement], None, lane);
                let offset = i64::from(displacement.wrapping_add(4 * lane));
                for base in pairs {
                    for ur in pairs {
                        let expected = u64::wrapping_add(base, ur).wrapping_add_signed(offset);
                        assert_eq!(evaluate(&words, ids, base, ur), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn full_vector_addresses_precede_predicated_writes() {
        for uniform in [false, true] {
            let mut words = vec![99, 98];
            let transfer = Global {
                address: [4, 5, URZ, URZ, -4],
                kind: GLOBAL,
                count: 4,
                live: 4,
                coherent: !uniform,
                predicate: 9,
                reg: 4,
                uniform,
                store: false,
            };
            transfer.emit(&mut words);
            assert_eq!(&words[..2], &[99, 98]);
            let plan = &words[3..];
            let tags = plan.iter().map(|word| word & 255).collect::<Vec<_>>();
            let first_write = tags.iter().position(|&t| t == 163).unwrap();
            let branch = tags.iter().position(|&t| t == 168).unwrap();
            let group = tags.iter().position(|&t| t == 164).unwrap();
            assert_eq!(
                tags[..first_write].iter().filter(|&&t| t == COPY).count(),
                8
            );
            assert_eq!(
                tags[first_write..branch]
                    .iter()
                    .filter(|&&t| t == 163)
                    .count(),
                4
            );
            assert_eq!(plan[branch] >> 24, i32::from(uniform));
            assert_eq!(plan[group] >> 16 & 255, 4);
            assert_eq!(plan[group] >> 24, i32::from(!uniform));
            assert_eq!(tags[group..].iter().filter(|&&t| t == 165).count(), 4);
            assert_eq!(tags.last(), Some(&167));
        }
    }

    #[test]
    fn patch_and_vector_streams_fit_one_byte_operand_ids() {
        let mut words = Vec::new();
        patch(&mut words);
        assert!(words.len() + 3 <= 256);
        let locations = words
            .windows(2)
            .filter(|w| w[0] & 255 == 175)
            .map(|w| w[1] >> 8)
            .collect::<Vec<_>>();
        assert_eq!(locations, (0..31).collect::<Vec<_>>());

        for opcode in [
            0x381, 0x981, 0x8b8, 0x386, 0x986, 0x983, 0x984, 0x987, 0x988, 0x9a8, 0x38c,
        ] {
            for variant in 0..256 {
                let lo = (0x7fffffff << 32) | (4 << 24) | (4 << 16) | opcode;
                let hi = (1 << 27)
                    | (6 << 9)
                    | ((variant & 15) << 23)
                    | if opcode == 0x8b8 {
                        0
                    } else {
                        (variant >> 4) | (1 << 8)
                    };
                words.clear();
                crate::emit_amp_mem::plan(0, lo, hi, &mut words);
                assert!(!words.is_empty() && words.len() + 3 <= 256);
            }
        }
    }
}
