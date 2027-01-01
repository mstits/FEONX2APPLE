// SPDX-License-Identifier: MIT
//! Maxwell control flow, condition codes and barriers adapted from
//! Ryujinx.Graphics.Shader/Instructions/InstEmit{FlowControl,ConditionCode,
//! Barrier}.cs. Copyright (c) Ryujinx Team and Contributors.
//!
//! Plan raw instruction semantics once per decoded function. The replay
//! bridge supplies labels, call targets and synchronization locals that
//! depend on the live CFG. Predication outside the emitter remains with
//! Translator.EmitOps, especially for multi-target stack pops.

// Pinned IntermediateRepresentation/Instruction.cs.
const BARRIER: i32 = 14;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const BRANCH: i32 = 24;
const BRANCH_FALSE: i32 = 25;
const BRANCH_TRUE: i32 = 26;
const CALL: i32 = 27;
const FP_BOOL: i32 = 42;
const COPY: i32 = 53;
const DISCARD: i32 = 57;
const FSI_BEGIN: i32 = 62;
const FSI_END: i32 = 63;
const GROUP_BARRIER: i32 = 74;
const MARK: i32 = 88;
const MEMORY_BARRIER: i32 = 91;
const RETURN: i32 = 102;

// Additional value constructors outside the instruction space.
const REGISTER: i32 = 240;
const CONSTANT: i32 = 241;
const GPR: i32 = 1;
const PREDICATE: i32 = 2;
const PT: i32 = 7;
const ALWAYS: i32 = 15;

type Slot = i32;

// Each condition leads its IR program. Slot 1 is the first value. Keep the
// original left-to-right operation order, even for redundant flag checks.
// Static slices avoid constructing and parsing a prefix expression per use.
const NF: i32 = REGISTER | (1 << 8);
const ZF: i32 = REGISTER;
const CF: i32 = REGISTER | (2 << 8);
const VF: i32 = REGISTER | (3 << 8);
const TRUE: i32 = CONSTANT | (-1 << 8);
const FALSE: i32 = CONSTANT;

const fn inv(x: Slot) -> i32 {
    NOT | x << 8
}
const fn and(x: Slot, y: Slot) -> i32 {
    AND | x << 8 | y << 16
}
const fn or(x: Slot, y: Slot) -> i32 {
    OR | x << 8 | y << 16
}
const fn xor(x: Slot, y: Slot) -> i32 {
    XOR | x << 8 | y << 16
}

const CONDITIONS: [&[i32]; 32] = [
    &[FALSE],                                    // F
    &[NF, ZF, inv(2), and(1, 3), VF, xor(4, 5)], // LT
    &[NF, inv(1), ZF, and(2, 3)],                // EQ
    &[NF, ZF, VF, or(2, 3), xor(1, 4)],          // LE
    &[NF, VF, xor(1, 2), ZF, or(3, 4), inv(5)],  // GT
    &[ZF, inv(1)],                               // NE
    &[NF, VF, xor(1, 2), inv(3)],                // GE
    &[NF, ZF, and(1, 2), inv(3)],                // NUM
    &[NF, ZF, and(1, 2)],                        // NAN
    &[NF, VF, xor(1, 2)],                        // LTU
    &[ZF],                                       // EQU
    &[NF, VF, xor(1, 2), ZF, or(3, 4)],          // LEU
    &[NF, inv(1), VF, ZF, or(3, 4), xor(2, 5)],  // GTU
    &[NF, ZF, inv(2), or(1, 3)],                 // NEU
    &[NF, inv(1), ZF, or(2, 3), VF, xor(4, 5)],  // GEU
    &[TRUE],                                     // T
    &[VF, inv(1)],                               // OFF
    &[CF, inv(1)],                               // LO
    &[NF, inv(1)],                               // SFF
    &[ZF, CF, inv(2), or(1, 3)],                 // LS
    &[CF, ZF, inv(2), and(1, 3)],                // HI
    &[NF],                                       // SFT
    &[CF],                                       // HS
    &[VF],                                       // OFT
    // CSM and FCSM default to true except for EXIT.
    &[TRUE],
    &[TRUE],
    &[TRUE],
    &[TRUE],
    &[TRUE],
    &[TRUE],
    &[NF, ZF, or(1, 2)],         // RLE
    &[NF, ZF, or(1, 2), inv(3)], // RGT
];

struct Builder<'a> {
    words: &'a mut Vec<i32>,
    last: Slot,
}

impl Builder<'_> {
    // Low byte is the operation, then up to three operand bytes.
    // Values occupy consecutive slots, writes and branches consume none.
    fn value(&mut self, op: i32, a: i32, b: i32) -> Slot {
        self.words.push(op | a << 8 | b << 16);
        self.last += 1;
        self.last
    }

    fn predicate(&mut self, index: i32, inverse: bool) -> Slot {
        let value = if index == PT {
            self.value(CONSTANT, -1, 0)
        } else {
            self.value(REGISTER, index, PREDICATE)
        };
        if inverse {
            self.value(NOT, value, 0)
        } else {
            value
        }
    }

    fn condition(&mut self, test: i32) -> Slot {
        debug_assert_eq!(self.last, 0);
        let code = CONDITIONS[test as usize];
        self.words.extend_from_slice(code);
        self.last = code.len() as Slot;
        self.last
    }

    fn branch(&mut self, raw: u64) {
        let test = raw as i32 & 31;
        let index = (raw >> 16) as i32 & 7;
        let inverse = raw & (1 << 19) != 0;
        let (op, source) = if test != ALWAYS {
            // CSM and FCSM default to true, but still use the
            // conditional branch form. Only Ccc.T takes the fast path.
            let mut condition = self.condition(test);
            if index != PT {
                let pred = self.predicate(index, inverse);
                condition = self.value(AND, pred, condition);
            }
            (BRANCH_TRUE, condition)
        } else if index == PT {
            (BRANCH, 0)
        } else {
            let op = if inverse { BRANCH_FALSE } else { BRANCH_TRUE };
            (op, self.predicate(index, false))
        };
        self.words.push(op | source << 8);
    }

    fn exit(&mut self, test: i32) {
        match test {
            0 | 24..=29 => {} // F, CSM and FCSM
            ALWAYS => self.words.push(RETURN),
            _ => {
                let value = self.condition(test);
                self.words.extend([BRANCH_FALSE | value << 8, RETURN, MARK]);
            }
        }
    }

    fn copy(&mut self, kind: i32, index: i32, value: Slot) {
        if (kind, index) != (PREDICATE, PT) && (kind, index) != (GPR, 255) {
            self.words
                .push(COPY | value << 8 | index << 16 | kind << 24);
        }
    }

    fn set(&mut self, raw: u64, pair: bool) {
        let condition = self.condition((raw >> 8) as i32 & 31);
        let inverse = if pair {
            self.value(NOT, condition, 0)
        } else {
            0
        };
        let pred = self.predicate((raw >> 39) as i32 & 7, raw & (1 << 42) != 0);
        let combine = |plan: &mut Self, value| match (raw >> 45) & 3 {
            0 => plan.value(AND, value, pred),
            1 => plan.value(OR, value, pred),
            2 => plan.value(XOR, value, pred),
            _ => value,
        };
        let value = combine(self, condition);
        if pair {
            let other = combine(self, inverse);
            self.copy(PREDICATE, (raw >> 3) as i32 & 7, value);
            self.copy(PREDICATE, raw as i32 & 7, other);
        } else {
            let result = if raw & (1 << 44) != 0 {
                self.value(FP_BOOL, value, 0)
            } else {
                value
            };
            self.copy(GPR, raw as i32 & 255, result);
        }
    }
}

pub(crate) fn plan(row: u32, lo: u64, _hi: u64, words: &mut Vec<i32>) {
    let mut ir = Builder { words, last: 0 };
    match row {
        9 => {
            let mode = (lo >> 32) as i32 & 7;
            ir.words.push(if mode == 0 { BARRIER } else { mode });
        }
        18 | 19 | 26 | 260 => ir.branch(lo), // BRA, BRK, CONT, SYNC
        20 => {
            // BRX: pack the signed relative offset above the source GPR.
            ir.words
                .push(((lo >> 20) as i32) << 8 | (lo >> 8) as i32 & 255);
        }
        21 => {
            // Signed displacement and the four FunctionType actions in
            // enum order: ordinary function, unused, interlock begin/end.
            let offset = (((lo >> 20) as i32) << 8 >> 8) + 8;
            ir.words.extend([offset, CALL, 0, FSI_BEGIN, FSI_END]);
        }
        27 | 28 => ir.set(lo, row == 28),
        50 => ir.exit(lo as i32 & 31),
        162 => ir.words.push(DISCARD),
        182 => ir.words.push(if lo & (3 << 8) == 0 {
            GROUP_BARRIER
        } else {
            MEMORY_BARRIER
        }),
        216 => ir.words.push(RETURN),
        // DEPBAR is a no-op. PBK, PCNT and SSY copy CFG-provided IDs.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(row: u32, raw: u64) -> Vec<i32> {
        let mut words = vec![456];
        plan(row, raw, 0, &mut words);
        assert_eq!(words.remove(0), 456);
        words
    }

    // Check the flag truth tables as observed by the two branch forms.
    // A false conditional branch on EXIT skips the following return.
    fn taken(code: &[i32], flags: [bool; 4], predicate: bool) -> bool {
        let mut values = vec![false];
        for &word in code {
            let a = (word >> 8) as usize & 255;
            let b = (word >> 16) as usize & 255;
            let value = match word & 255 {
                REGISTER if b == 0 => flags[a],
                REGISTER if b == PREDICATE as usize => predicate,
                CONSTANT => word >> 8 == -1,
                AND => values[a] & values[b],
                OR => values[a] | values[b],
                XOR => values[a] ^ values[b],
                NOT => !values[a],
                BRANCH | RETURN => return true,
                BRANCH_TRUE => return values[a],
                BRANCH_FALSE if code.ends_with(&[RETURN, MARK]) => return values[a],
                BRANCH_FALSE => return !values[a],
                _ => panic!("unexpected branch operation {word}"),
            };
            values.push(value);
        }
        false
    }

    #[test]
    fn condition_programs_preserve_the_flag_truth_tables() {
        for f in 0..16 {
            let flags = [f & 1 != 0, f & 2 != 0, f & 4 != 0, f & 8 != 0];
            let [z, n, c, v] = flags;
            let expected = [
                false,
                (n & !z) ^ v,
                !n & z,
                n ^ (z | v),
                !((n ^ v) | z),
                !z,
                !(n ^ v),
                !(n & z),
                n & z,
                n ^ v,
                z,
                (n ^ v) | z,
                !n ^ (v | z),
                n | !z,
                (!n | z) ^ v,
                true,
                !v,
                !c,
                !n,
                z | !c,
                c & !z,
                n,
                c,
                v,
                true,
                true,
                true,
                true,
                true,
                true,
                n | z,
                !(n | z),
            ];
            for (cc, condition) in expected.into_iter().enumerate() {
                let exit = words(50, cc as u64);
                assert_eq!(
                    taken(&exit, flags, false),
                    condition && !(24..=29).contains(&cc)
                );
                for guard in 0..16 {
                    let code = words(18, guard << 16 | cc as u64);
                    for p in [false, true] {
                        // The outer emitter skips !PT before dispatch.
                        let active = guard & 7 == 7 || p ^ (guard >= 8);
                        assert_eq!(taken(&code, flags, p), condition && active);
                    }
                }
            }
        }
    }

    #[test]
    fn single_target_pops_match_bra_and_retain_branch_form() {
        for test in 0..32 {
            for guard in 0..16 {
                let raw = test | guard << 16;
                let branch = words(18, raw);
                for row in [19, 26, 260] {
                    assert_eq!(words(row, raw), branch);
                }
                let op = match (test, guard) {
                    (15, 7 | 15) => BRANCH,
                    (15, 8..=14) => BRANCH_FALSE,
                    _ => BRANCH_TRUE,
                };
                assert_eq!(branch.last().unwrap() & 255, op);
            }
        }
    }

    #[test]
    fn cset_writes_fit_the_inline_replay_slots() {
        for row in [27, 28] {
            for cc in 0..32 {
                for control in 0..256 {
                    let raw = control << 39 | cc << 8;
                    let code = words(row, raw);
                    let values = code.len() - (row as usize - 26);
                    assert!(values < 16);
                    assert!(code[values..].iter().all(|word| word & 255 == COPY));
                    // Writes to RZ or PT are dropped after computing the results.
                    assert_eq!(words(row, raw | 255), code[..values]);
                }
            }
        }
        let set_pair = words(28, (15 << 8) | (2 << 3) | 3);
        assert_eq!(set_pair[0..3], [TRUE, inv(1), REGISTER | PREDICATE << 16]);
        assert_eq!(set_pair[3..5], [and(1, 3), and(2, 3)]);
        assert_eq!(set_pair[5..], [0x02020435, 0x02030535]);
    }

    #[test]
    fn calls_and_indirect_branches_keep_signed_displacements() {
        for offset in [-8_388_608i32, -9, -8, -1, 0, 1, 8_388_607] {
            for reg in 0..=255 {
                let raw = ((offset as u64) << 20) | (reg << 8);
                let packed = words(20, raw)[0];
                assert_eq!(packed & 255, reg as i32);
                assert_eq!(packed >> 8, offset);
                assert_eq!(words(21, raw), [offset + 8, CALL, 0, FSI_BEGIN, FSI_END]);
            }
        }
    }

    #[test]
    fn barrier_scope_and_diagnostics_do_not_alias() {
        assert_eq!(words(9, 0), [BARRIER]);
        for mode in 1..=7 {
            assert_eq!(words(9, mode << 32), [mode as i32]);
        }
        assert_eq!(words(182, 0), [GROUP_BARRIER]);
        for scope in 1..=3 {
            assert_eq!(words(182, scope << 8), [MEMORY_BARRIER]);
        }
        for row in [0, 33, 195, 196, 232, 239, 285, u32::MAX] {
            assert!(words(row, u64::MAX).is_empty());
        }
    }
}
