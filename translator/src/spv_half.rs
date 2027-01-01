// SPDX-License-Identifier: MIT
//! Packed Float16 lowering from Ryujinx CodeGen/Spirv/Instructions.cs.
//! Copyright (c) Ryujinx Team and Contributors and copyright (c) 2026 seedds.
//! Plan complete operations in one call, preserving SPIR-V ID creation order.
//! No host floating-point conversion may quiet a NaN or flush a subnormal.
use std::mem::MaybeUninit;

pub(crate) const CAPACITY: usize = 40;
const HALF: u8 = 1;
const VECTOR: u8 = 2;
const SAT: u32 = 1 << 12;
const RELU: u32 = 1 << 13;
const ROTATE: u32 = 1 << 14;
const NAN_WINS: u32 = 1 << 15;
pub(crate) const SAME_NODE: u32 = 64;
pub(crate) const FORCE_PRECISE: u32 = 128;
pub(crate) const REDUCED_PRECISION: u32 = 256;

// Negative operations obtain SPIR-V IDs. Positive ones are the pinned
// Khronos opcodes, with the optional GLSL.std.450 ID in the high type byte.
#[repr(i16)]
enum Op {
    Source = -1,
    Predicate = -2,
    BoolVector = -3,
    Uint16 = -4,
    Vector = -5,
    Composite = -6,
    Packed = -7,
    Shuffle = -8,
    NoContraction = -9,
    ExtInst = 12,
    Construct = 80,
    Bitcast = 124,
    Negate = 127,
    Add = 129,
    Mul = 133,
    IsNan = 156,
    LogicalOr = 166,
    Select = 169,
    Equal = 170,
    ShiftLeft = 196,
    Or = 197,
    And = 199,
}

#[repr(u8)]
enum Glsl {
    Abs = 4,
    Clamp = 43,
    Fma = 50,
    Min = 79,
    Max = 80,
}

// Same wire layout as the scalar operation templates in spv_ops.rs.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Step {
    pub(crate) op: i16,
    pub(crate) data: u16,
    pub(crate) args: [u8; 4],
}
const _: () = assert!(size_of::<Step>() == 8);

pub(crate) type Steps = [MaybeUninit<Step>; CAPACITY];

#[derive(Clone, Copy)]
struct Source {
    index: u8,
    modifier: u8,
    bits: Option<[u16; 2]>,
}

impl Source {
    fn new(index: u8, flags: u32, tags: u32, raw: u32) -> Self {
        let modifier = ((flags >> (index * 4)) & 15) as u8;
        let bits = (tags & (1 << index) != 0).then(|| {
            let [lo, hi] = [raw as u16, (raw >> 16) as u16];
            let lanes = match modifier & 3 {
                2 => [lo, lo],
                3 => [hi, hi],
                _ => [lo, hi],
            };
            let mask = if modifier & 4 != 0 { 0x7fff } else { 0xffff };
            let sign = if modifier & 8 != 0 { 0x8000 } else { 0 };
            lanes.map(|lane| (lane & mask) ^ sign)
        });
        Self {
            index,
            modifier,
            bits,
        }
    }

    fn nonzero(self) -> bool {
        self.bits
            .is_some_and(|lanes| lanes.iter().all(|v| v & 0x7fff != 0))
    }

    fn zero(self) -> Option<u16> {
        match self.bits {
            Some([0, 0]) => Some(0),
            Some([0x8000, 0x8000]) => Some(0x8000),
            _ => None,
        }
    }
}

fn plain(bits: u16) -> bool {
    bits == 0 || (0x0400..0x7c00).contains(&(bits & 0x7fff))
}

struct Planner<'a> {
    steps: &'a mut Steps,
    count: usize,
}

#[derive(Clone, Copy)]
struct Unsigned {
    scalar: u8,
    vector: u8,
}

// A zero operand is known only when both lanes equal the same signed
// zero. Otherwise generate the per-lane sign fixup from both bit patterns.
struct ZeroFix {
    vector: u8,
    bits: [u8; 2],
    known: [Option<u16>; 2],
    mask: u8,
}

impl Planner<'_> {
    fn step(&mut self, op: Op, data: u16, args: [u8; 4]) -> u8 {
        let slot = self.steps.get_mut(self.count);
        self.count += 1;
        if let Some(slot) = slot {
            slot.write(Step {
                op: op as i16,
                data,
                args,
            });
            // Slot zero is absent. Slots 1 and 2 hold the pre-created types.
            self.count as u8 + 2
        } else {
            // The ABI checks the final length before executing the plan.
            0
        }
    }

    fn simple(&mut self, op: Op, source: u8) -> u8 {
        self.step(op, 0, [source, 0, 0, 0])
    }

    fn alu(&mut self, op: Op, ty: u8, a: u8, b: u8) -> u8 {
        self.step(op, u16::from(ty), [a, b, 0, 0])
    }

    fn glsl(&mut self, op: Glsl, a: u8, b: u8, c: u8) -> u8 {
        self.step(
            Op::ExtInst,
            ((op as u16) << 8) | u16::from(VECTOR),
            [a, b, c, 0],
        )
    }

    fn select(&mut self, ty: u8, condition: u8, yes: u8, no: u8) -> u8 {
        self.step(Op::Select, u16::from(ty), [condition, yes, no, 0])
    }

    fn constant(&mut self, vector: u8, scalar: u8, [lo, hi]: [u16; 2]) -> u8 {
        let [c, d] = hi.to_le_bytes();
        self.step(Op::Composite, lo, [vector, scalar, c, d])
    }

    fn packed(&mut self, [lo, hi]: [u16; 2]) -> u8 {
        let [c, d] = hi.to_le_bytes();
        self.step(Op::Packed, lo, [0, 0, c, d])
    }

    fn operand(&mut self, src: Source) -> u8 {
        if let Some(bits) = src.bits {
            return if bits.into_iter().all(plain) {
                self.constant(VECTOR, HALF, bits)
            } else {
                self.packed(bits)
            };
        }
        let input = self.simple(Op::Source, src.index);
        let mut value = self.alu(Op::Bitcast, VECTOR, input, 0);
        if src.modifier & 2 != 0 {
            let lane = src.modifier & 1;
            value = self.step(Op::Shuffle, 0, [value, value, lane, lane]);
        }
        if src.modifier & 4 != 0 {
            value = self.glsl(Glsl::Abs, value, 0, 0);
        }
        if src.modifier & 8 != 0 {
            value = self.alu(Op::Negate, VECTOR, value, 0);
        }
        value
    }

    fn arithmetic(&mut self, kind: u32, flags: u32, tags: u32, src: [Source; 3]) -> u8 {
        let a = self.operand(src[0]);
        let mut b = self.operand(src[1]);
        let mut value = if kind == 2 {
            let c = self.operand(src[2]);
            if flags & ROTATE != 0 {
                let neg = self.alu(Op::Negate, VECTOR, b, 0);
                b = self.step(Op::Shuffle, 0, [neg, b, 1, 2]);
            }
            self.glsl(Glsl::Fma, a, b, c)
        } else {
            let op = if kind == 0 { Op::Add } else { Op::Mul };
            let value = self.alu(op, VECTOR, a, b);
            if tags & REDUCED_PRECISION == 0 || tags & FORCE_PRECISE != 0 {
                self.simple(Op::NoContraction, value);
            }
            value
        };
        if flags & RELU != 0 {
            let zero = self.constant(VECTOR, HALF, [0; 2]);
            let bools = self.simple(Op::BoolVector, 0);
            let nan = self.alu(Op::IsNan, bools, value, 0);
            let clamped = self.glsl(Glsl::Max, value, zero, 0);
            value = self.select(VECTOR, nan, value, clamped);
        }
        if flags & SAT != 0 {
            let zero = self.constant(VECTOR, HALF, [0; 2]);
            let one = self.constant(VECTOR, HALF, [0x3c00; 2]);
            value = self.glsl(Glsl::Clamp, value, zero, one);
        }
        value
    }

    fn unsigned(&mut self) -> Unsigned {
        let scalar = self.simple(Op::Uint16, 0);
        let vector = self.simple(Op::Vector, scalar);
        Unsigned { scalar, vector }
    }

    fn predicate(&mut self, bools: u8) -> u8 {
        let p = self.simple(Op::Predicate, 0);
        self.alu(Op::Construct, bools, p, p)
    }

    fn zero_fix(&mut self, ty: Unsigned, bools: u8, values: [u8; 2], src: [Source; 3]) -> ZeroFix {
        let vector = ty.vector;
        let one = self.constant(vector, ty.scalar, [1; 2]);
        let zero = self.constant(vector, ty.scalar, [0; 2]);
        let known = [src[0].zero(), src[1].zero()];
        let mut bits = [0; 2];
        let combined = if known[1].is_some() {
            self.alu(Op::Bitcast, vector, values[0], 0)
        } else if known[0].is_some() {
            self.alu(Op::Bitcast, vector, values[1], 0)
        } else {
            bits = values.map(|v| self.alu(Op::Bitcast, vector, v, 0));
            self.alu(Op::Or, vector, bits[0], bits[1])
        };
        let shifted = self.alu(Op::ShiftLeft, vector, combined, one);
        let mask = self.alu(Op::Equal, bools, shifted, zero);
        ZeroFix {
            vector,
            bits,
            known,
            mask,
        }
    }

    fn extreme(&mut self, minimum: bool, [a, b]: [u8; 2], fix: Option<&ZeroFix>) -> u8 {
        let op = if minimum { Glsl::Min } else { Glsl::Max };
        let value = self.glsl(op, a, b, 0);
        let Some(fix) = fix else { return value };
        let zero = match (minimum, fix.known) {
            (true, [Some(0x8000), _] | [_, Some(0x8000)]) => self.packed([0x8000; 2]),
            (false, [Some(0), _] | [_, Some(0)]) => self.constant(VECTOR, HALF, [0; 2]),
            (_, [_, Some(_)]) => a,
            (_, [Some(_), _]) => b,
            _ => {
                let combine = if minimum { Op::Or } else { Op::And };
                let bits = self.alu(combine, fix.vector, fix.bits[0], fix.bits[1]);
                self.alu(Op::Bitcast, VECTOR, bits, 0)
            }
        };
        self.select(VECTOR, fix.mask, zero, value)
    }

    fn minmax(&mut self, src: [Source; 3], same: bool, pred: Option<bool>, nan_wins: bool) -> u8 {
        let bools = self.simple(Op::BoolVector, 0);
        let a = self.operand(src[0]);
        let delta = src[0].modifier ^ src[1].modifier;
        if same && matches!(delta, 0 | 8) {
            // For x and -x the minimum is -abs(x), the maximum is abs(x).
            let mut value = a;
            if delta == 8 {
                let abs = self.glsl(Glsl::Abs, a, 0, 0);
                value = match pred {
                    Some(false) => abs,
                    Some(true) => self.alu(Op::Negate, VECTOR, abs, 0),
                    None => {
                        let p = self.predicate(bools);
                        let neg = self.alu(Op::Negate, VECTOR, abs, 0);
                        self.select(VECTOR, p, neg, abs)
                    }
                };
            }
            if nan_wins {
                let ty = self.unsigned();
                let canon = self.constant(ty.vector, ty.scalar, [0x7fff; 2]);
                let nan = self.alu(Op::IsNan, bools, a, 0);
                let bits = self.alu(Op::Bitcast, ty.vector, value, 0);
                value = self.select(ty.vector, nan, canon, bits);
            }
            return value;
        }

        let b = self.operand(src[1]);
        let signed_zero = !src[0].nonzero() && !src[1].nonzero();
        let ty = (signed_zero || nan_wins).then(|| self.unsigned());
        let fix = ty
            .filter(|_| signed_zero)
            .map(|ty| self.zero_fix(ty, bools, [a, b], src));
        let value = match pred {
            Some(minimum) => self.extreme(minimum, [a, b], fix.as_ref()),
            None => {
                let p = self.predicate(bools);
                let min = self.extreme(true, [a, b], fix.as_ref());
                let max = self.extreme(false, [a, b], fix.as_ref());
                self.select(VECTOR, p, min, max)
            }
        };
        if let Some(ty) = ty.filter(|_| nan_wins) {
            let na = self.alu(Op::IsNan, bools, a, 0);
            let nb = self.alu(Op::IsNan, bools, b, 0);
            let nan = self.alu(Op::LogicalOr, bools, na, nb);
            let canon = self.constant(ty.vector, ty.scalar, [0x7fff; 2]);
            let bits = self.alu(Op::Bitcast, ty.vector, value, 0);
            self.select(ty.vector, nan, canon, bits)
        } else {
            value
        }
    }
}

// Tags 0..2 classify immediate values, 3..5 classify constant-buffer
// references. Identity also holds for repeated references to any AST node.
// Return the step count in the high bytes and the final slot in the low byte.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_spv_half(
    kind: u32,
    flags: u32,
    tags: u32,
    a: u32,
    b: u32,
    c: u32,
    steps: *mut Steps,
    bytes: i32,
) -> i32 {
    if kind > 3 || steps.is_null() || !steps.is_aligned() || bytes != size_of::<Steps>() as i32 {
        return -1;
    }
    // SAFETY: the caller provides a private, writable array of 40
    // steps for this synchronous invocation. Only the written prefix is read.
    let output = unsafe { &mut *steps };
    match plan_half(kind, flags, tags, [a, b, c], output) {
        Some((steps, slot)) => (steps.len() as i32) << 8 | i32::from(slot),
        None => -1,
    }
}

/// The planner writes a dense prefix of the caller's scratch space. Return
/// that prefix and the final result slot without copying or allocating.
pub(crate) fn plan_half(
    kind: u32,
    flags: u32,
    tags: u32,
    args: [u32; 3],
    steps: &mut Steps,
) -> Option<(&[Step], u8)> {
    if kind > 3 {
        return None;
    }
    let [a, b, c] = args;
    let mut p = Planner { steps, count: 0 };
    let src = std::array::from_fn(|i| Source::new(i as u8, flags, tags, args[i]));
    let result = if kind == 3 {
        let same = tags & SAME_NODE != 0 || (a == b && (tags & 3 == 3 || tags & 24 == 24));
        p.minmax(
            src,
            same,
            (tags & 4 != 0).then_some(c != 0),
            flags & NAN_WINS != 0,
        )
    } else {
        p.arithmetic(kind, flags, tags, src)
    };
    let prefix = p.steps.get(..p.count)?;
    // SAFETY: Planner::step initializes each slot starting at zero before
    // advancing past it. An overflowing plan was rejected by the range check.
    Some((unsafe { prefix.assume_init_ref() }, result))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: Step = Step {
        op: 0,
        data: 0,
        args: [0; 4],
    };

    fn plan(kind: u32, flags: u32, tags: u32, args: [u32; 3]) -> (Vec<Step>, u8) {
        let mut output = [MaybeUninit::new(EMPTY); CAPACITY];
        let [a, b, c] = args;
        // SAFETY: the output is a writable Steps array, fully initialized.
        let result = unsafe {
            feo_ryu_spv_half(
                kind,
                flags,
                tags,
                a,
                b,
                c,
                &mut output,
                size_of::<Steps>() as i32,
            )
        };
        assert!(result > 0);
        let count = (result >> 8) as usize;
        assert!(count <= CAPACITY);
        let slots = output[..count]
            .iter()
            .map(|step| unsafe { step.assume_init() })
            .collect();
        (slots, result as u8)
    }

    #[test]
    fn every_flag_word_references_only_existing_slots() {
        for flags in 0..=u16::MAX as u32 {
            for kind in 0..4 {
                let (steps, result) = plan(kind, flags, 0, [0; 3]);
                let mut valid = [false; CAPACITY + 3];
                valid[1] = true;
                valid[2] = true;
                for (i, s) in steps.iter().enumerate() {
                    let [a, b, c, d] = s.args;
                    let inputs = match s.op {
                        -4..=-1 | -7 => [0; 4],
                        -5 | -9 => [a, 0, 0, 0],
                        -6 | -8 => [a, b, 0, 0],
                        1.. => {
                            assert_ne!(a, 0);
                            assert_eq!(d, 0);
                            [s.data as u8, a, b, c]
                        }
                        _ => panic!("unknown plan step"),
                    };
                    assert!(inputs.into_iter().all(|v| v == 0 || valid[v as usize]));
                    valid[i + 3] = s.op != Op::NoContraction as i16;
                }
                assert!(valid[result as usize]);
            }
        }
    }

    #[test]
    fn half_constants_preserve_noncanonical_bits() {
        for bits in 0..=u16::MAX {
            let normal = matches!((bits >> 10) & 31, 1..=30);
            assert_eq!(plain(bits), normal || bits == 0);
            let raw = u32::from(bits) | (u32::from(!bits) << 16);
            for modifier in 0..16 {
                let mut pair = [bits, !bits];
                if modifier & 3 == 2 {
                    pair[1] = pair[0];
                }
                if modifier & 3 == 3 {
                    pair[0] = pair[1];
                }
                for lane in &mut pair {
                    if modifier & 4 != 0 {
                        *lane &= 0x7fff;
                    }
                    if modifier & 8 != 0 {
                        *lane ^= 0x8000;
                    }
                }
                assert_eq!(Source::new(1, modifier << 4, 2, raw).bits, Some(pair));
            }
        }
    }

    #[test]
    fn signed_zero_and_nan_have_distinct_lowerings() {
        let (ops, _) = plan(3, NAN_WINS, 0, [0; 3]);
        let codes = ops.iter().map(|step| step.op).collect::<Vec<_>>();
        // Dynamic predicate and both operands unknown. The first OR tests
        // zero, the second implements min(-0,+0), and AND implements max.
        assert_eq!(codes.iter().filter(|&&op| op == Op::Or as i16).count(), 2);
        assert!(codes.contains(&(Op::And as i16)));
        assert!(codes.contains(&(Op::LogicalOr as i16)));
        assert!(ops.iter().any(|step| step.op == Op::Composite as i16
            && step.data == 0x7fff
            && step.args[2..] == [255, 127]));
        for tags in [SAME_NODE, 3, 24] {
            let (same, _) = plan(3, 0, tags, [0; 3]);
            assert!(!same.iter().any(|s| s.op == Op::Uint16 as i16));
            let (opposite, _) = plan(3, 8 << 4, tags, [0; 3]);
            assert!(opposite.iter().any(|s| s.op == Op::Negate as i16));
            assert!(!opposite.iter().any(|s| s.op == Op::Or as i16));
        }
    }

    #[test]
    fn precision_rotation_and_abi_guards() {
        for tags in [
            0,
            REDUCED_PRECISION,
            FORCE_PRECISE,
            REDUCED_PRECISION | FORCE_PRECISE,
        ] {
            for kind in 0..3 {
                let (ops, _) = plan(kind, ROTATE | RELU | SAT, tags, [0; 3]);
                assert_eq!(
                    ops.iter().any(|s| s.op == Op::NoContraction as i16),
                    kind != 2 && tags != REDUCED_PRECISION
                );
                assert_eq!(
                    ops.iter()
                        .any(|s| s.op == Op::Shuffle as i16 && s.args[2..] == [1, 2]),
                    kind == 2
                );
                assert_eq!(ops.last().unwrap().data >> 8, Glsl::Clamp as u16);
            }
        }
        let mut output = [MaybeUninit::new(EMPTY); CAPACITY];
        let size = size_of::<Steps>() as i32;
        // SAFETY: the bridge rejects an invalid pointer, size or operation
        // before accessing the caller's array.
        unsafe {
            assert_eq!(feo_ryu_spv_half(4, 0, 0, 0, 0, 0, &mut output, size), -1);
            assert_eq!(
                feo_ryu_spv_half(1, 0, 0, 0, 0, 0, &mut output, size - 1),
                -1
            );
            assert_eq!(
                feo_ryu_spv_half(1, 0, 0, 0, 0, 0, std::ptr::null_mut(), size),
                -1
            );
            assert_eq!(output[0].assume_init().op, 0);
        }
    }
}
