//! Mac process exit and program handoff. A slow Metal draw must not prevent
//! the archive write or consume the next program's only chance to start.
use core::{
    ffi::{c_char, c_void},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};
use std::sync::OnceLock;

type Ptr = *mut c_void;
type Text = *const c_char;
type Callback = unsafe extern "C" fn(Ptr);

const DRAIN_MS: i32 = 1_500;
const ARCHIVE_MS: i32 = 10_000; // DM_QUIT_ARCH_MS in dm.h
const DEADLINE_MS: i32 = ARCHIVE_MS + 500;
const NS_PER_MS: u64 = 1_000_000;

// Darwin arm64 signal.h and sys/qos.h. The signal handler field holds
// SIG_IGN, a sentinel that must never be represented as a Rust function.
#[repr(C)]
struct Sigaction {
    handler: usize,
    mask: u32,
    flags: i32,
}

const SIGTERM: i32 = 15;
const SIG_IGN: usize = 1;
const USER_INITIATED: isize = 0x19;
const USER_INTERACTIVE: isize = 0x21;

unsafe extern "C" {
    fn sigaction(signal: i32, action: *const Sigaction, previous: *mut Sigaction) -> i32;
    fn pause() -> i32;
    fn _exit(status: i32) -> !;
    fn pthread_create(
        thread: *mut Ptr,
        attr: *const c_void,
        start: unsafe extern "C" fn(Ptr) -> Ptr,
        arg: Ptr,
    ) -> i32;
    fn pthread_detach(thread: Ptr) -> i32;
    fn malloc(size: usize) -> *mut u8;
    fn free(ptr: Ptr);

    static _dispatch_source_type_signal: u8;
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Ptr;
    fn dispatch_source_create(kind: *const u8, handle: usize, mask: usize, queue: Ptr) -> Ptr;
    fn dispatch_source_set_event_handler_f(source: Ptr, handler: Callback);
    fn dispatch_resume(source: Ptr);
    fn dispatch_source_cancel(source: Ptr);
    fn dispatch_release(object: Ptr);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: Ptr, context: Ptr, handler: Callback);
    fn dispatch_async_f(queue: Ptr, context: Ptr, handler: Callback);
    fn dispatch_group_create() -> Ptr;
    fn dispatch_group_async_f(group: Ptr, queue: Ptr, context: Ptr, handler: Callback);
    fn dispatch_group_wait(group: Ptr, timeout: u64) -> isize;

    fn dm_log(format: Text, ...);
    fn now_ns() -> u64;
    fn dm_teardown_is_guest_thread() -> i32;
    fn dm_teardown_park_self();
    fn hlecount_flush();
    fn dm_rec_finish();
    fn dm_cheats_exit();
    fn dm_audio_suspend(on: i32);
    fn dm_gfx_quit_begin();
    fn dm_gfx_suspend(on: i32);
    fn dm_gfx_quit(wait_ms: i32);
    fn dm_session_events_end_quit();
}

// Installing the continuation also claims the shutdown sequence. Both
// finish paths get the same opaque argument from the winning caller.
static HANDOFF: OnceLock<Option<Callback>> = OnceLock::new();
static EXIT_TAKEN: AtomicBool = AtomicBool::new(false);

unsafe fn finish(arg: Ptr) -> ! {
    if EXIT_TAKEN.swap(true, Ordering::AcqRel) {
        // The other path could be inside execve. Do not terminate it.
        loop {
            unsafe { pause() };
        }
    }
    unsafe {
        dm_session_events_end_quit();
        if let Some(Some(then)) = HANDOFF.get() {
            then(arg);
        }
        _exit(0);
    }
}

unsafe extern "C" fn deadline(arg: Ptr) {
    unsafe {
        dm_log(
            c"[dm] [RED] graceful exit not done in %.1f seconds, exiting at once".as_ptr(),
            f64::from(DEADLINE_MS) / 1e3,
        );
        finish(arg);
    }
}

unsafe extern "C" fn drain(_: Ptr) {
    unsafe { dm_gfx_suspend(1) };
}

fn remaining(start: u64, budget_ms: i32) -> i32 {
    let elapsed = unsafe { now_ns() }.wrapping_sub(start) / NS_PER_MS;
    (budget_ms as u64).saturating_sub(elapsed) as i32
}

fn after_ms(ms: i32) -> u64 {
    unsafe { dispatch_time(0, i64::from(ms) * NS_PER_MS as i64) }
}

struct Shutdown {
    why: Text,
    then: Option<Callback>,
    arg: Ptr,
}

unsafe extern "C" fn host_thread(context: Ptr) -> Ptr {
    unsafe {
        let shutdown = context.cast::<Shutdown>().read();
        free(context);
        dm_host_shutdown_then(shutdown.why, shutdown.then, shutdown.arg);
    }
    null_mut()
}

// The guest has a different TLS/stack context. Keep it parked and run the
// exit on a detached host thread. If allocation or thread creation fails,
// continue synchronously so that the quit and handoff are still attempted.
unsafe fn move_to_host(shutdown: Shutdown) -> bool {
    unsafe {
        let context = malloc(size_of::<Shutdown>()).cast::<Shutdown>();
        if context.is_null() {
            return false;
        }
        context.write(shutdown);
        let mut thread = null_mut();
        if pthread_create(&mut thread, null(), host_thread, context.cast()) != 0 {
            free(context.cast());
            return false;
        }
        pthread_detach(thread);
        dm_teardown_park_self();
        true
    }
}

// The Mac host always exits or execs. hle_svc asks this before reporting
// a fatal guest break. There is no in-process mobile shell to return to.
#[unsafe(no_mangle)]
pub extern "C" fn dm_host_has_shell_quit() -> i32 {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_host_shutdown(why: Text) {
    unsafe { dm_host_shutdown_then(why, None, null_mut()) }
}

// The reason and any handoff plan must remain live until process exit.
// The host passes a static plan for ExecuteProgram and literal reasons.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_host_shutdown_then(why: Text, then: Option<Callback>, arg: Ptr) {
    unsafe {
        if dm_teardown_is_guest_thread() != 0 && move_to_host(Shutdown { why, then, arg }) {
            return;
        }
        if HANDOFF.set(then).is_err() {
            return;
        }
        let start = now_ns();
        let reason = if why.is_null() {
            c"(null)".as_ptr()
        } else {
            why
        };
        dm_log(c"[dm] received %s: graceful exit".as_ptr(), reason);
        let queue = dispatch_get_global_queue(USER_INTERACTIVE, 0);
        dispatch_after_f(after_ms(DEADLINE_MS), queue, arg, deadline);

        // _exit skips atexit. Finish state writers before pausing audio and
        // starting the archive write in parallel with the graphics drain.
        hlecount_flush();
        dm_rec_finish();
        dm_cheats_exit();
        dm_audio_suspend(1);
        dm_gfx_quit_begin();
        let group = dispatch_group_create();
        if !group.is_null() {
            dispatch_group_async_f(group, queue, null_mut(), drain);
            let timed_out = dispatch_group_wait(group, after_ms(remaining(start, DRAIN_MS))) != 0;
            // GCD holds its own reference for the work even after a timeout.
            dispatch_release(group);
            if timed_out {
                dm_log(
                    c"[dm] [RED] graceful exit: graphics not suspended in %.1f seconds (a draw under way, most often one compiling its pipeline): the pipeline archive is written all the same".as_ptr(),
                    f64::from(DRAIN_MS) / 1e3,
                );
            }
        } else {
            dm_log(c"[dm] [RED] graceful exit: cannot allocate graphics drain group".as_ptr());
            // Still start the drain, but never block archive completion on it.
            dispatch_async_f(queue, null_mut(), drain);
        }
        dm_gfx_quit(remaining(start, ARCHIVE_MS));
        dm_log(
            c"[dm] graceful exit done (%.3f s)".as_ptr(),
            now_ns().wrapping_sub(start) as f64 / 1e9,
        );
        finish(arg);
    }
}

unsafe extern "C" fn terminate(_: Ptr) {
    unsafe { dm_host_shutdown(c"SIGTERM".as_ptr()) }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_term_install() {
    static TERM: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
    let ignore = Sigaction {
        handler: SIG_IGN,
        mask: 0,
        flags: 0,
    };
    unsafe {
        // Deliver SIGTERM on a normal GCD worker. No host code runs from
        // the kernel's signal handler, even when a guest thread is active.
        let queue = dispatch_get_global_queue(USER_INITIATED, 0);
        let source = dispatch_source_create(
            &raw const _dispatch_source_type_signal,
            SIGTERM as usize,
            0,
            queue,
        );
        if source.is_null() {
            dm_log(c"[dm] [RED] unable to create SIGTERM source".as_ptr());
            return;
        }
        if sigaction(SIGTERM, &ignore, null_mut()) != 0 {
            dm_log(c"[dm] [RED] unable to ignore default SIGTERM action".as_ptr());
        }
        dispatch_source_set_event_handler_f(source, terminate);
        dispatch_resume(source);
        let prior = TERM.swap(source, Ordering::AcqRel);
        if !prior.is_null() {
            dispatch_source_cancel(prior);
            dispatch_release(prior);
        }
    }
}
