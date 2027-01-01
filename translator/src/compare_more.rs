// SPDX-License-Identifier: MIT
//! Ordered, unordered and self-comparisons from InstEmitFloatComparison.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.
//!
//! Maxwell knows operand identities during planning. The shared Ampere
//! emitter can only inspect those identities after building operands from
//! the live graph. Give it both paths in one byte of the existing ALU plan.

const EQ: i32 = 32;
const GT: i32 = 33;
const GE: i32 = 34;
const LT: i32 = 37;
const LE: i32 = 38;
const NE: i32 = 41;

#[derive(Clone, Copy)]
pub(crate) enum Test {
    Constant(bool),
    Nan,
    Ordered(i32),
}

#[derive(Clone, Copy)]
pub(crate) struct Comparison {
    pub(crate) test: Test,
    pub(crate) invert: bool,
    pub(crate) include_nan: bool,
}

/// Return the base test and modifiers for each IEEE condition mask.
/// In particular, LTU is !(>=), NEU is !(==), but EQU needs both the
/// equality result and explicit NaN checks.
pub(crate) const fn comparison(cond: i32, same: bool) -> Comparison {
    let cond = cond & 15;
    if same {
        // Only equality and unordered are possible. Avoid self-comparisons
        // under relaxed Metal math, which can lose valid NaN guards.
        let test = match cond & 10 {
            0 => Test::Constant(false),
            10 => Test::Constant(true),
            _ => Test::Nan,
        };
        return Comparison {
            test,
            invert: cond & 10 == 2,
            include_nan: false,
        };
    }
    let test = match cond {
        0 | 15 => Test::Constant(cond == 15),
        7 | 8 => Test::Nan,
        1 | 14 => Test::Ordered(LT),
        2 | 10 | 13 => Test::Ordered(EQ),
        3 | 12 => Test::Ordered(LE),
        4 | 11 => Test::Ordered(GT),
        5 => Test::Ordered(NE),
        _ => Test::Ordered(GE),
    };
    Comparison {
        test,
        invert: matches!(cond, 7 | 9 | 11..=14),
        include_nan: cond == 10,
    }
}

pub(crate) const fn ampere(cond: i32) -> i32 {
    // Low nibble: ordered Instruction relative to CompareEqual, constant
    // false/true, or a NaN test. Bits 4 and 5 request inversion and NaN
    // checks. The upper two bits encode the specialized self test.
    let normal = comparison(cond, false);
    let base = match normal.test {
        Test::Ordered(inst) => inst - EQ,
        Test::Constant(value) => 10 + value as i32,
        Test::Nan => 12,
    };
    let same = comparison(cond, true);
    let self_test = match same.test {
        Test::Constant(value) => value as i32,
        _ => 2 + same.invert as i32,
    };
    base | ((normal.invert as i32) << 4)
        | (((normal.include_nan || base == 12) as i32) << 5)
        | (self_test << 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Execute only the compact test selection. The independent oracle is
    // the ISA's four-bit mask for less, equal, greater and unordered.
    fn run(plan: i32, a: f32, b: f32, same: bool) -> bool {
        if same {
            return match plan >> 6 {
                0 => false,
                1 => true,
                2 => a.is_nan(),
                _ => !a.is_nan(),
            };
        }
        let nan = a.is_nan() || b.is_nan();
        let result = match (plan & 15) + EQ {
            EQ => a == b,
            GT => a > b,
            GE => a >= b,
            LT => a < b,
            LE => a <= b,
            NE => !nan && a != b,
            42 | 44 => false,
            43 => true,
            _ => panic!("unexpected comparison instruction"),
        };
        (result || (plan & 32 != 0 && nan)) ^ (plan & 16 != 0)
    }

    #[test]
    fn all_ampere_conditions_include_nan_and_self_cases() {
        let values = [
            -0.0,
            0.0,
            -1.0,
            1.0,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::from_bits(1),
            f32::from_bits(0x7fa0_0001),
            f32::NAN,
        ];
        for mask in 0..16 {
            let plan = ampere(mask);
            assert!(u8::try_from(plan).is_ok());
            for a in values {
                for b in values {
                    let bit = if a.is_nan() || b.is_nan() {
                        8
                    } else if a < b {
                        1
                    } else if a > b {
                        4
                    } else {
                        2
                    };
                    let expected = mask & bit != 0;
                    assert_eq!(run(plan, a, b, false), expected);
                    if a.to_bits() == b.to_bits() {
                        assert_eq!(run(plan, a, b, true), expected);
                    }
                }
            }
        }
    }
}
