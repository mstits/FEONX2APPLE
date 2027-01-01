// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shader write classification and render-pass attachment tracking. The
//! renderer supplies immutable reflection snapshots for one linked program.
use core::mem::{MaybeUninit, offset_of};

#[repr(C)]
#[derive(Clone, Copy)]
struct Binding {
    kind: u8,
    write: u8,
    _types: [MaybeUninit<u8>; 2],
    register: u16,
    _other: [MaybeUninit<u8>; 22],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Stage {
    bindings: *const Binding,
    count: i32,
    readonly: u32,
}

#[repr(C)]
struct Attachment {
    _target: [MaybeUninit<u64>; 3],
    index: i32,
    depth: u8,
    _properties: [MaybeUninit<u8>; 5],
    wrote: u8,
    reason: u8,
    image: u8,
    raster: u8,
    _rest: [MaybeUninit<u8>; 26],
}

const _: () = {
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, register) == 4);
    assert!(size_of::<Attachment>() == 64 && offset_of!(Attachment, wrote) == 34);
};

// The values come from nvn_refl.h. Read-only storage registers are omitted
// from the write mask but still count as reads for a later ordering barrier.
const SBUFP: u8 = 6;
const WRITE_KINDS: u64 =
    (1 << 4) | (1 << SBUFP) | (1 << 16) | (1 << 28) | (1 << 30) | (1 << 33) | (1 << 43) | (1 << 45);
const AUXILIARY: u64 = (1 << 2)
    | (1 << 7)
    | (1 << 8)
    | (1 << 9)
    | (1 << 10)
    | (1 << 11)
    | (1 << 14)
    | (1 << 15)
    | (1 << 18)
    | (1 << 20)
    | (1 << 23)
    | (1 << 25)
    | (1 << 27)
    | (1 << 32)
    | (1 << 34)
    | (1 << 35);

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_draw_effects(stages: *const [Stage; 6]) -> u32 {
    let mut effects = 0;
    for (i, s) in unsafe { &*stages }.iter().enumerate() {
        if s.count <= 0 {
            continue;
        }
        let stage = 1 << i.min(2);
        for b in unsafe { core::slice::from_raw_parts(s.bindings, s.count as usize) } {
            let flag = 1u64.checked_shl(u32::from(b.kind)).unwrap_or(0);
            if i != 0 && flag & AUXILIARY == 0 {
                effects |= 8;
            }
            if b.write != 0
                && flag & WRITE_KINDS != 0
                && !(b.kind == SBUFP && b.register < 32 && (s.readonly >> b.register) & 1 != 0)
            {
                effects |= stage;
                break;
            }
        }
    }
    effects
}

// A vertex barrier is sufficient only for ordinary, non-merged draws whose
// earlier vertex fetches are ordered by the Metal vertex stage. A game barrier
// can additionally order fragments. Metal cannot order a prior fragment
// against the vertex stage of a subsequent draw without splitting the pass.
#[unsafe(no_mangle)]
extern "C" fn feo_draw_barrier(writes: i32, order: i32, late: i32, merged: i32, draws: i32) -> i32 {
    if writes == 0 || (order == 0 && (draws == 0 || writes & 1 == 0)) {
        return 0;
    }
    if writes & 4 != 0 || merged != 0 || draws & 2 != 0 || (order & 2 != 0 && late != 0) {
        return -1;
    }
    if order != 0 { writes & 3 } else { 1 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_draw_written(
    targets: *mut Attachment,
    n: i32,
    pending: u32,
    raster: u32,
    image: i32,
    depth: i32,
    stencil: i32,
) -> u32 {
    let want = (raster & 255)
        | (u32::from(depth != 0) << 8)
        | (u32::from(stencil != 0) << 9)
        | (u32::from(image != 0) << 10);
    if pending & want == 0 {
        return pending;
    }
    let mut mask = 0;
    for i in 0..n {
        let t = unsafe { &mut *targets.add(i as usize) };
        let slot = if t.depth == 0 && t.index >= 0 {
            1u32.checked_shl(t.index as u32).unwrap_or(0)
        } else {
            0
        };
        let color = slot & raster != 0;
        if image != 0 {
            t.image = 1;
        }
        if color {
            t.raster = 1;
        }
        let reason = if image != 0 {
            1
        } else if color {
            2
        } else if t.depth == 1 && depth != 0 {
            4
        } else if t.depth == 2 && stencil != 0 {
            5
        } else {
            0
        };
        if reason != 0 {
            t.wrote = 1;
            t.reason = reason;
        }
        if t.wrote == 0 || t.raster == 0 {
            mask |= slot;
        }
        if t.wrote == 0 && matches!(t.depth, 1 | 2) {
            mask |= 1 << (7 + t.depth);
        }
        if t.image == 0 || t.wrote == 0 {
            mask |= 1 << 10;
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflect_writable_and_late_resources() {
        for stage in 0..6 {
            for kind in 1..48 {
                for writable in [false, true] {
                    for readonly in [false, true] {
                        let mut b = unsafe { core::mem::zeroed::<Binding>() };
                        b.kind = kind;
                        b.write = u8::from(writable);
                        b.register = 31;
                        let mut all = [Stage {
                            bindings: core::ptr::null(),
                            count: 0,
                            readonly: 0,
                        }; 6];
                        all[stage] = Stage {
                            bindings: &b,
                            count: 1,
                            readonly: if readonly { 1 << 31 } else { 0 },
                        };
                        let late = stage > 0
                            && !matches!(
                                kind,
                                2 | 7..=11 | 14 | 15 | 18 | 20 | 23 | 25 | 27 | 32 | 34 | 35
                            );
                        let written = writable
                            && matches!(kind, 4 | 6 | 16 | 28 | 30 | 33 | 43 | 45)
                            && !(kind == 6 && readonly);
                        assert_eq!(
                            unsafe { feo_draw_effects(&all) },
                            (u32::from(late) << 3) | (u32::from(written) << stage.min(2))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn barriers_and_attachment_masks() {
        for order in 0..4 {
            for draws in 0..4 {
                for writes in 0..8 {
                    for merged in 0..2 {
                        for late in 0..2 {
                            let action = feo_draw_barrier(writes, order, late, merged, draws);
                            if writes == 0 || (order == 0 && (draws == 0 || writes & 1 == 0)) {
                                assert_eq!(action, 0);
                            } else if merged != 0
                                || draws & 2 != 0
                                || writes & 4 != 0
                                || (late != 0 && order & 2 != 0)
                            {
                                assert_eq!(action, -1);
                            } else {
                                assert_eq!(action, if order != 0 { writes & 3 } else { 1 });
                            }
                        }
                    }
                }
            }
        }
        for mask in 0..2048u32 {
            let mut targets = unsafe { core::mem::zeroed::<[Attachment; 10]>() };
            for (i, t) in targets.iter_mut().enumerate() {
                t.index = if i < 8 { i as i32 } else { -1 };
                t.depth = i.saturating_sub(7) as u8;
            }
            let pending = unsafe {
                feo_draw_written(
                    targets.as_mut_ptr(),
                    10,
                    2047,
                    mask,
                    (mask >> 10) as i32,
                    (mask >> 8 & 1) as i32,
                    (mask >> 9 & 1) as i32,
                )
            };
            let image = mask & 1024 != 0;
            for (i, t) in targets.iter().enumerate() {
                assert_eq!(t.wrote != 0, image || mask & (1 << i) != 0);
                assert_eq!(t.image != 0, image);
                assert_eq!(t.raster != 0, i < 8 && mask & (1 << i) != 0);
                assert_eq!(
                    pending & (1 << i) != 0,
                    mask & (1 << i) == 0 && (i < 8 || !image)
                );
            }
            assert_eq!(pending & 1024 == 0, image);
        }
    }
}
