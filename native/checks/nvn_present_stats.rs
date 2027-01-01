// SPDX-License-Identifier: MIT
#[path = "../nvn_present_stats.rs"]
mod nvn_present_stats;

#[unsafe(no_mangle)]
unsafe extern "C" fn port_collect(window: *mut core::ffi::c_void, t0: u64) -> u64 {
    unsafe { nvn_present_stats::collect(window, t0) }
}

#[unsafe(no_mangle)]
extern "C" fn port_complete(now: u64) {
    nvn_present_stats::complete(now);
}
