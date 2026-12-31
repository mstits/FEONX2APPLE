// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Test bindings. All event, activity, controller and view objects come
//! from the same synthetic Objective-C fixture as the pinned implementation.
mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct Rect {
        origin: Point,
        size: Point,
    }
    unsafe extern "C" {
        fn mock_window() -> Id;
        fn mock_layer() -> Id;
        fn mock_app() -> Id;
        fn mock_modal(on: i32);
        pub(crate) fn sync_hold();
    }
    pub(crate) fn class(name: &CStr) -> Id {
        let class = match name.to_bytes() {
            b"GCController" => c"TestPad",
            b"NSProcessInfo" => c"TestProcess",
            b"NSCursor" => c"TestCursor",
            b"NSCharacterSet" => name,
            _ => panic!("unexpected live class"),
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
    pub(crate) fn set_modal(value: i32) {
        unsafe { mock_modal(value) }
    }
    pub(crate) fn ns(s: &CStr) -> Id {
        unsafe { string(s) }
    }
}

mod front_home {
    use crate::metal_library::Id;
    unsafe extern "C" {
        pub(crate) fn hq_prompting() -> bool;
        pub(crate) fn hq_fade(view: Id, on: bool);
        pub(crate) fn hq_close();
        pub(crate) fn dc_handle_key(key: u16, down: i32) -> i32;
    }
}

mod front_view {
    #[unsafe(no_mangle)]
    pub(crate) static mut G_MOUSE_DOWN: i32 = 0;
}

mod touch {
    #[repr(C)]
    pub(crate) struct Touch {
        id: u32,
        x: f32,
        y: f32,
    }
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

#[unsafe(no_mangle)]
unsafe extern "C" fn test_reassign() {
    unsafe { front_input::pads_reassign() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_route() -> i32 {
    unsafe {
        i32::from(front_input::keyboard_enabled())
            | (i32::from(front_input::pad_enabled()) << 1)
            | (i32::from(front_input::merged()) << 2)
    }
}
