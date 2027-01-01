// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Persistent private buffers for indirect masks. Replay is serialized;
//! completion blocks only inspect their own submitted cursor and the atomic
//! capacity and ownership fields. The renderer tears down the strong slots
//! once outstanding submissions finish.
use super::{Indirect, Staging};
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use core::{
    ffi::{CStr, c_char},
    ptr,
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64,
        Ordering::{AcqRel, Relaxed, Release},
    },
};

const SLOTS: usize = 8;
const ICB_MAX: u32 = 262_144;
const PRIVATE: usize = 32;

#[repr(C)]
struct SparseSlot {
    indices: Id,
    jobs: Id,
    cursor: Id,
    submission: u64,
    busy: AtomicI32,
}

#[repr(C)]
struct IcbSlot {
    commands: Id,
    cursor: Id,
    submission: u64,
    capacity: u32,
    busy: AtomicI32,
}

#[repr(C)]
struct Rings {
    sparse: *mut SparseSlot,
    icb: *mut IcbSlot,
    current_sparse: *mut *mut SparseSlot,
    current_icb: *mut *mut IcbSlot,
    ib_cap: *const AtomicU64,
    jobs_cap: *const AtomicU32,
    icb_cap: *const AtomicU32,
    submission: *const u64,
    device: *const Id,
}

#[repr(C)]
struct ResourceId(u64);

const _: () = {
    assert!(size_of::<Rings>() == 72);
    assert!(size_of::<SparseSlot>() == 40 && core::mem::offset_of!(SparseSlot, busy) == 32);
    assert!(size_of::<IcbSlot>() == 32 && core::mem::offset_of!(IcbSlot, busy) == 28);
};

unsafe extern "C" {
    static feo_m6_rings: Rings;
}

unsafe extern "C-unwind" {
    fn feo_m6_wait();
    fn feo_m6_fatal(message: *const c_char, count: u64) -> !;
    fn feo_m6_install(slot: *mut Id, new: Id);
    fn feo_m6_resident();
    fn feo_m6_completion(busy: *const AtomicI32, cursor: Id, capacity: u32);
    fn feo_m6_overflow(kind: u32, capacity: u32, requested: u32, next: u32);
}

fn claim<T>(base: *mut T, flag: impl Fn(*mut T) -> *const AtomicI32, message: &CStr) -> *mut T {
    for _ in 0..2 {
        for i in 0..SLOTS {
            let slot = unsafe { base.add(i) };
            let busy = unsafe { &*flag(slot) };
            if busy.compare_exchange(0, 1, AcqRel, Relaxed).is_ok() {
                return slot;
            }
        }
        unsafe { feo_m6_wait() };
    }
    unsafe { feo_m6_fatal(message.as_ptr(), 0) }
}

fn install(slot: *mut Id, object: Owned, label: &CStr, what: &CStr, n: u64) {
    if object.0.is_null() {
        unsafe { feo_m6_fatal(what.as_ptr(), n) }
    }
    // ARC takes the new reference and defers disposal of the previous one.
    unsafe {
        send!(object.0, c"setLabel:", Id => string(label); ());
        feo_m6_install(slot, object.0);
    }
}

fn buffer(device: Id, slot: *mut Id, bytes: u64, mode: usize, label: &CStr, what: &CStr) -> bool {
    unsafe {
        let current = *slot;
        if !current.is_null() && send!(current, c"length"; usize) as u64 >= bytes {
            return false;
        }
        let b = Owned(
            send!(device, c"newBufferWithLength:options:", usize => bytes as usize, usize => mode; Id),
        );
        install(slot, b, label, what, bytes);
    }
    true
}

fn begin(busy: *const AtomicI32, cursor: Id, capacity: u32, words: [u32; 4]) {
    unsafe {
        let data = send!(cursor, c"contents"; *mut [u32; 4]);
        data.write(words);
        feo_m6_completion(busy, cursor, capacity);
    }
}

pub(super) fn sparse() -> Staging {
    unsafe {
        let r = &feo_m6_rings;
        let current = *r.current_sparse;
        let s = if !current.is_null() && (*current).submission == *r.submission {
            current
        } else {
            let s = claim(
                r.sparse,
                |s| &raw const (*s).busy,
                c"sparse indirect index staging ring exhausted",
            );
            let bytes = (*r.ib_cap).load(Relaxed);
            let jobs = (*r.jobs_cap).load(Relaxed);
            let mut added = buffer(
                *r.device,
                &raw mut (*s).indices,
                bytes,
                PRIVATE,
                c"SIB compact indices",
                c"sparse indirect index staging buffer",
            );
            added |= buffer(
                *r.device,
                &raw mut (*s).jobs,
                u64::from(jobs) * 32,
                PRIVATE,
                c"SIB copy jobs",
                c"sparse indirect index job buffer",
            );
            added |= buffer(
                *r.device,
                &raw mut (*s).cursor,
                16,
                0,
                c"SIB cursors",
                c"sparse indirect index cursor buffer",
            );
            if added {
                feo_m6_resident();
            }
            let n = send!((*s).indices, c"length"; usize).min(u32::MAX as usize) as u32;
            (*s).submission = *r.submission;
            *r.current_sparse = s;
            begin(&raw const (*s).busy, (*s).cursor, 0, [0, 0, 0, n]);
            s
        };
        Staging {
            indices: send!((*s).indices, c"gpuAddress"; u64),
            len: send!((*s).indices, c"length"; usize) as u64,
            cursor: send!((*s).cursor, c"gpuAddress"; u64),
            jobs: send!((*s).jobs, c"gpuAddress"; u64),
            capacity: (send!((*s).jobs, c"length"; usize) / 32) as u32,
        }
    }
}

pub(super) fn indirect() -> Indirect {
    unsafe {
        let r = &feo_m6_rings;
        let current = *r.current_icb;
        let s = if !current.is_null() && (*current).submission == *r.submission {
            current
        } else {
            let s = claim(
                r.icb,
                |s| &raw const (*s).busy,
                c"multi-draw indirect command buffer ring exhausted",
            );
            let capacity = (*r.icb_cap).load(Relaxed);
            let mut added = false;
            if (*s).commands.is_null() || (*s).capacity < capacity {
                let desc = Owned(
                    send!(objc_getClass(c"MTLIndirectCommandBufferDescriptor".as_ptr()), c"new"; Id),
                );
                send!(desc.0,c"setCommandTypes:",usize => 3; ());
                send!(desc.0,c"setInheritPipelineState:",bool => true; ());
                send!(desc.0,c"setInheritBuffers:",bool => true; ());
                send!(desc.0,c"setMaxVertexBufferBindCount:",usize => 0; ());
                send!(desc.0,c"setMaxFragmentBufferBindCount:",usize => 0; ());
                let commands = Owned(
                    send!(*r.device,c"newIndirectCommandBufferWithDescriptor:maxCommandCount:options:",
                    Id => desc.0, usize => capacity as usize, usize => PRIVATE; Id),
                );
                install(
                    &raw mut (*s).commands,
                    commands,
                    c"MDX multi-draw ICB",
                    c"multi-draw indirect command buffer",
                    capacity.into(),
                );
                (*s).capacity = capacity;
                added = true;
            }
            added |= buffer(
                *r.device,
                &raw mut (*s).cursor,
                16,
                0,
                c"MDX ICB cursors",
                c"multi-draw ICB cursor buffer",
            );
            if added {
                feo_m6_resident();
            }
            (*s).submission = *r.submission;
            *r.current_icb = s;
            begin(
                &raw const (*s).busy,
                (*s).cursor,
                (*s).capacity,
                [0, 0, (*s).capacity, 0],
            );
            s
        };
        Indirect {
            buffer: (*s).commands,
            resource: send!((*s).commands, c"gpuResourceID"; ResourceId).0,
            cursor: send!((*s).cursor,c"gpuAddress"; u64),
            capacity: (*s).capacity,
        }
    }
}

// A zero capacity identifies a sparse staging cursor. The submission keeps
// the cursor object alive, and its four words are coherent on completion.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_completed(
    busy: *const AtomicI32,
    words: *const [u32; 4],
    capacity: u32,
) {
    unsafe {
        let r = &feo_m6_rings;
        let [_, request, jobs, _] = ptr::read(words);
        if capacity != 0 {
            if request > capacity {
                let cap = &*r.icb_cap;
                let old = cap.load(Relaxed);
                let next = request.min(ICB_MAX).next_power_of_two().max(old);
                cap.fetch_max(next, Relaxed);
                feo_m6_overflow(2, capacity, request, next);
            }
        } else {
            if request != 0 {
                let cap = &*r.ib_cap;
                let old = cap.load(Relaxed);
                if old < 128 << 20 {
                    cap.fetch_max(old * 2, Relaxed);
                }
                feo_m6_overflow(0, (old >> 20) as u32, 0, 0);
            }
            if jobs != 0 {
                let cap = &*r.jobs_cap;
                let old = cap.load(Relaxed);
                if old < 262_144 {
                    cap.fetch_max(old * 2, Relaxed);
                }
                feo_m6_overflow(1, old, 0, 0);
            }
        }
        (*busy).store(0, Release);
    }
}
