// Rust harness for the shared Foundation doubles. Use the actual window,
// layer, geometry and Objective-C helpers from the front end.
#[allow(dead_code)]
#[path = "../front.rs"]
mod front;
#[path = "../front_dialog.rs"]
mod front_dialog;
#[path = "../metal_library.rs"]
mod metal_library;

mod front_home {
    pub(crate) unsafe fn bg_active() -> bool {
        false
    }
    pub(crate) unsafe fn dc_paused() -> bool {
        false
    }
}

mod front_input {
    unsafe extern "C" {
        pub(crate) fn input_modal_begin();
        pub(crate) fn input_modal_end();
    }
}

mod front_view {
    use std::sync::atomic::AtomicI32;
    #[unsafe(no_mangle)]
    pub(crate) static G_QUIT_WAITING: AtomicI32 = AtomicI32::new(0);
    unsafe extern "C" {
        pub(crate) fn request_app_terminate();
    }
}

mod touch {
    unsafe extern "C" {
        pub(crate) fn dm_touch_set(points: *const std::ffi::c_void, n: i32);
    }
}

mod front_display {
    use std::sync::atomic::AtomicI32;
    #[unsafe(no_mangle)]
    pub(crate) static G_HAS_WINDOW: AtomicI32 = AtomicI32::new(0);
    #[unsafe(no_mangle)]
    pub(crate) static G_FULLSCREEN: AtomicI32 = AtomicI32::new(0);
    #[unsafe(no_mangle)]
    pub(crate) static G_FS_STARTING: AtomicI32 = AtomicI32::new(0);
    #[unsafe(no_mangle)]
    pub(crate) static G_FS_ENTERING: AtomicI32 = AtomicI32::new(0);
    #[unsafe(no_mangle)]
    pub(crate) static G_FS_EXITING: AtomicI32 = AtomicI32::new(0);
}

mod game_profile {
    use std::ffi::c_char;
    #[repr(C)]
    pub(crate) struct Game {
        pub(crate) name: *const c_char,
    }
    unsafe extern "C" {
        pub(crate) fn dm_game_cur() -> *const Game;
        pub(crate) fn dm_game_app_title_id() -> *const c_char;
    }
}
