// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Select the Mac keyboard map at startup. Return a +0 NSString in the
//! caller's autorelease pool, or nil to leave the default bindings in place.
use crate::{
    front::{class, ns},
    front_prefs::{preferences_domain, setting_lock},
    mapping::input_map_valid,
    metal_library::{Id, objc_msgSend, sel_registerName, send},
};
use std::{
    env::var_os,
    ffi::{CString, c_char, c_void},
    io::Write,
};

type Cf = *const c_void;
const NIL: Id = std::ptr::null_mut();
const UTF8: usize = 4;

unsafe extern "C" {
    fn CFPreferencesCopyAppValue(key: Cf, domain: Cf) -> Cf;
    fn objc_autorelease(object: Id) -> Id;
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_front_keymap() -> Id {
    let domain = preferences_domain();
    // Standalone hosts lack a launch list. Explicit overrides go straight to
    // the host parser, which can apply the valid entries of a partial map.
    if let Some(value) = var_os("DM_KEYMAP")
        && (var_os("DM_ENV_LAUNCH_KEYS").is_none() || unsafe { setting_lock(c"DM_KEYMAP") } != 0)
    {
        return CString::new(value.into_encoded_bytes()).map_or(NIL, |s| ns(&s));
    }

    if domain.is_null() || var_os("DM_SAVED_CHOICES").is_some_and(|v| v == "0") {
        return NIL;
    }
    unsafe {
        let saved = CFPreferencesCopyAppValue(ns(c"launcher.DM_KEYMAP"), domain);
        if saved.is_null() {
            return NIL;
        }
        // Saved choices must pass the whole keyboard grammar and byte limit.
        let value = objc_autorelease(saved.cast_mut());
        if send!(value, c"isKindOfClass:", Id => class(c"NSString"); bool)
            && send!(value, c"lengthOfBytesUsingEncoding:", usize => UTF8; usize) <= 1023
            && input_map_valid(send!(value, c"UTF8String"; *const c_char), 0) != 0
        {
            return value;
        }
    }
    let _ = writeln!(
        std::io::stderr(),
        "[RED] saved DM_KEYMAP ignored: invalid input map"
    );
    NIL
}
