// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Compare synthetic shader names, suffixes and live-map overlap with the pin.
//! CFSet and NSSet are toll-free bridged on macOS. No GPU device is required.
#[path = "../metal_m8_fx.rs"]
mod fx;

use std::{
    ffi::{CString, c_char, c_void},
    ptr::null,
};

type Ref = *const c_void;
type Text = *const c_char;
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Ref;
    fn objc_autoreleasePoolPop(pool: Ref);
    static kCFTypeSetCallBacks: u8;
    fn CFSetCreate(allocator: Ref, values: *const Ref, n: isize, callbacks: Ref) -> Ref;
    fn CFStringCreateWithCString(allocator: Ref, value: Text, encoding: u32) -> Ref;
    fn CFRelease(object: Ref);
    fn pinned_count(list: Text, keys: Ref) -> i32;
    fn pinned_named(list: Text, keys: Ref, shader: Text) -> i32;
}
unsafe extern "C-unwind" {
    fn feo_m8_key_count(list: Text, keys: Ref) -> i32;
    fn feo_m8_named(list: Text, keys: Ref, shader: Text) -> i32;
}

#[test]
fn live_and_profile_keys_match_the_driver() {
    for round in 0..1024_u64 {
        let name = |i: u64| format!("{:016x}", (round * 31 + i).wrapping_mul(0x9e3779b97f4a7c15));
        let length = round % 13;
        let separator = if round.is_multiple_of(3) { "" } else { "," };
        let list = CString::new((0..length).map(name).collect::<Vec<_>>().join(separator)).unwrap();
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let strings: Vec<_> = (0..round % 17)
                .map(|i| {
                    let value = CString::new(name(i + round % 7)).unwrap();
                    CFStringCreateWithCString(null(), value.as_ptr(), 0x08000100)
                })
                .collect();
            let keys = if round.is_multiple_of(5) {
                null()
            } else {
                CFSetCreate(
                    null(),
                    strings.as_ptr(),
                    strings.len() as isize,
                    (&raw const kCFTypeSetCallBacks).cast(),
                )
            };
            assert_eq!(
                feo_m8_key_count(list.as_ptr(), keys),
                pinned_count(list.as_ptr(), keys)
            );
            for key in [
                name(round % 16),
                name(0),
                name(length),
                name(25),
                format!("{}_cs", name(1)),
                String::new(),
            ] {
                let shader = CString::new(key).unwrap();
                let (names, key) = (list.as_ptr(), shader.as_ptr());
                assert_eq!(
                    feo_m8_named(names, keys, key),
                    pinned_named(names, keys, key)
                );
            }
            if !keys.is_null() {
                CFRelease(keys);
            }
            for string in strings {
                CFRelease(string);
            }
            objc_autoreleasePoolPop(pool);
        }
    }
}
