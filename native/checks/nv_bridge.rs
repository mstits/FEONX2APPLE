//! Link the same test binary against the original registrations and the Rust
//! replacement. Walk the actual Mach-O section through the host stack switch.
use core::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::atomic::{AtomicI32, AtomicUsize, Ordering::Relaxed},
};
use std::collections::BTreeMap;

type Text = *const c_char;
type Handle = *mut c_void;
#[repr(C)]
struct Registration {
    name: Text,
    handler: *const c_void,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const u8;
}

static SDK: AtomicI32 = AtomicI32::new(0);
static STACK: AtomicUsize = AtomicUsize::new(0);
static SWITCHES: AtomicUsize = AtomicUsize::new(0);

// Synthetic host callbacks. Alternate between the normal entry and the
// guarded host stack without registering a guest or executing guest code.
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(sp: usize) -> i32 {
    let anchor = STACK.load(Relaxed);
    i32::from(anchor != 0 && sp.abs_diff(anchor) < 64 * 1024)
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_major() -> i32 {
    let here = 0u8;
    let anchor = STACK.load(Relaxed);
    if anchor != 0 && std::ptr::from_ref(&here).addr().abs_diff(anchor) >= 64 * 1024 {
        SWITCHES.fetch_add(1, Relaxed);
    }
    SDK.load(Relaxed)
}

fn table() -> BTreeMap<&'static CStr, *const c_void> {
    let mut n = 0;
    // SAFETY: the host and fixture are both arm64 Mach-O. The size and
    // alignment checks precede all reads of the executable's section data.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut n,
        );
        assert!(!p.is_null());
        assert_eq!(size_of::<Registration>(), 32);
        assert_eq!(n, 14 * size_of::<Registration>());
        assert_eq!(p.addr() % align_of::<Registration>(), 0);
        let mut names = BTreeMap::new();
        let mut lines = BTreeMap::new();
        for row in std::slice::from_raw_parts(p.cast::<Registration>(), 14) {
            assert!(!row.name.is_null() && !row.reason.is_null());
            assert!(row.alias.is_null() && !row.handler.is_null());
            let name = CStr::from_ptr(row.name);
            let reason = CStr::from_ptr(row.reason);
            assert!(names.insert(name, row.handler).is_none());
            lines.insert(name, reason);
        }
        for (name, reason) in lines {
            println!("{name:?} {reason:?}");
        }
        names
    }
}

fn main() {
    let entries = table();
    // SAFETY: each typed call below uses the signature from hle_nv.c or
    // hle_nvdrv.c, including the 64-bit time and SDK-dependent output sizes.
    macro_rules! lookup {
        ($name:literal,$sig:ty) => {
            unsafe { core::mem::transmute::<*const c_void, $sig>(entries[$name]) }
        };
    }
    let initialize = lookup!(
        c"_ZN2nv18InitializeGraphicsEPvm",
        unsafe extern "C" fn(Handle, usize)
    );
    let finalize = lookup!(c"_ZN2nv16FinalizeGraphicsEv", unsafe extern "C" fn());
    let ready = lookup!(c"_ZN2nv9InitCheckEv", unsafe extern "C" fn());
    let check = lookup!(
        c"_ZN2nn2gs3sdk30CheckGraphicsSystemInitializedEPKcm",
        unsafe extern "C" fn(Text, usize)
    );
    let gpu_time = lookup!(
        c"_ZN2nn2gs3sdk27QueryApplicationGpuTimeSpanEPNS_8TimeSpanEmm",
        unsafe extern "C" fn(*mut i64, u64, u64) -> u32
    );
    let info = lookup!(
        c"_ZN2nv21GetGraphicsMemoryInfoEPNS_10MemoryInfoE",
        unsafe extern "C" fn(*mut u64)
    );
    let dump = lookup!(c"_ZN2nv22DumpGraphicsMemoryInfoEv", unsafe extern "C" fn());
    let open = lookup!(c"NvOsDrvOpen", unsafe extern "C" fn(Text) -> i32);
    let close = lookup!(c"NvOsDrvClose", unsafe extern "C" fn(i32));
    let map = lookup!(c"NvOsDrvMapSharedMem", unsafe extern "C" fn(i32) -> i32);
    let query = lookup!(
        c"_Z17NvOsDrvQueryEventijPN2nn2os15SystemEventTypeE",
        unsafe extern "C" fn(i32, u32, Handle) -> i32
    );
    let controls = [c"NvOsDrvIoctl", c"NvOsDrvIoctl2", c"NvOsDrvIoctl3"].map(|name| unsafe {
        core::mem::transmute::<*const c_void, unsafe extern "C" fn(i32, u32, Handle, usize) -> i32>(
            entries[name],
        )
    });
    let mut storage = [0x73u8; 256];
    for i in 0..400usize {
        let major = [-1, 0, 1, 3, 8, 9, 10, 11, 12, 20, 22][(i / 2) % 11];
        SDK.store(major, Relaxed);
        let switched = i % 2 == 1;
        STACK.store(if switched { storage.as_ptr().addr() } else { 0 }, Relaxed);
        let check_record = |pool: usize| {
            let mut block = [0xa5a5_a5a5_a5a5_a5a5u64; 10];
            let mut expected = block;
            let n = if (0..=10).contains(&major) { 4 } else { 8 };
            expected[1..=n].fill(0);
            expected[1] = pool as u64;
            expected[3] = pool as u64;
            unsafe {
                info(block[1..].as_mut_ptr());
            }
            assert_eq!(block, expected, "SDK {major} iteration {i}");
        };
        let size = match i % 8 {
            0 => 0,
            1 => usize::MAX,
            2 => 4096,
            _ => i * 0x1_0000_0413,
        };
        let (begin, end) = match i % 5 {
            0 => (0, u64::MAX),
            1 => (u64::MAX, 0),
            2 => (13, 13),
            _ => (i as u64, i as u64 * 1709),
        };
        let mut elapsed = -1;
        unsafe {
            check_record(0);
            initialize(storage.as_mut_ptr().cast(), size);
            ready();
            check(c"synthetic".as_ptr(), 9);
            check_record(size);
            assert_eq!(gpu_time(&mut elapsed, begin, end), 0);
            assert_eq!(elapsed, end.saturating_sub(begin) as i64);
            dump();
            finalize();
            check_record(0);
            assert_eq!(
                open(if switched {
                    null()
                } else {
                    c"synthetic".as_ptr()
                }),
                -1
            );
            close(i as i32);
            assert_eq!(map(i as i32), 3);
            assert_eq!(query(-1, i as u32, null_mut()), 3);
            for ioctl in controls {
                assert_eq!(
                    ioctl(-1, i as u32, storage.as_mut_ptr().cast(), storage.len()),
                    3
                );
            }
        }
        assert_eq!(storage, [0x73; 256]);
        println!("{i} {major} {size} {elapsed}");
    }
    STACK.store(0, Relaxed);
    assert!(
        SWITCHES.load(Relaxed) >= 600,
        "guarded stack was never used"
    );
}
