// SPDX-License-Identifier: MIT
//! Buffer and stage-interface planning for the Ryujinx SPIR-V generator.
//! Derived from CodeGen/Spirv/Declarations.cs and Translation/AggregateType.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! Keep declaration order intact: SPIR-V IDs, repeated decoration suppression,
//! and the order of writes to the module are observable in the shader cache.
//! All rows consist of 32-bit words, including enum discriminants.

const ARRAY: i32 = 1 << 10;
const ELEMENT: i32 = 0xff;
const VEC4_F32: i32 = (3 << 8) | 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Field {
    pub(crate) ty: i32,
    pub(crate) length: i32,
    pub(crate) layout: i32, // first field carries BufferLayout, subsequent fields use -1
    pub(crate) offset: i32,
    pub(crate) stride: i32, // -1 for scalar/vector (no ArrayStride)
}

pub(crate) fn layout(fields: &mut [Field]) {
    let mut offset = 0i32;
    let mut mask = 3;
    for field in fields {
        if field.layout != -1 {
            mask = if field.layout == 0 { 15 } else { 3 };
            offset = 0;
        }
        let scalar = match field.ty & ELEMENT {
            2 | 3 | 5 | 6 => 4, // bool, FP32, S32, U32
            4 => 8,             // FP64
            _ => 0,
        };
        let size = scalar * (1 + ((field.ty >> 8) & 3));
        let stride = (size + mask) & !mask;
        field.offset = offset;
        // A zero-length array is a trailing runtime array. Match unchecked
        // Int32 arithmetic even when a synthetic layout exceeds 2 GiB.
        let is_array = field.ty & ARRAY != 0;
        field.stride = if is_array { stride } else { -1 };
        let count = if is_array { field.length } else { 1 };
        offset = offset.wrapping_add(stride.wrapping_mul(count));
    }
}

const TESS_CONTROL: i32 = 2;
const GEOMETRY: i32 = 4;
const FRAGMENT: i32 = 5;

const COLOR: i32 = 10;
const POSITION: i32 = 23;
const USER: i32 = 38;
const PER_VERTEX: i32 = 49;

#[repr(C)]
#[derive(Default)]
pub struct Interface {
    pub(crate) stage: i32,
    pub(crate) dual_source: i32,
    pub(crate) indexed: i32,
    pub(crate) vertices: i32,
    pub(crate) threads: i32,
    pub(crate) gp_passthrough: i32,
    pub(crate) supports_passthrough: i32,
    pub(crate) reduced_precision: i32,
    pub(crate) passthrough_mask: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) action: i32,
    pub(crate) ty: i32,
    pub(crate) outer_length: i32,
    pub(crate) decorations: [[i32; 2]; 4],
}

// IoDefinition and EnumConversion.Io come directly from the translator.
// The latter is a row from the existing Rust spirv_types table.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Io {
    pub(crate) storage: i32,
    pub(crate) variable: i32,
    pub(crate) location: i32,
    pub(crate) component: i32,
    pub(crate) built_in: i32,
    pub(crate) builtin_type: i32,
    pub(crate) length: i32,
    pub(crate) vertex: i32,
    pub(crate) member: i32,
    pub(crate) custom_type: i32,
    pub(crate) mode: i32,
    pub(crate) feedback_width: i32,
    pub(crate) patch_location: i32,
    pub(crate) plan: Plan,
}

pub(crate) const SKIP: i32 = 0;
const DECLARE: i32 = 1;
pub(crate) const WRAP_ARRAY: i32 = 2;
pub(crate) const SPLIT: i32 = 3;

// Operand-bearing SPIR-V decorations use positive codes, flags use their
// negation. Zero terminates the list. LDTRAM's debug name has its own opcode.
pub(crate) const LDTRAM_NAME: i32 = -1;
const BUILT_IN: i32 = 11;
const NO_PERSPECTIVE: i32 = -13;
const FLAT: i32 = -14;
const PATCH: i32 = -15;
const INVARIANT: i32 = -18;
const LOCATION: i32 = 30;
const COMPONENT: i32 = 31;
const INDEX: i32 = 32;
const PASSTHROUGH: i32 = -5250;

fn plan_io(state: &Interface, io: &Io, first_color: Option<i32>) -> Option<Plan> {
    let fragment = state.stage == FRAGMENT;
    if !fragment && io.member >= 0 {
        return Some(Plan {
            action: SKIP,
            ..Plan::default()
        });
    }
    let output = matches!(io.storage, 3 | 4);
    let patch = matches!(io.storage, 2 | 4);
    let ty = match io.variable {
        USER | COLOR => io.custom_type,
        PER_VERTEX => VEC4_F32,
        _ => io.builtin_type,
    };
    let mut plan = Plan {
        action: DECLARE,
        ty,
        ..Plan::default()
    };
    let component = io.variable == USER && io.feedback_width == 1;
    if io.variable == USER && io.feedback_width != 0 {
        let vector = match io.feedback_width {
            2..=4 => (io.feedback_width - 1) << 8,
            _ => 0,
        };
        plan.ty = (ty & ELEMENT) | vector;
    }
    if fragment
        && !output
        && !patch
        && io.variable == USER
        && state.indexed != 0
        && !component
        && io.location == 0
    {
        // Split the indexed array into individually qualified inputs on AGX.
        plan.action = SPLIT;
        return Some(plan);
    }

    // At most four operations: e.g. Patch, Invariant, BuiltIn, Flat. Reject
    // an overfull plan instead of dropping an annotation at the ABI boundary.
    let mut slots = plan.decorations.iter_mut();
    let mut add = |code, operand| {
        *slots.next()? = [code, operand];
        Some(())
    };
    if !patch && !output && io.vertex != 0 && (TESS_CONTROL..=GEOMETRY).contains(&state.stage) {
        plan.action = WRAP_ARRAY;
        plan.outer_length = if state.stage == GEOMETRY {
            state.vertices
        } else {
            32
        };
        if state.gp_passthrough != 0 && state.supports_passthrough != 0 {
            add(PASSTHROUGH, 0)?;
        }
    } else if !patch && output && state.stage == TESS_CONTROL {
        plan.action = WRAP_ARRAY;
        plan.outer_length = state.threads;
    }

    if patch {
        add(PATCH, 0)?;
    }
    match io.variable {
        USER if patch => add(LOCATION, io.patch_location)?,
        COLOR | PER_VERTEX if patch => {}
        USER => {
            add(LOCATION, io.location)?;
            if component {
                add(COMPONENT, io.component)?;
            }
            if !output
                && state.supports_passthrough != 0
                && state.passthrough_mask & 1i32.wrapping_shl(io.location as u32) != 0
            {
                add(PASSTHROUGH, 0)?;
            }
        }
        PER_VERTEX => {
            add(LOCATION, io.location.wrapping_add(64))?;
            add(LDTRAM_NAME, io.location)?;
        }
        COLOR => {
            if let Some(first) = first_color
                && (io.location.wrapping_sub(first) as u32) < 2
            {
                add(LOCATION, first)?;
                add(INDEX, io.location.wrapping_sub(first))?;
            } else {
                add(LOCATION, io.location)?;
            }
        }
        _ => {
            if state.reduced_precision != 0 && io.variable == POSITION {
                add(INVARIANT, 0)?;
            }
            add(BUILT_IN, io.built_in)?;
        }
    }

    if fragment && !output {
        match io.variable {
            USER if io.mode == 1 => add(FLAT, 0)?,
            USER if io.mode == 3 => add(NO_PERSPECTIVE, 0)?,
            USER | COLOR => {}
            PER_VERTEX => add(FLAT, 0)?,
            _ if matches!(io.builtin_type & ELEMENT, 5 | 6) => add(FLAT, 0)?,
            _ => {}
        }
    }
    Some(plan)
}

pub(crate) fn interface(state: &Interface, rows: &mut [Io]) -> bool {
    let first_color = if state.stage == FRAGMENT && state.dual_source != 0 {
        rows.iter()
            .filter(|r| r.variable == COLOR)
            .map(|r| r.location)
            .min()
    } else {
        None
    };
    for row in rows {
        let Some(plan) = plan_io(state, row, first_color) else {
            return false;
        };
        row.plan = plan;
    }
    true
}

/// Compute offsets and array strides for one ordered group of buffers.
///
/// # Safety
/// For matching row sizes, a non-null pointer must identify `count` initialized
/// and exclusively writable field records for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_fields(rows: *mut Field, count: i32, stride: i32) -> i32 {
    if stride != size_of::<Field>() as i32 || count < 0 || !rows.is_aligned() {
        return -1;
    }
    if count == 0 {
        return 0;
    }
    if rows.is_null() {
        return -1;
    }
    // SAFETY: The caller supplies the initialized span. Counts are signed
    // 32-bit and the byte length always fits isize on the arm64 target.
    layout(unsafe { std::slice::from_raw_parts_mut(rows, count as usize) });
    0
}

/// Plan the shader's complete input and output interface in enumeration order.
///
/// # Safety
/// For matching record sizes, non-null pointers must point at an initialized
/// interface and a disjoint, exclusively writable span of `count` initialized
/// I/O rows for this call. The planner does not retain either pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_interface(
    state: *const Interface,
    bytes: i32,
    rows: *mut Io,
    count: i32,
    stride: i32,
) -> i32 {
    if bytes != size_of::<Interface>() as i32
        || state.is_null()
        || !state.is_aligned()
        || stride != size_of::<Io>() as i32
        || count < 0
        || !rows.is_aligned()
    {
        return -1;
    }
    if count == 0 {
        return 0;
    }
    if rows.is_null() {
        return -1;
    }
    // SAFETY: As above, the validated span fits isize on arm64.
    let ok = unsafe {
        interface(
            &*state,
            std::slice::from_raw_parts_mut(rows, count as usize),
        )
    };
    if ok { 0 } else { -2 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};

    #[test]
    fn abi_guards() {
        assert_eq!(
            (size_of::<Field>(), size_of::<Interface>(), size_of::<Io>()),
            (20, 36, 96)
        );
        assert_eq!(std::mem::offset_of!(Io, plan), 52);
        let state = Interface::default();
        let mut row = Io::default();
        let mut field = Field::default();
        // SAFETY: All non-null destinations are live records. Invalid sizes
        // and null spans must be rejected before reads or writes.
        unsafe {
            assert_eq!(feo_ryu_spv_fields(null_mut(), 0, 20), 0);
            assert_eq!(feo_ryu_spv_fields(null_mut(), 1, 20), -1);
            assert_eq!(feo_ryu_spv_fields(&mut field, -1, 20), -1);
            assert_eq!(feo_ryu_spv_fields(&mut field, 1, 16), -1);
            assert_eq!(feo_ryu_spv_interface(&state, 36, null_mut(), 0, 96), 0);
            assert_eq!(feo_ryu_spv_interface(null(), 36, &mut row, 1, 96), -1);
            assert_eq!(feo_ryu_spv_interface(&state, 36, null_mut(), 1, 96), -1);
            assert_eq!(feo_ryu_spv_interface(&state, 36, &mut row, -1, 96), -1);
            assert_eq!(feo_ryu_spv_interface(&state, 35, &mut row, 1, 96), -1);
            assert_eq!(feo_ryu_spv_interface(&state, 36, &mut row, 1, 95), -1);
        }
        assert_eq!(row.plan, Plan::default());
        assert_eq!((field.offset, field.stride), (0, 0));
    }

    #[test]
    fn field_layouts() {
        // The pinned generator rounds field *sizes*, not starting offsets.
        // Each batch contains a new structure, a fixed array, a runtime array
        // and a following structure with the other layout.
        for (layout, alignment) in [(0, 16i64), (1, 4)] {
            for (scalar, bytes) in [(2, 4), (3, 4), (4, 8), (5, 4), (6, 4)] {
                for lanes in 1..=4 {
                    for count in [1, 2, 3, 7, 11, 32, 257, 4096, i32::MAX] {
                        let array = scalar | ((lanes - 1) << 8) | ARRAY;
                        let make = |ty, length, layout| Field {
                            ty,
                            length,
                            layout,
                            ..Field::default()
                        };
                        let mut fields = [
                            make(6, 99, layout),
                            make(array, count, -1),
                            make(array, 0, -1),
                            make(array, 5, 1 - layout),
                        ];
                        // SAFETY: The span contains four initialized fields.
                        unsafe { assert_eq!(feo_ryu_spv_fields(fields.as_mut_ptr(), 4, 20), 0) };
                        let width = i64::from(lanes * bytes);
                        let stride = ((width + alignment - 1) / alignment) * alignment;
                        assert_eq!(fields[0].stride, -1);
                        assert_eq!(fields[1].offset, alignment as i32);
                        assert_eq!(fields[1].stride, stride as i32);
                        assert_eq!(
                            fields[2].offset,
                            (alignment + stride * i64::from(count)) as i32
                        );
                        assert_eq!(fields[2].stride, stride as i32);
                        assert_eq!(fields[3].offset, 0);
                    }
                }
            }
        }
    }

    #[test]
    fn ordered_decorations() {
        // Pinned Declarations.DeclareAll emitted 768 modules. Read OpDecorate
        // by variable ID in IoDefinitions order, encode a flag as (-code, 0),
        // append a zero word per variable and FNV-mix the 32-bit words.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut mix =
            |word: i32| hash = (hash ^ u64::from(word as u32)).wrapping_mul(0x0100_0000_01b3);
        for stage in 0..6 {
            for storage in 1..=4 {
                for mode in 0..4 {
                    for flags in 0..8 {
                        let state = Interface {
                            stage,
                            dual_source: flags & 1,
                            vertices: 3,
                            threads: 12,
                            gp_passthrough: flags & 2,
                            supports_passthrough: flags & 4,
                            reduced_precision: 1,
                            passthrough_mask: 1 << 7,
                            ..Interface::default()
                        };
                        let row = |variable, location, built_in, builtin_type, vertex| Io {
                            variable,
                            location,
                            built_in,
                            builtin_type,
                            vertex,
                            storage,
                            mode,
                            member: -1,
                            custom_type: VEC4_F32,
                            patch_location: location,
                            ..Io::default()
                        };
                        let mut rows = [
                            row(USER, 7, 0, 0, 1),
                            row(PER_VERTEX, 14, 0, 0, 0),
                            row(COLOR, 2, 0, 0, 0),
                            row(COLOR, 1, 0, 0, 0),
                            row(COLOR, 4, 0, 0, 0),
                            row(19, 0, 9, 5, 1),    // Layer
                            row(14, 0, 17, 2, 0),   // FrontFacing
                            row(21, 0, 16, 259, 1), // PointCoord
                        ];
                        // SAFETY: Local state and eight disjoint initialized rows.
                        unsafe {
                            assert_eq!(
                                feo_ryu_spv_interface(&state, 36, rows.as_mut_ptr(), 8, 96),
                                0
                            )
                        };
                        for row in rows {
                            for [code, operand] in row.plan.decorations {
                                if code != 0 && code != LDTRAM_NAME {
                                    mix(code);
                                    mix(operand);
                                }
                            }
                            mix(0);
                        }
                    }
                }
            }
        }
        assert_eq!(hash, 0x13e3_0e25_f182_f985);
    }

    #[test]
    fn split_inputs_components_and_control_point_arrays() {
        let mut state = Interface {
            stage: FRAGMENT,
            indexed: 1,
            ..Interface::default()
        };
        let mut row = Io {
            storage: 1,
            variable: USER,
            member: -1,
            vertex: 1,
            custom_type: VEC4_F32 | ARRAY,
            component: 3,
            mode: 3,
            ..Io::default()
        };
        let plan = |state: &Interface, row: &Io| plan_io(state, row, None).unwrap();
        assert_eq!(plan(&state, &row).action, SPLIT);
        row.feedback_width = 1;
        assert_eq!(
            plan(&state, &row),
            Plan {
                action: DECLARE,
                ty: 3,
                outer_length: 0,
                decorations: [[LOCATION, 0], [COMPONENT, 3], [NO_PERSPECTIVE, 0], [0, 0]]
            }
        );
        state.stage = TESS_CONTROL;
        row.storage = 3;
        for threads in 0..=32 {
            state.threads = threads;
            for width in 1..=4 {
                row.feedback_width = width;
                let p = plan(&state, &row);
                assert_eq!(
                    (p.action, p.outer_length, p.ty),
                    (WRAP_ARRAY, threads, 3 | ((width - 1) << 8))
                );
            }
        }
        row.storage = 4;
        row.patch_location = 23;
        assert_eq!(
            plan(&state, &row).decorations,
            [[PATCH, 0], [LOCATION, 23], [0; 2], [0; 2]]
        );
        state.stage = GEOMETRY;
        row.storage = 1;
        state.vertices = 6;
        state.passthrough_mask = 1;
        state.gp_passthrough = 1;
        state.supports_passthrough = 1;
        row.feedback_width = 1;
        let p = plan(&state, &row);
        assert_eq!(p.outer_length, 6);
        assert_eq!(
            p.decorations,
            [
                [PASSTHROUGH, 0],
                [LOCATION, 0],
                [COMPONENT, 3],
                [PASSTHROUGH, 0]
            ]
        );
    }
}
