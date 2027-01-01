// SPDX-License-Identifier: MIT
//! Constructors shared by the channel, exception and Apple adapter fixtures.
//! Only the pinned fake properties are set here. Calls that can raise still
//! run inside the corresponding adapter's Objective-C exception boundary.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;

unsafe extern "C" {
    static GCProductCategoryDualSense: Id;
    static GCHapticsLocalityDefault: Id;
    static GCHapticsLocalityLeftHandle: Id;
    static GCHapticsLocalityRightHandle: Id;
    static GCHapticsLocalityHandles: Id;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFDictionaryCreateMutable(
        allocator: *const c_void,
        capacity: isize,
        keys: *const c_void,
        values: *const c_void,
    ) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

// Replace IOServiceMatching even on the pinned side. The mock enumerator
// consumes the dictionary and returns synthetic entries from the test only.
#[unsafe(no_mangle)]
unsafe extern "C" fn mock_dictionary(name: *const c_char) -> Id {
    unsafe {
        assert_eq!(CStr::from_ptr(name), c"IOHIDDevice");
        CFDictionaryCreateMutable(
            null(),
            0,
            (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
            (&raw const kCFTypeDictionaryValueCallBacks).cast(),
        )
    }
}

pub(super) fn pooled(run: impl FnOnce()) {
    let pool = unsafe { objc_autoreleasePoolPush() };
    run();
    unsafe { objc_autoreleasePoolPop(pool) }
}

pub(super) fn fake(class: &CStr) -> Owned {
    let h = Owned(unsafe { send!(objc_getClass(class.as_ptr()), c"new"; Id) });
    assert!(!h.0.is_null(), "missing mock {class:?}");
    h
}

pub(super) fn channel(h: &Owned, route: i32, plain: bool, stage: i32, attempt: i32) -> Owned {
    let pad = fake(c"TestController");
    // The fake setter retains the set, which retains its items. This is the
    // non-variadic NSSet constructor, including the one-item failure set.
    unsafe {
        let set = |items: &[Id]| {
            send!(objc_getClass(c"NSSet".as_ptr()), c"setWithObjects:count:",
                *const Id => items.as_ptr(), usize => items.len(); Id)
        };
        let default = GCHapticsLocalityDefault;
        let handles = GCHapticsLocalityHandles;
        let left = GCHapticsLocalityLeftHandle;
        let right = GCHapticsLocalityRightHandle;
        let localities = match route {
            0 => set(&[default]),
            1 => set(&[default, string(c"JoyCon (L)"), string(c"JoyCon (R)")]),
            2 => set(&[default, left, right]),
            3..=5 => set(&[default, left, right, handles]),
            _ => panic!("unknown route {route}"),
        };
        if route == 4 {
            send!(pad.0, c"setProductCategory:", Id => GCProductCategoryDualSense; ());
        } else if route == 5 {
            send!(h.0, c"setFailingLocalities:", Id => set(&[handles]); ());
        }
        send!(h.0, c"setSupportedLocalities:", Id => localities; ());
        send!(h.0, c"setNoAdvanced:", bool => plain; ());
        send!(h.0, c"setFailureStage:", i32 => stage; ());
        send!(h.0, c"setFailureAttempt:", i32 => attempt; ());
        send!(pad.0, c"setHaptics:", Id => h.0; ());
    }
    pad
}
