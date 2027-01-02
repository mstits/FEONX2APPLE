// SPDX-License-Identifier: MIT
// The production entry points are private Rust helpers of the queue.
#[path = "../nvn_present_config.rs"]
mod config;
#[path = "../frame_cap.rs"]
mod frame_cap;
use core::ffi::c_void;

mod nvn_scheduler {
    unsafe extern "C" {
        #[link_name = "fixture_restart_sample"]
        pub(crate) fn restart_frame_step();
    }
}

#[unsafe(no_mangle)]
extern "C" fn check_configure(target: i32, profile: i32, ticks: i32) {
    frame_cap::reset();
    frame_cap::configure(target, profile, ticks != 0);
    assert_eq!(frame_cap::status(), Some(target != 0));
}

#[unsafe(no_mangle)]
extern "C" fn check_toggle() -> i32 {
    i32::from(frame_cap::toggle().unwrap())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_begin(window: *mut c_void, presents: u64) {
    unsafe { config::begin(window, presents) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_finish(queue: *mut c_void) {
    unsafe { config::finish(queue) };
}
