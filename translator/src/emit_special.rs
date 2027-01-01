// SPDX-License-Identifier: MIT
//! Special-register reads, voting and shared warp operations. Adapted from
//! Ryujinx.Graphics.Shader/Instructions/InstEmit{Move,Warp,AmpereAlu}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::emit_move::{
    Builder,
    Op::*,
    Value,
    Value::{Imm, Slot},
};

// The managed replay knows these conditions at emission time. A nested
// ballot re-queries subgroup size just like the individual vote helpers.
const SMALL: i32 = 1;
const PAIR: i32 = 2;
const VECTOR: i32 = 3;
const WIDE: i32 = 4;
const FRAGMENT: i32 = 5;
const DIRECT_CBE: i32 = 6;
const TESS: i32 = 7;
const TOPOLOGY: i32 = 8;
const RAY: i32 = 9;

// IoVariable IDs from the pinned table.
const CTA: i32 = 6;
const INVOCATION: i32 = 18;
const PATCH_VERTICES: i32 = 20;
const LANE: i32 = 29;
const THREAD: i32 = 36;
const KILL: i32 = 37;
const CBE_LOW: i32 = 46;

#[derive(Clone, Copy)]
enum Group {
    Mask(i32),
    Ballot(Value),
}

impl Group {
    fn part(self, p: &mut Builder<'_>, index: i32) -> Value {
        match self {
            Self::Mask(io) => p.push(Input, io | ((index + 1) << 8)),
            Self::Ballot(pred) => {
                let id = p.slot(pred);
                p.push(Ballot, id | (index << 8))
            }
        }
    }

    // The guest always sees a 32-lane warp. Select the corresponding
    // scalar word even on a host with 64- or 128-lane subgroups.
    fn read(self, p: &mut Builder<'_>) -> Value {
        p.push(QueryGroup, 0);
        let lane = p.when(WIDE, |p| p.push(Input, LANE));
        let element = p.when(VECTOR, |p| p.op(ShrU, [lane, Imm(5)]));
        // Every width uses the low word. Update its slot after each select
        // while retaining all intermediate IR values and their use links.
        let result = self.part(p, 0);
        p.when(PAIR, |p| {
            let high = self.part(p, 1);
            let bit = p.op(And, [lane, Imm(32)]);
            p.op(SelectInto, [bit, high, result]);
        });
        p.when(VECTOR, |p| {
            for index in 1..=3 {
                let matched = p.op(Equal, [element, Imm(index)]);
                let next = self.part(p, index);
                p.op(SelectInto, [matched, next, result]);
            }
        });
        result
    }
}

fn system(p: &mut Builder<'_>, sr: i32) -> Value {
    match sr {
        0 => p.push(Lane, 0),
        17 => p.push(Input, INVOCATION),
        18 => p.literal(1f32.to_bits() as i32),
        19 | 21 | 22 => {
            let (condition, input) = if sr == 19 {
                (FRAGMENT, KILL)
            } else {
                (DIRECT_CBE, CBE_LOW + sr - 21)
            };
            let result = p.literal(0);
            p.when(condition, |p| {
                let value = p.push(Input, input);
                p.op(Assign, [result, value]);
            });
            result
        }
        29 => {
            // ISBE offsets use the vertex count in the upper half-word.
            let result = p.literal(0);
            p.when(TESS, |p| {
                let vertices = p.push(Input, PATCH_VERTICES);
                let packed = p.op(Shl, [vertices, Imm(16)]);
                p.op(Assign, [result, packed]);
            });
            p.when(TOPOLOGY, |p| {
                let packed = p.push(Definition, 0);
                p.op(Assign, [result, packed]);
            });
            result
        }
        32 => {
            let x = p.push(Input, THREAD | (1 << 8));
            let y = p.push(Input, THREAD | (2 << 8));
            let z = p.push(Input, THREAD | (3 << 8));
            let y = p.op(Shl, [y, Imm(16)]);
            let z = p.op(Shl, [z, Imm(26)]);
            let yz = p.op(Or, [y, z]);
            p.op(Or, [x, yz])
        }
        33 => {
            let x = p.push(Input, THREAD | (1 << 8));
            // A ray program numbers workgroup threads linearly.
            p.when(RAY, |p| {
                let y = p.push(Input, THREAD | (2 << 8));
                let z = p.push(Input, THREAD | (3 << 8));
                let width = p.push(Definition, 1);
                let row = p.op(Multiply, [y, width]);
                let area = p.push(Definition, 2);
                let plane = p.op(Multiply, [z, area]);
                let offset = p.op(Add, [row, plane]);
                let linear = p.op(Add, [x, offset]);
                p.op(Assign, [x, linear]);
            });
            x
        }
        34 | 35 => p.push(Input, THREAD | ((sr - 32) << 8)),
        37..=39 => p.push(Input, CTA | ((sr - 36) << 8)),
        56..=60 => Group::Mask([26, 31, 30, 28, 27][(sr - 56) as usize]).read(p),
        // VariableRate encodes pixels per fragment in the X and Y bytes.
        132 => p.literal(0x10100),
        _ => p.literal(0),
    }
}

fn vote(p: &mut Builder<'_>, lo: u64, hi: u64, ampere: bool) {
    let uniform = ampere && lo & 0xfff == 0x886;
    let zero = if uniform { 63 } else { 255 };
    let (source, mode, pd, rd) = if ampere {
        (hi >> 23, hi >> 8, hi >> 17, lo >> 16)
    } else {
        (lo >> 39, lo >> 48, lo >> 45, lo)
    };
    let mut pred = p.push(Pred, source as i32 & 7);
    if source & 8 != 0 {
        pred = p.op(Not, [pred]);
    }
    let mode = mode & 3;
    let dst = p.push(QueryGroup, 0);
    if mode != 3 {
        p.when(SMALL, |p| {
            let vote = p.op([VoteAll, VoteAny, VoteEqual][mode as usize], [pred]);
            p.op(Assign, [dst, vote]);
        });
    }
    p.when(WIDE, |p| {
        let mask = Group::Ballot(pred).read(p);
        let result = match mode {
            0 | 2 => {
                let active = p.literal(-1);
                let full = Group::Ballot(active).read(p);
                let all = p.op(Equal, [mask, full]);
                if mode == 0 {
                    all
                } else {
                    let none = p.op(Equal, [mask, Imm(0)]);
                    p.op(Or, [all, none])
                }
            }
            1 => p.op(Ne, [mask, Imm(0)]),
            _ => return,
        };
        p.op(Assign, [dst, result]);
    });

    if mode != 3 {
        let dest = p.push(if uniform { UniformPred } else { Pred }, pd as i32 & 7);
        p.op(Copy, [dest, dst]);
    } else if !ampere {
        p.push(InvalidVote, mode as i32);
    }
    let rd = rd as i32 & zero;
    if rd != zero {
        let ballot = Group::Ballot(pred).read(p);
        p.store(rd, ballot, uniform);
    }
}

// PRMT shares the Maxwell byte algorithm. AAluSrcs still owns the dynamic
// C0 layout, bindless reads and form validation. Its three values occupy
// slots 77..79, above every operation produced by Builder::permute.
fn permute(p: &mut Builder<'_>, lo: u64, hi: u64) {
    let uniform = lo & 0x1ff == 0x096;
    let mode = (hi >> 8) as i32 & 7;
    p.push(AmpereSources, i32::from(uniform) | (mode << 8));
    let mut fields = [2 | i32::from(uniform)];
    crate::amp_control::attach_sources(lo, hi, &mut fields);
    p.payload(fields[0]);
    if mode > 6 {
        return;
    }
    let mask = if uniform { 63 } else { 255 };
    let b = (lo >> 32) as i32;
    let constant = match (lo >> 9) & 7 {
        1 if b & mask == mask => Some(0),
        2 | 3 | 7 if hi as i32 & mask == mask => Some(0),
        4 => Some(b),
        5 if hi & (1 << 27) != 0 && b & 63 == 63 => Some(0),
        6 if b & 63 == 63 => Some(0),
        _ => None,
    };
    let value = p.permute(mode, Slot(77), Slot(78), Slot(79), constant);
    p.store((lo >> 16) as i32 & mask, value, uniform);
}

fn shuffle(lo: u64, hi: u64, ampere: bool, words: &mut Vec<i32>) {
    let field = |shift: u32, mask: i32| (lo >> shift) as i32 & mask;
    let (rd, ra, lane, control, mode, pred) = if ampere {
        let opcode = lo & 0xfff;
        let b = if matches!(opcode, 0x989 | 0xf89) {
            !field(53, 31)
        } else {
            field(32, 255)
        };
        let c = if matches!(opcode, 0x589 | 0xf89) {
            !field(40, 0x1fff)
        } else {
            hi as i32 & 255
        };
        (
            field(16, 255),
            field(24, 255),
            b,
            c,
            field(58, 3),
            (hi >> 17) as i32 & 7,
        )
    } else {
        let b = if field(28, 1) != 0 {
            !field(20, 31)
        } else {
            field(20, 255)
        };
        let c = if field(29, 1) != 0 {
            !field(34, 0x1fff)
        } else {
            field(39, 255)
        };
        (
            field(0, 255),
            field(8, 255),
            b,
            c,
            field(30, 3),
            field(48, 7),
        )
    };
    // Shuffle, ShuffleUp, ShuffleDown and ShuffleXor in Instruction.cs.
    let inst = [107, 109, 108, 110][mode as usize];
    words.extend([rd, ra, lane, control, inst, pred]);
}

pub(crate) fn plan(row: u32, lo: u64, hi: u64, words: &mut Vec<i32>) {
    let mut p = Builder::new(words);
    match (row, lo & 0xfff) {
        (221, _) => {
            let value = system(&mut p, (lo >> 20) as i32 & 255);
            p.store(lo as i32 & 255, value, false);
        }
        (232, _) | (0, 0x389 | 0x589 | 0x989 | 0xf89) => shuffle(lo, hi, row == 0, words),
        (285, _) | (0, 0x806 | 0x886) => vote(&mut p, lo, hi, row == 0),
        (0, opcode @ (0x805 | 0x919 | 0x9c3)) => {
            let uniform = opcode == 0x9c3;
            let rd = (lo >> 16) as i32 & if uniform { 63 } else { 255 };
            let sr = (hi >> 8) as i32 & 255;
            let pair = opcode == 0x805 && hi & (1 << 16) != 0;
            for k in 0..=i32::from(pair) {
                if opcode == 0x805 && rd + k >= 255 {
                    break;
                }
                let value = system(&mut p, sr + k);
                p.store(rd + k, value, uniform);
            }
        }
        (0, opcode @ (0x804 | 0x204)) => {
            let value = p.push(Gpr, (lo >> 24) as i32 & 255);
            let mask = if opcode == 0x804 {
                p.literal((lo >> 32) as i32)
            } else {
                p.push(Gpr, (lo >> 32) as i32 & 255)
            };
            p.register_to_predicates(false, (hi >> 12) as i32, value, mask);
        }
        (0, op) if matches!(op & 0x1ff, 0x016 | 0x096) => permute(&mut p, lo, hi),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(row: u32, lo: u64, hi: u64) -> Vec<i32> {
        let mut words = vec![13, 37];
        plan(row, lo, hi, &mut words);
        assert_eq!(words[..2], [13, 37]);
        words.split_off(2)
    }

    // Follow the generated vote branches without constructing managed IR.
    fn active_vote(words: &[i32], width: u32) -> Vec<u8> {
        let mut at = 0;
        let mut ops = Vec::new();
        while at < words.len() {
            let word = words[at];
            at += 1;
            if word as u8 == When as u8 {
                let take = match (word >> 8) & 255 {
                    SMALL => width <= 32,
                    PAIR => width == 64,
                    VECTOR => width > 32 && width != 64,
                    WIDE => width > 32,
                    _ => panic!("unexpected vote condition"),
                };
                if !take {
                    at += (word >> 16) as usize;
                }
            } else {
                ops.push(word as u8);
            }
        }
        assert_eq!(at, words.len());
        ops
    }

    #[test]
    fn equal_vote_matches_native_or_sliced_ballots() {
        let words = recipe(0, 0x886, 2 << 8);
        for (width, ballots) in [(16, 1), (32, 1), (48, 12), (64, 6), (128, 12)] {
            let ops = active_vote(&words, width);
            assert_eq!(ops.contains(&(VoteEqual as u8)), width <= 32);
            assert_eq!(
                ops.iter().filter(|&&op| op == Ballot as u8).count(),
                ballots
            );
            assert!(ops.contains(&(UniformPred as u8)));
            assert_eq!(ops.last(), Some(&(SetUniform as u8)));
        }
        let invalid = active_vote(&recipe(285, (3 << 48) | 255, 0), 64);
        assert_eq!(invalid.last(), Some(&(InvalidVote as u8)));
        assert_eq!(invalid.iter().filter(|&&op| op == Ballot as u8).count(), 2);
    }

    #[test]
    fn immediate_lanes_and_controls_share_shuffle_order() {
        for (mode, expected) in [107, 109, 108, 110].into_iter().enumerate() {
            let mode = mode as u64;
            let maxwell = (mode << 30) | (3 << 28) | (31 << 20) | (8191 << 34);
            let ampere = (mode << 58) | (31 << 53) | (8191 << 40) | 0xf89;
            let words = recipe(232, maxwell, 0);
            assert_eq!(words, [0, 0, !31, !8191, expected, 0]);
            assert_eq!(words, recipe(0, ampere, 0));
        }
    }

    #[test]
    fn system_register_pairs_stop_before_zero() {
        assert!(recipe(0, 0x805 | (255 << 16), 1 << 16).is_empty());
        for sr in 0..=255 {
            let low = recipe(221, (sr << 20) | 254, 0);
            assert_eq!(low, recipe(0, 0x805 | (254 << 16), (sr << 8) | (1 << 16)));
            assert_eq!(low, recipe(0, 0x919 | (254 << 16), sr << 8));
        }
        let rate = recipe(221, 132 << 20, 0);
        assert_eq!(rate[0] >> 8, 0x10100);
        let pair = recipe(0, 0x805, (33 << 8) | (1 << 16));
        assert_eq!(
            pair.iter().filter(|&&w| w as u8 == StoreGpr as u8).count(),
            2
        );
    }

    #[test]
    fn bindless_zero_selector_folds_while_live_handles_stay_dynamic() {
        let op = 0xa16 | (63 << 32);
        let zero = recipe(0, op, 1 << 27);
        let live = recipe(0, op, 0);
        let immediate = recipe(0, 0x816, 0);
        assert_eq!(zero[2..], immediate[2..]);
        assert!(zero.len() < live.len());
    }

    #[test]
    fn move_frames_fit_all_opcode_forms() {
        let mut state = 0x9e3779b97f4a7c15_u64;
        for _ in 0..256 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            for code in [0x805, 0x919, 0x9c3, 0x804, 0x204, 0x806, 0x886] {
                let words = recipe(0, (state & !4095) | code, state.rotate_left(23));
                assert!(words.len() < 80);
            }
            for form in 0..8 {
                for op in [0x016, 0x096] {
                    let lo = (state & !4095) | (form << 9) | op;
                    let words = recipe(0, lo, state.rotate_left(23));
                    assert_eq!(words[0] as u8, AmpereSources as u8);
                    assert!(words.len() < 77, "overwrites ALU sources");
                }
            }
        }
    }
}
