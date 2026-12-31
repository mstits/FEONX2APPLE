//! Minimal host bridge for the synthetic HDR comparison.
#[path = "../front_hdr.rs"]
mod front_hdr;
#[allow(dead_code)]
#[path = "../front_prefs.rs"]
mod front_prefs;
#[path = "../mac_l10n.rs"]
mod mac_l10n;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../profile.rs"]
mod profile;

mod front {
    use super::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;
    unsafe extern "C" {
        fn test_win() -> Id;
        fn test_layer() -> Id;
    }
    pub(crate) fn win() -> Id {
        unsafe { test_win() }
    }
    pub(crate) fn layer() -> Id {
        unsafe { test_layer() }
    }
    pub(crate) fn class(name: &CStr) -> Id {
        let name = if name == c"CATransaction" {
            c"TestTransaction"
        } else {
            name
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn ns(name: &CStr) -> Id {
        unsafe { string(name) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_screen(screen: metal_library::Id) {
    unsafe {
        front_hdr::hdr_screen(screen);
        front_hdr::hdr_menu_screen();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_mute(muted: i32) {
    unsafe { front_hdr::mute_save_choice(muted) }
}
