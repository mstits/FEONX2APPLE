// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Host-initiated audio and movie work that needs a guest thread context.
//! The SDK owns 64-bit stack backing. ARM32 uses a Darwin pthread and an
//! auxiliary stack inside the guest's 32-bit address window.
use core::{
    ffi::{CStr, c_char, c_void},
    mem::transmute,
    ptr::{null, null_mut},
};
use std::sync::Mutex;

type Ptr = *mut c_void;
type Entry = unsafe extern "C" fn(Ptr);
type Create = unsafe extern "C" fn(Ptr, Entry, Ptr, Ptr, usize, i32) -> i32;
type Allocate = unsafe extern "C" fn(usize) -> Ptr;

unsafe extern "C" {
    static mut g_is_arm32: i32;
    fn guest_sym(name: *const c_char) -> Ptr;
    fn dm_log(format: *const c_char, ...);
    fn dm_thread_mark_host();
    fn dm_thread_register_host(priority: i32);
    fn dm_thread_exit_host();
    fn arm32_alloc_aux(size: usize, align: usize) -> u32;
    fn arm32_thread_init(top: u32);
    fn pthread_create(
        thread: *mut Ptr,
        attr: *const c_void,
        start: unsafe extern "C" fn(Ptr) -> Ptr,
        arg: Ptr,
    ) -> i32;
    fn pthread_join(thread: Ptr, value: *mut Ptr) -> i32;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: Ptr);
}

// The SDK sees a 16-byte aligned ThreadType at offset zero. Session teardown
// can free the entire handle directly in hle_movie.c and hle_audren_sv.c.
#[repr(C, align(16))]
struct Handle {
    thread: [u8; 0x200],
    allocation: Ptr,
    pthread: Ptr,
    is_pthread: i32,
}

struct Start {
    entry: Entry,
    arg: Ptr,
    priority: i32,
}

#[cold]
fn fatal(reason: &CStr) -> ! {
    unsafe {
        dm_log(
            c"[dm] FATAL host guest thread: %s".as_ptr(),
            reason.as_ptr(),
        )
    };
    std::process::abort()
}

unsafe fn resolve(name: &CStr) -> Ptr {
    let symbol = unsafe { guest_sym(name.as_ptr()) };
    if symbol.is_null() {
        unsafe {
            dm_log(
                c"[dm] FATAL host guest thread: missing symbol %s".as_ptr(),
                name.as_ptr(),
            )
        };
        std::process::abort()
    }
    symbol
}

unsafe fn sdk_call(name: &CStr, arg: Ptr) {
    // Each caller names a single-pointer SDK routine in the current image.
    let call = unsafe { transmute::<Ptr, Entry>(resolve(name)) };
    unsafe { call(arg) }
}

unsafe extern "C" fn sdk_start(raw: Ptr) {
    // Exactly one worker consumes the allocation, before entering guest code.
    let start = unsafe { *Box::from_raw(raw.cast::<Start>()) };
    unsafe {
        dm_thread_mark_host();
        (start.entry)(start.arg);
    }
}

const STACK32: u32 = 64 << 10;
const CAPACITY: usize = 0x0600_0000 / STACK32 as usize; // ARM32_AUX_SIZE in arm32.h
struct FreeStacks {
    slots: [u32; CAPACITY],
    count: usize,
}
static STACKS: Mutex<FreeStacks> = Mutex::new(FreeStacks {
    slots: [0; CAPACITY],
    count: 0,
});

fn stacks() -> std::sync::MutexGuard<'static, FreeStacks> {
    STACKS.lock().unwrap_or_else(|e| e.into_inner())
}

// The auxiliary allocator is monotonic within a session. Its teardown resets
// the cursor, invalidating every cached offset even if the next mapping reuses
// the same host address. The host stops its workers before this point.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_sdk_worker_reset() {
    stacks().count = 0;
}

unsafe extern "C" fn arm32_start(raw: Ptr) -> Ptr {
    let start = unsafe { *Box::from_raw(raw.cast::<Start>()) };
    unsafe { dm_thread_register_host(start.priority) };
    let saved = {
        let mut pool = stacks();
        if pool.count == 0 {
            None
        } else {
            pool.count -= 1;
            Some(pool.slots[pool.count])
        }
    };
    let base = saved.unwrap_or_else(|| unsafe { arm32_alloc_aux(STACK32 as usize, 16) });
    let Some(top) = base.checked_add(STACK32).filter(|_| base != 0) else {
        fatal(c"invalid ARM32 stack");
    };
    unsafe {
        arm32_thread_init(top);
        (start.entry)(start.arg);
    }
    // No guest code runs after this point. Release the lock before the
    // nonreturning host exit, which closes the thread's kernel handle.
    {
        let mut pool = stacks();
        let i = pool.count;
        if i >= CAPACITY {
            fatal(c"ARM32 stack pool overflow");
        }
        pool.slots[i] = base;
        pool.count += 1;
    }
    unsafe { dm_thread_exit_host() };
    null_mut()
}

// SAFETY: The caller is on a guest thread, keeps the SDK loaded, and provides
// an entry and argument valid through the worker's last call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_guest_thread_spawn(
    entry: Option<Entry>,
    arg: Ptr,
    priority: i32,
    stack_size: usize,
) -> Ptr {
    let Some(entry) = entry else {
        fatal(c"missing entry")
    };
    let start = Box::into_raw(Box::new(Start {
        entry,
        arg,
        priority,
    }))
    .cast();
    // Darwin calloc provides 16-byte alignment and a zeroed ThreadType.
    let handle = unsafe { calloc(1, size_of::<Handle>()) }.cast::<Handle>();
    if handle.is_null() {
        fatal(c"allocation failed");
    }
    if unsafe { g_is_arm32 != 0 } {
        unsafe {
            (*handle).is_pthread = 1;
            if pthread_create(&raw mut (*handle).pthread, null(), arm32_start, start) != 0 {
                fatal(c"pthread_create failed");
            }
        }
        return handle.cast();
    }

    // MapMemory borrows guest heap pages. Keep the unaligned address for the
    // SDK free after DestroyThread finishes copying back the aligned range.
    const MASK: usize = 0xfff;
    let Some(size) = stack_size.checked_add(MASK).map(|n| n & !MASK) else {
        fatal(c"stack allocation failed");
    };
    let alloc = unsafe { transmute::<Ptr, Allocate>(resolve(c"malloc")) };
    let allocation = unsafe { alloc(size + MASK) };
    if allocation.is_null() {
        fatal(c"stack allocation failed");
    }
    let stack = allocation.map_addr(|a| a.wrapping_add(MASK) & !MASK);
    unsafe {
        (*handle).allocation = allocation;
        let create = transmute::<Ptr, Create>(resolve(
            c"_ZN2nn2os12CreateThreadEPNS0_10ThreadTypeEPFvPvES3_S3_mi",
        ));
        let rc = create(handle.cast(), sdk_start, start, stack, size, priority);
        if rc != 0 {
            dm_log(
                c"[dm] FATAL host guest thread: CreateThread failed %#x".as_ptr(),
                rc as u32,
            );
            std::process::abort()
        }
        sdk_call(c"_ZN2nn2os11StartThreadEPNS0_10ThreadTypeE", handle.cast());
    }
    handle.cast()
}

// SAFETY: Exactly one caller consumes a live handle from dm_guest_thread_spawn.
// Avoid forming a Rust reference to ThreadType while the SDK can mutate it.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_guest_thread_join(raw: Ptr) {
    if raw.is_null() {
        return;
    }
    let handle = raw.cast::<Handle>();
    unsafe {
        if (*handle).is_pthread != 0 {
            if pthread_join((*handle).pthread, null_mut()) != 0 {
                fatal(c"pthread_join failed");
            }
        } else {
            sdk_call(c"_ZN2nn2os10WaitThreadEPNS0_10ThreadTypeE", raw);
            sdk_call(c"_ZN2nn2os13DestroyThreadEPNS0_10ThreadTypeE", raw);
            sdk_call(c"free", (*handle).allocation);
        }
        free(raw);
    }
}
