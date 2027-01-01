// The window check links Foundation and the Rust display policy only. The
// separate per-component comparisons cover each registration block in detail.
use metal_library::Id;

mod front {
    use super::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct Point {
        pub(crate) x: f64,
        pub(crate) y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct Size {
        pub(crate) width: f64,
        pub(crate) height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct Rect {
        pub(crate) origin: Point,
        pub(crate) size: Size,
    }

    unsafe extern "C" {
        fn test_window() -> Id;
        fn test_app() -> Id;
    }

    pub(crate) fn app() -> Id {
        unsafe { test_app() }
    }
    pub(crate) fn win() -> Id {
        unsafe { test_window() }
    }
    pub(crate) fn class(name: &CStr) -> Id {
        let name = match name.to_bytes() {
            b"NSApplication" => c"TestApp",
            b"CAMetalLayer" => c"FixtureLayer",
            b"NSWindow" => c"FixtureWindow",
            b"NSColor" => c"FixtureColor",
            b"NSScreen" => c"FixtureScreen",
            _ => name,
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn ns(value: &CStr) -> Id {
        unsafe { string(value) }
    }
}

mod game_profile {
    #[repr(C)]
    pub(crate) struct Game {
        pub(crate) name: *const std::ffi::c_char,
    }
    unsafe extern "C" {
        pub(crate) fn dm_game_cur() -> *const Game;
    }
}
mod front_cursor {
    use super::Id;
    unsafe extern "C" {
        fn test_prepare(hidden: *mut bool) -> f64;
        #[link_name = "test_cursor"]
        pub(crate) fn install(win: Id, idle: f64, hidden: bool);
    }

    pub(crate) unsafe fn prepare() -> (f64, bool) {
        let mut hidden = false;
        let idle = unsafe { test_prepare(&mut hidden) };
        (idle, hidden)
    }
}
mod front_view {
    use super::Id;
    pub(crate) unsafe fn register_view_classes() {}
    unsafe extern "C" {
        pub(crate) fn guest_tramp(arg: Id) -> Id;
    }
}
mod front_display {
    use super::Id;
    use std::sync::atomic::AtomicI32;
    pub(crate) static G_HAS_WINDOW: AtomicI32 = AtomicI32::new(0);
    unsafe extern "C" {
        pub(crate) fn layer_opaque_sync(screen: Id, full: i32);
        pub(crate) fn screen_refresh(screen: Id);
    }
}
mod front_input {
    pub(crate) static mut G_FOCUS_KEEP: i32 = 0;
}
mod front_hdr {
    use super::Id;
    unsafe extern "C" {
        pub(crate) fn front_hdr_layer_apply(layer: Id, mode: i32);
    }
}
mod front_hud {
    use super::Id;
    unsafe extern "C" {
        pub(crate) fn dm_mac_hud_init(layer: Id);
        pub(crate) fn dm_mac_fps_init();
    }
}
mod front_screen {
    use super::Id;
    unsafe extern "C" {
        pub(crate) fn place(window: Id, view: Id);
    }
}
mod front_lifecycle {
    use super::Id;
    unsafe extern "C" {
        pub(crate) fn occlusion(win: Id);
        pub(crate) fn lifecycle(win: Id, view: Id);
    }
}
mod front_fullscreen {
    use super::Id;
    unsafe extern "C" {
        pub(crate) fn startup(win: Id);
    }
}
mod front_devices {
    use super::Id;
    unsafe extern "C" {
        #[link_name = "test_devices"]
        pub(crate) fn setup(win: Id);
    }
}
mod front_menu {
    use super::Id;
    unsafe extern "C" {
        #[link_name = "test_menu"]
        pub(crate) fn setup(app: Id, view: Id, title: Id, top: i32, strict: i32);
    }
}

#[unsafe(no_mangle)]
extern "C" fn test_published(reset: bool) -> i32 {
    use front_display::G_HAS_WINDOW;
    use std::sync::atomic::Ordering::SeqCst;
    if reset {
        G_HAS_WINDOW.swap(0, SeqCst)
    } else {
        G_HAS_WINDOW.load(SeqCst)
    }
}

#[unsafe(no_mangle)]
extern "C" fn test_focus() -> i32 {
    unsafe { front_input::G_FOCUS_KEEP }
}
