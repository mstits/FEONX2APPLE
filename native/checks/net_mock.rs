//! Deterministic scheduler, guest symbols and recording transport.
//! No descriptor or resolver operation here invokes a host backend.
use super::{Arg, PollFd, Ptr, Text, dm_sk_close, dm_sk_socket};
use std::{
    arch::{asm, global_asm},
    cell::{Cell, RefCell},
    ffi::CStr,
    ptr::null_mut,
    sync::atomic::{AtomicI32, Ordering},
};

thread_local! {
    pub(super) static NATIVE: Cell<bool> = const { Cell::new(false) };
    pub(super) static MODE: Cell<i32> = const { Cell::new(0) };
    pub(super) static PARKING: Cell<bool> = const { Cell::new(false) };
    pub(super) static REUSE: Cell<i32> = const { Cell::new(0) };
    pub(super) static TRACE: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
    static ROUND: Cell<i32> = const { Cell::new(0) };
    static GUEST_ERROR: Cell<i32> = const { Cell::new(0) };
    static NOW: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn reset(native: bool, round: i32) {
    NATIVE.set(native);
    MODE.set(0);
    NOW.set(0);
    GUEST_ERROR.set(0);
    ROUND.set(round);
    TRACE.with_borrow_mut(Vec::clear);
}

pub(super) fn record(value: impl Into<i64>) {
    TRACE.with_borrow_mut(|log| {
        assert!(log.len() < 8192);
        log.push(value.into());
    });
}

pub(super) fn bytes(data: &[u8]) {
    TRACE.with_borrow_mut(|log| {
        assert!(log.len() + data.len() <= 8192);
        log.extend(data.iter().copied().map(i64::from));
    });
}

// Stable Rust thread_local! cannot export the Darwin __thread variable
// expected by both implementations. Supply the same TLV as the host.
global_asm!(
    ".tbss _dm_host_work$tlv$init, 4, 2",
    ".section __DATA,__thread_vars,thread_local_variables",
    ".p2align 3",
    ".globl _dm_host_work",
    "_dm_host_work:",
    ".quad __tlv_bootstrap, 0, _dm_host_work$tlv$init",
    ".text",
);

pub(super) fn with_host_work(f: impl FnOnce()) {
    // SAFETY: Darwin arm64's TLV thunk resolves the calling thread's
    // aligned atomic slot. The address stays on the current thread.
    let work = unsafe {
        let p: *mut AtomicI32;
        asm!(
            "adrp x0, _dm_host_work@TLVPPAGE",
            "ldr x0, [x0, _dm_host_work@TLVPPAGEOFF]",
            "ldr x9, [x0]",
            "blr x9",
            lateout("x0") p,
            lateout("x9") _,
            lateout("x16") _,
            lateout("x17") _,
            lateout("x30") _,
        );
        &*p
    };
    let initial = work.fetch_add(1, Ordering::SeqCst);
    f();
    work.fetch_sub(1, Ordering::SeqCst);
    assert_eq!(work.load(Ordering::SeqCst), initial);
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(address: usize) -> i32 {
    assert_ne!(address, 0);
    ROUND.get() & 1
}

#[unsafe(no_mangle)]
extern "C" fn guest_ns() -> u64 {
    NOW.get()
}

#[unsafe(no_mangle)]
extern "C" fn dm_detclock_enabled() -> i32 {
    ROUND.get() & 1
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_sleep_ns(ns: i64) {
    record(ns);
    NOW.set(NOW.get().wrapping_add_signed(ns));
}

#[unsafe(no_mangle)]
extern "C" fn dm_teardown_is_parking() -> i32 {
    i32::from(PARKING.get())
}

#[unsafe(no_mangle)]
extern "C" fn dm_teardown_check_current_thread() {
    record(700);
}

unsafe extern "C" {
    fn pthread_mutex_lock(m: Ptr) -> i32;
    fn pthread_mutex_unlock(m: Ptr) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_cond_wait_ns(cv: Ptr, mutex: Ptr, ns: i64) {
    assert!(!cv.is_null() && !mutex.is_null() && ns > 0);
    // The caller owns the service lock. Simulate reuse while sleeping
    // and reacquire the lock before returning, like a condition wait.
    unsafe {
        assert_eq!(pthread_mutex_unlock(mutex), 0);
        dm_guest_sleep_ns(ns);
        let old = REUSE.replace(0);
        if old != 0 {
            assert_eq!(dm_sk_close(old), 0);
            assert_eq!(dm_sk_socket(2, 2, 0), old);
        }
        assert_eq!(pthread_mutex_lock(mutex), 0);
    }
}

extern "C" fn location() -> *mut i32 {
    if ROUND.get() & 2 != 0 {
        GUEST_ERROR.with(Cell::as_ptr)
    } else {
        null_mut()
    }
}

extern "C" fn orig_close(fd: i32) -> i32 {
    fd + 2000
}
extern "C" fn orig_fcntl(fd: i32, cmd: i32, arg: isize) -> i32 {
    record(arg as i64);
    fd + cmd
}
extern "C" fn orig_read(fd: i32, _: Ptr, n: usize) -> isize {
    fd as isize + n as isize
}
extern "C" fn orig_write(fd: i32, _: Arg, n: usize) -> isize {
    fd as isize - n as isize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: Text) -> Ptr {
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"__errno_location" => location as *const () as Ptr,
        b"close" => orig_close as *const () as Ptr,
        b"fcntl" => orig_fcntl as *const () as Ptr,
        b"read" => orig_read as *const () as Ptr,
        b"write" => orig_write as *const () as Ptr,
        _ => null_mut(),
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_finalize() -> u32 {
    record(701);
    13
}
#[unsafe(no_mangle)]
extern "C" fn dm_ssl_apple_teardown() {
    record(702);
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_backend_teardown() {
    record(703);
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_mode() -> i32 {
    MODE.get()
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_enabled() -> i32 {
    i32::from(MODE.get() != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_ipconfig(address: *mut u32, mask: *mut u32) -> i32 {
    record(704);
    if MODE.get() == 0 || ROUND.get() & 8 != 0 {
        return -1;
    }
    unsafe {
        if !address.is_null() {
            *address = ROUND.get() as u32 + 1;
        }
        if !mask.is_null() {
            *mask = !255;
        }
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_socket(family: i32, kind: i32, protocol: i32) -> i32 {
    record(family);
    record(kind);
    record(protocol);
    128
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_close(fd: i32) -> i32 {
    fd + 2
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_bind(fd: i32, _: Arg, n: u32) -> i32 {
    fd + n as i32
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_connect(fd: i32, _: Arg, n: u32) -> i32 {
    fd - n as i32
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_listen(fd: i32, backlog: i32) -> i32 {
    fd + backlog
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_accept(fd: i32, _: Ptr, _: *mut u32) -> i32 {
    fd + 9
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_name(fd: i32, _: Ptr, _: *mut u32, peer: i32) -> i32 {
    fd + peer
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_shutdown(fd: i32, how: i32) -> i32 {
    fd - how
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_fcntl(fd: i32, cmd: i32, v: i32) -> i32 {
    record(cmd);
    record(v);
    fd
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_sockopt(
    _: i32,
    level: i32,
    option: i32,
    value: Ptr,
    len: *mut u32,
    set: i32,
) -> i32 {
    record(level);
    record(option);
    record(set);
    if set == 0 && option == 0x1008 && unsafe { *len } >= 4 {
        unsafe {
            value.cast::<i32>().write_unaligned(1 + (ROUND.get() & 1));
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_recv(
    fd: i32,
    buf: Ptr,
    mut n: usize,
    flags: i32,
    _: Ptr,
    len: *mut u32,
) -> isize {
    record(fd);
    record(n as i64);
    record(flags);
    record(if len.is_null() {
        u32::MAX
    } else {
        unsafe { *len }
    });
    let r = ROUND.get();
    if r & 16 != 0 {
        return -1;
    }
    if !len.is_null() {
        unsafe {
            *len = 11;
        }
    }
    if n > 0 && r & 4 != 0 {
        n -= 1;
    }
    if n > 0 {
        unsafe {
            buf.cast::<u8>().write_bytes(r as u8, n);
        }
    }
    n as isize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_send(
    fd: i32,
    buf: Arg,
    n: usize,
    flags: i32,
    _: Arg,
    len: u32,
) -> isize {
    record(fd);
    record(n as i64);
    record(flags);
    record(len);
    if n > 0 {
        assert!(n <= 8192);
        bytes(unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), n) });
    }
    n as isize
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_eventfd(initial: u64, flags: i32) -> i32 {
    record(initial as i64);
    record(flags);
    129
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_eventfd_read(_: i32, value: *mut u64) -> i32 {
    unsafe {
        *value = ROUND.get() as u64 * 1023;
    }
    -i32::from(ROUND.get() & 32 != 0)
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_eventfd_write(_: i32, value: u64) -> i32 {
    record(value as i64);
    -i32::from(ROUND.get() & 32 != 0)
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_is_event(fd: i32) -> i32 {
    i32::from(fd == 129)
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_is_open(fd: i32) -> i32 {
    i32::from(matches!(fd, 128 | 129))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_poll(fds: Ptr, n: u64, ms: i32) -> i32 {
    record(n as i64);
    record(ms);
    let mut count = 0;
    for i in 0..n as usize {
        let p = unsafe { &mut *fds.cast::<PollFd>().add(i) };
        assert_eq!(p.revents, 0);
        if (128..1024).contains(&p.fd) {
            p.revents = (ROUND.get() & 0x7f) as i16;
            count += i32::from(p.revents != 0);
        }
    }
    if ROUND.get() & 128 != 0 { -1 } else { count }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_getaddrinfo(
    _: Text,
    _: Text,
    _: Arg,
    result: *mut Ptr,
    layout: i32,
) -> i32 {
    record(layout);
    if !result.is_null() {
        unsafe {
            *result = null_mut();
        }
    }
    17
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_freeaddrinfo(_: Ptr) {
    record(705);
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_gethostbyname(name: Text, id: u32) -> Ptr {
    record(id);
    name.cast_mut().cast()
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_request_cancel_handle() -> u32 {
    706
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_cancel(id: u32) -> i32 {
    id as i32 + 707
}
