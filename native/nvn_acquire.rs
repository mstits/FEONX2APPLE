// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN window acquisition and present receipt ownership (hle_nvn.c).
// The replay queue takes its own lock before the acquire mutex. Never call
// into the queue with that mutex held, including when dropping receipts.
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};

type Ptr = *mut c_void;

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn dm_thread_native_wait(entering: i32);
    fn dm_detclock_enabled() -> i32;
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn now_ns() -> u64;
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn pthread_mutex_lock(mutex: Ptr) -> i32;
    fn pthread_mutex_unlock(mutex: Ptr) -> i32;
    fn pthread_cond_wait(cond: Ptr, mutex: Ptr) -> i32;
    fn pthread_cond_broadcast(cond: Ptr) -> i32;
    fn mtl_last_fence() -> u64;
    fn nvn_queue_present_gpu_wait_timeout(ticket: u64, timeout: u64, wait_texture: i32) -> i32;
    fn nvn_queue_present_release(ticket: u64);
    fn nvn_sync_set_acq(sync: Ptr, handle: u64);
    fn nvn_sync_set_acq_fence(sync: Ptr, fence: u64);
    fn feo_nvn_sync_acquire(wait: Ptr, timeout: u64, waited: *mut i32) -> i32;
    fn feo_nvn_acquire_mu() -> Ptr;
    fn feo_nvn_acquire_cv() -> Ptr;
    fn feo_nvn_acquire_wait_ns() -> *const AtomicU64;
    fn feo_nvn_acquire_unref(wait: *mut Wait);
    fn feo_nvn_acquire_rt(window: *const Window);
    fn feo_nvn_acquire_pace(window: *mut Window, at: u64);
}

// Opaque guest bytes (win_t). Only the LRU and acquire-owned fields are
// touched here. Texture handles and pacing counters have other owners.
#[repr(C, packed)]
struct Window {
    magic: u32,
    origin: i32,
    count: i32,
    interval: i32,
    lru: [u8; 4],
    crop: [i32; 4],
    offscreen: i32,
    textures_and_presents: [MaybeUninit<u8>; 40],
    available: [u64; 4],
    pace: u64,
    ticket: [u64; 4],
    next_ticket: [u64; 4],
    active: i32,
    follow: i32,
    last_present: i32,
    pad: u32,
    pending: *mut Wait,
}

// Shared with the C sync wait path. The final reference is freed there.
#[repr(C)]
struct Wait {
    window: *mut Window,
    available: u64,
    ticket: u64,
    next: u64,
    refs: u32,
    paced: i32,
    done: i32,
}

const _: () = {
    assert!(size_of::<Window>() == 208 && offset_of!(Window, pending) == 200);
    assert!(offset_of!(Window, available) == 80 && offset_of!(Window, active) == 184);
    assert!(size_of::<Wait>() == 48 && offset_of!(Wait, done) == 40);
};

// Keep the inactive images in the LRU so a later increase in the active
// count selects the oldest available image instead of the just-presented one.
unsafe fn image(w: *mut Window) -> usize {
    unsafe {
        let count = (*w).count;
        let active = (*w).active;
        let n = if active > 0 && active < count {
            active
        } else {
            count
        };
        if n <= 0 {
            return 0;
        }
        // Four fixed permutations let arm64 rotate the selected slot to
        // the tail without a variable-length copy under the mutex.
        let [a, b, c, d] = (*w).lru;
        let lru = if i32::from(a) < n {
            [b, c, d, a]
        } else if i32::from(b) < n {
            [a, c, d, b]
        } else if i32::from(c) < n {
            [a, b, d, c]
        } else {
            return usize::from(d);
        };
        (*w).lru = lru;
        usize::from(lru[3])
    }
}

unsafe fn wait_ticket(ticket: u64, texture: bool) {
    if ticket != 0 {
        unsafe {
            let start = now_ns();
            nvn_queue_present_gpu_wait_timeout(ticket, u64::MAX, i32::from(texture));
            nvn_queue_present_release(ticket);
            let elapsed = now_ns().wrapping_sub(start);
            (*feo_nvn_acquire_wait_ns()).fetch_add(elapsed, SeqCst);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowAcquireTexture(w: *mut Window, sync: Ptr, index: *mut i32) -> i32 {
    unsafe {
        if (*w).offscreen != 0 {
            index.write_unaligned(image(w) as i32);
            if !sync.is_null() {
                nvn_sync_set_acq_fence(sync, mtl_last_fence());
            }
            return 0;
        }

        // Drain the previous deferred acquire even when the caller used only
        // a queue-side wait and never called SyncWait on the CPU.
        let mutex = feo_nvn_acquire_mu();
        pthread_mutex_lock(mutex);
        let previous = (*w).pending;
        (*w).pending = ptr::null_mut();
        pthread_mutex_unlock(mutex);
        if !previous.is_null() {
            let mut waited = 0;
            feo_nvn_sync_acquire(previous.cast(), u64::MAX, &mut waited);
        }
        if dm_detclock_enabled() == 0 {
            feo_nvn_acquire_rt(w);
        }

        // Image selection, display time and both receipt transfers form a
        // single transaction with respect to a concurrent queue present.
        pthread_mutex_lock(mutex);
        let slot = image(w);
        index.write_unaligned(slot as i32);
        let (available, ticket, next) = if slot < 4 {
            let current = (*w).ticket[slot];
            let next = (*w).next_ticket[slot];
            (*w).ticket[slot] = 0;
            (*w).next_ticket[slot] = 0;
            ((*w).available[slot], current, next)
        } else {
            (0, 0, 0)
        };
        pthread_mutex_unlock(mutex);

        if sync.is_null() {
            dm_thread_native_wait(1);
            feo_nvn_acquire_pace(w, available);
            wait_ticket(ticket, true);
            wait_ticket(next, false);
            dm_thread_native_wait(0);
            return 0;
        }

        let wait = calloc(1, size_of::<Wait>()).cast::<Wait>();
        if wait.is_null() {
            dm_log(c"[dm] FATAL acquire wait allocation failed".as_ptr());
            std::process::abort();
        }
        (*wait).window = w;
        (*wait).available = available;
        (*wait).ticket = ticket;
        (*wait).next = next;
        (*wait).refs = 2; // The window and the sync each own a reference.
        pthread_mutex_lock(mutex);
        (*w).pending = wait;
        pthread_mutex_unlock(mutex);
        nvn_sync_set_acq(sync, wait as u64);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueAcquireTexture(_: Ptr, w: *mut Window, index: *mut i32) -> i32 {
    let result = unsafe { h_nvnWindowAcquireTexture(w, ptr::null_mut(), index) };
    i32::from(result != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowFinalize(w: *mut Window) {
    // Two pending receipts plus two per swap-chain image.
    let mut release = [0; 10];
    unsafe {
        let mutex = feo_nvn_acquire_mu();
        pthread_mutex_lock(mutex);
        let wait = (*w).pending;
        if !wait.is_null() {
            let cond = feo_nvn_acquire_cv();
            while (*wait).done == 1 && dm_teardown_is_parking() == 0 {
                pthread_cond_wait(cond, mutex);
            }
            if dm_teardown_is_parking() != 0 {
                pthread_mutex_unlock(mutex);
                dm_teardown_check_current_thread();
                return;
            }
            if (*wait).done == 0 {
                (*wait).done = 2;
                (*wait).window = ptr::null_mut();
                release[0] = (*wait).ticket;
                release[1] = (*wait).next;
                (*wait).ticket = 0;
                (*wait).next = 0;
                pthread_cond_broadcast(cond);
            }
            (*w).pending = ptr::null_mut();
        }
        for i in 0..4 {
            release[2 + i * 2] = (*w).ticket[i];
            release[3 + i * 2] = (*w).next_ticket[i];
            (*w).ticket[i] = 0;
            (*w).next_ticket[i] = 0;
        }
        (*w).last_present = 0;
        pthread_mutex_unlock(mutex);
        if !wait.is_null() {
            feo_nvn_acquire_unref(wait);
        }
        for ticket in release {
            if ticket != 0 {
                nvn_queue_present_release(ticket);
            }
        }
    }
}
