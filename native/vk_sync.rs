// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Synchronization on the Vulkan host's single Metal queue. A submitted
//! fence or query becomes ready when the completion callback publishes its
//! ticket. Zero is already signaled. The all-ones ticket is never submitted.
//!
//! Handles and caller-provided arrays must stay valid for each operation.
//! Creation and destruction are externally synchronized. Metal may update
//! ticket and value slots concurrently, using the same C11 atomic ordering.
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};

type Handle = *mut c_void;
type Input = *const c_void;
type Fence = *mut AtomicU64;

const SUCCESS: i32 = 0;
const NOT_READY: i32 = 1;
const TIMEOUT: i32 = 2;
const FENCE_NONE: u64 = u64::MAX;
const SIGNALED: u32 = 1;
const OCCLUSION: i32 = 0;
const TIMESTAMP: i32 = 2;
const RESULT_64: u32 = 1;
const WAIT: u32 = 2;
const AVAILABILITY: u32 = 4;
const PARTIAL: u32 = 8;

#[repr(C)]
struct Completion {
    lock: Handle,
    done: *const AtomicU64,
}

#[repr(C)]
struct FenceInfo {
    ty: u32,
    next: Input,
    flags: u32,
}

#[repr(C)]
struct QueryInfo {
    ty: u32,
    next: Input,
    flags: u32,
    kind: i32,
    count: u32,
    statistics: u32,
}

#[repr(C)]
struct QueryPool {
    kind: i32,
    count: u32,
    values: *mut AtomicU64,
    tickets: *mut AtomicU64,
}

const _: () = {
    assert!(size_of::<AtomicU64>() == 8);
    assert!(offset_of!(FenceInfo, flags) == 16);
    assert!(offset_of!(QueryInfo, kind) == 20);
    assert!(offset_of!(QueryInfo, count) == 24);
    assert!(size_of::<QueryPool>() == 24);
    assert!(offset_of!(QueryPool, values) == 8);
    assert!(offset_of!(QueryPool, tickets) == 16);
};

unsafe extern "C" {
    static feo_vk_completion: Completion;
    fn feo_vk_wait_done(ticket: u64);
    fn feo_vk_timedwait(delay: *const [i64; 2]);
    fn dm_vk_drain();
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn dm_log(format: *const c_char, ...);
    fn now_ns() -> u64;
    fn pthread_mutex_lock(mutex: Handle) -> i32;
    fn pthread_mutex_unlock(mutex: Handle) -> i32;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: Handle);
}

fn allocate<T>(count: u32) -> *mut T {
    let p = unsafe { calloc(count as usize, size_of::<T>()) };
    if p.is_null() {
        let size = count as usize * size_of::<T>();
        unsafe { dm_log(c"[dm] FATAL [vk] out of memory %zu".as_ptr(), size) };
        std::process::abort();
    }
    p.cast()
}

// Both entry points drain exactly the queue snapshot taken by suspend.
// The host releases the submission lock before waiting for that ticket.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkQueueWaitIdle(_: Handle) -> i32 {
    unsafe { dm_vk_drain() };
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDeviceWaitIdle(_: Handle) -> i32 {
    unsafe { dm_vk_drain() };
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateFence(
    _: Handle,
    info: *const FenceInfo,
    _: Input,
    out: *mut Fence,
) -> i32 {
    let fence = allocate::<AtomicU64>(1);
    unsafe {
        let initial = if (*info).flags & SIGNALED != 0 {
            0
        } else {
            FENCE_NONE
        };
        fence.write(AtomicU64::new(initial));
        out.write(fence);
    }
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyFence(_: Handle, fence: Fence, _: Input) {
    unsafe { free(fence.cast()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkResetFences(_: Handle, count: u32, fences: *const Fence) -> i32 {
    for i in 0..count as usize {
        unsafe { (**fences.add(i)).store(FENCE_NONE, SeqCst) };
    }
    SUCCESS
}

#[inline]
fn completed(ticket: u64) -> bool {
    ticket != FENCE_NONE && unsafe { (*feo_vk_completion.done).load(SeqCst) } >= ticket
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetFenceStatus(_: Handle, fence: Fence) -> i32 {
    if completed(unsafe { (*fence).load(SeqCst) }) {
        SUCCESS
    } else {
        NOT_READY
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkWaitForFences(
    _: Handle,
    count: u32,
    fences: *const Fence,
    all: u32,
    timeout: u64,
) -> i32 {
    unsafe {
        let start = now_ns();
        let mut warned = false;
        let mutex = feo_vk_completion.lock;
        pthread_mutex_lock(mutex);
        let result = loop {
            if dm_teardown_is_parking() != 0 {
                // Parking may never return. Release the same lock used by
                // completion callbacks before handing off to teardown.
                pthread_mutex_unlock(mutex);
                dm_teardown_check_current_thread();
                return TIMEOUT;
            }
            let mut ready = 0u32;
            for i in 0..count as usize {
                ready += u32::from(completed((**fences.add(i)).load(SeqCst)));
            }
            if (all != 0 && ready == count) || (all == 0 && ready != 0) {
                break SUCCESS;
            }
            let elapsed = now_ns().wrapping_sub(start);
            if elapsed >= timeout {
                break TIMEOUT;
            }
            if !warned && elapsed > 5_000_000_000 {
                warned = true;
                dm_log(
                    c"[dm] [vk] [RED] fence wait over 5 s (%u fences, %u done; a fence never submitted never completes)".as_ptr(),
                    count, ready,
                );
            }
            // Darwin takes a relative timespec. Recheck teardown and
            // recompute the remaining deadline after each wakeup.
            let nanoseconds = (timeout - elapsed).min(100_000_000);
            feo_vk_timedwait(&[0, nanoseconds as i64]);
        };
        pthread_mutex_unlock(mutex);
        result
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateQueryPool(
    _: Handle,
    info: *const QueryInfo,
    _: Input,
    out: *mut *mut QueryPool,
) -> i32 {
    unsafe {
        let kind = (*info).kind;
        let count = (*info).count;
        if !matches!(kind, OCCLUSION | TIMESTAMP) {
            dm_log(
                c"[dm] [vk] [RED] query pool type %d not implemented".as_ptr(),
                kind,
            );
        }
        let pool = allocate::<QueryPool>(1);
        let values = allocate::<AtomicU64>(count.max(1));
        let tickets = allocate::<AtomicU64>(count.max(1));
        // Initialize all slots before publishing the pool. The callbacks
        // share these zero values and all-ones tickets as atomic words.
        ptr::write_bytes(tickets, 0xff, count as usize);
        pool.write(QueryPool {
            kind,
            count,
            values,
            tickets,
        });
        dm_log(
            c"[dm] [vk] query pool %p: type %d, %u queries".as_ptr(),
            pool.cast::<c_void>(),
            kind,
            count,
        );
        out.write(pool);
    }
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyQueryPool(_: Handle, pool: *mut QueryPool, _: Input) {
    if !pool.is_null() {
        unsafe {
            free((*pool).values.cast());
            free((*pool).tickets.cast());
            free(pool.cast());
        }
    }
}

#[inline]
fn result_size(flags: u32) -> usize {
    let word = if flags & RESULT_64 != 0 { 8 } else { 4 };
    if flags & AVAILABILITY != 0 {
        word * 2
    } else {
        word
    }
}

// Replay also uses this layout for the staging buffer of CmdCopyQueryPoolResults.
// Unavailable results without PARTIAL leave the destination value untouched.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_write_query_result(
    out: *mut u8,
    value: u64,
    available: i32,
    flags: u32,
) {
    let write = available != 0 || flags & PARTIAL != 0;
    unsafe {
        if flags & RESULT_64 != 0 {
            let dst = out.cast::<u64>();
            if write {
                dst.write_unaligned(value);
            }
            if flags & AVAILABILITY != 0 {
                dst.add(1).write_unaligned(available as u64);
            }
        } else {
            let dst = out.cast::<u32>();
            if write {
                dst.write_unaligned(value as u32);
            }
            if flags & AVAILABILITY != 0 {
                dst.add(1).write_unaligned(available as u32);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetQueryPoolResults(
    _: Handle,
    pool: *const QueryPool,
    first: u32,
    count: u32,
    size: usize,
    data: Handle,
    stride: u64,
    flags: u32,
) -> i32 {
    let mut result = SUCCESS;
    if count == 0 {
        return result;
    }
    // The header is immutable while in use. Only the pointed-to atomic
    // arrays are shared with the submission and completion paths.
    let pool = unsafe { &*pool };
    let count = count.min(pool.count.saturating_sub(first));
    let element = result_size(flags);
    let mut offset = 0usize;
    for i in 0..count as usize {
        let index = first as usize + i;
        let ticket = unsafe { (*pool.tickets.add(index)).load(SeqCst) };
        // A never-submitted slot cannot signal. Wait only for real tickets,
        // before checking the remaining output space, as the host does.
        if ticket != FENCE_NONE && flags & WAIT != 0 {
            unsafe { feo_vk_wait_done(ticket) };
        }
        let available = completed(ticket);
        if size.saturating_sub(offset) < element {
            break;
        }
        let value = if available {
            unsafe { (*pool.values.add(index)).load(SeqCst) }
        } else {
            result = NOT_READY;
            0
        };
        unsafe {
            feo_vk_write_query_result(
                data.cast::<u8>().add(offset),
                value,
                i32::from(available),
                flags,
            )
        };
        offset = offset.saturating_add(stride as usize);
    }
    result
}

// A single serial queue already orders all semaphore waits. Semaphores
// still have distinct live handles with the host's VkSemaphore_T layout.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateSemaphore(_: Handle, _: Input, _: Input, out: *mut Handle) -> i32 {
    unsafe { out.write(allocate::<i32>(1).cast()) };
    SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroySemaphore(_: Handle, semaphore: Handle, _: Input) {
    unsafe { free(semaphore) };
}
