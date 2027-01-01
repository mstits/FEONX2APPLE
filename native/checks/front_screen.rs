//! Route the host's NSScreen lookup to a Foundation-only test class.
#[path = "../front_screen.rs"]
mod front_screen;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../present.rs"]
mod present;

mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    #[repr(C)]
    pub(crate) struct Point {
        pub(crate) x: f64,
        pub(crate) y: f64,
    }
    #[repr(C)]
    pub(crate) struct Size {
        pub(crate) width: f64,
        pub(crate) height: f64,
    }
    #[repr(C)]
    pub(crate) struct Rect {
        pub(crate) origin: Point,
        pub(crate) size: Size,
    }

    pub(crate) fn class(name: &CStr) -> Id {
        let class = if name == c"NSScreen" {
            c"ScreenDouble"
        } else {
            name
        };
        unsafe { objc_getClass(class.as_ptr()) }
    }

    pub(crate) fn ns(value: &CStr) -> Id {
        unsafe { string(value) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn place_window(win: metal_library::Id, view: metal_library::Id) {
    unsafe { front_screen::place(win, view) }
}
