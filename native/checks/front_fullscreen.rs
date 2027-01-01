// The fixture supplies a Foundation-only app and the display callbacks.
// Keep the real Objective-C messaging, block ABI and Rust observer lifetime.
#[path = "../front_fullscreen.rs"]
mod front_fullscreen;
#[path = "../metal_library.rs"]
mod metal_library;

mod front {
    use crate::metal_library::{Id, objc_getClass};
    use std::ffi::CStr;

    unsafe extern "C" {
        static NSApp: Id;
    }
    pub(crate) fn class(name: &CStr) -> Id {
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn app() -> Id {
        unsafe { NSApp }
    }
}

mod front_display {
    use crate::metal_library::Id;
    use std::sync::atomic::AtomicI32;

    #[unsafe(no_mangle)]
    pub(crate) static G_FS_STARTING: AtomicI32 = AtomicI32::new(0);

    unsafe extern "C" {
        pub(crate) fn start_fullscreen();
        pub(crate) fn layer_opaque_sync(screen: Id, fullscreen: i32);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn startup(win: metal_library::Id) {
    unsafe { front_fullscreen::startup(win) }
}
