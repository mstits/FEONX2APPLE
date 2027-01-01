// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal descriptor export, prewarm cache and resource creation.
//! Every message uses a concrete arm64 Darwin signature. Autoreleased
//! values stay in the caller's pool unless wrapped in an Owned reference.
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::OnceLock,
};

type Id = *mut c_void;
type Name = &'static CStr;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(token: Id);
}

macro_rules! selector {
    ($name:literal) => {{
        static SEL: OnceLock<usize> = OnceLock::new();
        *SEL.get_or_init(|| unsafe { sel_registerName($name.as_ptr()) as usize }) as Id
    }};
}
macro_rules! class {
    ($name:literal) => {{
        static CLASS: OnceLock<usize> = OnceLock::new();
        *CLASS.get_or_init(|| unsafe { objc_getClass($name.as_ptr()) as usize }) as Id
    }};
}
macro_rules! send {
    ($receiver:expr, $name:literal $(, $ty:ty => $arg:expr)*; $out:ty) => {{
        let call: unsafe extern "C-unwind" fn(Id,Id $(,$ty)*) -> $out =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        let receiver=$receiver;
        let sel=selector!($name);
        unsafe { call(receiver,sel $(,$arg)*) }
    }};
}

struct Owned(Id);
impl Owned {
    fn retain(object: Id) -> Self {
        Self(unsafe { objc_retain(object) })
    }
    fn into_raw(self) -> Id {
        let object = self.0;
        std::mem::forget(self);
        object
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}

struct Pool(Id);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

fn string(value: &CStr) -> Id {
    send!(class!(c"NSString"), c"stringWithUTF8String:", *const c_char=>value.as_ptr(); Id)
}
fn array() -> Id {
    send!(class!(c"NSMutableArray"),c"array";Id)
}
fn add(list: Id, value: Id) {
    send!(list,c"addObject:", Id=>value;());
}
fn entries(list: Id) -> impl Iterator<Item = Id> {
    (0..send!(list,c"count";usize)).map(move |i| at(list, i))
}
fn at(list: Id, index: usize) -> Id {
    send!(list,c"objectAtIndex:",usize=>index;Id)
}
fn length(value: Id) -> usize {
    send!(value,c"length";usize)
}

#[path = "metal_m5_export.rs"]
mod export;
#[path = "metal_m5_resources.rs"]
mod resources;
#[path = "metal_m5_warm.rs"]
mod warm;

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn clock_gettime_nsec_np(clock: u32) -> u64;
}
fn now() -> u64 {
    unsafe { clock_gettime_nsec_np(8) }
}
fn utf8(value: Id) -> *const c_char {
    send!(value,c"UTF8String";*const c_char)
}

#[path = "metal_m5_sample.rs"]
mod sample;
