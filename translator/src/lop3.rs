// SPDX-License-Identifier: MIT
//! Bitwise lowering adapted from Ryujinx.Graphics.Shader/Instructions/
//! Lop3Expression.cs, InstEmitIntegerLogical.cs and InstEmitAmpereAlu.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

// One table for 256 LOP3s, 256 Ampere predicate LUTs, 16 LOPs and four
// predicate tests. The first 532 words are offsets. The rest are sequences
// of (opcode, destination, lhs, rhs) nibbles. Slots 0..=2 are the original
// arguments, 3..=5 their inverses and 6..=7 expression temporaries.
const ENTRIES: usize = 532;
const WORDS: usize = 8021;
const RETURN: u16 = 0;
const FALSE: u16 = 1;
const TRUE: u16 = 2;
const NOT: u16 = 3;
const AND: u16 = 4;
const OR: u16 = 5;
const XOR: u16 = 6;
const ZERO: u16 = 7;
const NONZERO: u16 = 8;

struct Plans {
    words: [u16; WORDS],
    next: usize,
}

// Swap the selected low bits with the corresponding high bits.
const fn swap(table: u8, low: u8, distance: u32) -> u8 {
    let delta = (table ^ (table >> distance)) & low;
    table ^ delta ^ (delta << distance)
}

impl Plans {
    const fn emit(&mut self, op: u16, dst: u16, x: u16, y: u16) -> u16 {
        self.words[self.next] = op << 12 | dst << 8 | x << 4 | y;
        self.next += 1;
        dst
    }

    const fn invert(&mut self, slot: u16, enabled: bool) -> u16 {
        if enabled {
            self.emit(NOT, 3 + slot, slot, 0)
        } else {
            slot
        }
    }

    // Return the result slot of a recognized expression. Keep operand
    // evaluation and grouping identical to the managed IR builder.
    const fn expression(&mut self, table: u8, [x, y, z]: [u16; 3]) -> Option<u16> {
        let result = match table {
            0x00 => self.emit(FALSE, 6, 0, 0),
            0xff => self.emit(TRUE, 6, 0, 0),
            0xf0 => x,
            0xc0 => self.emit(AND, 6, x, y),
            0xfc => self.emit(OR, 6, x, y),
            0x3c => self.emit(XOR, 6, x, y),
            // One hot and majority share both subexpressions.
            0x16 | 0xe8 => {
                self.emit(OR, 6, x, y);
                self.emit(AND, 7, x, y);
                self.emit(OR, 7, z, 7);
                self.emit(if table == 0x16 { XOR } else { AND }, 6, 6, 7)
            }
            0x7e => {
                self.emit(XOR, 6, x, y);
                self.emit(XOR, 7, x, z);
                self.emit(OR, 6, 6, 7)
            }
            0x1a => {
                self.emit(XOR, 6, x, z);
                self.emit(NOT, 7, y, 0);
                self.emit(OR, 7, 7, z);
                self.emit(AND, 6, 6, 7)
            }
            0xca => {
                self.emit(AND, 6, x, y);
                self.emit(NOT, 7, x, 0);
                self.emit(AND, 7, 7, z);
                self.emit(OR, 6, 6, 7)
            }
            // All remaining canonical forms are outer(x, inner(y, z)).
            _ => {
                let (outer, inner) = match table {
                    0x80 => (AND, AND),
                    0xe0 => (AND, OR),
                    0x60 => (AND, XOR),
                    0xf8 => (OR, AND),
                    0xfe => (OR, OR),
                    0xf6 => (OR, XOR),
                    0x78 => (XOR, AND),
                    0x1e => (XOR, OR),
                    0x96 => (XOR, XOR),
                    _ => return None,
                };
                self.emit(inner, 6, y, z);
                self.emit(outer, 6, x, 6)
            }
        };
        Some(result)
    }

    const fn lop3(&mut self, table: u8) -> u16 {
        let mut i = 0;
        while i < 64 {
            let mut t = table;
            let mut args = [0, 1, 2];
            if i & 1 != 0 {
                args.swap(0, 1);
                t = swap(t, 0x0c, 2);
            }
            if i & 2 != 0 {
                args.swap(0, 2);
                t = swap(t, 0x0a, 3);
            }
            if i & 4 != 0 {
                args.swap(1, 2);
                t = swap(t, 0x22, 1);
            }
            // Failed attempts emitted NOTs too. Preserve those nodes since
            // the optimizer sees them before dead-code elimination.
            if i & 8 != 0 {
                args[0] = self.invert(args[0], true);
                t = t.rotate_left(4);
            }
            if i & 16 != 0 {
                args[1] = self.invert(args[1], true);
                t = swap(t, 0x33, 2);
            }
            if i & 32 != 0 {
                args[2] = self.invert(args[2], true);
                t = swap(t, 0x55, 1);
            }
            if let Some(slot) = self.expression(t, args) {
                return slot;
            }
            if let Some(slot) = self.expression(!t, args) {
                return self.emit(NOT, 6, slot, 0);
            }
            i += 1;
        }
        panic!("uncovered LOP3 truth table")
    }

    // PLOP3 has a different lowering: emit each selected minterm in order.
    const fn predicate_lut(&mut self, table: u8) -> u16 {
        if table == 0 || table == 255 {
            return self.emit(if table == 0 { FALSE } else { TRUE }, 6, 0, 0);
        }
        let mut bit = 0;
        let mut first = true;
        while bit < 8 {
            if table & (1 << bit) != 0 {
                let a = self.invert(0, bit & 4 == 0);
                let b = self.invert(1, bit & 2 == 0);
                self.emit(AND, 7, a, b);
                let c = self.invert(2, bit & 1 == 0);
                self.emit(AND, if first { 6 } else { 7 }, 7, c);
                if !first {
                    self.emit(OR, 6, 6, 7);
                }
                first = false;
            }
            bit += 1;
        }
        6
    }

    const fn build() -> Self {
        let mut plans = Self {
            words: [0; WORDS],
            next: ENTRIES,
        };
        let mut index = 0;
        while index < ENTRIES {
            plans.words[index] = plans.next as u16;
            let result = match index {
                0..=255 => plans.lop3(index as u8),
                256..=511 => plans.predicate_lut(index as u8),
                512..=527 => {
                    let a = plans.invert(0, index & 4 != 0);
                    let b = plans.invert(1, index & 8 != 0);
                    match index & 3 {
                        0 => plans.emit(AND, 6, a, b),
                        1 => plans.emit(OR, 6, a, b),
                        2 => plans.emit(XOR, 6, a, b),
                        _ => b,
                    }
                }
                _ => plans.emit([FALSE, TRUE, ZERO, NONZERO][index - 528], 6, 0, 0),
            };
            plans.emit(RETURN, result, 0, 0);
            index += 1;
        }
        assert!(plans.next == WORDS);
        plans
    }
}

static PLANS: Plans = Plans::build();

/// Borrow the compiled plans directly for instruction replay.
pub(crate) fn plans() -> &'static [u16] {
    &PLANS.words
}

/// Copy all lowering plans once at managed type initialization.
///
/// # Safety
/// For a matching length, a non-null output must be writable for that
/// many u16s and must not overlap the static plans.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_lop3_plans(out: *mut u16, len: i32) -> i32 {
    if len != WORDS as i32 || out.is_null() {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(PLANS.words.as_ptr(), out, WORDS) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_table_requires_exact_layout() {
        let mut storage = [0xa55a; WORDS + 2];
        let dst = storage[1..].as_mut_ptr();
        unsafe {
            assert_eq!(feo_ryu_lop3_plans(std::ptr::null_mut(), WORDS as i32), -1);
            for len in [-1, 0, WORDS as i32 - 1, WORDS as i32 + 1] {
                assert_eq!(feo_ryu_lop3_plans(dst, len), -1);
            }
            assert!(storage.iter().all(|&word| word == 0xa55a));
            assert_eq!(feo_ryu_lop3_plans(dst, WORDS as i32), 0);
        }
        assert_eq!(storage[0], 0xa55a);
        assert_eq!(&storage[1..=WORDS], &PLANS.words);
        assert_eq!(storage[WORDS + 1], 0xa55a);
    }

    // Model the managed bridge. Name each new operand by emission order,
    // including all discarded NOTs. Reference identity matters for SSA.
    fn replay(index: usize, [a, b, c]: [u32; 3], trace: &mut Vec<[u8; 3]>) -> u32 {
        let mut values = [a, b, c, 0, 0, 0, 0, 0];
        let mut ids = [0, 1, 2, 255, 255, 255, 255, 255];
        let start = PLANS.words[index] as usize;
        let end = if index + 1 == ENTRIES {
            WORDS
        } else {
            PLANS.words[index + 1] as usize
        };
        for (i, &word) in PLANS.words[start..end].iter().enumerate() {
            let dst = usize::from(word >> 8 & 15);
            let x = usize::from(word >> 4 & 15);
            let y = usize::from(word & 15);
            let op = word >> 12;
            if op == RETURN {
                assert_eq!(i + 1, end - start);
                assert_ne!(ids[dst], 255);
                trace.push([0, ids[dst], 0]);
                return values[dst];
            }
            assert!((3..8).contains(&dst));
            assert!(![ids[x], ids[y]].contains(&255));
            trace.push([op as u8, ids[x], ids[y]]);
            ids[dst] = u8::try_from(i + 3).unwrap();
            values[dst] = match op {
                FALSE => 0,
                TRUE => u32::MAX,
                NOT => !values[x],
                AND => values[x] & values[y],
                OR => values[x] | values[y],
                XOR => values[x] ^ values[y],
                ZERO => 0u32.wrapping_sub(u32::from(values[x] == 0)),
                NONZERO => 0u32.wrapping_sub(u32::from(values[x] != 0)),
                _ => panic!("bad opcode {op}"),
            };
        }
        panic!("plan {index} has no result")
    }

    #[test]
    fn all_truth_tables_and_managed_operand_traces() {
        // Bit n is the result for inputs (n >> 2, n >> 1 & 1, n & 1).
        let input = [0xf0f0_f0f0, 0xcccc_cccc, 0xaaaa_aaaa];
        let mut trace = Vec::new();
        for index in 0..512 {
            assert_eq!(
                replay(index, input, &mut trace),
                u32::from_ne_bytes([index as u8; 4]),
                "plan {index}"
            );
        }
        for index in 512..528 {
            let a = if index & 4 != 0 { !input[0] } else { input[0] };
            let b = if index & 8 != 0 { !input[1] } else { input[1] };
            let expected = [a & b, a | b, a ^ b, b][index & 3];
            assert_eq!(replay(index, input, &mut trace), expected, "plan {index}");
        }
        for (index, expected) in [0, u32::MAX, 0, u32::MAX].into_iter().enumerate() {
            assert_eq!(replay(528 + index, input, &mut trace), expected);
        }
        // FNV-1a of (operation, left ID, right ID) from all 532 pinned
        // managed traces. Return is (0, result ID, 0), inputs are 0..=2.
        let digest = trace
            .iter()
            .flatten()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, byte| {
                (h ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
            });
        assert_eq!(digest, 0x5a27_89f6_fa5f_43e1);
        assert_eq!(replay(530, [0; 3], &mut trace), u32::MAX);
        assert_eq!(replay(531, [0; 3], &mut trace), 0);
    }
}
