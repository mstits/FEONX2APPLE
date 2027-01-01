//! Link the actual keyboard parser and preferences domain against a mock bundle.
#[path = "../front_keymap.rs"]
mod front_keymap;
#[allow(dead_code)]
#[path = "../front_prefs.rs"]
mod front_prefs;
#[path = "../mac_l10n.rs"]
mod mac_l10n;
#[path = "../mapping.rs"]
mod mapping;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../profile.rs"]
mod profile;

mod front {
    use super::metal_library::{Id, objc_getClass, string};
    use std::ffi::CStr;

    pub(crate) fn class(name: &CStr) -> Id {
        let name = if name == c"NSBundle" {
            c"TestBundle"
        } else {
            name
        };
        unsafe { objc_getClass(name.as_ptr()) }
    }
    pub(crate) fn ns(name: &CStr) -> Id {
        unsafe { string(name) }
    }
}
