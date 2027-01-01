// SPDX-License-Identifier: MIT
// Capture the handoff between the independent frame policy, accounting,
// and display observers while using the production queue and pacer.
#[path = "../nvn_queue.rs"]
mod nvn_queue;
#[path = "../pacing.rs"]
mod pacing;
mod nvn_present_config {
    use core::ffi::c_void;
    unsafe extern "C" {
        #[link_name = "test_begin"]
        pub(crate) fn begin(window: *mut c_void, presents: u64);
        #[link_name = "test_finish"]
        pub(crate) fn finish(queue: *mut c_void);
    }
}
mod nvn_present_stats {
    use core::ffi::c_void;
    unsafe extern "C" {
        #[link_name = "test_collect"]
        pub(crate) fn collect(window: *mut c_void, t0: u64) -> u64;
        #[link_name = "test_complete"]
        pub(crate) fn complete(now: u64);
    }
}
mod nvn_present_display {
    unsafe extern "C" {
        #[link_name = "test_observe"]
        pub(crate) fn observe(frame: u64, slot: u64, period: u64);
    }
}
