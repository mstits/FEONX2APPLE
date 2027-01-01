//! Kernel and host callbacks for both dispatchers. Only the synthetic service
//! thread touches mappings. Initialization and stack tests use real threads.
use super::{PAGE, service::ReadOnlyShmem};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
};

pub(super) const ARM32_AUX: u32 = 0x0a00_0000;

#[unsafe(no_mangle)]
static mut g_flag: [i32; 6] = [0; 6];
#[unsafe(no_mangle)]
pub(super) static mut g_is_arm32: i32 = 0;
#[unsafe(no_mangle)]
pub(super) static mut g_guest32_base: *mut u8 = ptr::null_mut();

#[unsafe(no_mangle)]
extern "C" fn arm32_alloc_aux(size: usize, align: usize) -> u32 {
    // The loader publishes ARM32 mode before creating the worker threads.
    assert_ne!(unsafe { g_is_arm32 }, 0);
    assert_eq!((size, align), (PAGE, PAGE));
    ARM32_AUX
}

pub(super) static CALLS: AtomicU32 = AtomicU32::new(0);
pub(super) static PREP: AtomicU32 = AtomicU32::new(0);
pub(super) static TRACES: AtomicU32 = AtomicU32::new(0);
static EVENTS: AtomicU32 = AtomicU32::new(0);
static WAITS: AtomicU32 = AtomicU32::new(0);
static POLLS: AtomicU32 = AtomicU32::new(0);

pub(super) fn check_dispatch_counts() {
    for counter in [&EVENTS, &WAITS, &POLLS] {
        assert_eq!(counter.load(Relaxed), 256);
    }
}

#[unsafe(no_mangle)]
extern "C" fn hlecount_svc(_: i32) {
    CALLS.fetch_add(1, Relaxed);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn svc_thread(number: i32, regs: *mut u64) -> i32 {
    if number != 0x18 {
        return 0;
    }
    EVENTS.fetch_add(1, Relaxed);
    // SAFETY: svc_dispatch passes the caller's complete register frame.
    unsafe { *regs = *regs.add(1) ^ 0x187 };
    1
}

pub(super) static READ_ONLY: [u8; 32768] = {
    let mut data = [0; 32768];
    data[0] = 0x88;
    data[32767] = 0x23;
    data
};
static SHARED: ReadOnlyShmem = ReadOnlyShmem {
    bytes: READ_ONLY.as_ptr(),
    size: READ_ONLY.len(),
};

#[unsafe(no_mangle)]
extern "C" fn hle_get_readonly_shmem(handle: u32) -> *const ReadOnlyShmem {
    if handle == 0x42 { &SHARED } else { ptr::null() }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Transfer {
    address: usize,
    size: usize,
    owner_perm: u32,
}
const _: () = assert!(size_of::<Transfer>() == 24);
static TRANSFER: Mutex<Option<Transfer>> = Mutex::new(None);

#[unsafe(no_mangle)]
extern "C" fn hle_new_transfer_memory(memory: Transfer) -> u32 {
    *TRANSFER.lock().unwrap() = Some(memory);
    0x43
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hle_get_transfer_memory(handle: u32, out: *mut Transfer) -> i32 {
    if handle == 0x43
        && let Some(memory) = *TRANSFER.lock().unwrap()
        && memory.size != 0
    {
        // SAFETY: the mapping API supplies one writable transfer descriptor.
        unsafe { out.write(memory) };
        return 1;
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_write_prepare(address: *mut c_void, len: usize) {
    assert!(!address.is_null() && len != 0);
    PREP.fetch_add(1, Relaxed);
}

#[unsafe(no_mangle)]
extern "C" fn dm_backtrace(fp: u64) {
    assert_eq!(
        fp,
        if super::enabled("TEST_BREAK") {
            0
        } else {
            0x88
        }
    );
    TRACES.fetch_add(1, Relaxed);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_clock_poll(site: u64, regs: *const u64) {
    assert_eq!(site, 0x1234);
    // SAFETY: the clock observer receives the active caller's register frame.
    assert_eq!(unsafe { *regs }, 0x42);
    POLLS.fetch_add(1, Relaxed);
}

#[unsafe(no_mangle)]
extern "C" fn guest_clock_read_wait() {
    WAITS.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn guest_ticks() -> u64 {
    0xabcdef
}
#[unsafe(no_mangle)]
extern "C" fn dm_entropy64() -> u64 {
    0x2345
}
#[unsafe(no_mangle)]
extern "C" fn thr_limit_used() -> i32 {
    13
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_ounce() -> i32 {
    i32::from(super::enabled("TEST_OUNCE"))
}
#[unsafe(no_mangle)]
extern "C" fn dm_ue_heap_owns(_: u64, _: u64) -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn gate_obs_set(_: i32, _: Option<unsafe extern "C" fn(*mut u64, i32)>) {}

#[unsafe(no_mangle)]
extern "C" fn dm_host_has_shell_quit() -> i32 {
    0
}

unsafe extern "C" {
    fn _exit(status: i32) -> !;
    fn write(fd: i32, data: *const c_void, size: usize) -> isize;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_host_shutdown(reason: *const c_char) {
    // SAFETY: both dispatcher implementations supply a constant C string.
    assert_eq!(unsafe { CStr::from_ptr(reason) }, c"svcExitProcess");
    unsafe { _exit(71) }
}

#[unsafe(no_mangle)]
extern "C" fn dm_teardown_park_self() {
    unsafe { _exit(72) }
}

#[unsafe(no_mangle)]
extern "C" fn dm_session_events_end_crash_exit(code: i32) {
    assert_eq!(code, 42);
    // The dispatcher immediately calls _exit, without flushing stdio.
    let bytes = b"crash\n";
    assert_eq!(unsafe { write(1, bytes.as_ptr().cast(), bytes.len()) }, 6);
}
