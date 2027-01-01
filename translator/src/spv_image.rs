// SPDX-License-Identifier: MIT
//! Storage image instruction selection, including Metal's guarded atomics.
//! Derived from Ryujinx.Graphics.Shader/CodeGen/Spirv/Instructions.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

// IR and sampler discriminants from the pinned translator.
const LOAD: u32 = 75;
const STORE: u32 = 76;
const ATOMIC: u32 = 77;
const LOD: u32 = 80;
const BUFFER: u32 = 2;
const ARRAY: u32 = 1 << 8;
const R32_UINT: u32 = 11;
const R32_SINT: u32 = 12;
const RG32_UINT: u32 = 23;
const DISCARD: u32 = 1 << 22;
const PREDICATE_OR_TRAP: u32 = (1 << 24) | (3 << 20);

const BOOL: u8 = 2;
const FP32: u8 = 3;
const S32: u8 = 5;
const U32: u8 = 6;

// Positive opcodes emit ordinary typed instructions. Negative steps are
// operations on backend values, literal operands or block labels.
pub(crate) const TYPE: i16 = -1;
pub(crate) const IMAGE_POINTER: i16 = -2;
pub(crate) const SOURCE: i16 = -3;
pub(crate) const NON_UNIFORM: i16 = -4;
pub(crate) const VECTOR: i16 = -5;
pub(crate) const BIAS: i16 = -6;
pub(crate) const READ: i16 = -7;
pub(crate) const SWIZZLE: i16 = -8;
pub(crate) const WRITE: i16 = -9;
pub(crate) const PAD: i16 = -10;
pub(crate) const LABEL: i16 = -11;
pub(crate) const MERGE: i16 = -12;
pub(crate) const CONDITIONAL: i16 = -13;
pub(crate) const ADD_LABEL: i16 = -14;
pub(crate) const BRANCH: i16 = -15;
pub(crate) const CONSTANT: i16 = -16;
pub(crate) const COMPARE_EXCHANGE: i16 = -17;
pub(crate) const EXTRACT_LOD: i16 = -18;

// Slot zero is null. The first three slots arrive from ImageDeclaration.
pub(crate) const IMAGE: u8 = 1;
pub(crate) const IMAGE_TYPE: u8 = 2;
pub(crate) const IMAGE_PTR_TYPE: u8 = 3;
const COMPONENT: u8 = 4;
const TEXEL_PTR_TYPE: u8 = 5;
const COORD: u8 = 6;
pub(crate) const VALUE: u8 = 7;
const HIGH: u8 = 8;
const UINT: u8 = 9;
const BOOLEAN: u8 = 10;
const COORD_TYPE: u8 = 11;
const COMPARE_TYPE: u8 = 12;
const UNSIGNED: u8 = 13;
const LOADED: u8 = 14;
const EXTENT: u8 = 15;
const INSIDE: u8 = 16;
const VALID: u8 = 17;
const MERGED: u8 = 18;
const INVALID: u8 = 19;
const POINTER: u8 = 20;
const SCOPE: u8 = 21;
const ZERO: u8 = 22;
pub(crate) const RESULT: u8 = 23;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) op: i16,
    pub(crate) dst: u8,
    pub(crate) ty: u8,
    pub(crate) args: [u8; 4],
}
const _: () = assert!(size_of::<Step>() == 8);

#[derive(Clone, Copy)]
pub(crate) struct Image {
    pub(crate) operation: u32,
    pub(crate) sampler: u32,
    pub(crate) format: u32,
    pub(crate) flags: u32,
    pub(crate) scalar: u8,
    pub(crate) sources: u32,
    pub(crate) indexed: bool,
    pub(crate) metal: bool,
}

fn atomic_opcode(operation: u32, scalar: u8) -> i16 {
    match operation {
        1 if scalar == S32 => 236, // SMin
        1 => 237,                  // UMin
        2 if scalar == S32 => 238, // SMax
        2 => 239,                  // UMax
        3 => 232,                  // IIncrement
        4 => 233,                  // IDecrement
        5 => 240,                  // And
        6 => 241,                  // Or
        7 => 242,                  // Xor
        8 => 229,                  // Exchange
        9 => COMPARE_EXCHANGE,
        _ => 234, // IAdd, including the upstream unknown-op fallback
    }
}

pub(crate) fn plan(image: Image, steps: &mut [Step]) -> Result<usize, i32> {
    let lod = image.operation == LOD;
    let atomic = image.operation == ATOMIC;
    let bounded = atomic && image.metal;
    let wide = bounded && image.format == RG32_UINT;
    let discard = image.flags & DISCARD != 0;
    let mode = (image.flags >> 16) & 15;
    if bounded {
        if image.flags & PREDICATE_OR_TRAP != 0 {
            return Err(-1);
        }
        if wide && (!discard || !matches!(mode, 1 | 2) || image.sampler == BUFFER) {
            return Err(-2);
        }
        if !matches!(image.sampler, BUFFER | 3 | 4 | 259)
            || !matches!(image.format, R32_UINT | R32_SINT | RG32_UINT)
        {
            return Err(-3);
        }
    }
    let coords = match image.sampler & 255 {
        1 | BUFFER => 1,
        3 => 2,
        4 | 5 => 3,
        _ => return Err(-4),
    } + u8::from(!lod && image.sampler & ARRAY != 0);
    let mut n = 0;
    let mut emit = |op, dst, ty, args: &[u8]| {
        let mut step = Step {
            op,
            dst,
            ty,
            args: [0; 4],
        };
        step.args[..args.len()].copy_from_slice(args);
        if let Some(slot) = steps.get_mut(n) {
            *slot = step;
        }
        n += 1;
    };

    // Keep type creation and recursive source evaluation in the original
    // order. Even the first use of a constant can change every later ID.
    let scalar = image.scalar;
    if atomic {
        emit(TYPE, COMPONENT, scalar, &[]);
        emit(IMAGE_POINTER, TEXEL_PTR_TYPE, COMPONENT, &[]);
    }
    if image.indexed {
        emit(SOURCE, VALUE, S32, &[0]);
        emit(65, IMAGE, IMAGE_PTR_TYPE, &[IMAGE, VALUE]); // AccessChain
        emit(NON_UNIFORM, 0, 0, &[IMAGE]);
    }
    if !atomic && !lod {
        emit(61, IMAGE, IMAGE_TYPE, &[IMAGE]); // Load
        if image.indexed {
            emit(NON_UNIFORM, 0, 0, &[IMAGE]);
        }
    }

    let start = u8::from(image.indexed);
    let coordinate = if lod { FP32 } else { S32 };
    for lane in 0..coords {
        emit(SOURCE, VALUE + lane, coordinate, &[start + lane]);
    }
    if coords == 1 {
        if !lod {
            emit(BIAS, COORD, 0, &[VALUE]);
        }
    } else {
        emit(TYPE, COORD_TYPE, coordinate, &[]);
        emit(VECTOR, COORD_TYPE, COORD_TYPE, &[coords]);
        emit(
            80,
            COORD,
            COORD_TYPE,
            &[VALUE, HIGH, UINT, BOOLEAN][..coords as usize],
        );
    }
    let first = start + coords;
    match image.operation {
        LOD => {
            emit(TYPE, COMPONENT, FP32, &[]);
            emit(VECTOR, COORD_TYPE, COMPONENT, &[2]);
            let position = if coords == 1 { VALUE } else { COORD };
            emit(105, RESULT, COORD_TYPE, &[IMAGE, position]); // ImageQueryLod
            emit(EXTRACT_LOD, RESULT, COMPONENT, &[RESULT]);
        }
        LOAD => {
            emit(TYPE, COMPONENT, scalar, &[]);
            emit(VECTOR, COORD_TYPE, COMPONENT, &[4]);
            emit(READ, RESULT, COORD_TYPE, &[IMAGE, COORD]);
            emit(SWIZZLE, RESULT, scalar, &[RESULT]);
        }
        STORE => {
            for lane in 0..4 {
                let index = first + lane;
                if u32::from(index) < image.sources {
                    emit(SOURCE, VALUE + lane, scalar, &[index]);
                } else {
                    emit(PAD, VALUE + lane, scalar, &[]);
                }
            }
            emit(TYPE, COMPONENT, scalar, &[]);
            emit(VECTOR, COORD_TYPE, COMPONENT, &[4]);
            emit(80, RESULT, COORD_TYPE, &[VALUE, HIGH, UINT, BOOLEAN]);
            emit(WRITE, 0, 0, &[IMAGE, COORD, RESULT]);
        }
        ATOMIC => {
            emit(SOURCE, VALUE, scalar, &[first]);
            if wide {
                emit(SOURCE, HIGH, scalar, &[first + 1]);
            }
            emit(TYPE, UINT, U32, &[]);
            if bounded {
                // Compare the original coordinates (including array layer)
                // as unsigned before forming the pointer. Negative inputs
                // fail this comparison as well.
                let (mut coord_ty, mut bool_ty) = (UINT, BOOLEAN);
                if coords > 1 {
                    emit(VECTOR, COORD_TYPE, UINT, &[coords]);
                    coord_ty = COORD_TYPE;
                }
                emit(TYPE, BOOLEAN, BOOL, &[]);
                if coords > 1 {
                    emit(VECTOR, COMPARE_TYPE, BOOLEAN, &[coords]);
                    bool_ty = COMPARE_TYPE;
                }
                emit(124, UNSIGNED, coord_ty, &[COORD]); // Bitcast
                emit(61, LOADED, IMAGE_TYPE, &[IMAGE]);
                emit(104, EXTENT, coord_ty, &[LOADED]); // ImageQuerySize
                emit(176, INSIDE, bool_ty, &[UNSIGNED, EXTENT]); // ULessThan
                if coords > 1 {
                    emit(155, INSIDE, BOOLEAN, &[INSIDE]); // All
                }
                emit(LABEL, VALID, 0, &[]);
                emit(LABEL, MERGED, 0, &[]);
                let fail = if discard {
                    MERGED
                } else {
                    emit(LABEL, INVALID, 0, &[]);
                    INVALID
                };
                emit(MERGE, 0, 0, &[MERGED]);
                emit(CONDITIONAL, 0, 0, &[INSIDE, VALID, fail]);
                emit(ADD_LABEL, 0, 0, &[VALID]);
            }

            emit(CONSTANT, ZERO, UINT, &[0]);
            emit(60, POINTER, TEXEL_PTR_TYPE, &[IMAGE, COORD, ZERO]); // ImageTexelPointer
            emit(CONSTANT, SCOPE, UINT, &[1]);
            emit(CONSTANT, ZERO, UINT, &[0]);
            let opcode = atomic_opcode(mode, scalar);
            match opcode {
                COMPARE_EXCHANGE => {
                    emit(SOURCE, HIGH, scalar, &[first + 1]);
                    emit(
                        COMPARE_EXCHANGE,
                        RESULT,
                        COMPONENT,
                        &[POINTER, SCOPE, ZERO, HIGH],
                    );
                }
                232 | 233 => emit(opcode, RESULT, COMPONENT, &[POINTER, SCOPE, ZERO]),
                _ => emit(opcode, RESULT, COMPONENT, &[POINTER, SCOPE, ZERO, VALUE]),
            }
            if wide {
                // The Metal pass recognizes this consecutive low/high pair
                // as a marker for one unsigned 64-bit minimum or maximum.
                emit(opcode, RESULT, COMPONENT, &[POINTER, SCOPE, ZERO, HIGH]);
            }

            if bounded {
                emit(BRANCH, 0, 0, &[MERGED]);
                if !discard {
                    emit(ADD_LABEL, 0, 0, &[INVALID]);
                    emit(BRANCH, 0, 0, &[MERGED]);
                }
                emit(ADD_LABEL, 0, 0, &[MERGED]);
                if discard {
                    emit(CONSTANT, RESULT, COMPONENT, &[0]);
                } else {
                    emit(CONSTANT, ZERO, COMPONENT, &[0]);
                    emit(245, RESULT, COMPONENT, &[RESULT, VALID, ZERO, INVALID]); // Phi
                }
            }
        }
        _ => return Err(-5),
    }
    if n > steps.len() { Err(-5) } else { Ok(n) }
}

/// # Safety
/// The caller supplies a writable array of 48 ImageSteps, local to this
/// invocation. Source evaluation may recursively request another plan.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_spv_image(
    operation: u32,
    sampler: u32,
    format: u32,
    flags: u32,
    scalar: u32,
    sources: u32,
    features: u32,
    output: *mut Step,
    bytes: i32,
) -> i32 {
    if output.is_null() || bytes != size_of::<[Step; 48]>() as i32 {
        return -5;
    }
    let image = Image {
        operation,
        sampler,
        format,
        flags,
        scalar: scalar as u8,
        sources,
        indexed: features & 1 != 0,
        metal: features & 2 != 0,
    };
    let mut rows = [Step::default(); 48];
    match plan(image, &mut rows) {
        Ok(n) => {
            unsafe { std::ptr::copy_nonoverlapping(rows.as_ptr(), output, n) };
            n as i32
        }
        Err(status) => status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Image = Image {
        operation: ATOMIC,
        sampler: 3,
        format: R32_UINT,
        flags: 0,
        scalar: U32,
        sources: 9,
        indexed: false,
        metal: true,
    };

    #[test]
    fn atomic_routes_and_bounds() {
        for i in 0..2048 {
            let mode = (i >> 4) & 15;
            let signed = i & 1 != 0;
            let discard = i & 2 != 0;
            let indexed = i & 4 != 0;
            let metal = i & 8 != 0;
            let image = Image {
                sampler: [BUFFER, 3, ARRAY | 3, 4][(i >> 8) as usize % 4],
                scalar: if signed { S32 } else { U32 },
                format: if signed { R32_SINT } else { R32_UINT },
                flags: mode << 16 | if discard { DISCARD } else { 0 },
                indexed,
                metal,
                ..BASE
            };
            let mut steps = [Step::default(); 48];
            let n = plan(image, &mut steps).unwrap();
            let opcodes: Vec<_> = steps[..n].iter().map(|s| s.op).collect();
            let at = |op| opcodes.iter().position(|x| *x == op);
            let atomic = [
                234,
                237 - i16::from(signed),
                239 - i16::from(signed),
                232,
                233,
                240,
                241,
                242,
                229,
                COMPARE_EXCHANGE,
            ];
            let selected = atomic.get(mode as usize).copied().unwrap_or(234);
            assert!(at(60).unwrap() < at(selected).unwrap());
            assert_eq!(at(65).is_some(), indexed);
            assert_eq!(at(BIAS).is_some(), image.sampler == BUFFER);
            assert_eq!(at(245).is_some(), metal && !discard);
            assert_eq!(at(155).is_some(), metal && image.sampler != BUFFER);
            assert_eq!(at(CONDITIONAL).is_some(), metal);
            if metal {
                assert!(at(176).unwrap() < at(CONDITIONAL).unwrap());
                assert!(at(CONDITIONAL).unwrap() < at(60).unwrap());
            }
        }
    }

    #[test]
    fn wide_markers_and_unsupported_modes() {
        for i in 0..512 {
            let mode = i & 15;
            let sampler = [BUFFER, 3, ARRAY | 3, 4][(i >> 4) as usize % 4];
            let discard = i & 64 != 0;
            let flags = (mode << 16)
                | if discard { DISCARD } else { 0 }
                | (i & 128) << 13
                | (i & 256) << 16;
            let mut rows = [Step::default(); 48];
            let n = plan(
                Image {
                    sampler,
                    format: RG32_UINT,
                    flags,
                    ..BASE
                },
                &mut rows,
            );
            if i >= 128 {
                assert_eq!(n, Err(-1));
            } else if !discard || sampler == BUFFER || !matches!(mode, 1 | 2) {
                assert_eq!(n, Err(-2));
            } else {
                let marker = if mode == 1 { 237 } else { 239 };
                let pair = rows[..n.unwrap()]
                    .windows(2)
                    .find(|p| p[0].op == marker && p[1].op == marker)
                    .unwrap();
                assert_eq!(pair[0].args, [POINTER, SCOPE, ZERO, VALUE]);
                assert_eq!(pair[1].args, [POINTER, SCOPE, ZERO, HIGH]);
            }
        }
    }

    #[test]
    fn read_write_lod_lanes_and_abi_capacity() {
        let mut steps = [Step::default(); 48];
        let bytes = size_of_val(&steps) as i32;
        for i in 0..512 {
            let operation = [LOAD, STORE, LOD][i % 3];
            let sampler = [1, 2, 3, 4, 5][i % 5] | if i & 8 == 0 { 0 } else { ARRAY };
            let indexed = u32::from(i & 16 != 0 && operation != LOD);
            let coords =
                [1, 1, 2, 3, 3][i % 5] + u32::from(sampler & ARRAY != 0 && operation != LOD);
            let lanes = (i as u32 / 5) % 5;
            let inputs = indexed + coords + lanes;
            let call = |dst, size| unsafe {
                feo_ryu_spv_image(
                    operation,
                    sampler,
                    0,
                    0,
                    FP32.into(),
                    inputs,
                    indexed,
                    dst,
                    size,
                )
            };
            assert_eq!(call(std::ptr::null_mut(), bytes), -5);
            assert_eq!(call(steps.as_mut_ptr(), bytes - 1), -5);
            let n = usize::try_from(call(steps.as_mut_ptr(), bytes)).unwrap();
            let steps = &steps[..n];
            let source: Vec<_> = steps
                .iter()
                .filter(|s| s.op == SOURCE)
                .map(|s| u32::from(s.args[0]))
                .collect();
            let end = if operation == STORE {
                inputs
            } else {
                indexed + coords
            };
            assert_eq!(source, (0..end).collect::<Vec<_>>());
            let expected = match operation {
                LOAD => SWIZZLE,
                STORE => {
                    assert_eq!(
                        steps.iter().filter(|s| s.op == PAD).count(),
                        4 - lanes as usize
                    );
                    WRITE
                }
                _ => EXTRACT_LOD,
            };
            assert_eq!(steps.last().unwrap().op, expected);
        }
    }
}
