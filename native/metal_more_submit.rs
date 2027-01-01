// SPDX-License-Identifier: MIT
//! Metal upload batches belong to the current submitter. A new submitter
//! adopts the dirty tracker first, then publishes its identity to readers.
use core::ffi::{c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicPtr, Ordering::*};

type Thread = *mut c_void;
static OWNER: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

unsafe extern "C" {
    fn pthread_self() -> Thread;
    fn pthread_equal(a: Thread, b: Thread) -> i32;
    fn pthread_getname_np(thread: Thread, out: *mut c_char, len: usize) -> i32;
    fn nvn_dirty_own_thread();
    fn dm_log(format: *const c_char, ...);
    fn backtrace(out: *mut *mut c_void, limit: i32) -> i32;
    fn backtrace_symbols_fd(trace: *const *mut c_void, len: i32, fd: i32);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_submit_enter(registered: *const AtomicI32) {
    // Submit calls are serialized, but completion and texture callbacks on
    // other threads can still inspect the owner during a handover.
    unsafe {
        let current = pthread_self();
        let previous = OWNER.load(Acquire);
        if previous.is_null() || pthread_equal(previous, current) == 0 {
            nvn_dirty_own_thread();
            OWNER.store(current, Release);
        }
        // Keep the shared readiness bit for the renderer and its census.
        (*registered).store(1, SeqCst);
    }
}

#[unsafe(no_mangle)]
extern "C" fn on_sub_thread() -> i32 {
    let owner = OWNER.load(Acquire);
    i32::from(!owner.is_null() && unsafe { pthread_equal(pthread_self(), owner) != 0 })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn up_owner_check(site: *const c_char) {
    let owner = OWNER.load(Acquire);
    if !owner.is_null() && unsafe { pthread_equal(pthread_self(), owner) == 0 } {
        unsafe { wrong_thread(site) }
    }
}

#[cold]
unsafe fn wrong_thread(site: *const c_char) -> ! {
    unsafe {
        let mut name = [0; 64];
        pthread_getname_np(pthread_self(), name.as_mut_ptr(), name.len());
        dm_log(c"[dm] [nvn-mtl] [RED] upload batches belong to the submit thread only: %s called on thread '%s'".as_ptr(), site, name.as_ptr());
        let mut trace = [ptr::null_mut(); 32];
        let n = backtrace(trace.as_mut_ptr(), trace.len() as i32);
        backtrace_symbols_fd(trace.as_ptr(), n, 2);
    }
    std::process::abort()
}
