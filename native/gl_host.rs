// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! EGL and desktop GL on Metal. The GL entry guard serializes the active
//! context, its share group and the encoder. Methods below that guard must
//! not retain Rust references over callbacks that can re-enter GL.
//!
//! Keep the field and entry names from the GL ABI so that table layout and
//! callbacks can be audited against the independent implementation modules.
#![allow(non_snake_case, non_upper_case_globals, non_camel_case_types)]
#![allow(unsafe_op_in_unsafe_fn, clippy::too_many_arguments)]
use crate::metal_library::{
    Id, Owned, host_msl_lib, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    ffi::{CStr, c_char, c_void},
    mem::{offset_of, zeroed},
    ptr::{self, null, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU64, Ordering},
    },
};
include!("gl_host/enums.rs");
include!("gl_host/abi.rs");

unsafe extern "C" {
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    #[link_name = "objc_autorelease"]
    fn autorelease(object: Id) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: Id);
    fn realloc(p: Id, size: usize) -> Id;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atoi(s: *const c_char) -> i32;
    fn fopen(path: *const c_char, mode: *const c_char) -> Id;
    fn fclose(f: Id) -> i32;
    fn ferror(f: Id) -> i32;
    fn snprintf(dst: *mut c_char, len: usize, fmt: *const c_char, ...) -> i32;
    fn dm_log(format: *const c_char, ...);
    fn now_ns() -> u64;
    fn dm_gfx_enter();
    fn dm_gfx_leave();
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn mtl_nvn_event() -> Id;
    fn dm_msl_trailer_teardown();
}

struct Pool(Id);
impl Pool {
    unsafe fn new() -> Self {
        Self(objc_autoreleasePoolPush())
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}
unsafe fn ns(s: &CStr) -> Id {
    string(s)
}
unsafe fn class(s: &CStr) -> Id {
    objc_getClass(s.as_ptr())
}
unsafe fn error_text(e: Id) -> *const c_char {
    let description = send!(e,c"localizedDescription";Id);
    let text = send!(description,c"UTF8String";*const c_char);
    if text.is_null() {
        c"Metal function unavailable".as_ptr()
    } else {
        text
    }
}
// take consumes a +1 reference. store takes a borrowed reference. Both
// perform the assignment before releasing the old object, as ARC does.
unsafe fn take(slot: *mut Id, next: Id) {
    objc_release(slot.replace(next))
}
unsafe fn store(slot: *mut Id, next: Id) {
    take(slot, objc_retain(next))
}
macro_rules! log {
    ($fmt:literal $(,$arg:expr)* $(,)?)=>{dm_log(concat!("[dm] [gl] ",$fmt,"\0").as_ptr().cast() $(,$arg)*)}
}
macro_rules! red {
    ($fmt:literal $(,$arg:expr)* $(,)?)=>{{
        static SEEN:AtomicBool=AtomicBool::new(false);
        if !SEEN.swap(true,Ordering::Relaxed) {
            dm_log(concat!("[dm] [gl] [RED] ",$fmt,"\0").as_ptr().cast() $(,$arg)*)
        }
    }}
}
macro_rules! olog {
    ($($args:tt)*)=>{{if g_log!=0 {log!($($args)*)}}}
}
unsafe fn die(reason: *const c_char) -> ! {
    dm_log(c"[dm] FATAL %s".as_ptr(), reason);
    std::process::abort()
}
unsafe extern "C" fn zalloc(n: usize) -> Id {
    let p = calloc(1, n).cast::<c_void>();
    if p.is_null() {
        die(c"[gl] out of memory".as_ptr())
    }
    p
}
macro_rules! bigstack {
    ($entry:ident,$target:ident $(,$arg:ident:$ty:ty)*)=>{
        #[unsafe(naked)]
        unsafe extern "C" fn $entry($($arg:$ty),*){
            core::arch::naked_asm!(
                "adrp x16, {target}@PAGE",
                "add x16, x16, {target}@PAGEOFF",
                "b _dm_bigstack_enter",
                target=sym $target
            );
        }
    }
}

#[path = "gl_host/draw.rs"]
mod draw;
#[path = "gl_host/textures.rs"]
mod textures;
use draw::*;
use textures::*;
include!("gl_host/objects.rs");
include!("gl_host/device.rs");
include!("gl_host/buffers.rs");
include!("gl_host/programs.rs");
include!("gl_host/contexts.rs");
include!("gl_host/entries.rs");

#[cfg(test)]
pub(super) unsafe fn check_device(textures_only: bool) {
    if textures_only {
        textures::texture_tests()
    } else {
        draw::hardware_tests()
    }
}
