// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Startup fullscreen on the main thread. Wait for both app activation and
//! arrival on the active Space. Only startup's own request can trigger a retry.
use crate::{
    front::{app, class},
    front_display::{G_FS_STARTING, layer_opaque_sync, start_fullscreen},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    cell::{Cell, RefCell},
    ffi::c_char,
    ptr::null_mut,
    rc::Rc,
    sync::atomic::Ordering::SeqCst,
};

const NIL: Id = null_mut();
const FULLSCREEN: usize = 1 << 14; // NSWindowStyleMaskFullScreen
type Callback = Option<unsafe extern "C" fn()>;
type Notify = unsafe extern "C" fn(Id, Id);

unsafe extern "C" {
    static NSApplicationDidBecomeActiveNotification: Id;
    static NSWorkspaceActiveSpaceDidChangeNotification: Id;
    static NSWindowWillEnterFullScreenNotification: Id;
    static NSWindowWillExitFullScreenNotification: Id;
    static NSWindowDidEnterFullScreenNotification: Id;
    static _NSConcreteStackBlock: [Id; 32];
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: Id, context: Id, job: unsafe extern "C" fn(Id));
    fn objc_retain(object: Id) -> Id;
    fn dm_log(format: *const c_char, ...);
}

// The notification centers copy these blocks. They capture no Rust data.
// Both AppKit and the workspace deliver these notifications on the main thread.
#[repr(C)]
struct Block {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: Notify,
    descriptor: *const [usize; 2],
}

struct Observer {
    center: Owned,
    token: Owned,
}

impl Drop for Observer {
    fn drop(&mut self) {
        unsafe { send!(self.center.0, c"removeObserver:", Id => self.token.0; ()) };
    }
}

unsafe fn observe(center: Id, name: Id, object: Id, invoke: Notify) -> Observer {
    static DESC: [usize; 2] = [0, size_of::<Block>()];
    let block = Block {
        isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
        flags: 0,
        reserved: 0,
        invoke,
        descriptor: &DESC,
    };
    unsafe {
        let token = send!(center, c"addObserverForName:object:queue:usingBlock:",
            Id => name, Id => object, Id => NIL, *const Block => &block; Id);
        Observer {
            center: Owned(objc_retain(center)),
            token: Owned(objc_retain(token)),
        }
    }
}

#[derive(Clone, Copy)]
enum Request {
    Waiting { retry: bool },
    Entering { retry: bool },
    Done,
}

struct Startup {
    _observers: [Observer; 5],
    window: Owned,
    request: Cell<Request>,
}

thread_local! {
    static STARTUP: RefCell<Option<Rc<Startup>>> = const { RefCell::new(None) };
    static FAILED: Cell<Callback> = const { Cell::new(None) };
    static EXIT_FAILED: Cell<Callback> = const { Cell::new(None) };
}

// Do not hold a borrow over an AppKit call. A toggle can synchronously
// deliver window notifications or call the delegate's refusal method.
fn current() -> Option<Rc<Startup>> {
    STARTUP.with_borrow(Clone::clone)
}

unsafe fn enter(s: &Startup) {
    let Request::Waiting { retry } = s.request.get() else {
        return;
    };
    let win = s.window.0;
    unsafe {
        if send!(win, c"styleMask"; usize) & FULLSCREEN != 0
            || !send!(app(), c"isActive"; bool)
            || !send!(win, c"isOnActiveSpace"; bool)
        {
            return;
        }
        s.request.set(Request::Entering { retry });
        send!(win, c"toggleFullScreen:", Id => NIL; ());
    }
}

unsafe fn queue_enter(s: &Startup) {
    unsafe extern "C" fn attempt(window: Id) {
        // The pointer is only an identity. The registered window owns the
        // reference needed by enter, including during nested notifications.
        if let Some(s) = current().filter(|s| s.window.0 == window) {
            unsafe { enter(&s) };
        }
    }
    unsafe {
        dispatch_async_f(
            (&raw const _dispatch_main_q).cast_mut().cast(),
            s.window.0,
            attempt,
        )
    };
}

unsafe extern "C" fn activated(_: Id, _: Id) {
    if let Some(s) = current() {
        unsafe { enter(&s) };
    }
}

unsafe extern "C" fn will_transition(_: Id, _: Id) {
    if let Some(s) = current()
        && !matches!(s.request.get(), Request::Entering { .. })
    {
        // A manual transition supersedes a startup attempt still waiting.
        s.request.set(Request::Done);
        FAILED.set(None);
    }
}

unsafe extern "C" fn did_enter(_: Id, _: Id) {
    if let Some(s) = current() {
        s.request.set(Request::Done);
        FAILED.set(None);
    }
    // The display observer clears G_FS_STARTING after applying its mode.
}

unsafe extern "C" fn refused() {
    let Some(s) = current() else { return };
    let Request::Entering { retry } = s.request.get() else {
        return;
    };
    s.request.set(Request::Done);
    unsafe {
        dm_log(
            c"[dm] front end: fullscreen was refused (app active %d, window on the active Space %d)%s".as_ptr(),
            i32::from(send!(app(), c"isActive"; bool)),
            i32::from(send!(s.window.0, c"isOnActiveSpace"; bool)),
            if retry { c"" } else { c", asking once more" }.as_ptr(),
        );
        if retry {
            G_FS_STARTING.store(0, SeqCst);
            layer_opaque_sync(send!(s.window.0, c"screen"; Id), 0);
        } else {
            s.request.set(Request::Waiting { retry: true });
            queue_enter(&s);
        }
    }
}

/// Call once on the main thread with the host's live NSWindow.
pub(crate) unsafe fn startup(win: Id) {
    unsafe {
        start_fullscreen();
        let center = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        let workspace = send!(class(c"NSWorkspace"), c"sharedWorkspace"; Id);
        let spaces = send!(workspace, c"notificationCenter"; Id);
        let s = Rc::new(Startup {
            window: Owned(objc_retain(win)),
            request: Cell::new(Request::Waiting { retry: false }),
            _observers: [
                observe(
                    center,
                    NSApplicationDidBecomeActiveNotification,
                    NIL,
                    activated,
                ),
                observe(
                    spaces,
                    NSWorkspaceActiveSpaceDidChangeNotification,
                    NIL,
                    activated,
                ),
                observe(
                    center,
                    NSWindowWillEnterFullScreenNotification,
                    win,
                    will_transition,
                ),
                observe(
                    center,
                    NSWindowWillExitFullScreenNotification,
                    win,
                    will_transition,
                ),
                observe(
                    center,
                    NSWindowDidEnterFullScreenNotification,
                    win,
                    did_enter,
                ),
            ],
        });
        STARTUP.replace(Some(Rc::clone(&s)));
        FAILED.set(Some(refused));
        queue_enter(&s);
    }
}

// The window delegate and the pre-exec handoff use these same slots. Copy a
// callback before invoking it because completion can clear either slot.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn fs_failed() {
    if let Some(cb) = FAILED.get() {
        unsafe { cb() };
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn fs_exit_failed() {
    if let Some(cb) = EXIT_FAILED.get() {
        unsafe { cb() };
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn fs_cancel() {
    if let Some(s) = current()
        && !matches!(s.request.get(), Request::Done)
    {
        s.request.set(Request::Done);
        FAILED.set(None);
        G_FS_STARTING.store(0, SeqCst);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn set_fs_failed(cb: Callback) {
    FAILED.set(cb);
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn set_fs_exit_failed(cb: Callback) {
    EXIT_FAILED.set(cb);
}
