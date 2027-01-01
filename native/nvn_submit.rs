// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN queue submission entry. The scheduler takes ownership of interpreting
//! the handle list, including the count, after the teardown check.

use core::ffi::c_void;

unsafe extern "C" {
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn nvn_queue_submit(queue: *mut c_void, count: i32, handles: *const u64);
}

// queue_t lives in opaque caller storage. Only the submission count changes
// here. Avoid assuming alignment or borrowing a queue across scheduler calls.
#[repr(C, packed)]
struct QueuePrefix {
    magic: u32,
    pad: u32,
    device: *mut c_void,
    submits: u64,
}
const _: () = assert!(core::mem::offset_of!(QueuePrefix, submits) == 16);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueSubmitCommands(queue: *mut c_void, count: i32, handles: *const u64) {
    // During teardown even the queue and handle storage can be gone. A
    // returning parking checkpoint still ends this submission attempt.
    if unsafe { dm_teardown_is_parking() } != 0 {
        unsafe { dm_teardown_check_current_thread() };
        return;
    }
    let prefix = queue.cast::<QueuePrefix>();
    unsafe {
        (*prefix).submits = (*prefix).submits.wrapping_add(1);
        nvn_queue_submit(queue, count, handles);
    }
}
