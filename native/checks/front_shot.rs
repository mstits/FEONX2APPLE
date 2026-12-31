// Foundation-only comparison. front_shot.sh supplies the real message helpers.
mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    #[derive(Clone, Copy)]
    #[repr(C)]
    pub struct Point {
        pub x: f64,
        pub y: f64,
    }
    #[derive(Clone, Copy)]
    #[repr(C)]
    pub struct Size {
        pub width: f64,
        pub height: f64,
    }
    #[derive(Clone, Copy)]
    #[repr(C)]
    pub struct Rect {
        pub origin: Point,
        pub size: Size,
    }

    unsafe extern "C" {
        fn test_window() -> Id;
        fn test_layer() -> Id;
    }
    pub fn class(name: &CStr) -> Id {
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub fn ns(s: &CStr) -> Id {
        unsafe { string(s) }
    }
    pub fn win() -> Id {
        unsafe { test_window() }
    }
    pub fn layer() -> Id {
        unsafe { test_layer() }
    }
}
mod front_home {
    use crate::metal_library::Id;
    unsafe extern "C" {
        pub fn fade(view: Id, visible: bool, duration: f64);
        pub fn hq_fade(view: Id, visible: bool);
    }
}
