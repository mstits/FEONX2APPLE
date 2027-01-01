// SPDX-License-Identifier: MIT
// The production entry points are private Rust helpers of the queue.
#[path = "../nvn_present_config.rs"]
mod config;
use core::ffi::c_void;

#[unsafe(no_mangle)]
unsafe extern "C" fn check_begin(window: *mut c_void, presents: u64) {
    unsafe { config::begin(window, presents) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_finish(queue: *mut c_void) {
    unsafe { config::finish(queue) };
}
