// SPDX-License-Identifier: MIT
//! Run the same staged entry points on 256 combinations of sparse fallback,
//! archive compatibility, shader kinds, capture success and working sets.
use std::ffi::{CString, c_char};

#[path = "../metal_late_warm.rs"]
mod metal_late_warm;
#[cfg(metal_driver)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(metal_driver)]
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(metal_driver)]
#[path = "../metal_m4_warmup.rs"]
mod metal_m4_warmup;

unsafe extern "C" {
    fn check_round(mode: u32, folder: *const c_char);
}

fn main() {
    let dir = CString::new(std::env::args().nth(1).unwrap()).unwrap();
    for mode in 0..256 {
        unsafe { check_round(mode, dir.as_ptr()) };
    }
}
