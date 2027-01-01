// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Exercise the production keyboard path through AppKit's copied monitor.
use std::ffi::c_char;

#[path = "../front_devices.rs"]
mod front_devices;
#[path = "../front_input.rs"]
mod front_input;
#[path = "../mapping.rs"]
mod mapping;
#[path = "../metal_library.rs"]
mod metal_library;

mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct Point(f64, f64);
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct Rect(Point, Point);
    unsafe extern "C" {
        fn mock_window() -> Id;
        fn mock_app() -> Id;
        fn mock_layer() -> Id;
        fn mock_modal(on: i32);
        pub(crate) fn sync_hold();
    }

    pub(crate) fn class(name: &CStr) -> Id {
        let class = match name.to_bytes() {
            b"NSNotificationCenter" => c"TestCenter",
            b"NSOperationQueue" => c"TestQueue",
            b"NSEvent" => c"TestMonitor",
            b"NSCharacterSet" => name,
            b"NSCursor" => c"TestCursor",
            b"NSProcessInfo" => c"TestProcess",
            _ => panic!("attempt to access a live device or window"),
        };
        unsafe { objc_getClass(class.as_ptr()) }
    }
    pub(crate) fn win() -> Id {
        unsafe { mock_window() }
    }
    pub(crate) fn app() -> Id {
        unsafe { mock_app() }
    }
    pub(crate) fn layer() -> Id {
        unsafe { mock_layer() }
    }
    pub(crate) fn set_modal(on: i32) {
        unsafe { mock_modal(on) }
    }
    pub(crate) fn ns(s: &CStr) -> Id {
        unsafe { string(s) }
    }
}

mod front_home {
    use crate::metal_library::Id;
    unsafe extern "C" {
        pub(crate) fn hq_start();
        pub(crate) fn bg_start();
        pub(crate) fn hq_log_setting();
        pub(crate) fn dc_count_changed(count: i32);
        pub(crate) fn hq_prompting() -> bool;
        pub(crate) fn hq_fade(view: Id, on: bool);
        pub(crate) fn hq_close();
        pub(crate) fn dc_handle_key(key: u16, down: i32) -> i32;
    }
}

mod haptics_apple {
    unsafe extern "C" {
        pub(crate) fn dm_haptics_apple_init();
    }
}

mod kbd_mac {
    type Object = *const std::ffi::c_void;
    type Text = *const super::c_char;
    include!(env!("TEST_KBD_FRONT"));
}

mod touch {
    pub(crate) type Touch = std::ffi::c_void;
}

mod front_view {
    #[unsafe(no_mangle)]
    pub(crate) static mut G_MOUSE_DOWN: i32 = 0;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn setup_devices(win: metal_library::Id) {
    unsafe { front_devices::setup(win) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_route() -> i32 {
    unsafe {
        i32::from(front_input::keyboard_enabled())
            | (i32::from(front_input::pad_enabled()) << 1)
            | (i32::from(front_input::merged()) << 2)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_reassign() {
    unsafe { front_input::pads_reassign() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_modal(open: i32) {
    unsafe {
        if open != 0 {
            front_input::input_modal_begin()
        } else {
            front_input::input_modal_end()
        }
    }
}
