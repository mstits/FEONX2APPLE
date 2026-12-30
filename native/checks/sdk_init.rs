//! Walk the linked SDK startup registrations as the Mac host does. The C and
//! Rust builds of this fixture must produce identical names, reasons and logs.
#[cfg(rust_port)]
#[path = "../force.rs"]
mod force;
#[cfg(rust_port)]
#[path = "../sdk_init.rs"]
mod sdk_init;

use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

#[repr(C)]
struct Registration {
    name: *const c_char,
    handler: Option<unsafe extern "C" fn()>,
    reason: *const c_char,
    alias: *const c_char,
}

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: *const c_char,
        section: *const c_char,
        size: *mut usize,
    ) -> *const Registration;
    fn dm_bigstack_teardown();
}

static GUEST: AtomicUsize = AtomicUsize::new(0);
static PROBES: AtomicUsize = AtomicUsize::new(0);

// The real host probes once in the registered entry, then again inside
// dm_log. A guarded call must already be off the guest stack at that point.
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(sp: usize) -> i32 {
    let base = GUEST.load(Relaxed);
    let guest = base != 0 && sp.abs_diff(base) < 64 * 1024;
    PROBES.fetch_add(if guest { 10 } else { 1 }, Relaxed);
    i32::from(guest)
}

fn main() {
    let mut size = 0;
    // SAFETY: The section is a dense table of hle_force_ent records in the
    // current executable. Both builds link only the seven no-argument calls.
    let handlers = unsafe {
        let ptr = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        );
        assert!(!ptr.is_null() && ptr.is_aligned());
        assert_eq!(size, 7 * size_of::<Registration>());
        let mut map = BTreeMap::new();
        for entry in std::slice::from_raw_parts(ptr, 7) {
            assert!(entry.alias.is_null() && !entry.name.is_null() && !entry.reason.is_null());
            let name = CStr::from_ptr(entry.name);
            let reason = CStr::from_ptr(entry.reason);
            assert!(map.insert(name, (reason, entry.handler.unwrap())).is_none());
        }
        map.into_iter()
            .map(|(name, (reason, handler))| {
                println!("{name:?} {reason:?}");
                handler
            })
            .collect::<Vec<_>>()
    };
    let mut order = [0, 1, 2, 3, 4, 5, 6];
    let mut seed = 0x874d9c27u32;
    for _ in 0..200 {
        for i in (1..order.len()).rev() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            order.swap(i, (seed >> 8) as usize % (i + 1));
        }
        for guarded in [false, true] {
            GUEST.store(if guarded { order.as_ptr().addr() } else { 0 }, Relaxed);
            for index in order {
                // SAFETY: The only registrations are void(void) SDK initializers.
                unsafe { handlers[index]() }
                assert_eq!(PROBES.swap(0, Relaxed), if guarded { 11 } else { 2 });
            }
        }
    }
    GUEST.store(0, Relaxed);
    unsafe { dm_bigstack_teardown() };
}
