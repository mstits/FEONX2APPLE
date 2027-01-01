// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan proc-address lookup uses the same immutable Mach-O import index
//! as the guest loader. Explicit extension registrations take precedence
//! over the corresponding core entry point.
use crate::dispatch;
use std::{
    collections::HashSet,
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{LazyLock, Mutex},
};

type Handle = *mut c_void;
type Text = *const c_char;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
}

static SEEN: LazyLock<Mutex<HashSet<Box<[u8]>>>> = LazyLock::new(Mutex::default);

unsafe fn lookup(name: Text) -> Handle {
    if name.is_null() {
        return ptr::null_mut();
    }
    // Vulkan supplies a terminated name only for this call. The diagnostic
    // table owns the bytes, including non-UTF8 names, up to the host limit.
    let key = unsafe { CStr::from_ptr(name) }.to_bytes();
    if !key.starts_with(b"vk") {
        return ptr::null_mut();
    }
    let resolve = |key: &[u8]| dispatch::implementation(key).filter(|p| !p.is_null());
    let function = resolve(key)
        .or_else(|| key.strip_suffix(b"KHR").and_then(resolve))
        .unwrap_or(ptr::null_mut());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 512 && !seen.contains(key) {
        seen.insert(key.into());
        let target = if function.is_null() {
            c"none (returns null)"
        } else {
            c"host implementation"
        };
        unsafe { dm_log(c"[dm] [vk] lookup %s → %s".as_ptr(), name, target.as_ptr()) };
    }
    function
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetInstanceProcAddr(_: Handle, name: Text) -> Handle {
    unsafe { lookup(name) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetDeviceProcAddr(_: Handle, name: Text) -> Handle {
    unsafe { lookup(name) }
}
