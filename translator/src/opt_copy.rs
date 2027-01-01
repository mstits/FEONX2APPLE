// SPDX-License-Identifier: MIT
//! SSA copy and phi propagation, half unpack and quad derivative rewrites,
//! dead-code policy and fragment interpolation cancellation. Adapted from
//! Ryujinx.Graphics.Shader/Translation/Optimizations/Optimizer.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.
//!
//! Simplification can turn the current node into a copy, and removing it
//! changes the next operation's sources and live outputs. Compile the rules
//! for all operand facts once so the IR walker can apply them at the original
//! point of mutation, without a native transition on every operation.

const COUNT: usize = 142;
pub(crate) const PHI: usize = COUNT;
const COPY: usize = 53;
const PACK: usize = 100;
const SHUFFLE_XOR: usize = 110;
const UNPACK: i32 = 121;
const SWIZZLE_ADD: i32 = 115;
const DDX: i32 = 55;
const DDY: i32 = 56;

// Input facts. A null destination is allowed in a vector of local outputs.
pub(crate) const LIVE: usize = 1;
pub(crate) const EXTERNAL_OR_EMPTY: usize = 2;
pub(crate) const QUALIFIED: usize = 4;
const STATES: usize = 8;
const SIZE: usize = (COUNT + 1) * STATES;

// Decision flags for the IR walker.
pub(crate) const REMOVE: u8 = 1;
const FOLLOW: u8 = 2;
pub(crate) const FORWARD: u8 = 4;
pub(crate) const REQUIRE_EQUAL: u8 = 8;

#[repr(C)]
#[derive(Default, Copy, Clone, PartialEq, Eq, Debug)]
pub struct Decision {
    pub(crate) flags: u8,
    pub(crate) first: u8,
    pub(crate) end: u8,
    pub(crate) float_inputs: u8,
    pub(crate) rz_inputs: u8,
}

// Bound the producer walks used by the two float passes. Two bits per
// opcode bank (plain, FP32, FP64, other). Comparisons use the masked
// opcode in the general pass. The narrower RZ probe handles loads and
// the local-variable requirement for copy separately in the IR bridge.
fn input_counts(inst: usize) -> (u8, u8) {
    const FP: u8 = 2;
    const DOUBLE: u8 = 4;
    let general = match inst {
        42 => 3,                     // Select
        29 => 3 << FP,               // Clamp
        20 | 23 | 104 => 2,          // AND, OR, SHL
        2 | 89 | 92 | 95 => 2 << FP, // Add, Max, Min, Mul
        COPY => 1,
        1 | 98 => (1 << FP) | (1 << DOUBLE), // Abs and Neg
        112 => 1 << FP,                      // Sqrt
        32..=41 => 0xaa,                     // comparison in any bank
        _ => 0,
    };
    let rz = match inst {
        COPY | 55 | 56 => 1, // Copy, Ddx, Ddy
        1 | 98 => 1 << FP,
        2 | 58 | 95 => 2 << FP, // Add, Div, Mul
        _ => 0,
    };
    (general, rz)
}

pub(crate) fn decide(inst: usize, facts: usize) -> Decision {
    // Qualifiers are ignored for side effects, but exact opcodes are
    // required for propagation. Calls and atomics keep all input links.
    let pure = !matches!(inst, 3..=12 | 27 | 77);
    let local = facts & EXTERNAL_OR_EMPTY == 0;
    let (float_inputs, rz_inputs) = input_counts(inst);
    let mut d = Decision {
        float_inputs,
        rz_inputs,
        ..Decision::default()
    };
    if pure && facts & LIVE == 0 {
        // RemoveNode can drop the last use of one output while other
        // outputs of the same producer are still needed. Only follow a
        // producer with no uses on *any* output.
        d.flags |= FOLLOW;
        if local {
            d.flags |= REMOVE;
            return d;
        }
    }
    if inst == PHI {
        d.flags |= FORWARD | REQUIRE_EQUAL;
    } else if local && facts & QUALIFIED == 0 {
        match inst {
            COPY => d.flags |= FORWARD,
            PACK => d.end = 1,
            SHUFFLE_XOR => {
                d.first = 1;
                d.end = 3;
            }
            _ => {}
        }
    }
    d
}

#[repr(C)]
#[derive(Default, Copy, Clone)]
pub struct Rewrite {
    pub(crate) user: i32,
    pub(crate) result: i32,
    pub(crate) lane: i32,
    pub(crate) bound: i32,
    pub(crate) mask: i32,
    pub(crate) picks: u32,
}

// Each pair of bits selects no rewrite, the first producer source or the
// second. A derivative requires both SSA identities, not just equal values.
const DEST_IS_FIRST: u32 = 1;
const HIGH_HALF: u32 = 2;
const SAME_INPUT: u32 = 4;
const MASK_MATCH: u32 = 8;

fn rewrite(lane: i32, mask: i32, result: i32) -> Rewrite {
    let mut picks = 0;
    for facts in 0..16 {
        let pick = if facts & DEST_IS_FIRST == 0 {
            0
        } else if lane == 0 {
            1 + u32::from(facts & HIGH_HALF != 0)
        } else {
            u32::from(facts & SAME_INPUT != 0 && facts & MASK_MATCH != 0)
        };
        picks |= pick << (2 * facts);
    }
    Rewrite {
        user: if lane == 0 { UNPACK } else { SWIZZLE_ADD },
        result,
        lane,
        bound: if lane == 0 { 0 } else { 0x1c03 },
        mask,
        picks,
    }
}

pub(crate) fn rewrites_for_copy() -> [Rewrite; 3] {
    [
        rewrite(0, 0, COPY as i32),
        rewrite(1, 0x99, DDX),
        rewrite(2, 0xa5, DDY),
    ]
}

/// Build the immutable operation and use tables once per translator.
///
/// # Safety
/// For valid dimensions, the two pointers designate disjoint, initialized,
/// aligned and exclusively writable arrays of the indicated element counts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_opt_copy_rules(
    decisions: *mut Decision,
    count: i32,
    decision_size: i32,
    rewrites: *mut Rewrite,
    rules: i32,
    rewrite_size: i32,
) -> i32 {
    if decisions.is_null()
        || count as usize != SIZE
        || decision_size as usize != size_of::<Decision>()
        || rewrites.is_null()
        || rules != 3
        || rewrite_size as usize != size_of::<Rewrite>()
    {
        return -1;
    }
    // SAFETY: dimensions checked above, the static initializer pins both arrays.
    let decisions = unsafe { std::slice::from_raw_parts_mut(decisions, SIZE) };
    let rewrites = unsafe { std::slice::from_raw_parts_mut(rewrites, 3) };
    for (inst, row) in decisions.as_chunks_mut::<STATES>().0.iter_mut().enumerate() {
        for (facts, decision) in row.iter_mut().enumerate() {
            *decision = decide(inst, facts);
        }
    }
    rewrites.copy_from_slice(&rewrites_for_copy());
    0
}

const FP32: i32 = 1 << 16;
const MUL: i32 = FP32 | 95;
const DIV: i32 = FP32 | 58;
const LOAD: i32 = 79;
const INPUT: i32 = 1;
const CONSTANT: i32 = 1;
const FRAGMENT_COORD: i32 = 9;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct Arm {
    pub(crate) inst: i32,
    pub(crate) arity: i32,
    pub(crate) left_kind: i32,
    pub(crate) left_value: i32,
    pub(crate) left_inst: i32,
    pub(crate) left_storage: i32,
    pub(crate) right_inst: i32,
    pub(crate) right_storage: i32,
    pub(crate) right_arity: i32,
    pub(crate) variable_kind: i32,
    pub(crate) variable: i32,
    pub(crate) element_kind: i32,
    pub(crate) element: i32,
}

impl Arm {
    fn coord_w(&self) -> bool {
        self.right_inst == LOAD
            && self.right_storage == INPUT
            && self.right_arity == 2
            && self.variable_kind == CONSTANT
            && self.variable == FRAGMENT_COORD
            && self.element_kind == CONSTANT
            && self.element == 3
    }

    // Only the outer multiply is commutative for this proof. Do not chase
    // copies, accept a different numerator, or relax the input storage kind.
    fn perspective(&self, reciprocal: &Self) -> Result<bool, ()> {
        if self.inst != MUL {
            return Ok(false);
        }
        if self.arity < 2 {
            return Err(());
        }
        if self.left_inst != LOAD
            || self.left_storage != INPUT
            || !self.coord_w()
            || reciprocal.inst != DIV
        {
            return Ok(false);
        }
        if reciprocal.arity < 2 {
            return Err(());
        }
        Ok(reciprocal.left_kind == CONSTANT
            && reciprocal.left_value == 0x3f80_0000
            && reciprocal.coord_w())
    }
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct Product {
    pub(crate) lhs: Arm,
    pub(crate) rhs: Arm,
    pub(crate) choice: i32,
}

impl Product {
    pub(crate) fn choose(&self) -> Result<i32, ()> {
        Ok(if self.lhs.perspective(&self.rhs)? {
            1
        } else if self.rhs.perspective(&self.lhs)? {
            2
        } else {
            0
        })
    }
}

/// Plan one block of fragment products. A rewritten product cannot itself
/// be a matching inner product, since the latter requires two input loads.
/// Return arity faults on the matching row to preserve mutation order.
///
/// # Safety
/// For a positive count and correct stride, rows must point to that many
/// initialized, pinned, exclusively writable, aligned Product records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_fragment_products(
    rows: *mut Product,
    count: i32,
    stride: i32,
) -> i32 {
    if rows.is_null() || count <= 0 || stride as usize != size_of::<Product>() {
        return -1;
    }
    // SAFETY: the bridge owns and pins the initialized span until return.
    for row in unsafe { std::slice::from_raw_parts_mut(rows, count as usize) } {
        row.choice = row.choose().unwrap_or(-1);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> ([Decision; SIZE], [Rewrite; 3]) {
        let mut states = [Decision::default(); SIZE];
        let mut rules = [Rewrite::default(); 3];
        // SAFETY: both output spans are initialized and disjoint.
        let rc = unsafe {
            feo_ryu_opt_copy_rules(
                states.as_mut_ptr(),
                SIZE as i32,
                5,
                rules.as_mut_ptr(),
                3,
                24,
            )
        };
        assert_eq!(rc, 0);
        (states, rules)
    }

    #[test]
    fn pinned_optimizer_dispositions() {
        let (states, _) = tables();
        // Original Optimizer.IsUnused, HasSideEffects, DestHasNoUses and
        // propagation dispatch on every instruction and a phi, in index
        // order. Each has eight combinations of live, external and FP flags.
        let mut digest = 2166136261u32;
        for d in states {
            for byte in [d.flags, d.first, d.end] {
                digest = (digest ^ u32::from(byte)).wrapping_mul(16777619);
            }
        }
        assert_eq!(digest, 0xf8d3_a1b6);
    }

    #[test]
    fn pinned_float_producer_widths() {
        // Paired input counts recorded from the managed OptimizeFloatPatterns
        // selector and NarrowDirectedFmulRz graph for every opcode and bank.
        let (states, _) = tables();
        let mut digest = 2166136261u32;
        for inst in 0..COUNT {
            let row = states[inst * STATES];
            for shift in [0, 2, 4, 6] {
                for widths in [row.float_inputs, row.rz_inputs] {
                    digest = (digest ^ u32::from((widths >> shift) & 3)).wrapping_mul(16777619);
                }
            }
        }
        assert_eq!(digest, 0xd7f4_33ca);
    }

    #[test]
    fn removal_keeps_effects_and_other_live_outputs() {
        let (states, _) = tables();
        for code in [3, 12, 27, 77] {
            for facts in 0..STATES {
                assert_eq!(states[code * STATES + facts].flags, 0);
            }
        }
        let image_load = &states[75 * STATES..];
        assert_eq!(image_load[0].flags, REMOVE | FOLLOW);
        assert_eq!(image_load[LIVE].flags, 0);
        assert_eq!(image_load[EXTERNAL_OR_EMPTY].flags, FOLLOW);
        assert_eq!(image_load[EXTERNAL_OR_EMPTY | LIVE].flags, 0);
        assert_eq!(states[PHI * STATES + LIVE].flags, FORWARD | REQUIRE_EQUAL);
        assert_eq!(states[COPY * STATES + LIVE].flags, FORWARD);
        assert_eq!(states[COPY * STATES + LIVE + QUALIFIED].flags, 0);
    }

    #[test]
    fn lane_indices_and_quad_masks_require_exact_sources() {
        let (states, rules) = tables();
        let pack = states[PACK * STATES + LIVE];
        let shuffle = states[SHUFFLE_XOR * STATES + LIVE];
        assert_eq!((pack.first, pack.end), (0, 1));
        assert_eq!((shuffle.first, shuffle.end), (1, 3));
        let [pair, dx, dy] = rules;
        assert_eq!(
            (pair.user, pair.result, pair.lane, pair.mask),
            (121, 53, 0, 0)
        );
        for (rule, lane, mask, op) in [(dx, 1, 0x99, 55), (dy, 2, 0xa5, 56)] {
            assert_eq!(
                (rule.user, rule.lane, rule.bound, rule.mask, rule.result),
                (115, lane, 0x1c03, mask, op)
            );
            for facts in 0..16u32 {
                let picked = |row: Rewrite| (row.picks >> (2 * facts)) & 3;
                assert_eq!(picked(pair), [0, 1, 0, 2][(facts & 3) as usize]);
                // Index does not affect derivative recognition.
                assert_eq!(picked(rule), u32::from(matches!(facts, 13 | 15)));
            }
        }
    }

    fn valid_pair() -> Product {
        let lhs = Arm {
            inst: MUL,
            arity: 2,
            left_inst: LOAD,
            left_storage: INPUT,
            right_inst: LOAD,
            right_storage: INPUT,
            right_arity: 2,
            variable_kind: CONSTANT,
            variable: FRAGMENT_COORD,
            element_kind: CONSTANT,
            element: 3,
            ..Arm::default()
        };
        let rhs = Arm {
            inst: DIV,
            left_kind: CONSTANT,
            left_value: 0x3f80_0000,
            left_inst: 0,
            left_storage: 0,
            ..lhs
        };
        Product {
            lhs,
            rhs,
            choice: 99,
        }
    }

    #[test]
    fn projection_proof_rejects_near_misses_in_both_orders() {
        let mut products = vec![valid_pair(); 1024];
        let mut expected = Vec::new();
        for (index, row) in products.iter_mut().enumerate() {
            let field = index / 2 % 24;
            let bit = 1 << (index / 48 % 31);
            let mut choice = if index % 2 == 0 { 1 } else { 2 };
            match field {
                0 => {}
                1 => row.lhs.inst = 95 | (1 << 17),
                2 => row.lhs.left_inst = LOAD | FP32,
                3 => row.lhs.left_storage = INPUT + 1,
                4 => row.lhs.right_inst = 0,
                5 => row.lhs.right_storage = 0,
                6 => row.lhs.right_arity = 3,
                7 => row.lhs.variable_kind = 0,
                8 => row.lhs.variable ^= bit,
                9 => row.lhs.element_kind = 0,
                10 => row.lhs.element ^= bit,
                11 => row.rhs.inst = 58,
                12 => row.rhs.left_kind = 0,
                13 => row.rhs.left_value ^= bit,
                14 => row.rhs.right_inst = 0,
                15 => row.rhs.right_storage = 2,
                16 => row.rhs.right_arity = 1,
                17 => row.rhs.variable_kind = 2,
                18 => row.rhs.variable ^= bit,
                19 => row.rhs.element_kind = 2,
                20 => row.rhs.element ^= bit,
                21 => row.lhs.arity = 1,
                22 => row.rhs.arity = 0,
                _ => {
                    row.lhs.left_inst = 0;
                    row.rhs.arity = 0;
                }
            }
            if field != 0 {
                choice = if matches!(field, 21 | 22) { -1 } else { 0 };
            }
            if index % 2 != 0 {
                std::mem::swap(&mut row.lhs, &mut row.rhs);
            }
            expected.push(choice);
        }
        // SAFETY: this call exclusively borrows the entire initialized batch.
        let rc =
            unsafe { feo_ryu_fragment_products(products.as_mut_ptr(), products.len() as i32, 108) };
        assert_eq!(rc, 0);
        for (i, (row, choice)) in products.iter().zip(expected).enumerate() {
            assert_eq!(row.choice, choice, "row {i}");
        }
    }

    #[test]
    fn malformed_abi_leaves_the_tables_and_batch_untouched() {
        let mut states = [Decision::default(); SIZE];
        let mut rules = [Rewrite::default(); 3];
        let mut product = valid_pair();
        // SAFETY: every non-null pointer has enough actual storage for its
        // indicated extent, and invalid ABI dimensions fail before access.
        unsafe {
            for (n, s, r, m) in [
                (0, 5, 3, 24),
                (1144, 4, 3, 24),
                (1144, 5, 2, 24),
                (1144, 5, 3, 20),
            ] {
                assert_eq!(
                    feo_ryu_opt_copy_rules(states.as_mut_ptr(), n, s, rules.as_mut_ptr(), r, m),
                    -1
                );
            }
            assert_eq!(feo_ryu_fragment_products(&mut product, 0, 108), -1);
            assert_eq!(feo_ryu_fragment_products(&mut product, 1, 104), -1);
            assert_eq!(feo_ryu_fragment_products(std::ptr::null_mut(), 1, 108), -1);
        }
        assert_eq!(product.choice, 99);
        assert!(states.iter().all(|d| *d == Decision::default()));
        assert!(rules.iter().all(|r| r.picks == 0));
    }
}
