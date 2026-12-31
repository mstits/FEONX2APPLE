// The framework boundary replaces live services with Objective-C doubles.
// All controller state, timers and notification delivery use one main thread.
use crate::metal_library::Id;
use std::ffi::{CStr, c_char};
unsafe extern "C" {
    fn fake_class(name: *const c_char) -> Id;
    fn fake_app() -> Id;
    fn fake_window() -> Id;
    fn fake_modal() -> i32;
}
mod front {
    use super::*;
    #[repr(C)]
    pub struct Rect(pub f64, pub f64, pub f64, pub f64);
    pub fn app() -> Id {
        unsafe { fake_app() }
    }
    pub fn win() -> Id {
        unsafe { fake_window() }
    }
    pub fn modal() -> i32 {
        unsafe { fake_modal() }
    }
    pub fn ns(s: &CStr) -> Id {
        unsafe { metal_library::string(s) }
    }
    pub fn class(name: &CStr) -> Id {
        unsafe { fake_class(name.as_ptr()) }
    }
}
mod front_input {
    unsafe extern "C" {
        pub fn display_awake(on: i32);
        pub fn input_sync(key: i32, mini: i32, modal: i32);
        pub fn focus_sync();
        pub fn pad_enabled() -> bool;
    }
}
mod front_view {
    unsafe extern "C" {
        pub static mut G_MOUSE_DOWN: i32;
        pub fn request_app_terminate();
    }
}
mod touch {
    unsafe extern "C" {
        pub fn dm_touch_set(t: *const std::ffi::c_void, n: i32);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_key(key: u16, down: i32) -> i32 {
    unsafe { front_home::dc_handle_key(key, down) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_prompt() -> bool {
    unsafe { front_home::hq_prompting() }
}
