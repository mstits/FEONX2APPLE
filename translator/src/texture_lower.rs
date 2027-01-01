// SPDX-License-Identifier: MIT
//! Batch texture operand layout and lowering plans, adapted from
//! Ryujinx.Graphics.Shader Translation/Transforms/TexturePass.cs.
//! Copyright (c) Ryujinx Team and Contributors.

// Pinned SamplerType and TextureFlags values.
const ARRAY: u32 = 1 << 8;
const MULTISAMPLE: u32 = 1 << 9;
const SHADOW: u32 = 1 << 10;
const BINDLESS: u32 = 1;
const GATHER: u32 = 2;
const DERIVATIVES: u32 = 4;
const INTEGER: u32 = 8;
const LOD_BIAS: u32 = 16;
const LOD_LEVEL: u32 = 32;
const OFFSET: u32 = 64;
const OFFSETS: u32 = 128;

// Resource and host facts supplied by the managed bridge.
const INDEXED: u32 = 1;
const SAMPLER_INDEXED: u32 = 2;
const SEPARATE: u32 = 4;
const UNNORMALIZED: u32 = 8;
const GATHER_OFFSETS: u32 = 16;
const RUNTIME_OFFSET: u32 = 32;
const FRAGMENT: u32 = 64;

const TEXEL: u32 = 1;
const BASE: u32 = 2;
const ZERO_LOD: u32 = 3;
const QUERY_LOD: u32 = 4;
const SPLIT: u32 = 5;

#[repr(C)]
#[derive(Default, Copy, Clone)]
pub struct Sample {
    pub(crate) ty: u32,
    pub(crate) flags: u32,
    pub(crate) index: u32,
    pub(crate) sources: u32,
    pub(crate) dests: u32,
    pub(crate) constants: u32,
    pub(crate) facts: u32,
    pub(crate) precision: u32,
    pub(crate) format: u32,
    pub(crate) plan: Plan,
}

#[repr(C)]
#[derive(Default, Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) dims: u32,
    pub(crate) handles: u32,
    pub(crate) normalize: u32,
    pub(crate) bias: u32,
    pub(crate) bias_scale: u32,
    pub(crate) snorm: u32,
    pub(crate) mode: u32,
    pub(crate) first: u32,
    pub(crate) remove: u32,
    pub(crate) offsets: u32,
    pub(crate) replay: u32,
}

// Preserve the exception category from the pinned IR walker when a
// malformed instruction reaches lowering. These follow the five modes.
#[derive(Debug)]
#[repr(u32)]
pub(crate) enum Fault {
    Sampler = 6,
    Bounds,
    Overflow,
    Missing,
}

pub(crate) fn lower(s: &Sample) -> Result<Plan, Fault> {
    let flag = |f| s.flags & f != 0;
    let has = |f| s.facts & f != 0;
    let base = s.ty & 255;
    let dims = match base {
        1 | 2 => 1,
        3 => 2,
        4 | 5 => 3,
        _ => 0,
    };
    let axes = if base == 5 { 2 } else { dims };
    let mut p = Plan {
        dims,
        handles: u32::from(flag(BINDLESS) || has(INDEXED)) + u32::from(has(SAMPLER_INDEXED)),
        ..Plan::default()
    };

    let normalize = has(UNNORMALIZED) && !flag(INTEGER | BINDLESS) && !has(INDEXED);
    let bias = flag(GATHER) && s.precision != 0;
    if axes == 0 && (normalize || bias) {
        return Err(Fault::Sampler);
    }
    if normalize {
        p.normalize = axes;
    }
    if bias {
        p.bias = axes;
        // The managed shift uses a signed int and masks the count to five bits.
        p.bias_scale = (1i32.wrapping_shl(s.precision.wrapping_add(1)) as f32).to_bits();
    }
    // The accessor supplies an actual format only for unsupported SNORM buffers.
    if s.ty == 2 && !flag(BINDLESS) {
        p.snorm = match s.format {
            2 | 14 | 26 => (1f32 / 127.).to_bits(),
            7 | 19 | 31 => (1f32 / 32767.).to_bits(),
            _ => 0,
        };
    }

    // SPIRV-Cross cannot pass a runtime sampled image to its ConstOffsets helper.
    let force = flag(OFFSETS) && (!has(GATHER_OFFSETS) || has(SEPARATE));
    if !force && (!flag(OFFSET | OFFSETS) || has(RUNTIME_OFFSET)) {
        return Ok(p);
    }
    let shadow = s.ty & SHADOW != 0;
    let first = p.handles
        + dims
        + u32::from(s.ty & ARRAY != 0)
        + u32::from(shadow)
        + u32::from(flag(DERIVATIVES)) * dims * 2
        + u32::from(s.ty & MULTISAMPLE != 0 || flag(LOD_LEVEL));
    let remove = if flag(OFFSETS) { dims * 4 } else { dims };
    // At most two handles, three coordinates, array, shadow, six derivatives,
    // one level/sample and twelve offsets. One word covers the whole range.
    if dims == 0 {
        return Err(Fault::Sampler);
    }
    if remove > s.sources {
        return Err(Fault::Overflow);
    }
    if first + remove > s.sources {
        return Err(Fault::Bounds);
    }
    let mask = ((1u32 << remove) - 1) << first;
    if !force && s.constants & mask == mask {
        return Ok(p);
    }
    let tail = u32::from(flag(LOD_BIAS)) + u32::from(flag(GATHER) && !shadow);
    match (first + remove + tail).cmp(&s.sources) {
        std::cmp::Ordering::Greater => return Err(Fault::Bounds),
        std::cmp::Ordering::Less => return Err(Fault::Missing),
        std::cmp::Ordering::Equal => {}
    }
    p.first = first;
    p.remove = remove;
    p.offsets = 1;
    p.mode = if flag(GATHER) && flag(OFFSETS) {
        let components = s.index & 15;
        let count = components.count_ones();
        if count > s.dests {
            return Err(Fault::Bounds);
        }
        // Low nibble first, one-based offsets relative to the first offset.
        // Inserting each new gather before the last reverses the samples.
        // The original walker visits every one except the last insertion.
        p.offsets = 0;
        for i in (0..4).rev() {
            if components & (1 << i) != 0 {
                p.offsets = (p.offsets << 4) | (1 + i * dims);
            }
        }
        p.replay = count.saturating_sub(1);
        SPLIT
    } else if flag(INTEGER) {
        TEXEL
    } else if flag(GATHER) {
        BASE
    } else if has(FRAGMENT) {
        QUERY_LOD
    } else {
        ZERO_LOD
    };
    Ok(p)
}

/// Return the number of samples requiring an edit. For a malformed sample,
/// return the bitwise complement of its index and store the fault in mode.
/// A null pointer or nonpositive count returns -1 without writing.
/// The caller can skip a second walk when the whole batch is unchanged.
///
/// # Safety
/// The caller lends an exclusive, initialized, aligned array of `count`
/// consecutive Sample records until the synchronous call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_texture_lower(samples: *mut Sample, count: i32) -> i32 {
    if samples.is_null() || count <= 0 {
        return -1;
    }
    let mut changed = 0;
    // SAFETY: The caller pins this disjoint array for the duration of the call.
    let samples = unsafe { std::slice::from_raw_parts_mut(samples, count as usize) };
    for (i, sample) in samples.iter_mut().enumerate() {
        let plan = match lower(sample) {
            Ok(plan) => plan,
            Err(fault) => {
                sample.plan.mode = fault as u32;
                return !(i as i32);
            }
        };
        changed += i32::from(plan.normalize | plan.bias | plan.snorm | plan.mode != 0);
        sample.plan = plan;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rows: &mut [Sample]) -> i32 {
        // SAFETY: This slice provides all records for the synchronous call.
        unsafe { feo_ryu_texture_lower(rows.as_mut_ptr(), rows.len() as i32) }
    }

    #[test]
    fn offset_layout_and_split_order() {
        assert_eq!(size_of::<Sample>(), 80);
        assert_eq!(size_of::<Plan>(), 44);
        let mut rows = Vec::new();
        let mut expected = Vec::new();
        let mut state = 17u32;
        for seed in 0..2048 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let bit = |n: u32| state.rotate_left(12) & (1u32 << n) != 0;
            let (mut ty, dims) = [(1, 1), (3, 2), (4, 3), (5, 3)][seed % 4];
            let mut flags = if bit(0) { OFFSETS | GATHER } else { OFFSET };
            let mut facts = 0;
            // Build the source list in emitter order, recording the offset
            // positions independently of the layout calculation in lower().
            let mut args = Vec::new();
            if bit(1) {
                flags |= BINDLESS;
                args.push("handle");
            } else {
                if bit(2) {
                    facts |= INDEXED;
                    args.push("texture");
                }
                if bit(3) {
                    facts |= SEPARATE;
                    if bit(4) {
                        facts |= SAMPLER_INDEXED;
                        args.push("sampler");
                    }
                }
            }
            let handles = args.len() as u32;
            args.extend(vec!["coord"; dims]);
            if bit(5) {
                ty |= ARRAY;
                args.push("layer");
            }
            if bit(6) {
                ty |= SHADOW;
                args.push("compare");
            }
            if bit(7) {
                flags |= DERIVATIVES;
                args.extend(vec!["derivatives"; dims * 2]);
            }
            if bit(8) {
                ty |= MULTISAMPLE;
                args.push("sample");
            } else if bit(9) {
                flags |= LOD_LEVEL;
                args.push("lod");
            }
            if bit(10) {
                flags |= GATHER;
            }
            if bit(11) {
                flags |= INTEGER;
            }
            let first = args.len() as u32;
            let remove = if bit(0) { dims * 4 } else { dims };
            args.extend(vec!["offset"; remove]);
            if bit(12) {
                flags |= LOD_BIAS;
                args.push("bias");
            }
            if flags & GATHER != 0 && ty & SHADOW == 0 {
                args.push("channel");
            }
            if bit(13) {
                facts |= RUNTIME_OFFSET;
            }
            if bit(14) {
                facts |= GATHER_OFFSETS;
            }
            if bit(15) {
                facts |= FRAGMENT;
            }
            let index = 1 + (state >> 16) % 15;
            let constants = if bit(16) { u32::MAX } else { !(1 << first) };
            let row = Sample {
                ty,
                flags,
                index,
                sources: args.len() as u32,
                dests: index.count_ones(),
                constants,
                facts,
                ..Sample::default()
            };
            let forced = bit(0) && (!bit(14) || facts & SEPARATE != 0);
            let mode = if !forced && (bit(13) || bit(16)) {
                0
            } else if bit(0) {
                SPLIT
            } else if bit(11) {
                TEXEL
            } else if bit(10) {
                BASE
            } else if bit(15) {
                QUERY_LOD
            } else {
                ZERO_LOD
            };
            expected.push((mode, handles, first, remove as u32, dims as u32));
            rows.push(row);
        }
        let edits = expected.iter().filter(|e| e.0 != 0).count() as i32;
        assert_eq!(run(&mut rows), edits);
        for (s, (mode, handles, first, remove, dims)) in rows.iter().zip(expected) {
            let p = s.plan;
            assert_eq!((p.mode, p.handles, p.dims), (mode, handles, dims));
            if mode == 0 {
                assert_eq!((p.remove, p.offsets, p.replay), (0, 0, 0));
                continue;
            }
            assert_eq!((p.first, p.remove), (first, remove));
            if mode == SPLIT {
                let mut schedule = p.offsets;
                for component in 0..4 {
                    if s.index & (1 << component) != 0 {
                        assert_eq!(schedule & 15, component * dims + 1);
                        schedule >>= 4;
                    }
                }
                assert_eq!(schedule, 0);
                assert_eq!(p.replay + 1, s.dests);
            } else {
                assert_eq!((p.offsets, p.replay), (1, 0));
            }
        }
    }

    #[test]
    fn coordinates_snorm_and_bias_bits() {
        for format in 0..40 {
            let mut sample = Sample {
                ty: 2,
                format,
                ..Sample::default()
            };
            let expected = match format {
                2 | 14 | 26 => 0x3c010204,
                7 | 19 | 31 => 0x38000100,
                _ => 0,
            };
            assert_eq!(lower(&sample).unwrap().snorm, expected);
            sample.flags = BINDLESS;
            assert_eq!(lower(&sample).unwrap().snorm, 0);
        }
        for precision in 0..96 {
            let mut sample = Sample {
                ty: 5 | ARRAY,
                flags: GATHER,
                facts: UNNORMALIZED,
                precision,
                ..Sample::default()
            };
            let p = lower(&sample).unwrap();
            assert_eq!(p.normalize, 2);
            assert_eq!(p.bias, if precision == 0 { 0 } else { 2 });
            let power = (precision + 1) % 32;
            let expected = if precision == 0 {
                0.
            } else if power == 31 {
                -2147483648f32
            } else {
                (1u32 << power) as f32
            };
            assert_eq!(p.bias_scale, expected.to_bits());
            sample.facts |= INDEXED;
            assert_eq!(lower(&sample).unwrap().normalize, 0);
        }
    }

    #[test]
    fn empty_invalid_and_unchanged_batches() {
        assert_eq!(run(&mut []), -1);
        // SAFETY: The null guard runs before constructing a slice.
        assert_eq!(
            unsafe { feo_ryu_texture_lower(std::ptr::null_mut(), 1) },
            -1
        );
        let s = Sample {
            ty: 3,
            sources: 4,
            flags: OFFSET,
            facts: RUNTIME_OFFSET,
            ..Sample::default()
        };
        assert_eq!(run(&mut [s; 384]), 0);
        let mut malformed = [
            s,
            Sample {
                sources: 1,
                facts: 0,
                ..s
            },
            s,
        ];
        assert_eq!(run(&mut malformed), !1);
        assert_eq!(malformed[1].plan.mode, Fault::Overflow as u32);
        let mut empty_mask = [Sample {
            sources: 11,
            flags: OFFSETS | GATHER,
            ..s
        }];
        assert_eq!(run(&mut empty_mask), 1);
        let p = empty_mask[0].plan;
        assert_eq!((p.mode, p.replay, p.offsets), (SPLIT, 0, 0));
        assert_eq!(
            run(&mut [Sample {
                sources: 3,
                facts: 0,
                ..s
            }]),
            -1
        );
        assert_eq!(
            run(&mut [Sample {
                sources: 11,
                flags: OFFSETS | GATHER,
                index: 15,
                dests: 3,
                ..s
            }]),
            -1
        );
        assert_eq!(
            run(&mut [Sample {
                ty: 0,
                facts: UNNORMALIZED,
                ..s
            }]),
            -1
        );
    }
}
