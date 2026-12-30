// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Graphics service registrations for the macOS host. The guest pool is
//! accounted for but never dereferenced. Metal tracks its own allocations.
//! Hardware decoder probes must see an unavailable nvdrv service.
use core::ffi::{c_char, c_void};
use core::ptr::null;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering::Relaxed},
};

type Text = *const c_char;
type Pointer = *mut c_void;
unsafe extern "C" {
    fn dm_sdk_major() -> i32;
    fn dm_bigstack_enter();
    fn dm_log(format: Text, ...);
}

static POOL: Mutex<Option<usize>> = Mutex::new(None);
static OPEN_LOGGED: AtomicBool = AtomicBool::new(false);

fn pool() -> std::sync::MutexGuard<'static, Option<usize>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}
extern "C" fn initialize(_memory: Pointer, bytes: usize) {
    *pool() = Some(bytes);
    unsafe {
        dm_log(c"[dm] nv::InitializeGraphics: pool %.2f MB, recorded (the host's graphics layer allocates its own)".as_ptr(), bytes as f64 / 1048576.0);
    }
}
extern "C" fn finalize() {
    *pool() = None;
}
extern "C" fn require_graphics() {
    if pool().is_none() {
        unsafe {
            dm_log(c"[dm] FATAL nv::InitCheck: graphics not initialised (nv::InitializeGraphics was not called)".as_ptr());
        }
        std::process::abort();
    }
}
extern "C" fn system_ready(_who: Text, _n: usize) {}
unsafe extern "C" fn gpu_time(out: *mut i64, begin: u64, end: u64) -> u32 {
    if out.is_null() {
        return 0x2a2;
    }
    // The application has the entire modeled GPU timeline, even when idle.
    unsafe {
        out.write_unaligned(end.saturating_sub(begin) as i64);
    }
    0
}
unsafe extern "C" fn memory_info(out: *mut u64) {
    if out.is_null() {
        return;
    }
    // SDK 0 through 10 allocate only four counters. Unknown SDKs use eight.
    let old = (0..=10).contains(&unsafe { dm_sdk_major() });
    let size = pool().unwrap_or(0) as u64;
    let counters = [size, 0, size, 0, 0, 0, 0, 0];
    // SAFETY: the caller provides a writable SDK record of the indicated
    // size. Byte copies also handle a guest record with reduced alignment.
    unsafe {
        out.cast::<u8>()
            .copy_from_nonoverlapping(counters.as_ptr().cast(), if old { 32 } else { 64 });
    }
}
extern "C" fn dump() {
    let size = pool().unwrap_or(0);
    unsafe {
        dm_log(
            c"[dm] nv::DumpGraphicsMemoryInfo: pool %.2f MB, 0 used (host graphics layer)".as_ptr(),
            size as f64 / 1048576.0,
        );
    }
}

unsafe extern "C" fn open(path: Text) -> i32 {
    if !OPEN_LOGGED.swap(true, Relaxed) {
        let name = if path.is_null() {
            c"(null)".as_ptr()
        } else {
            path
        };
        unsafe {
            dm_log(c"[dm] [RED] nvdrv: cannot open %s (the host has no nvdrv; only hardware movie decoding uses it)".as_ptr(), name);
        }
    }
    -1
}
extern "C" fn close(_fd: i32) {}
const NOT_INITIALIZED: i32 = 3;
extern "C" fn ioctl(_fd: i32, _req: u32, _arg: Pointer, _n: usize) -> i32 {
    NOT_INITIALIZED
}
extern "C" fn map(_fd: i32) -> i32 {
    NOT_INITIALIZED
}
extern "C" fn event(_fd: i32, _id: u32, _ev: Pointer) -> i32 {
    NOT_INITIALIZED
}

// host/hle.h hle_force_ent and host/registration.h: the loader walks all
// entries in this Mach-O section as one array, with no intervening padding.
#[repr(C)]
struct Entry {
    name: Text,
    handler: *const c_void,
    reason: Text,
    alias: Text,
}
// SAFETY: all pointers refer to immutable static strings or executable text.
unsafe impl Sync for Entry {}
const _: () = assert!(size_of::<Entry>() == 32 && align_of::<Entry>() == 8);

// As with HLE_FORCE, enter through the host's guarded stack switch. All of
// these calls fit in argument registers. No guest stack arguments are copied.
macro_rules! service {
    ($name:literal,$reason:literal,$implementation:ident($($ty:ty),*) $(-> $result:ty)?)=>{{
        const _:unsafe extern "C" fn($($ty),*) $(->$result)?=$implementation;
        #[unsafe(naked)]
        unsafe extern "C" fn entry($(_: $ty),*) $(->$result)? {
            core::arch::naked_asm!(
                "adrp x16, {function}@PAGE",
                "add x16, x16, {function}@PAGEOFF",
                "b {enter}",
                function=sym $implementation,
                enter=sym dm_bigstack_enter,
            )
        }
        Entry{name:$name.as_ptr(),handler:entry as *const c_void,reason:$reason.as_ptr(),alias:null()}
    }}
}

// The installer roots only this symbol at the real host link. Other consumers
// of libfeo.a can discard the table and its host callbacks with -dead_strip.
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_nv_services: [Entry; 14] = [
    service!(
        c"_ZN2nv18InitializeGraphicsEPvm",
        c"NVN has been replaced wholesale with a host null device, so the driver glue layer has nothing to do; pool recorded for nv::GetGraphicsMemoryInfo",
        initialize(Pointer,usize)
    ),
    service!(
        c"_ZN2nv16FinalizeGraphicsEv",
        c"NVN has been replaced wholesale with a host null device, so the driver glue layer has nothing to do",
        finalize()
    ),
    service!(
        c"_ZN2nv9InitCheckEv",
        c"NVN has been replaced wholesale with a host null device, so the driver glue layer has nothing to do; nv::InitializeGraphics recorded on the host",
        require_graphics()
    ),
    service!(
        c"_ZN2nn2gs3sdk30CheckGraphicsSystemInitializedEPKcm",
        c"the graphics system is the host's graphics layer, up from the start",
        system_ready(Text,usize)
    ),
    service!(
        c"_ZN2nn2gs3sdk27QueryApplicationGpuTimeSpanEPNS_8TimeSpanEmm",
        c"application GPU scheduling time: the application is the only client of the host's GPU timeline",
        gpu_time(*mut i64,u64,u64)->u32
    ),
    service!(
        c"_ZN2nv21GetGraphicsMemoryInfoEPNS_10MemoryInfoE",
        c"NVN has been replaced wholesale with a host null device, so the driver glue layer has nothing to do; pool figures from nv::InitializeGraphics, no driver statistics",
        memory_info(*mut u64)
    ),
    service!(
        c"_ZN2nv22DumpGraphicsMemoryInfoEv",
        c"NVN has been replaced wholesale with a host null device, so the driver glue layer has nothing to do; the dump goes to the host log",
        dump()
    ),
    service!(
        c"NvOsDrvOpen",
        c"nvdrv open device: the host has no nvdrv, returns −1",
        open(Text)->i32
    ),
    service!(
        c"NvOsDrvClose",
        c"nvdrv close device; nothing to do",
        close(i32)
    ),
    service!(
        c"NvOsDrvIoctl",
        c"nvdrv ioctl: returns an error",
        ioctl(i32,u32,Pointer,usize)->i32
    ),
    service!(
        c"NvOsDrvIoctl2",
        c"nvdrv ioctl2: returns an error",
        ioctl(i32,u32,Pointer,usize)->i32
    ),
    service!(
        c"NvOsDrvIoctl3",
        c"nvdrv ioctl3: returns an error",
        ioctl(i32,u32,Pointer,usize)->i32
    ),
    service!(
        c"NvOsDrvMapSharedMem",
        c"nvdrv shared memory map: returns an error",
        map(i32)->i32
    ),
    service!(
        c"_Z17NvOsDrvQueryEventijPN2nn2os15SystemEventTypeE",
        c"nvdrv query event: returns an error",
        event(i32,u32,Pointer)->i32
    ),
];
