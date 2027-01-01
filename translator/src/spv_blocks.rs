// SPDX-License-Identifier: MIT
//! SPIR-V per-vertex blocks, indexed input interpolation and structured
//! control flow. Derived from Ryujinx CodeGen/Spirv/Declarations.cs and
//! SpirvGenerator.cs, copyright (c) Ryujinx Team and Contributors and
//! copyright (c) 2026 seedds.
use std::slice;

const VERTEX: i32 = 1;
const CONTROL: i32 = 2;
const GEOMETRY: i32 = 4;
const INPUT: i32 = 1;
const OUTPUT: i32 = 3;

// The state already collected for feo_ryu_spv_interface. Reuse the same
// call-site values without gathering stage and host capabilities twice.
#[repr(C)]
#[derive(Default)]
pub struct Interface {
    pub(crate) stage: i32,
    pub(crate) dual_source: i32,
    pub(crate) indexed: i32,
    pub(crate) vertices: i32,
    pub(crate) threads: i32,
    pub(crate) passthrough: i32,
    pub(crate) host_passthrough: i32,
    pub(crate) reduced_precision: i32,
    pub(crate) passthrough_mask: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VertexBlock {
    pub(crate) storage: i32,
    pub(crate) array: i32,
    pub(crate) length: i32,
    pub(crate) invariant: i32,
    pub(crate) passthrough: i32,
    // SPIR-V BuiltIn and Ryujinx IoVariable for each gl_PerVertex member.
    // An invalid variable suppresses transform feedback for that member.
    pub(crate) members: [[i32; 2]; 4],
}

pub(crate) fn vertices(state: &Interface, blocks: &mut [VertexBlock; 2]) -> i32 {
    if !(VERTEX..=GEOMETRY).contains(&state.stage) {
        return 0;
    }
    let invariant = i32::from(state.reduced_precision != 0);
    let geometry = state.stage == GEOMETRY;
    let output = usize::from(state.stage != VERTEX);
    if output != 0 {
        blocks[0] = VertexBlock {
            storage: INPUT,
            array: 1,
            length: if geometry { state.vertices } else { 32 },
            invariant,
            passthrough: i32::from(
                geometry && state.passthrough != 0 && state.host_passthrough != 0,
            ),
            members: [[0, 0], [1, 0], [3, 0], [4, 0]],
        };
    }
    blocks[output] = VertexBlock {
        storage: OUTPUT,
        array: i32::from(state.stage == CONTROL),
        length: state.threads,
        invariant,
        passthrough: 0,
        // Position, PointSize and ClipDistance support feedback. CullDistance
        // is still declared as a built-in, but never gets Xfb decorations.
        members: [[0, 23], [1, 22], [3, 5], [4, 0]],
    };
    output as i32 + 1
}

/// # Safety
/// The managed caller supplies one readable interface and two writable,
/// nonoverlapping block records. Both records have a fixed 32-bit word ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_vertices(
    state: *const Interface,
    size: i32,
    first: *mut [VertexBlock; 2],
    stride: i32,
) -> i32 {
    if size != size_of::<Interface>() as i32
        || stride != size_of::<VertexBlock>() as i32
        || state.is_null()
        || first.is_null()
    {
        return -1;
    }
    let mut blocks = [VertexBlock::default(); 2];
    let count = vertices(unsafe { &*state }, &mut blocks);
    unsafe { first.write(blocks) };
    count
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Imap {
    pub(crate) lanes: [u8; 4],
    pub(crate) first: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Interpolation {
    pub(crate) decoration: i32,
    pub(crate) mixed: i32,
}

pub(crate) fn interpolation(imap: Imap) -> Interpolation {
    let mixed = imap.first != 0
        && imap
            .lanes
            .iter()
            .any(|&mode| mode != 0 && i32::from(mode) != imap.first);
    Interpolation {
        decoration: match imap.first {
            1 => 14, // Constant -> Flat.
            3 => 13, // ScreenLinear -> NoPerspective.
            _ => 0,
        },
        mixed: i32::from(mixed),
    }
}

/// # Safety
/// The input and output are disjoint contiguous arrays of count elements.
/// ImapPixelType is the explicit eight-byte record installed by ryu_header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spv_interpolation(
    input: *const Imap,
    output: *mut Interpolation,
    count: i32,
    stride: i32,
) -> i32 {
    if stride != size_of::<Imap>() as i32 || count < 0 || input.is_null() || output.is_null() {
        return -1;
    }
    let input = unsafe { slice::from_raw_parts(input, count as usize) };
    for (i, &imap) in input.iter().enumerate() {
        unsafe { output.add(i).write(interpolation(imap)) };
    }
    0
}

const _: () = {
    assert!(size_of::<Interface>() == 36);
    assert!(size_of::<VertexBlock>() == 52);
    assert!(size_of::<Imap>() == 8);
    assert!(size_of::<Interpolation>() == 8);
};

// The generator consumes one action per visitor event. Parent re-entry is
// independent of the branch itself, e.g. after an early return from an if.
const DO_WHILE: i32 = 0;
const IF: i32 = 1;
const ELSE: i32 = 2;
const ELSE_IF: i32 = 3;
const DISCARD: i32 = 57;
const BREAK: i32 = 86;
const CONTINUE: i32 = 87;
const RETURN: i32 = 102;

pub(crate) const SELECT_PARENT: i32 = 1;
pub(crate) const SELECT_ELSE: i32 = 2;
const REJECT: i32 = 3;
pub(crate) const LOOP_START: i32 = 4;
const LOOP_BACK: i32 = 5;
const MERGE: i32 = 6;
const RETURN_VOID: i32 = 7;
const REENTER: i32 = 8;

// A leaf call with no allocations, locks or managed callbacks. Keep the
// exact instruction discriminant, including any FP flags on malformed IR.
#[unsafe(no_mangle)]
pub extern "C" fn feo_ryu_spv_flow(event: i32, kind: i32, next: i32, tail: i32) -> i32 {
    match event {
        0 => match kind {
            IF if next == ELSE => SELECT_ELSE,
            IF => SELECT_PARENT,
            ELSE_IF => REJECT,
            DO_WHILE => LOOP_START,
            _ => 0,
        },
        1 => {
            let jump = if kind == DO_WHILE {
                LOOP_BACK
            } else if matches!(tail, DISCARD | BREAK | CONTINUE | RETURN) {
                0
            } else {
                MERGE
            };
            jump | if next == ELSE { 0 } else { REENTER }
        }
        2 if !matches!(tail, DISCARD | RETURN) => RETURN_VOID,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertex_stage_order_widths_and_decorations() {
        for stage in 0..6 {
            for seed in 0..256 {
                let state = Interface {
                    stage,
                    vertices: [1, 2, 4, 3, 6][seed as usize % 5],
                    threads: seed / 8,
                    passthrough: seed & 1,
                    host_passthrough: (seed >> 1) & 1,
                    reduced_precision: (seed >> 2) & 1,
                    ..Default::default()
                };
                let mut blocks = [VertexBlock::default(); 2];
                let n = unsafe { feo_ryu_spv_vertices(&state, 36, &mut blocks, 52) };
                assert_eq!(n, [0, 1, 2, 2, 2, 0][stage as usize]);
                for (i, b) in blocks[..n as usize].iter().enumerate() {
                    let input = n == 2 && i == 0;
                    assert_eq!(b.storage, if input { 1 } else { 3 });
                    assert_eq!(b.invariant != 0, seed & 4 != 0);
                    assert_eq!(b.passthrough != 0, input && stage == 4 && seed & 3 == 3);
                    assert_eq!(b.array != 0, input || stage == 2);
                    if input {
                        assert_eq!(b.length, if stage == 4 { state.vertices } else { 32 });
                    } else if stage == 2 {
                        assert_eq!(b.length, state.threads);
                    }
                    assert_eq!(b.members.map(|m| m[0]), [0, 1, 3, 4]);
                    assert_eq!(
                        b.members.map(|m| m[1]),
                        if input { [0; 4] } else { [23, 22, 5, 0] }
                    );
                }
            }
        }
    }

    #[test]
    fn every_fragment_qualifier_and_mixed_component_warning() {
        let rows: [Imap; 256] = std::array::from_fn(|i| {
            let lanes = std::array::from_fn(|j| ((i >> (2 * j)) & 3) as u8);
            let first = lanes.into_iter().find(|&mode| mode != 0).unwrap_or(0);
            Imap {
                lanes,
                first: first.into(),
            }
        });
        let mut out = [Interpolation::default(); 256];
        let rc = unsafe { feo_ryu_spv_interpolation(rows.as_ptr(), out.as_mut_ptr(), 256, 8) };
        assert_eq!(rc, 0);
        for (row, plan) in rows.iter().zip(out) {
            let modes = row.lanes.iter().fold(0u32, |set, i| set | (1 << i)) & !1;
            assert_eq!(plan.mixed != 0, modes.count_ones() > 1);
            assert_eq!(plan.decoration, [0, 14, 0, 13][row.first as usize]);
        }
    }

    #[test]
    fn branches_and_function_terminators_preserve_exact_opcodes() {
        for kind in 0..6 {
            for next in 0..6 {
                let has_else = next == 2;
                let enter = feo_ryu_spv_flow(0, kind, next, 0);
                assert_eq!(
                    enter,
                    [4, if has_else { 2 } else { 1 }, 0, 3, 0, 0][kind as usize]
                );
                for op in (0..150).chain([0x1_0039, 0x2_0066]) {
                    let leave = feo_ryu_spv_flow(1, kind, next, op);
                    assert_eq!(leave & REENTER != 0, !has_else);
                    let falls_through = !matches!(op, 57 | 86 | 87 | 102);
                    assert_eq!(leave & !REENTER == LOOP_BACK, kind == 0);
                    assert_eq!(leave & !REENTER == MERGE, kind != 0 && falls_through);
                    let ret = feo_ryu_spv_flow(2, kind, next, op);
                    assert_eq!(ret == RETURN_VOID, op != 57 && op != 102);
                }
            }
        }
    }

    #[test]
    fn reject_incorrect_abi_before_any_write() {
        let state = Interface {
            stage: VERTEX,
            ..Default::default()
        };
        let mut blocks = [VertexBlock::default(); 2];
        let mut item = Interpolation {
            decoration: 99,
            mixed: 0,
        };
        let input = Imap::default();
        unsafe {
            assert_eq!(feo_ryu_spv_vertices(&state, 32, &mut blocks, 52), -1);
            assert_eq!(feo_ryu_spv_vertices(&state, 36, &mut blocks, 48), -1);
            assert_eq!(feo_ryu_spv_interpolation(&input, &mut item, 1, 4), -1);
            assert_eq!(feo_ryu_spv_interpolation(&input, &mut item, -1, 8), -1);
        }
        assert_eq!(blocks, [VertexBlock::default(); 2]);
        assert_eq!(item.decoration, 99);
    }
}
