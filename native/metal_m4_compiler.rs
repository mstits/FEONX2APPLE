// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal pipeline builds. All callback tables live in the renderer for the
//! process lifetime. ARC arguments are borrowed unless marked strong. Every
//! worker drains its own autorelease pool before releasing the dispatch group.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::atomic::{AtomicI32, AtomicU64, Ordering::SeqCst},
};
type Text = *const c_char;
type Worker = unsafe extern "C" fn(Id);
type Counter = &'static AtomicI32;
type Total = &'static AtomicU64;
type Clock = unsafe extern "C" fn() -> u64;
type Void = unsafe extern "C" fn();
type Enabled = unsafe extern "C" fn() -> i32;
const NIL: Id = null_mut();
const USER_INITIATED: isize = 0x19;

unsafe extern "C" {
    fn objc_retain(object: Id) -> Id;
    fn objc_autorelease(object: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, object: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn dispatch_group_create() -> Id;
    fn dispatch_group_enter(group: Id);
    fn dispatch_group_leave(group: Id);
    fn dispatch_group_async_f(group: Id, queue: Id, ctx: Id, handler: Worker);
    fn dispatch_group_notify_f(group: Id, queue: Id, ctx: Id, handler: Worker);
    fn dispatch_group_wait(group: Id, timeout: u64) -> isize;
    fn dispatch_release(object: Id);
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_apply_f(n: usize, queue: Id, ctx: Id, work: unsafe extern "C" fn(Id, usize));
    fn dm_log(format: Text, ...);
    fn unlink(path: Text) -> i32;
}

macro_rules! note {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $fmt, "\0").as_ptr().cast() $(,$arg)*)
    };
}
fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}
fn pooled<T>(f: impl FnOnce() -> T) -> T {
    // T must not borrow an autoreleased object created by f.
    let token = unsafe { objc_autoreleasePoolPush() };
    let result = f();
    unsafe { objc_autoreleasePoolPop(token) };
    result
}
unsafe fn is(obj: Id, ty: &CStr) -> bool {
    unsafe { send!(obj, c"isKindOfClass:", Id => class(ty); bool) }
}
unsafe fn count(array: Id) -> usize {
    unsafe { send!(array, c"count"; usize) }
}
unsafe fn at(array: Id, index: usize) -> Id {
    unsafe { send!(array, c"objectAtIndexedSubscript:", usize => index; Id) }
}
unsafe fn add(array: Id, value: Id) {
    unsafe { send!(array, c"addObject:", Id => value; ()) }
}
unsafe fn key(dict: Id, name: &CStr) -> Id {
    unsafe { send!(dict, c"objectForKey:", Id => string(name); Id) }
}
fn ns(text: &str) -> Id {
    unsafe {
        let raw = send!(class(c"NSString"), c"alloc"; Id);
        objc_autorelease(
            send!(raw, c"initWithBytes:length:encoding:", *const u8 => text.as_ptr(), usize => text.len(), usize => 4; Id),
        )
    }
}
unsafe fn utf8(value: Id) -> Text {
    unsafe { send!(value, c"UTF8String"; Text) }
}
unsafe fn error_text(error: Id) -> Text {
    unsafe { utf8(send!(error, c"localizedDescription"; Id)) }
}
unsafe fn child(dir: Id, name: Id) -> Id {
    unsafe { send!(dir, c"stringByAppendingPathComponent:", Id => name; Id) }
}
unsafe fn file_name(path: Id) -> Text {
    unsafe { send!(path, c"fileSystemRepresentation"; Text) }
}

#[repr(C)]
struct Constants {
    mask: unsafe extern "C" fn(Id) -> u32,
    boolean: unsafe extern "C" fn(Id, usize, bool),
    uint: unsafe extern "C" fn(Id, usize, u32),
    mwa: unsafe extern "C" fn(Id, Id),
}
impl Constants {
    // The shader ABI indices are statically checked in nvn_mtl.m. A prebuilt
    // pair uses dynamic blend words and disables sparse/border corrections.
    // A visible function instead requests exact Z and storage bounds.
    unsafe fn make(&self, fc: Id, pair: bool, fits: bool, wide: bool) -> Owned {
        unsafe {
            let mask = (self.mask)(fc);
            let cv = Owned(send!(class(c"MTLFunctionConstantValues"), c"new"; Id));
            for (bit, index, value) in [
                (0, 216, pair),
                (3, 222, false),
                (4, 218, false),
                (5, 219, pair),
                (7, 236, wide),
            ] {
                if mask & (1 << bit) != 0 && (bit != 0 || pair) && (bit != 3 || !pair) {
                    (self.boolean)(cv.0, index, value);
                }
            }
            for (bit, index, value) in [
                (1, 217, 1 << 31),
                (2, 221, 1 << 31),
                (6, 223, if fits { u32::MAX } else { 0 }),
            ] {
                if mask & (1 << bit) != 0 {
                    (self.uint)(cv.0, index, value);
                }
            }
            (self.mwa)(cv.0, fc);
            cv
        }
    }
}

#[path = "metal_m4_compute.rs"]
mod compute;
#[path = "metal_m4_prebuild.rs"]
mod prebuild;
#[path = "metal_m4_wave.rs"]
mod wave;
