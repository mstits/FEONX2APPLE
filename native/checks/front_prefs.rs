//! Foundation-only bridge for comparing the live settings helpers.
#[path = "../front_prefs.rs"]
mod front_prefs;
#[path = "../mac_l10n.rs"]
mod mac_l10n;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../profile.rs"]
mod profile;

use metal_library::Id;
use std::ffi::{CStr, c_char};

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

#[unsafe(no_mangle)]
unsafe extern "C" fn test_lock(env: *const c_char) -> i32 {
    unsafe { front_prefs::setting_lock(CStr::from_ptr(env)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_label(lock: i32, current: Id) -> Id {
    unsafe { front_prefs::lock_subtitle(lock, current) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_subtitle(item: Id, subtitle: Id) {
    unsafe { front_prefs::set_subtitle(item, subtitle) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_default(env: *const c_char, fallback: Id, path: Id) -> Id {
    unsafe { front_prefs::default_in(CStr::from_ptr(env), fallback, path) }
}
