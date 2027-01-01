// SPDX-License-Identifier: MIT
//! Local IR rewrites from Ryujinx.Graphics.Shader/Translation/Transforms.
//! Copyright (c) Ryujinx Team and Contributors and 2026 nxnative contributors.
//!
//! The managed side supplies candidate operations in block order. Thread the
//! edits through those same rows in pass order: in particular, helper function
//! numbers depend on visiting all small shared stores before signed atomics,
//! and all shuffles before the first tensor instruction.
use std::slice;

const COMPUTE: i32 = 0;
const VERTEX: i32 = 1;
const FRAGMENT: i32 = 5;
const SPIRV: i32 = 1;
const SHUFFLES: i32 = 1 << 6;
const SHARED_MEMORY: i32 = 1 << 11;

// Instruction, StorageKind, and HelperFunctionName values in the pinned IR.
const DRAW_SOURCE: i32 = -1;
const ADD_FP32: i32 = 2 | (1 << 16);
const DIVIDE_FP32: i32 = 58 | (1 << 16);
const LOAD: i32 = 79;
const MIN_S32: i32 = 6;
const MAX_S32: i32 = 8;
const SHUFFLE: i32 = 107;
const SHUFFLE_XOR: i32 = 110;
const STORE: i32 = 113;
const MMA: i32 = 126;
const MATRIX_LOAD: i32 = 128;
const MATRIX_MOVE: i32 = 129;
const BROADCAST: i32 = 134;
const SWAP: i32 = 135;
const CBUF: i32 = 5;
const SHARED: i32 = 8;
const SHARED8: i32 = 9;
const SHARED16: i32 = 10;

#[repr(i32)]
pub(crate) enum Action {
    Draw = 1,
    Precise,
    Vector,
    Call,
    Quad,
    LoadLane,
    MoveLane,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Row {
    pub(crate) inst: i32,
    pub(crate) storage: i32,
    pub(crate) sources: i32,
    pub(crate) dests: i32,
    pub(crate) flags: i32,
    pub(crate) a: i32,
    pub(crate) b: i32,
    pub(crate) action: i32,
    pub(crate) next: i32,
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub(crate) stage: i32,
    pub(crate) language: i32,
    pub(crate) features: i32,
}

impl Row {
    fn helper(&mut self, name: i32, first: i32, sources: i32, results: i32) {
        self.action = Action::Call as i32;
        self.a = name;
        self.b = first;
        self.sources = sources;
        self.dests = results;
    }

    // Pack a straight-line sequence in two-bit slots, least significant
    // first. Load lane zero as the default, then select each later component
    // when its constant index equals the original dynamic expression.
    fn vector(&mut self) -> Option<usize> {
        let extra = (self.a >> 8) & 3;
        if self.storage != CBUF || self.sources < 3 || extra == 0 {
            return None;
        }
        const READ: i32 = 1;
        const EQUAL: i32 = 2;
        const SELECT: i32 = 3;
        let mut steps = READ;
        for i in 0..extra {
            steps |= (READ | EQUAL << 2 | SELECT << 4) << (2 + 6 * i);
        }
        self.a = steps;
        self.action = Action::Vector as i32;
        Some(1)
    }

    fn shuffle(&mut self, target: Target) -> Option<usize> {
        if target.features & SHUFFLES == 0 || self.sources != 3 || self.dests != 2 {
            return None;
        }
        // For a constant lane with segment mask 0x1c and clamp ending
        // in 3, every lane in the quad passes the validity check. Exclude
        // the Ampere stage-memory path and stages without Metal quad ops.
        let lane = self.a;
        let quad = target.language == SPIRV
            && matches!(target.stage, COMPUTE | FRAGMENT)
            && self.flags & 7 == 7
            && self.b & 0x1f03 == 0x1c03;
        let direct = match self.inst {
            SHUFFLE if quad && (0..=3).contains(&lane) => Some((BROADCAST, lane)),
            SHUFFLE_XOR if quad && (1..=3).contains(&lane) => Some((SWAP, lane - 1)),
            _ => None,
        };
        if let Some((inst, value)) = direct {
            self.action = Action::Quad as i32;
            self.a = inst;
            self.b = value;
        } else {
            // The four subgroup helpers follow the instruction order.
            self.helper(9 + self.inst - SHUFFLE, 0, 3, 2);
        }
        Some(4)
    }

    fn plan(&mut self, target: Target) -> Option<usize> {
        let shared = target.stage == COMPUTE && target.features & SHARED_MEMORY != 0;
        match self.inst {
            DRAW_SOURCE if target.stage == VERTEX => {
                // Cbuf packs the slot in the upper five bits, so comparing
                // the complete word index also requires slot zero.
                self.a = match self.a {
                    0x190 => 4, // BaseVertex
                    0x191 => 3, // BaseInstance
                    0x192 => 7, // DrawIndex
                    _ => return None,
                };
                self.action = Action::Draw as i32;
                Some(0)
            }
            DIVIDE_FP32
                if target.stage == FRAGMENT
                    && self.storage == ADD_FP32
                    && self.flags == 3
                    && self.a == 1f32.to_bits() as i32 =>
            {
                // Keep a constant denominator bias from rounding to zero.
                self.action = Action::Precise as i32;
                Some(0)
            }
            LOAD => self.vector(),
            STORE if shared && matches!(self.storage, SHARED8 | SHARED16) => {
                self.helper(if self.storage == SHARED8 { 7 } else { 8 }, 1, 2, 0);
                Some(2)
            }
            MAX_S32 | MIN_S32 if shared && target.language != SPIRV && self.storage == SHARED => {
                self.helper(if self.inst == MAX_S32 { 5 } else { 6 }, 1, 2, 1);
                Some(3)
            }
            SHUFFLE..=SHUFFLE_XOR => self.shuffle(target),
            MMA => {
                // Prepared HMMA inputs exclude the shared memory id. D1 is
                // the trailing out argument rather than a second IR result.
                self.helper(3, 1, 19, 2);
                Some(5)
            }
            MATRIX_LOAD | MATRIX_MOVE => {
                self.action = if self.inst == MATRIX_LOAD {
                    Action::LoadLane
                } else {
                    Action::MoveLane
                } as i32;
                Some(5)
            }
            _ => None,
        }
    }
}

pub(crate) fn plan(rows: &mut [Row], target: Target) -> i32 {
    // Walk backwards to prepend without auxiliary storage. Concatenate
    // the nonempty lists by remembering each pass's last operation.
    let mut head = [-1; 6];
    let mut tail = [-1; 6];
    for (index, row) in rows.iter_mut().enumerate().rev() {
        let Some(pass) = row.plan(target) else {
            continue;
        };
        row.next = head[pass];
        if row.next == -1 {
            tail[pass] = index as i32;
        }
        head[pass] = index as i32;
    }
    let mut first = -1;
    for (head, tail) in head.into_iter().zip(tail).rev() {
        if tail >= 0 {
            rows[tail as usize].next = first;
            first = head;
        }
    }
    first
}

/// Returns the first edit or -1 for an unchanged batch.
///
/// # Safety
/// The managed caller pins a writable, exclusive span of `count` rows
/// for the duration of this call. No references are retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_transform_passes(
    rows: *mut Row,
    count: i32,
    stage: i32,
    language: i32,
    features: i32,
) -> i32 {
    if count <= 0 || rows.is_null() {
        return -1;
    }
    let rows = unsafe { slice::from_raw_parts_mut(rows, count as usize) };
    plan(
        rows,
        Target {
            stage,
            language,
            features,
        },
    )
}

// The tail of texture_lower::Sample starting at Dims. Preserve that pass's
// ABI, including the distinction between a floating LOD of zero and a raw
// integer zero. Only samples that need arithmetic reach this emitter.
#[repr(C)]
#[derive(Default, Copy, Clone)]
pub struct TexturePlan {
    pub(crate) dims: i32,
    pub(crate) handles: i32,
    pub(crate) normalize: i32,
    pub(crate) bias: i32,
    pub(crate) bias_scale: i32,
    pub(crate) snorm: i32,
    pub(crate) mode: i32,
    pub(crate) first: i32,
    pub(crate) remove: i32,
    pub(crate) offsets: i32,
    pub(crate) replay: i32,
}

const TEXEL: i32 = 1;
const ZERO_LOD: i32 = 3;
const QUERY_LOD: i32 = 4;
const SPLIT: i32 = 5;
const INT_TO_FLOAT: i32 = 49;
const FLOAT_TO_INT: i32 = 45;
const MULTIPLY_FP32: i32 = 95 | (1 << 16);
const IS_NAN: i32 = 78;
const SELECT: i32 = 42;

// Positive opcodes are ordinary IR operations. Negative commands need a
// managed texture, its bindings, or a mutation of the linked list.
const NORMAL_SIZE: i32 = -1;
const SIZE: i32 = -2;
const SET_SOURCE: i32 = -3;
const LOD: i32 = -4;
const SET_ARG: i32 = -5;
const SAMPLE: i32 = -6;
const PREPARE: i32 = -7;
const ZERO: i32 = -1;
const ONE: i32 = -2;
const SCALE: i32 = -3;
fn source(slot: i32) -> i32 {
    -4 - slot
}

#[repr(C)]
#[derive(Default, Copy, Clone, Debug)]
pub struct Step {
    pub(crate) op: i32,
    pub(crate) a: i32,
    pub(crate) b: i32,
    pub(crate) c: i32,
}

struct Emitter<'a> {
    steps: &'a mut [std::mem::MaybeUninit<Step>],
    count: usize,
}

impl Emitter<'_> {
    fn emit(&mut self, op: i32, a: i32, b: i32, c: i32) -> i32 {
        let index = self.count;
        self.steps[index].write(Step { op, a, b, c });
        self.count += 1;
        index as i32
    }

    fn texture(&mut self, p: TexturePlan, replay: bool) {
        for axis in 0..p.normalize {
            let size = self.emit(NORMAL_SIZE, axis, 0, 0);
            let divisor = self.emit(INT_TO_FLOAT, size, 0, 0);
            let value = self.emit(DIVIDE_FP32, source(axis), divisor, 0);
            self.emit(SET_SOURCE, axis, value, 1);
        }
        for axis in 0..p.bias {
            let size = self.emit(SIZE, axis, ZERO, 0);
            let width = self.emit(INT_TO_FLOAT, size, 0, 0);
            let scaled = self.emit(MULTIPLY_FP32, width, SCALE, 0);
            let bias = self.emit(DIVIDE_FP32, ONE, scaled, 0);
            let slot = p.handles + axis;
            let value = self.emit(ADD_FP32, source(slot), bias, 0);
            self.emit(SET_SOURCE, slot, value, 0);
        }
        if replay || p.mode == 0 {
            return;
        }

        self.emit(PREPARE, 0, 0, 0);
        let mut coords = [0; 3];
        let mut sizes = [0; 3];
        for i in 0..p.dims {
            let coord = source(p.handles + i);
            // Split gathers must match the SPIR-V generator's NaN rule.
            coords[i as usize] = if p.mode == SPLIT {
                let nan = self.emit(IS_NAN, coord, 0, 0);
                self.emit(SELECT, nan, ZERO, coord)
            } else {
                coord
            };
        }
        if p.mode != TEXEL {
            let lod = if p.mode == QUERY_LOD {
                self.emit(LOD, p.handles + p.dims, 0, 0)
            } else {
                ZERO
            };
            for i in 0..p.dims {
                let level = if matches!(p.mode, QUERY_LOD | ZERO_LOD) {
                    self.emit(FLOAT_TO_INT, lod, 0, 0)
                } else {
                    ZERO
                };
                sizes[i as usize] = self.emit(SIZE, i, level, 0);
            }
        }
        let mut offsets = p.offsets;
        let mut dest = 0;
        while offsets != 0 {
            let start = p.first + (offsets & 15) - 1;
            for i in 0..p.dims {
                let delta = source(start + i);
                let coord = coords[i as usize];
                let sum = if p.mode == TEXEL {
                    self.emit(2, coord, delta, 0)
                } else {
                    let d = self.emit(INT_TO_FLOAT, delta, 0, 0);
                    let n = self.emit(INT_TO_FLOAT, sizes[i as usize], 0, 0);
                    let relative = self.emit(DIVIDE_FP32, d, n, 0);
                    self.emit(ADD_FP32, coord, relative, 0)
                };
                self.emit(SET_ARG, p.handles + i, sum, 0);
            }
            // Split gathers take W (the texel at 0,0), one destination each.
            self.emit(SAMPLE, if p.mode == SPLIT { dest } else { -1 }, 8, 0);
            dest += 1;
            offsets >>= 4;
        }
    }
}

/// Emit coordinate normalization, bias, and offset replacements. At most
/// 30 coordinate steps, 13 size/NaN steps and four 16-step samples.
///
/// # Safety
/// The caller pins the plan and a separate writable output of `capacity`
/// consecutive steps. Only the returned prefix of steps is initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_texture_steps(
    plan: *const TexturePlan,
    replay: i32,
    out: *mut std::mem::MaybeUninit<Step>,
    capacity: i32,
) -> i32 {
    if plan.is_null() || out.is_null() || capacity < 108 {
        return -1;
    }
    let p = unsafe { plan.read() };
    if !(0..=3).contains(&p.dims)
        || !(0..=p.dims).contains(&p.normalize)
        || !(0..=p.dims).contains(&p.bias)
        || !(0..=2).contains(&p.handles)
        || !(0..=5).contains(&p.mode)
        || !(0..=32).contains(&p.first)
        || !(0..=0xffff).contains(&p.offsets)
    {
        return -1;
    }
    let steps = unsafe { slice::from_raw_parts_mut(out, 108) };
    let mut emitter = Emitter { steps, count: 0 };
    emitter.texture(p, replay != 0);
    emitter.count as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_slot_bias_precision_and_component_fallback() {
        for i in 0..512 {
            let offset = 0x18f + i % 5;
            let slot = (i / 5) % 3;
            let mut draw = Row {
                inst: DRAW_SOURCE,
                a: slot << 27 | offset,
                ..Row::default()
            };
            let result = draw.plan(target(VERTEX));
            if slot == 0 && (0x190..=0x192).contains(&offset) {
                assert_eq!(result, Some(0));
                assert_eq!(draw.a, [4, 3, 7][(offset - 0x190) as usize]);
            } else {
                assert_eq!(result, None);
            }

            let mut divide = Row {
                inst: DIVIDE_FP32,
                storage: if i % 3 == 0 { MULTIPLY_FP32 } else { ADD_FP32 },
                a: 0x3f80_0000 + i % 5,
                flags: i % 4,
                ..Row::default()
            };
            assert_eq!(
                divide.plan(target(FRAGMENT)).is_some(),
                i % 3 != 0 && i % 5 == 0 && i % 4 == 3
            );

            let width = 1 + i % 4;
            let index = (i / 4) % 7 - 1;
            let mut vector = Row {
                inst: LOAD,
                storage: CBUF,
                sources: 3 + (i & 1),
                a: ((width - 1) << 8) | (i & 255) | 1024,
                ..Row::default()
            };
            if vector.plan(target(VERTEX)).is_none() {
                assert_eq!(width, 1);
                continue;
            }
            let mut lane = -1;
            let mut result = 0;
            let mut matched = false;
            while vector.a != 0 {
                match vector.a & 3 {
                    1 => lane += 1,
                    2 => matched = lane == index,
                    3 => {
                        if matched {
                            result = lane;
                        }
                    }
                    _ => panic!("invalid vector edit"),
                }
                vector.a >>= 2;
            }
            assert_eq!(lane + 1, width);
            assert_eq!(
                result,
                if (0..width).contains(&index) {
                    index
                } else {
                    0
                }
            );
        }
    }

    fn target(stage: i32) -> Target {
        Target {
            stage,
            language: SPIRV,
            features: SHARED_MEMORY | SHUFFLES,
        }
    }

    #[test]
    fn helper_order_preserves_first_use_across_blocks() {
        for i in 0..512 {
            let mut rows = [
                Row {
                    inst: MMA,
                    ..Row::default()
                },
                Row {
                    inst: SHUFFLE + i % 4,
                    sources: 3,
                    dests: 2,
                    ..Row::default()
                },
                Row {
                    inst: MIN_S32,
                    storage: SHARED,
                    ..Row::default()
                },
                Row {
                    inst: STORE,
                    storage: SHARED16,
                    ..Row::default()
                },
                Row {
                    inst: STORE,
                    storage: SHARED8,
                    ..Row::default()
                },
                Row {
                    inst: MAX_S32,
                    storage: SHARED,
                    ..Row::default()
                },
                Row {
                    inst: STORE,
                    storage: SHARED,
                    ..Row::default()
                },
            ];
            let mut t = target(COMPUTE);
            t.language = i & 1;
            if i & 2 != 0 {
                t.features &= !SHARED_MEMORY;
            }
            if i & 4 != 0 {
                t.features &= !SHUFFLES;
            }
            let mut j = plan(&mut rows, t);
            let mut actual = Vec::new();
            while j != -1 {
                let row = rows[j as usize];
                actual.push((row.a, row.b, row.sources, row.dests));
                assert!(actual.len() <= rows.len());
                j = row.next;
            }
            let mut expected = Vec::new();
            if i & 2 == 0 {
                expected.extend([(8, 1, 2, 0), (7, 1, 2, 0)]);
                if i & 1 == 0 {
                    expected.extend([(6, 1, 2, 1), (5, 1, 2, 1)]);
                }
            }
            if i & 4 == 0 {
                expected.push((9 + i % 4, 0, 3, 2));
            }
            expected.push((3, 1, 19, 2));
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn quad_segment_mask_and_lane_bounds() {
        for i in 0..1024i32 {
            let lane = i % 8 - 2;
            let mask = 0x1c03 ^ (1 << ((i / 8) % 16));
            let swap = i & 128 != 0;
            let mut row = Row {
                inst: if swap { SHUFFLE_XOR } else { SHUFFLE },
                sources: 3,
                dests: 2,
                flags: if i & 256 != 0 { 3 } else { 7 },
                a: lane,
                b: mask,
                ..Row::default()
            };
            let stage = if i & 512 == 0 { FRAGMENT } else { VERTEX };
            assert_eq!(row.plan(target(stage)), Some(4));
            let direct = i & 768 == 0
                && (mask >> 8) & 31 == 28
                && mask & 3 == 3
                && (i32::from(swap)..4).contains(&lane);
            assert_eq!(row.action == Action::Quad as i32, direct);
            if direct {
                assert_eq!(row.b, lane - i32::from(swap));
            }
        }
    }

    #[test]
    fn texture_stream_covers_all_gather_components_and_bounds() {
        for i in 0..512 {
            let dims = 1 + i % 3;
            let count = 1 + i / 3 % 4;
            let p = TexturePlan {
                dims,
                handles: i / 12 % 3,
                normalize: dims,
                bias: dims,
                mode: SPLIT,
                first: 5,
                offsets: (0..count).fold(0, |mask, axis| mask | ((1 + axis * dims) << (4 * axis))),
                ..TexturePlan::default()
            };
            let mut steps = [Step::default(); 108];
            let run = |replay, capacity, steps: &mut [Step]| unsafe {
                feo_ryu_texture_steps(&p, replay, steps.as_mut_ptr().cast(), capacity)
            };
            assert_eq!(run(0, 107, &mut steps), -1);
            assert_eq!(run(1, 108, &mut steps), dims * 10);
            let n = run(0, 108, &mut steps);
            assert!((1..=108).contains(&n));
            let generated = &steps[..n as usize];
            let samples: Vec<_> = generated
                .iter()
                .filter(|s| s.op == SAMPLE)
                .map(|s| (s.a, s.b))
                .collect();
            assert_eq!(samples, (0..count).map(|i| (i, 8)).collect::<Vec<_>>());
            assert_eq!(
                generated.iter().filter(|s| s.op == IS_NAN).count(),
                dims as usize
            );
        }
    }
}
