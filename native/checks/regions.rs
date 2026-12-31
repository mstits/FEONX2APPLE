//! Test the same observation gates and memory snapshots as the C fixture.
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;
#[path = "../regions.rs"]
mod regions;

use std::ffi::{CStr, OsStr, c_char};
use std::os::unix::ffi::OsStrExt;

mod svc {
    unsafe extern "C" {
        pub(super) fn svc_alias_range(base: *mut *mut u8, size: *mut usize);
        fn fixture_bits(exposed: i32, len: *mut usize) -> *const u64;
        fn fixture_ready() -> i32;
    }

    pub(super) fn mem_init() {
        assert_eq!(unsafe { fixture_ready() }, 1);
    }

    pub(super) fn bg_sleep(sec: u32) -> bool {
        assert!(matches!(sec, 0 | 2));
        sec == 2
    }

    pub(super) fn with_alias<T>(f: impl FnOnce(usize, usize, &[u64], &[u64]) -> T) -> T {
        let (mut base, mut size) = (std::ptr::null_mut(), 0);
        unsafe { svc_alias_range(&mut base, &mut size) };
        let bits = |exposed| {
            let mut len = 0;
            let ptr = unsafe { fixture_bits(exposed, &mut len) };
            if len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(ptr, len) }
            }
        };
        f(base.addr(), size, bits(0), bits(1))
    }
}

#[unsafe(no_mangle)]
extern "C" fn rust_clear() {
    regions::region_table_clear();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rust_snapshot(path: *const c_char) {
    let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
    regions::regions_thread(OsStr::from_bytes(bytes).to_owned());
}

unsafe extern "C" {
    fn trials(native: i32, fault: i32);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let native = args.next().unwrap().parse().unwrap();
    let fault = args.next().unwrap().parse().unwrap();
    regions::feo_regions_init();
    unsafe { trials(native, fault) }
}
