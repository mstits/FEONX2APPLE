//! Expose just the two installers to the Foundation-only differential.
#[path = "../front_lifecycle.rs"]
mod front_lifecycle;
#[path = "../metal_library.rs"]
pub mod metal_library;

mod front {
    use crate::metal_library::Id;
    use std::ffi::{CStr, c_char};

    unsafe extern "C" {
        fn fixture_class(name: *const c_char) -> Id;
        fn fixture_modal() -> i32;
    }

    pub fn class(name: &CStr) -> Id {
        unsafe { fixture_class(name.as_ptr()) }
    }

    pub fn modal() -> i32 {
        unsafe { fixture_modal() }
    }
}

mod front_display {
    use crate::metal_library::Id;
    use std::sync::atomic::AtomicI32;
    unsafe extern "C" {
        pub static G_FS_ENTERING: AtomicI32;
        pub static G_FS_EXITING: AtomicI32;
        pub static G_FS_STARTING: AtomicI32;
        pub static G_FULLSCREEN: AtomicI32;
        pub static G_WINDOW_COVERED: AtomicI32;
        pub fn layer_opaque_sync(screen: Id, full: i32);
        pub fn screen_match_apply();
        pub fn screen_refresh(screen: Id);
        pub fn win_fullscreen(window: Id) -> i32;
    }
}

mod front_home {
    unsafe extern "C" {
        pub fn bg_active() -> bool;
        pub fn dc_paused() -> bool;
        pub fn hq_close();
    }
}

mod front_input {
    unsafe extern "C" {
        pub static mut G_FOCUS_KEEP: i32;
        pub fn display_awake(on: i32);
        pub fn focus_sync();
        pub fn input_sync(key: i32, mini: i32, modal: i32);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn install_observers(win: metal_library::Id, view: metal_library::Id) {
    unsafe {
        front_lifecycle::occlusion(win);
        front_lifecycle::lifecycle(win, view);
    }
}
