// Foundation fixtures retain the actual preference policy and menu delegate.
// The separately compared HUD surface is represented by a state recorder.
#[path = "../front_prefs.rs"]
mod front_prefs;
#[path = "../front_settings.rs"]
mod front_settings;
#[path = "../metal_library.rs"]
mod metal_library;

mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;
    pub(crate) fn class(name: &CStr) -> Id {
        let name = if name == c"NSBundle" {
            c"FixtureBundle"
        } else {
            name
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn ns(name: &CStr) -> Id {
        unsafe { string(name) }
    }
}

mod front_hud {
    unsafe extern "C" {
        pub(crate) fn fps_on() -> bool;
        pub(crate) fn hud_on() -> bool;
        pub(crate) fn fps_overlay_set(value: bool);
        pub(crate) fn set_hud(on: bool);
        pub(crate) fn hud_live_available() -> bool;
    }
}

mod mac_l10n {
    use crate::metal_library::Id;
    use std::ffi::c_char;
    unsafe extern "C" {
        pub(crate) fn dm_mac_l10n_apply(menu: Id);
        pub(crate) fn dm_mac_menu_str(key: *const c_char, fallback: Id) -> Id;
        pub(crate) fn dm_mac_menu_fmt1(key: *const c_char, fallback: Id, sub: Id) -> Id;
    }
}
mod profile {
    #[repr(C)]
    pub(crate) struct Game {
        pub(crate) id: *const std::ffi::c_char,
        pub(crate) opmode: i32,
    }
}
mod game_profile {
    unsafe extern "C" {
        pub(crate) fn dm_game_cur() -> *const crate::profile::Game;
    }
}
