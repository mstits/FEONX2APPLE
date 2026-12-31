// Foundation-only bridge. The fake run loop captures real NSTimers for deterministic firing.
#[path = "../front_hud.rs"]
mod front_hud;
#[path = "../metal_library.rs"]
mod metal_library;

mod front {
    use super::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Point {
        pub x: f64,
        pub y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Size {
        pub width: f64,
        pub height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Rect {
        pub origin: Point,
        pub size: Size,
    }

    unsafe extern "C" {
        fn test_win() -> Id;
        fn test_layer() -> Id;
    }

    pub fn win() -> Id {
        unsafe { test_win() }
    }
    pub fn layer() -> Id {
        unsafe { test_layer() }
    }
    pub fn ns(value: &CStr) -> Id {
        unsafe { string(value) }
    }
    pub fn class(name: &CStr) -> Id {
        let name = if name == c"NSRunLoop" {
            c"TestRunLoop"
        } else {
            name
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_hud(on: bool) {
    unsafe { front_hud::set_hud(on) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_fps(on: bool) {
    unsafe { front_hud::fps_overlay_set(on) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_flags() -> i32 {
    unsafe {
        i32::from(front_hud::hud_live_available())
            | (i32::from(front_hud::hud_on()) << 1)
            | (i32::from(front_hud::fps_on()) << 2)
    }
}
