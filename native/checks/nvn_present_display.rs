// SPDX-License-Identifier: MIT
// Give the C comparison harness an entry point into the private Rust module.
#[path = "../nvn_present_display.rs"]
mod display;

#[unsafe(no_mangle)]
unsafe extern "C" fn test_display(frame: u64, slot: u64, period: u64) {
    unsafe { display::observe(frame, slot, period) };
}
