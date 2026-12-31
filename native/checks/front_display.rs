//! Foundation-only doubles for the window owner and HDR notification sinks.
//! Keep the real host's Objective-C messaging and presentation policies.
#[path = "../front_display.rs"]
mod front_display;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../present.rs"]
mod present;

mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::{
        ffi::{CStr, c_void},
        ptr::null_mut,
        sync::atomic::{AtomicPtr, Ordering::SeqCst},
    };

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(crate) struct Size {
        pub(crate) width: f64,
        pub(crate) height: f64,
    }
    #[repr(C)]
    pub(crate) struct Rect {
        pub(crate) origin: [f64; 2],
        pub(crate) size: Size,
    }

    static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
    static LAYER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
    #[unsafe(no_mangle)]
    extern "C" fn set_window(window: Id, layer: Id) {
        WINDOW.store(window, SeqCst);
        LAYER.store(layer, SeqCst);
    }
    pub(crate) fn layer() -> Id {
        LAYER.load(SeqCst)
    }
    pub(crate) fn win() -> Id {
        WINDOW.load(SeqCst)
    }
    pub(crate) fn class(name: &CStr) -> Id {
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn ns(name: &CStr) -> Id {
        unsafe { string(name) }
    }
}

mod front_hdr {
    use crate::metal_library::Id;
    unsafe extern "C" {
        #[link_name = "mock_hdr"]
        pub(crate) fn hdr_screen(s: Id);
        #[link_name = "mock_menu"]
        pub(crate) fn hdr_menu_screen();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn screen_native_pixels(s: metal_library::Id) -> front::Size {
    unsafe { front_display::screen_native_pixels(s) }
}

#[unsafe(no_mangle)]
extern "C" fn set_flags(starting: i32, full: i32, covered: i32) {
    use front_display::*;
    use std::sync::atomic::Ordering::SeqCst;
    if starting != 0 {
        unsafe { start_fullscreen() }
    } else {
        G_FS_STARTING.store(0, SeqCst);
    }
    G_FULLSCREEN.store(full, SeqCst);
    G_WINDOW_COVERED.store(covered, SeqCst);
}
