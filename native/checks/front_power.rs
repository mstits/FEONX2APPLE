//! Restrict observer registration and process queries to the Foundation test doubles.
#[path = "../front_power.rs"]
mod front_power;
#[path = "../metal_library.rs"]
mod metal_library;

mod front {
    use crate::metal_library::{Id, objc_getClass};
    use std::ffi::CStr;

    pub(crate) fn class(name: &CStr) -> Id {
        let mock = match name.to_bytes() {
            b"NSProcessInfo" => c"TestProcessInfo",
            b"NSNotificationCenter" => c"TestNotificationCenter",
            _ => panic!("unexpected class {name:?}"),
        };
        unsafe { objc_getClass(mock.as_ptr()) }
    }
}
