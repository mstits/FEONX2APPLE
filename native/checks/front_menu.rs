// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Only setup is under test. The harness supplies the separately tested
// submenus and retains the real arm64 Objective-C message signatures.
#[path = "../front_menu.rs"]
mod front_menu;
#[path = "../metal_library.rs"]
mod metal_library;

use metal_library::Id;

mod front {
    use crate::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    pub(crate) fn class(name: &CStr) -> Id {
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn ns(text: &CStr) -> Id {
        unsafe { string(text) }
    }
}
mod front_hdr {
    unsafe extern "C" {
        pub(crate) fn install_hdr_menu(window: super::Id);
    }
}
mod front_settings {
    unsafe extern "C" {
        pub(crate) fn dm_mac_menu_finalize(bar: super::Id);
    }
}
mod front_shot {
    unsafe extern "C" {
        pub(crate) fn shot_target() -> super::Id;
    }
}
mod pad_panel {
    unsafe extern "C" {
        pub(crate) fn front_controllers_menu() -> super::Id;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn build_menu(app: Id, view: Id, title: Id, top: i32, strict: i32) {
    unsafe { front_menu::setup(app, view, title, top, strict) }
}
