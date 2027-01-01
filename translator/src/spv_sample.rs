// SPDX-License-Identifier: MIT
//! Texture sampling and query lowering for CodeGen/Spirv/Instructions.cs.
//! Derived from Ryujinx Team and Contributors and copyright (c) 2026 seedds.
//! The source evaluation order is observable in the SPIR-V ID stream. It
//! differs from the order in which OpImage* consumes its optional operands.

const ARRAY: u32 = 1 << 8;
const MULTISAMPLE: u32 = 1 << 9;
const SHADOW: u32 = 1 << 10;
const BUFFER: u32 = 2;
const GATHER: u32 = 2;
const GRADIENTS: u32 = 4;
const INTEGER: u32 = 8;
const LOD_BIAS: u32 = 16;
const LOD_LEVEL: u32 = 32;
const OFFSET: u32 = 64;
const OFFSETS: u32 = 128;
const ROW_WRAP: u32 = 512;

// Indices into the per-invocation instruction slots. A zero nibble
// terminates an order. The first slot to be read occupies the lowest bits.
pub(crate) const DREF: u8 = 1;
pub(crate) const DX: u8 = 2;
pub(crate) const DY: u8 = 3;
pub(crate) const SAMPLE: u8 = 4;
pub(crate) const LEVEL: u8 = 5;
pub(crate) const OFFSET_0: u8 = 6;
pub(crate) const BIAS: u8 = 10;
pub(crate) const COMPONENT: u8 = 11;
pub(crate) const ZERO: u8 = 12;
pub(crate) const QUAD: u8 = 13;

// Coordinate and result actions for the SPIR-V emitter.
pub(crate) const VECTOR: u8 = 1;
pub(crate) const BIAS_BUFFER: u8 = 2;
pub(crate) const WRAP: u8 = 4;
pub(crate) const SPLIT_GATHER: u8 = 8;
pub(crate) const CONFLICTING_OFFSETS: u8 = 16;

#[repr(C)]
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SamplePlan {
    pub(crate) sources: u64,
    pub(crate) constant_order: u32,
    pub(crate) dynamic_order: u32,
    pub(crate) opcode: u8,
    pub(crate) dimensions: u8,
    pub(crate) width: u8,
    pub(crate) scalar: u8,
    pub(crate) actions: u8,
    pub(crate) extra: u8,
    pub(crate) constant_mask: u8,
    pub(crate) dynamic_mask: u8,
    pub(crate) cache_tag: u8,
}

const _: () = assert!(size_of::<SamplePlan>() == 32);

fn dimensions(sampler: u32, query: bool) -> u8 {
    match sampler & 0xff {
        1 | BUFFER => 1,
        3 => 2,
        5 if query => 2, // a cube needs three coordinates but reports two dimensions
        4 | 5 => 3,
        _ => 0,
    }
}

#[derive(Default)]
struct Operands {
    mask: u8,
    order: u32,
    shift: u32,
}

impl Operands {
    fn push(&mut self, mask: u8, slot: u8) {
        self.mask |= mask;
        self.order |= u32::from(slot) << self.shift;
        self.shift += 4;
    }
}

pub(crate) fn sample(sampler: u32, flags: u32, fragment: bool) -> Option<SamplePlan> {
    let dim = dimensions(sampler, false);
    if dim == 0 {
        return None;
    }
    let array = sampler & ARRAY != 0;
    let shadow = sampler & SHADOW != 0;
    let msaa = sampler & MULTISAMPLE != 0;
    let integer = flags & INTEGER != 0;
    let gather = flags & GATHER != 0;
    let gradients = flags & GRADIENTS != 0;
    let bias = flags & LOD_BIAS != 0;
    let level = flags & LOD_LEVEL != 0;
    let offset = flags & OFFSET != 0;
    let offsets = flags & OFFSETS != 0;
    let width = dim + u8::from(array);
    let implicit = !(gather || integer || msaa || level || gradients);
    let force_level = implicit && !fragment;

    let mut plan = SamplePlan {
        dimensions: dim,
        width,
        scalar: if integer { 5 } else { 3 }, // S32 or FP32
        ..SamplePlan::default()
    };
    // Keep the plain fragment 2D select inline for border emulation, even
    // when the sanitized coordinates would otherwise be reusable.
    let plain = fragment
        && dim == 2
        && !(gather || shadow || array || level || gradients || bias || offset || offsets);
    if !integer && !plain {
        plan.cache_tag = width | (u8::from(array) << 4);
    }
    if gather || !shadow {
        plan.actions |= VECTOR;
    }
    if integer && sampler == BUFFER {
        plan.actions |= BIAS_BUFFER;
    }
    if integer && flags & ROW_WRAP != 0 {
        plan.actions |= WRAP;
    }
    if !integer && gather && offsets {
        plan.actions |= SPLIT_GATHER;
        if offset {
            plan.actions |= CONFLICTING_OFFSETS;
        }
    }

    // Choose the Khronos opcode, including the pinned shadow path where
    // derivatives alone do not select explicit LOD.
    plan.opcode = if integer {
        95 // fetch
    } else if gather {
        96 + u8::from(shadow)
    } else if shadow {
        89 + u8::from(level || force_level)
    } else {
        87 + u8::from(gradients || level || force_level)
    };
    plan.extra = match plan.opcode {
        89 | 90 | 97 => DREF,
        96 => COMPONENT,
        _ => 0,
    };

    let mut shift = 0;
    let mut read = |slot: u8| {
        plan.sources |= u64::from(slot) << shift;
        shift += 4;
    };
    if shadow {
        read(DREF);
    }
    if gradients {
        read(DX);
        read(DY);
    }
    if msaa {
        read(SAMPLE);
    } else if level {
        read(LEVEL);
    }
    if offset {
        read(OFFSET_0);
    } else if offsets {
        for n in 0..4 {
            read(OFFSET_0 + n);
        }
    }
    if bias {
        read(BIAS);
    } else if force_level {
        read(ZERO);
    }
    if gather && !shadow {
        read(COMPONENT);
    }

    // Only source evaluation knows which offsets become OpConstant.
    // Prepare both encodings so the emitter can select after evaluation.
    let operands = |constant: bool| {
        let mut ids = Operands::default();
        if force_level {
            ids.push(2, if bias { BIAS } else { ZERO });
        } else {
            if bias {
                ids.push(1, BIAS);
            }
            if level && !msaa {
                ids.push(2, LEVEL);
            }
        }
        if gradients {
            ids.push(4, DX);
            ids.push(4, DY);
        }
        if offset {
            ids.push(if constant { 8 } else { 16 }, OFFSET_0);
        } else if offsets && constant {
            ids.push(32, QUAD);
        }
        if msaa {
            ids.push(64, SAMPLE);
        }
        // A register-based four-offset gather is four gathers using Offset.
        // The varying offset is appended after the shared operand prefix.
        if !constant && plan.actions & SPLIT_GATHER != 0 {
            ids.mask |= 16;
        }
        ids
    };
    let fixed = operands(true);
    let varying = operands(false);
    plan.constant_order = fixed.order;
    plan.dynamic_order = varying.order;
    plan.constant_mask = fixed.mask;
    plan.dynamic_mask = varying.mask;
    Some(plan)
}

/// # Safety
/// A valid, aligned output pointer must provide space for one writable plan.
/// The caller supplies its record size to check the native ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_sample(
    sampler: u32,
    flags: u32,
    fragment: i32,
    output: *mut SamplePlan,
    bytes: i32,
) -> i32 {
    if output.is_null() || !output.is_aligned() || bytes != size_of::<SamplePlan>() as i32 {
        return -1;
    }
    let Some(plan) = sample(sampler, flags, fragment != 0) else {
        return 0;
    };
    // SAFETY: size and alignment checked above, lifetime guaranteed by caller.
    unsafe { output.write(plan) };
    1
}

// The high half selects the SPIR-V query opcode. The low byte is the
// width, followed by flags for LOD, buffer bias and logical row width.
#[unsafe(no_mangle)]
pub extern "C" fn feo_ryu_spv_query(sampler: u32, index: i32, samples: i32) -> u32 {
    if samples != 0 {
        return (107 << 16) | 1; // OpImageQuerySamples
    }
    if index == 3 {
        return (106 << 16) | 1; // OpImageQueryLevels
    }
    let dim = dimensions(sampler, true);
    if dim == 0 {
        return 0;
    }
    let mut plan = u32::from(dim) + u32::from(sampler & ARRAY != 0);
    if sampler == BUFFER {
        plan |= 512;
    } else if sampler & MULTISAMPLE == 0 {
        plan |= 256;
    }
    if index == 0 {
        plan |= 1024;
    }
    let opcode = if plan & 256 != 0 { 103 } else { 104 };
    plan | (opcode << 16)
}

// A nonnegative result names the children that must themselves be proven
// non-NaN. Unknown limits arrive as NaN.
#[unsafe(no_mangle)]
pub extern "C" fn feo_ryu_spv_proof(instruction: u32, lo: u32, hi: u32) -> i32 {
    match instruction {
        49 | 51 => 0, // S32/U32 to FP32
        42 => 6,      // ConditionalSelect, both alternatives
        op if op >> 16 == 1 => match op & 0xffff {
            1 | 28 | 67 | 98 | 103 | 119 => 1, // abs, ceil, floor, negate, round, truncate
            89 | 92 => 3,                      // max, min
            29 => {
                let (lo, hi) = (f32::from_bits(lo), f32::from_bits(hi));
                if lo.is_finite() && hi.is_finite() && lo <= hi {
                    0
                } else {
                    7
                }
            }
            _ => -1,
        },
        _ => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(mut order: u64) -> Vec<u8> {
        let mut result = Vec::new();
        while order != 0 {
            result.push((order & 15) as u8);
            order >>= 4;
        }
        result
    }

    #[test]
    fn source_and_operand_orders() {
        // The hardware input and Khronos operand streams differ even on valid
        // combinations with the same number of arguments.
        let plan = sample(3 | SHADOW, GRADIENTS | OFFSET | LOD_BIAS, true).unwrap();
        assert_eq!(slots(plan.sources), [DREF, DX, DY, OFFSET_0, BIAS]);
        assert_eq!(slots(plan.constant_order.into()), [BIAS, DX, DY, OFFSET_0]);
        assert_eq!(plan.constant_mask, 1 | 4 | 8);
        assert_eq!(plan.dynamic_mask, 1 | 4 | 16);
        assert_eq!((plan.opcode, plan.extra), (89, DREF));

        let plan = sample(3, OFFSETS | GATHER, true).unwrap();
        assert_eq!(slots(plan.sources), [6, 7, 8, 9, COMPONENT]);
        assert_eq!(slots(plan.constant_order.into()), [QUAD]);
        assert_eq!((plan.constant_mask, plan.dynamic_mask), (32, 16));
        assert_eq!(plan.dynamic_order, 0);
        assert_ne!(plan.actions & SPLIT_GATHER, 0);
        assert_eq!((plan.opcode, plan.extra), (96, COMPONENT));

        for (flags, arg) in [(0, ZERO), (LOD_BIAS, BIAS)] {
            let plan = sample(3, flags, false).unwrap();
            assert_eq!(slots(plan.sources), [arg]);
            assert_eq!(slots(plan.constant_order.into()), [arg]);
            assert_eq!((plan.opcode, plan.constant_mask), (88, 2));
        }
    }

    #[test]
    fn all_sample_variants_reference_initialized_slots() {
        let mut variants = 0;
        for kind in 1..=5 {
            for attributes in 0..8 {
                for flags in 0..128 {
                    for fragment in [false, true] {
                        let sampler = kind | (attributes << 8);
                        let plan = sample(sampler, flags << 1, fragment).unwrap();
                        assert!((1..=3).contains(&plan.dimensions));
                        assert!((1..=4).contains(&plan.width));
                        let src = slots(plan.sources);
                        if plan.extra != 0 {
                            assert!(src.contains(&plan.extra));
                        }
                        for (mask, order) in [
                            (plan.constant_mask, plan.constant_order),
                            (plan.dynamic_mask, plan.dynamic_order),
                        ] {
                            let operands = slots(order.into());
                            assert!(operands.len() <= 6);
                            for id in operands {
                                if id == QUAD {
                                    assert!((6..=9).all(|id| src.contains(&id)));
                                } else {
                                    assert!(src.contains(&id));
                                }
                            }
                            assert!(mask < 128);
                        }
                        variants += 1;
                    }
                }
            }
        }
        assert_eq!(variants, 10_240);
    }

    #[test]
    fn dimensions_cache_and_depth_limits() {
        assert_eq!(sample(3, 0, true).unwrap().cache_tag, 0);
        assert_eq!(sample(3, 0, false).unwrap().cache_tag, 2);
        assert_eq!(sample(3 | ARRAY, 0, true).unwrap().cache_tag, 0x13);
        let wrapped = sample(BUFFER, INTEGER | ROW_WRAP, true).unwrap();
        assert_eq!(wrapped.actions, VECTOR | BIAS_BUFFER | WRAP);
        assert_eq!(wrapped.opcode, 95);
        for face in 0..256 {
            assert_eq!(feo_ryu_spv_query(0, face, 1), (107 << 16) | 1);
            if face == 3 {
                assert_eq!(feo_ryu_spv_query(0, face, 0), (106 << 16) | 1);
                continue;
            }
            assert_eq!(
                feo_ryu_spv_query(5 | ARRAY, face, 0),
                (103 << 16) | 259 | (u32::from(face == 0) << 10)
            );
            assert_eq!(
                feo_ryu_spv_query(3 | MULTISAMPLE, face, 0),
                (104 << 16) | 2 | (u32::from(face == 0) << 10)
            );
            assert_eq!(
                feo_ryu_spv_query(BUFFER, face, 0),
                (104 << 16) | 513 | (u32::from(face == 0) << 10)
            );
            let lo = (face as f32 - 90.0).to_bits();
            let hi = (90.0 - face as f32).to_bits();
            let clamp = 0x1_001d;
            assert_eq!(
                feo_ryu_spv_proof(clamp, lo, hi),
                if face <= 90 { 0 } else { 7 }
            );
            assert_eq!(feo_ryu_spv_proof(clamp, lo, f32::NAN.to_bits()), 7);
            assert_eq!(feo_ryu_spv_proof(clamp, lo, f32::INFINITY.to_bits()), 7);
        }
        assert_eq!(feo_ryu_spv_proof(0x1_0001, 0, 0), 1);
        assert_eq!(feo_ryu_spv_proof(42, 0, 0), 6);
        assert_eq!(feo_ryu_spv_proof(0x2_0001, 0, 0), -1);
    }

    #[test]
    fn malformed_sampler_and_abi_do_not_write() {
        let mut out = sample(3, 0, true).unwrap();
        let original = out;
        let bytes = size_of::<SamplePlan>() as i32;
        // SAFETY: output storage is live and exclusively writable. The
        // intentionally null pointer must fail before any dereference.
        unsafe {
            assert_eq!(feo_ryu_spv_sample(3, 0, 0, std::ptr::null_mut(), bytes), -1);
            assert_eq!(feo_ryu_spv_sample(3, 0, 0, &mut out, bytes - 1), -1);
            for kind in 6..=255 {
                assert_eq!(feo_ryu_spv_sample(kind, 0, 0, &mut out, bytes), 0);
                assert_eq!(feo_ryu_spv_query(kind, 0, 0), 0);
            }
        }
        assert_eq!(out, original);
    }
}
