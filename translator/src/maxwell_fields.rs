// SPDX-License-Identifier: MIT
//! Maxwell branch conditions, warp, barrier and range reduction planning.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit*.cs and
//! Decoders/InstDecoders.cs. Copyright (c) Ryujinx Team and Contributors.
//!
//! The instruction family planners read raw operands directly. The former
//! intermediate 16-byte decode record is no longer needed.

// Prefix expressions, low nibble first. Preserve left-to-right creation of
// temporary operands even when e.g. a native flag test could be simplified.
const NF: i32 = 1;
const ZF: i32 = 2;
const CF: i32 = 3;
const VF: i32 = 4;
const TRUE: i32 = 5;
const FALSE: i32 = 6;
const AND: i32 = 7;
const OR: i32 = 8;
const XOR: i32 = 9;
const NOT: i32 = 10;

const fn inv(a: i32) -> i32 {
    NOT | a << 4
}
const fn expr(op: i32, a: i32, b: i32) -> i32 {
    // Prefix subtrees use a whole number of four-bit tokens.
    let shift = 4 + (32 - a.leading_zeros()).next_multiple_of(4);
    op | (a << 4) | (b << shift)
}

fn condition(cc: i32, exit: bool) -> i32 {
    match cc {
        0 => FALSE,
        1 => expr(XOR, expr(AND, NF, inv(ZF)), VF),
        2 => expr(AND, inv(NF), ZF),
        3 => expr(XOR, NF, expr(OR, ZF, VF)),
        4 => inv(expr(OR, expr(XOR, NF, VF), ZF)),
        5 => inv(ZF),
        6 => inv(expr(XOR, NF, VF)),
        7 => inv(expr(AND, NF, ZF)),
        8 => expr(AND, NF, ZF),
        9 => expr(XOR, NF, VF),
        10 => ZF,
        11 => expr(OR, expr(XOR, NF, VF), ZF),
        12 => expr(XOR, inv(NF), expr(OR, VF, ZF)),
        13 => expr(OR, NF, inv(ZF)),
        14 => expr(XOR, expr(OR, inv(NF), ZF), VF),
        15 => TRUE,
        16 => inv(VF),
        17 => inv(CF),
        18 => inv(NF),
        19 => expr(OR, ZF, inv(CF)),
        20 => expr(AND, CF, inv(ZF)),
        21 => NF,
        22 => CF,
        23 => VF,
        30 => expr(OR, NF, ZF),
        31 => inv(expr(OR, NF, ZF)),
        _ if exit => FALSE,
        _ => TRUE,
    }
}

pub(crate) fn plan(row: u32, lo: u64, out: &mut Vec<i32>) {
    let bits = |pos: u32, mask: i32| (lo >> pos) as i32 & mask;
    let dest = bits(0, 255);
    let a = bits(8, 255);
    let b = bits(20, 255);
    match row {
        9 => out.push(bits(32, 7)), // BAR
        18 | 19 | 26 | 50 | 260 => out.push(condition(dest & 31, row == 50)),
        20 => out.push(a), // BRX
        27 | 28 => {
            // CSET, CSETP
            out.extend([
                condition(a & 31, false),
                bits(39, 7),
                bits(42, 1),
                bits(45, 3),
            ]);
            if row == 27 {
                out.extend([dest, bits(44, 1)]);
            } else {
                out.extend([bits(3, 7), dest & 7]);
            }
        }
        89 => out.extend([dest, a, b, bits(28, 255), bits(47, 1)]), // FSWZADD
        182 => out.push(i32::from(a & 3 == 0)),                     // MEMBAR.CTA
        187 => out.extend([dest, a, bits(46, 1), bits(48, 1), b & 15, bits(50, 1)]), // MUFU
        217..=219 => {
            // RRO's split floating immediate occupies bits 31..12.
            let src = match row {
                217 => b,
                218 => (bits(56, 1) << 31) | (bits(20, 0x7ffff) << 12),
                _ => bits(20, 0x3fff),
            };
            out.extend([dest, src, bits(34, 31), bits(49, 1), bits(45, 1)]);
        }
        232 => {
            // SHFL immediates use complemented values to distinguish them
            // from register numbers, including constant zero vs register 0.
            let src_b = if bits(28, 1) != 0 { !(b & 31) } else { b };
            let src_c = if bits(29, 1) != 0 {
                !bits(34, 0x1fff)
            } else {
                bits(39, 255)
            };
            out.extend([dest, a, src_b, src_c, bits(30, 3), bits(48, 7)]);
        }
        285 => out.extend([dest, bits(39, 7), bits(42, 1), bits(48, 3), bits(45, 7)]), // VOTE
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(code: &mut i32, flags: &[bool; 4]) -> bool {
        let op = *code & 15;
        *code >>= 4;
        match op {
            NF..=VF => flags[(op - 1) as usize],
            TRUE => true,
            FALSE => false,
            AND => eval(code, flags) & eval(code, flags),
            OR => eval(code, flags) | eval(code, flags),
            XOR => eval(code, flags) ^ eval(code, flags),
            NOT => !eval(code, flags),
            _ => panic!("Invalid condition code"),
        }
    }

    #[test]
    fn condition_programs_preserve_the_flag_truth_tables() {
        for f in 0..16 {
            let flags = [f & 1 != 0, f & 2 != 0, f & 4 != 0, f & 8 != 0];
            let [n, z, c, v] = flags;
            for exit in [false, true] {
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
                    !exit,
                    !exit,
                    !exit,
                    !exit,
                    !exit,
                    !exit,
                    n | z,
                    !(n | z),
                ];
                for (i, want) in expected.into_iter().enumerate() {
                    let mut code = condition(i as i32, exit);
                    assert_eq!(eval(&mut code, &flags), want);
                    assert_eq!(code, 0);
                }
            }
        }
    }

    #[test]
    fn immediate_and_register_sources_keep_their_sign_and_identity() {
        for reg in 0..256 {
            let raw = (reg as u64) << 20 | (reg as u64) << 39;
            let mut words = vec![];
            plan(232, raw, &mut words);
            assert_eq!(&words[2..4], &[reg, reg]);
            words.clear();
            plan(232, raw | (3 << 28), &mut words);
            assert_eq!(&words[2..4], &[!(reg & 31), !(reg << 5)]);
            words.clear();
            plan(218, raw | (1 << 56), &mut words);
            assert_eq!(words[1], i32::MIN | (reg << 12));
        }
    }
}
