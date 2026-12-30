// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! HLE_FORCE entries for host callbacks taking up to eight scalar arguments.
//! Match hle.h and registration.h. The loader reads all of __DATA,swforce
//! as a contiguous array, and the installer roots each named table.
use core::ffi::{CStr, c_char, c_void};

unsafe extern "C" {
    pub(crate) fn dm_bigstack_enter();
}

#[repr(C)]
pub(crate) struct Entry {
    name: *const c_char,
    handler: *const c_void,
    reason: *const c_char,
    alias: *const c_char,
}
// SAFETY: Every entry holds only immutable static strings and executable text.
unsafe impl Sync for Entry {}
const _: () = assert!(size_of::<Entry>() == 32 && align_of::<Entry>() == 8);

impl Entry {
    pub(crate) const fn new(
        name: &'static CStr,
        handler: *const c_void,
        reason: &'static CStr,
    ) -> Self {
        Self {
            name: name.as_ptr(),
            handler,
            reason: reason.as_ptr(),
            alias: core::ptr::null(),
        }
    }
}

// As in HLE_FORCE, the shim runs without a stack frame and hands the original
// argument registers to the host stack switch. Stack arguments would require
// the distinct dm_bigstack_enter_n protocol and are not supported here.
macro_rules! service {
    ($name:expr, $reason:expr, $implementation:ident($($ty:ty),* $(,)?) $(-> $result:ty)? $(,)?) => {{
        const _: unsafe extern "C" fn($($ty),*) $(-> $result)? = $implementation;
        const _: () = {
            let sizes: &[usize] = &[$(size_of::<$ty>()),*];
            assert!(sizes.len() <= 8);
            let mut i = 0;
            while i < sizes.len() {
                assert!(sizes[i] <= 8);
                i += 1;
            }
        };
        #[unsafe(naked)]
        unsafe extern "C" fn entry($(_: $ty),*) $(-> $result)? {
            core::arch::naked_asm!(
                "adrp x16, {function}@PAGE",
                "add x16, x16, {function}@PAGEOFF",
                "b {enter}",
                function = sym $implementation,
                enter = sym $crate::force::dm_bigstack_enter,
            )
        }
        $crate::force::Entry::new($name, entry as *const core::ffi::c_void, $reason)
    }};
}
pub(crate) use service;
