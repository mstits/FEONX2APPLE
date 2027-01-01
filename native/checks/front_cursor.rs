// AppKit objects are provided by the same fixtures as the pinned implementation.
#[path = "../front_cursor.rs"]
mod front_cursor;
#[path = "../metal_library.rs"]
mod metal_library;

mod front {
    use crate::metal_library::{Id, objc_getClass};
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
        fn test_app() -> Id;
    }

    pub(crate) fn app() -> Id {
        unsafe { test_app() }
    }

    pub(crate) fn class(name: &CStr) -> Id {
        let fixture = match name.to_bytes() {
            b"NSCursor" => c"TestCursor",
            b"NSEvent" => c"TestEvent",
            b"NSTimer" => c"TestTimer",
            _ => panic!("unexpected AppKit class"),
        };
        unsafe { objc_getClass(fixture.as_ptr()) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_prepare(start: *mut bool) -> f64 {
    unsafe {
        let (idle, hidden) = front_cursor::prepare();
        start.write(hidden);
        idle
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_install(win: metal_library::Id, idle: f64, hidden: bool) {
    unsafe { front_cursor::install(win, idle, hidden) }
}
