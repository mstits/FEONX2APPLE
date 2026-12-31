// Stand in for sibling front-end modules, exposing effects to front_view.m.
mod front {
    use crate::metal_library::{Id, objc_getClass};
    use std::ffi::CStr;

    #[repr(C)]
    #[derive(Default, Clone, Copy, PartialEq)]
    pub struct Point {
        pub x: f64,
        pub y: f64,
    }
    #[repr(C)]
    #[derive(Default, Clone, Copy, PartialEq)]
    pub struct Size {
        pub width: f64,
        pub height: f64,
    }
    #[repr(C)]
    #[derive(Default, Clone, Copy, PartialEq)]
    pub struct Rect {
        pub origin: Point,
        pub size: Size,
    }
    unsafe extern "C" {
        static NSApp: Id;
        pub fn sync_hold();
        pub fn sync_keep_on_top(on: bool);
        pub fn fs_failed();
        pub fn fs_exit_failed();
    }
    pub fn app() -> Id {
        unsafe { NSApp }
    }
    pub fn class(name: &CStr) -> Id {
        let name = if name == c"CAMetalLayer" {
            c"FixtureMetalLayer"
        } else if name == c"NSView" {
            c"FixtureView"
        } else {
            name
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
}
mod front_input {
    unsafe extern "C" {
        pub fn keyboard_enabled() -> bool;
        pub fn merged() -> bool;
        pub fn pads_reassign();
    }
}
mod front_hdr {
    unsafe extern "C" {
        pub fn mute_save_choice(on: i32);
    }
}
mod front_display {
    use crate::{front::Size, metal_library::Id};
    use std::sync::atomic::AtomicI32;

    #[unsafe(no_mangle)]
    pub static G_FS_ENTERING: AtomicI32 = AtomicI32::new(0);
    #[unsafe(no_mangle)]
    pub static G_FS_EXITING: AtomicI32 = AtomicI32::new(0);

    unsafe extern "C" {
        pub fn win_fullscreen(win: Id) -> i32;
        pub fn screen_native_pixels(screen: Id) -> Size;
    }
}
#[unsafe(no_mangle)]
extern "C" fn current_owner() -> i32 {
    unsafe { front_view::G_MOUSE_DOWN }
}
