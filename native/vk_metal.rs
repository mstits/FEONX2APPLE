// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal messages for the Vulkan backend. Apple silicon uses the regular
//! objc_msgSend entry for aggregate results too. Each call spells out the
//! exact method ABI, including NSUInteger arguments and struct returns.

use std::ffi::{CStr, c_char, c_void};

pub(crate) type Id = *mut c_void;

#[link(name = "objc")]
unsafe extern "C" {
    pub(crate) fn objc_msgSend();
    pub(crate) fn sel_registerName(name: *const c_char) -> Id;
    fn objc_getClass(name: *const c_char) -> Id;
    #[link_name = "objc_retain"]
    pub(crate) fn retain(value: Id) -> Id;
    #[link_name = "objc_release"]
    pub(crate) fn release(value: Id);
    #[link_name = "objc_autorelease"]
    pub(crate) fn autorelease(value: Id) -> Id;
    #[link_name = "objc_storeStrong"]
    pub(crate) fn strong(slot: *mut Id, value: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(token: Id);
}

macro_rules! msg {
    ($obj:expr, $name:literal => $ret:ty $(, $arg:expr => $ty:ty)* $(,)?) => {{
        use $crate::vk_metal as runtime;
        static SEL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let selector = *SEL.get_or_init(|| runtime::sel_registerName(concat!($name, "\0").as_ptr().cast()) as usize) as runtime::Id;
        let send: unsafe extern "C-unwind" fn(runtime::Id, runtime::Id $(, $ty)*) -> $ret =
            std::mem::transmute(runtime::objc_msgSend as unsafe extern "C" fn());
        send($obj, selector $(, $arg)*)
    }};
}
pub(crate) use msg;

pub(crate) unsafe fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}

/// Returns an owned reference. Pass it to release or transfer into a strong slot.
pub(crate) unsafe fn new(name: &CStr) -> Id {
    unsafe { msg!(class(name), "new" => Id) }
}

pub(crate) unsafe fn string(text: &CStr) -> Id {
    unsafe {
        msg!(class(c"NSString"), "stringWithUTF8String:" => Id, text.as_ptr() => *const c_char)
    }
}

pub(crate) fn pool<T>(body: impl FnOnce() -> T) -> T {
    struct Pool(Id);
    impl Drop for Pool {
        fn drop(&mut self) {
            unsafe { objc_autoreleasePoolPop(self.0) }
        }
    }
    let _guard = Pool(unsafe { objc_autoreleasePoolPush() });
    body()
}
