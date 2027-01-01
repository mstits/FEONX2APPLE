// SPDX-License-Identifier: MIT
//! Ampere tree traversal lowering adapted from InstEmitAmpereTtu.cs.
//! Copyright (c) Ryujinx Team and Contributors and copyright (c) 2026 seedds.
//!
//! Append one instruction's actions to the function-wide emission batch.
//! Each action occupies two words. The second is a literal or up to three
//! byte-sized arguments. Result references are one-based action indices, so
//! repeated uses of a value resolve to the same managed operand.

const OPEN: u64 = 0x3d0;
const STORE: u64 = 0x3d1;
const LOAD: u64 = 0x3d2;
const GO: u64 = 0x3d3;
const RZ: u8 = 255;

// Positive actions are pinned Ryujinx instructions with a local destination.
const ADD: i32 = 2;
const AND: i32 = 20;
const LT_U32: i32 = 40;
const NE: i32 = 41;
const SELECT: i32 = 42;
const MUL: i32 = 95;
const SHR_U32: i32 = 106;

// The other actions refer to the current emitter's resources and IR objects.
const LITERAL: i32 = -1;
const READ_GPR: i32 = -2;
const WRITE_GPR: i32 = -3;
const READ_STATE: i32 = -4;
const WRITE_STATE: i32 = -5;
const GLOBAL: i32 = -6;
const BIND_C0: i32 = -7;
const BRANCH_TRUE: i32 = -8;
const TRAVERSE: i32 = -9;
const MARK: i32 = -10;
const INVALID_ST: i32 = -11;
const INVALID_LD: i32 = -12;

// Word indices in the 48-word private TTU state shared with SPIR-V RayQuery.
// 0..20 hold flags, ray origin, direction, traversal flags and root address.
// 24..26 are the previous candidate and hit distance retained by RayQuery.
const LEAF: u8 = 20;
const HAS_INIT: u8 = 22;
const HAS_POS: u8 = 23;
const HIT: u8 = 26;
const INSTANCE: u8 = 30;
const STACK: u8 = 32;
const POSITION: u8 = 36;

struct Plan<'a> {
    words: &'a mut Vec<i32>,
    start: usize,
}

impl Plan<'_> {
    fn emit(&mut self, action: i32, arg: i32) -> u8 {
        self.words.extend([action, arg]);
        let slot = (self.words.len() - self.start) / 2;
        debug_assert!(slot < 96); // Inline array in the managed reader.
        slot as u8
    }

    fn binary(&mut self, action: i32, a: u8, b: u8) -> u8 {
        self.emit(action, i32::from_le_bytes([a, b, 0, 0]))
    }

    fn read(&mut self, reg: u8) -> u8 {
        if reg == RZ {
            self.emit(LITERAL, 0)
        } else {
            self.emit(READ_GPR, reg.into())
        }
    }

    fn flag(&mut self, offset: u8, value: bool) {
        let value = self.emit(LITERAL, i32::from(value));
        self.binary(WRITE_STATE, offset, value);
    }

    // Reconstruct the high half using the unsigned carry out of the low sum.
    fn add64(&mut self, (lo, hi): (u8, u8), add: u8) -> (u8, u8) {
        let sum = self.binary(ADD, lo, add);
        let less = self.binary(LT_U32, sum, lo);
        let one = self.emit(LITERAL, 1);
        let zero = self.emit(LITERAL, 0);
        let carry = self.emit(SELECT, i32::from_le_bytes([less, one, zero, 0]));
        (sum, self.binary(ADD, hi, carry))
    }

    fn position_fetch(&mut self, rc: u8) {
        // The handle encodes a 53-bit leaf address and a four-bit triangle
        // index. Each triangle occupies three tightly packed float3 vertices.
        let lo = self.read(rc);
        let packed = self.read(rc.saturating_add(1));
        self.binary(WRITE_STATE, LEAF, lo);
        self.binary(WRITE_STATE, LEAF + 1, packed);
        self.flag(HAS_POS, true);
        let high_mask = self.emit(LITERAL, 0x1f_ffff);
        let hi = self.binary(AND, packed, high_mask);
        let shift = self.emit(LITERAL, 21);
        let index = self.binary(SHR_U32, packed, shift);
        let index_mask = self.emit(LITERAL, 15);
        let triangle = self.binary(AND, index, index_mask);
        let stride = self.emit(LITERAL, 36);
        let offset = self.binary(MUL, triangle, stride);
        let base = self.add64((lo, hi), offset);
        for word in 0..9 {
            let (lo, hi) = if word == 0 {
                base
            } else {
                let bytes = self.emit(LITERAL, i32::from(word) * 4);
                self.add64(base, bytes)
            };
            // Two distinct four-word vector accesses, then one scalar.
            // Zero means scalar, lanes 1..=4 belong to a vector.
            let lane = if word < 8 { 1 + word % 4 } else { 0 };
            let value = self.emit(GLOBAL, i32::from_le_bytes([lo, hi, lane, 0]));
            self.binary(WRITE_STATE, POSITION + word, value);
        }
    }

    fn store(&mut self, slot: i32, rc: u8, rb: u8) {
        let base = match slot {
            0 => 0,
            0x040 => 4,
            0x050 => 8,
            0x080 => 12,
            0x200 => 16,
            0x280 => return self.position_fetch(rc),
            // The Metal intersection query retains its own traversal stack.
            0x100 | 0x180 | 0x190 => return,
            _ => {
                self.emit(INVALID_ST, slot);
                return;
            }
        };
        for (word, reg) in pair_lanes(rc, rb) {
            let value = self.read(reg);
            self.binary(WRITE_STATE, base + word, value);
        }
        if slot == 0x200 {
            self.flag(HAS_INIT, true);
        }
    }

    fn load(&mut self, slot: i32, rd: u8, rc: u8) {
        let (base, length) = match slot {
            0x300 => (HIT, 4),
            0x320 => (INSTANCE, 2),
            0x380 => (STACK, 4),
            0x3c0 | 0x3d0 => (0, 0),
            0x340 => (POSITION, 4),
            0x350 => (POSITION + 4, 4),
            0x360 => (POSITION + 8, 1),
            _ => {
                self.emit(INVALID_LD, slot);
                return;
            }
        };
        for (word, reg) in pair_lanes(rd, rc) {
            // Preserve the load itself even when the destination is RZ.
            let value = if word < length {
                self.emit(READ_STATE, (base + word).into())
            } else if reg != RZ {
                self.emit(LITERAL, 0)
            } else {
                continue;
            };
            if reg != RZ {
                self.binary(WRITE_GPR, reg, value);
            }
        }
    }

    fn go(&mut self) {
        // Address matching may require the constant bank even on a query
        // that branches past the traversal for a position fetch.
        let binding = self.emit(BIND_C0, 0);
        let pos = self.emit(READ_STATE, HAS_POS.into());
        let zero = self.emit(LITERAL, 0);
        let skip = self.binary(NE, pos, zero);
        let end = self.emit(BRANCH_TRUE, skip.into());
        self.emit(TRAVERSE, binding.into());
        self.emit(MARK, end.into());
    }
}

fn pair_lanes(first: u8, second: u8) -> [(u8, u8); 4] {
    [
        (0, first),
        (1, first.saturating_add(1)),
        (2, second),
        (3, second.saturating_add(1)),
    ]
}

pub(crate) fn plan(row: u32, lo: u64, hi: u64, words: &mut Vec<i32>) {
    let opcode = lo & 0xfff;
    if row != 0 || !(OPEN..=GO).contains(&opcode) {
        return;
    }
    let slot = (lo >> 40) as i32;
    let rc = hi as u8;
    let mut p = Plan {
        start: words.len(),
        words,
    };
    match opcode {
        OPEN => {
            p.flag(HAS_INIT, false);
            p.flag(HAS_POS, false);
        }
        STORE => p.store(slot, rc, (lo >> 32) as u8),
        LOAD => p.load(slot, (lo >> 16) as u8, rc),
        GO => p.go(),
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions(op: u64, slot: u64, first: u8, rc: u8) -> Vec<[i32; 2]> {
        let mut batch = vec![0x1234, 0x5678, 0x9abc];
        let lo = op | (u64::from(first) << 16) | (u64::from(first) << 32) | (slot << 40);
        plan(0, lo, u64::from(rc), &mut batch);
        assert_eq!(batch[..3], [0x1234, 0x5678, 0x9abc]);
        let (pairs, tail) = batch[3..].as_chunks::<2>();
        assert!(tail.is_empty() && pairs.len() < 96);
        pairs.to_vec()
    }

    #[test]
    fn exact_forms_only_and_errors_keep_full_slot() {
        let mut words = Vec::new();
        for opcode in 0..4096 {
            words.clear();
            plan(0, opcode | (0xabcdef << 40), u64::MAX, &mut words);
            assert_eq!(!words.is_empty(), (OPEN..=GO).contains(&opcode));
            words.clear();
            plan(1, opcode, u64::MAX, &mut words);
            assert!(words.is_empty());
        }
        assert_eq!(actions(LOAD, 0, 1, 2), [[INVALID_LD, 0]]);
        assert_eq!(actions(LOAD, 0xff_ffff, 1, 2), [[INVALID_LD, 0xff_ffff]]);
        assert_eq!(actions(STORE, 0xab_cdef, 1, 2), [[INVALID_ST, 0xab_cdef]]);
        for slot in [0x100, 0x180, 0x190] {
            assert!(actions(STORE, slot, 1, 2).is_empty());
        }
    }

    #[test]
    fn state_and_branch_actions_are_ordered() {
        assert_eq!(
            actions(OPEN, 0, 0, 0),
            [
                [LITERAL, 0],
                [WRITE_STATE, 22 | 1 << 8],
                [LITERAL, 0],
                [WRITE_STATE, 23 | 3 << 8],
            ]
        );
        assert_eq!(
            actions(GO, 0, 0, 0),
            [
                [BIND_C0, 0],
                [READ_STATE, 23],
                [LITERAL, 0],
                [NE, 2 | 3 << 8],
                [BRANCH_TRUE, 4],
                [TRAVERSE, 1],
                [MARK, 5],
            ]
        );
    }

    #[test]
    fn register_pairs_stop_at_rz_and_load_before_write() {
        for r in 0..=255u8 {
            let rc = 255 - r;
            for (slot, base) in [(0, 0), (0x40, 4), (0x50, 8), (0x80, 12), (0x200, 16)] {
                let code = actions(STORE, slot, r, rc);
                let inputs = [rc as i32, rc as i32 + 1, r as i32, r as i32 + 1];
                for (i, reg) in inputs.into_iter().enumerate() {
                    assert_eq!(
                        code[i * 2],
                        if reg >= 255 {
                            [LITERAL, 0]
                        } else {
                            [READ_GPR, reg]
                        }
                    );
                    assert_eq!(
                        code[i * 2 + 1],
                        [WRITE_STATE, (base + i as i32) | ((2 * i as i32 + 1) << 8)]
                    );
                }
                if slot == 0x200 {
                    assert_eq!(code[8..], [[LITERAL, 1], [WRITE_STATE, 22 | 9 << 8]]);
                } else {
                    assert_eq!(code.len(), 8);
                }
            }
            for (slot, base, n) in [
                (0x300, 26, 4),
                (0x320, 30, 2),
                (0x340, 36, 4),
                (0x350, 40, 4),
                (0x360, 44, 1),
                (0x380, 32, 4),
                (0x3c0, 0, 0),
                (0x3d0, 0, 0),
            ] {
                let code = actions(LOAD, slot, r, rc);
                let outputs = [r as i32, r as i32 + 1, rc as i32, rc as i32 + 1];
                let mut pos = 0;
                for (word, reg) in outputs.into_iter().enumerate() {
                    if word < n {
                        assert_eq!(code[pos], [READ_STATE, base + word as i32]);
                        pos += 1;
                    } else if reg < 255 {
                        assert_eq!(code[pos], [LITERAL, 0]);
                        pos += 1;
                    }
                    if reg < 255 {
                        assert_eq!(code[pos], [WRITE_GPR, reg | (pos as i32) << 8]);
                        pos += 1;
                    }
                }
                assert_eq!(pos, code.len());
            }
        }
    }

    #[test]
    fn position_fetch_carries_and_groups_nine_words() {
        let code = actions(STORE, 0x280, 11, 23);
        // Interpret the generated integer IR and compare every load address
        // against direct 64-bit arithmetic at both sides of the 4 GiB edge.
        for triangle in 0..16 {
            for low in [0, 4, 0xffff_fdf0, 0xffff_fff0, u32::MAX] {
                let packed = 0xfe00_0123 | (triangle << 21);
                let base = (0x123u64 << 32) + u64::from(low) + 36 * u64::from(triangle);
                let mut values = [0u32; 96];
                let mut state = [0u32; 48];
                let mut loads = 0;
                for (i, &[op, arg]) in code.iter().enumerate() {
                    let [a, b, c, _] = arg.to_le_bytes().map(usize::from);
                    let operand = |index: usize| {
                        assert!(index > 0 && index <= i);
                        values[index]
                    };
                    let value = match op {
                        LITERAL => arg as u32,
                        READ_GPR if arg == 23 => low,
                        READ_GPR if arg == 24 => packed,
                        AND => operand(a) & operand(b),
                        ADD => operand(a).wrapping_add(operand(b)),
                        MUL => operand(a).wrapping_mul(operand(b)),
                        SHR_U32 => operand(a) >> operand(b),
                        LT_U32 => {
                            if operand(a) < operand(b) {
                                u32::MAX
                            } else {
                                0
                            }
                        }
                        SELECT => {
                            if operand(a) != 0 {
                                operand(b)
                            } else {
                                operand(c)
                            }
                        }
                        GLOBAL => {
                            let addr = u64::from(operand(a)) | (u64::from(operand(b)) << 32);
                            assert_eq!(addr, base + loads * 4);
                            assert_eq!(c, [1, 2, 3, 4, 1, 2, 3, 4, 0][loads as usize]);
                            loads += 1;
                            loads as u32
                        }
                        WRITE_STATE => {
                            state[a] = operand(b);
                            0
                        }
                        _ => panic!("unexpected TTU action {op}"),
                    };
                    values[i + 1] = value;
                }
                assert_eq!(loads, 9);
                assert_eq!(state[20..24], [low, packed, 0, 1]);
                assert_eq!(state[36..45], [1, 2, 3, 4, 5, 6, 7, 8, 9]);
            }
        }
    }
}
