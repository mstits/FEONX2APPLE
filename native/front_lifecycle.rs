// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Window lifecycle observers and the delayed initial focus and visibility
//! checks. The main thread can deliver another notification synchronously
//! during a display switch, a view resize or a focus update.
use crate::{
    front::{class, modal},
    front_display::{
        G_FS_ENTERING, G_FS_EXITING, G_FS_STARTING, G_FULLSCREEN, G_WINDOW_COVERED,
        layer_opaque_sync, screen_match_apply, screen_refresh, win_fullscreen,
    },
    front_home::{bg_active, dc_paused, hq_close},
    front_input::{G_FOCUS_KEEP, display_awake, focus_sync, input_sync},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    ffi::c_char,
    ptr::null_mut,
    sync::atomic::{AtomicI32, Ordering::SeqCst},
};

const NIL: Id = null_mut();
const NORMAL_LEVEL: isize = 0;
const FLOATING_LEVEL: isize = 3;
const VISIBLE: usize = 1 << 1; // NSWindowOcclusionStateVisible

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn dm_focus_set(state: i32);
    fn dm_fstep_settle();
    fn feo_sync_window_hold(pause: bool, key: bool, mini: bool);
    fn feo_sync_panel_level();
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    static _NSConcreteStackBlock: [Id; 32];
    static _dispatch_main_q: u8;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: Id, context: Id, run: unsafe extern "C" fn(Id));

    static NSWindowDidChangeOcclusionStateNotification: Id;
    static NSWindowDidChangeScreenNotification: Id;
    static NSApplicationDidChangeScreenParametersNotification: Id;
    static NSWindowWillEnterFullScreenNotification: Id;
    static NSWindowWillExitFullScreenNotification: Id;
    static NSWindowDidEnterFullScreenNotification: Id;
    static NSWindowDidExitFullScreenNotification: Id;
    static NSWindowDidResignKeyNotification: Id;
    static NSWindowDidBecomeKeyNotification: Id;
    static NSWindowDidMiniaturizeNotification: Id;
    static NSWindowDidDeminiaturizeNotification: Id;
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum Event {
    Visibility,
    ChangeScreen,
    ChangeParameters,
    WillEnter,
    WillExit,
    DidEnter,
    DidExit,
    ResignKey,
    BecomeKey,
    Minimize,
    Restore,
    InitialFocus,
}

unsafe fn visibility(win: Id) {
    // The presentation thread follows the host clock while the display
    // link for an entirely covered window is throttled. Record the first
    // observation even if it confirms the default (visible) state.
    static LAST: AtomicI32 = AtomicI32::new(-1);
    unsafe {
        let visible = send!(win, c"occlusionState"; usize) & VISIBLE != 0;
        if LAST.swap(i32::from(visible), SeqCst) == i32::from(visible) {
            return;
        }
        G_WINDOW_COVERED.store(i32::from(!visible), SeqCst);
        if visible {
            dm_fstep_settle();
            dm_log(c"[dm] front end: window visible".as_ptr());
        } else {
            dm_log(c"[dm] front end: window covered (its display link fires about once a second: presents follow the host's clock until it is visible)".as_ptr());
        }
    }
}

unsafe fn release_cursor() {
    unsafe {
        send!(class(c"NSCursor"), c"setHiddenUntilMouseMoves:", bool => false; ());
        display_awake(0);
    }
}

impl Event {
    unsafe fn handle(self, win: Id, view: Id) {
        unsafe {
            // Read AppKit properties again after callbacks. In particular,
            // screen_refresh can synchronously change the current screen.
            let screen = || send!(win, c"screen"; Id);
            let key = || send!(win, c"isKeyWindow"; bool);
            let mini = || send!(win, c"isMiniaturized"; bool);
            let pause = || send!(view, c"pauseOnFocusLoss"; bool);
            match self {
                Self::Visibility => visibility(win),
                Self::ChangeScreen | Self::ChangeParameters => {
                    screen_refresh(screen());
                    if !screen().is_null() {
                        send!(view, c"fitDrawable"; ());
                    }
                    let current = screen();
                    let full = win_fullscreen(win) != 0 || G_FS_STARTING.load(SeqCst) != 0;
                    layer_opaque_sync(current, i32::from(full));
                    if matches!(self, Self::ChangeScreen) {
                        screen_match_apply();
                        dm_fstep_settle();
                    }
                }
                Self::WillEnter => {
                    G_FS_ENTERING.store(1, SeqCst);
                    layer_opaque_sync(screen(), 1);
                    dm_fstep_settle();
                }
                Self::WillExit => {
                    G_FS_EXITING.store(1, SeqCst);
                    dm_fstep_settle();
                }
                Self::DidEnter => {
                    G_FS_ENTERING.store(0, SeqCst);
                    screen_refresh(screen());
                    send!(view, c"fitDrawable"; ());
                    layer_opaque_sync(screen(), 1);
                    // Apply the screen mode before publishing fullscreen so
                    // the presenter waits for the new display link to settle.
                    screen_match_apply();
                    G_FULLSCREEN.store(1, SeqCst);
                    G_FS_STARTING.store(0, SeqCst);
                    dm_fstep_settle();
                }
                Self::DidExit => {
                    G_FS_EXITING.store(0, SeqCst);
                    G_FULLSCREEN.store(0, SeqCst);
                    screen_refresh(screen());
                    send!(view, c"fitDrawable"; ());
                    layer_opaque_sync(screen(), 0);
                    screen_match_apply();
                    let level = if send!(view, c"keepOnTop"; bool) {
                        FLOATING_LEVEL
                    } else {
                        NORMAL_LEVEL
                    };
                    send!(win, c"setLevel:", isize => level; ());
                    feo_sync_panel_level();
                    dm_fstep_settle();
                }
                Self::ResignKey => {
                    hq_close();
                    release_cursor();
                    input_sync(0, i32::from(mini() || bg_active()), modal());
                    if !mini() && modal() == 0 && G_FOCUS_KEEP == 0 && !bg_active() && !dc_paused()
                    {
                        dm_focus_set(2);
                    }
                    feo_sync_window_hold(pause(), false, mini());
                }
                Self::BecomeKey => {
                    if bg_active() {
                        return;
                    }
                    if modal() == 0 {
                        display_awake(1);
                    }
                    input_sync(1, i32::from(mini()), modal());
                    feo_sync_window_hold(pause(), true, mini());
                    if !mini() && !dc_paused() {
                        focus_sync();
                    }
                }
                Self::Minimize => {
                    release_cursor();
                    input_sync(i32::from(key()), 1, modal());
                    hq_close();
                    focus_sync();
                    feo_sync_window_hold(pause(), key(), true);
                }
                Self::Restore => {
                    if dc_paused() || bg_active() {
                        return;
                    }
                    feo_sync_window_hold(pause(), key(), false);
                    input_sync(i32::from(key()), 0, modal());
                    focus_sync();
                }
                Self::InitialFocus => {
                    if bg_active() || dc_paused() {
                        return;
                    }
                    if pause() && !key() && modal() == 0 && G_FOCUS_KEEP == 0 {
                        dm_focus_set(if mini() { 3 } else { 2 });
                    }
                    feo_sync_window_hold(pause(), key(), mini());
                }
            }
        }
    }
}

// NSNotificationCenter copies the stack block and keeps its observer for
// the host's lifetime. Its copy owns both objects, as an ARC capture would.
#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut Observer, *const Observer),
    dispose: unsafe extern "C" fn(*const Observer),
}

#[repr(C)]
struct Observer {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const Observer, Id),
    descriptor: *const Descriptor,
    win: Id,
    view: Id,
    event: Event,
}

unsafe fn observe(center: Id, name: Id, win: Id, view: Id, event: Event) {
    unsafe extern "C" fn copy(_: *mut Observer, src: *const Observer) {
        unsafe {
            objc_retain((*src).win);
            objc_retain((*src).view);
        }
    }
    unsafe extern "C" fn dispose(block: *const Observer) {
        unsafe {
            objc_release((*block).view);
            objc_release((*block).win);
        }
    }
    unsafe extern "C" fn invoke(block: *const Observer, _: Id) {
        unsafe { (*block).event.handle((*block).win, (*block).view) }
    }
    static DESC: Descriptor = Descriptor {
        reserved: 0,
        size: size_of::<Observer>(),
        copy,
        dispose,
    };
    let block = Observer {
        isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
        flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
        reserved: 0,
        invoke,
        descriptor: &DESC,
        win,
        view,
        event,
    };
    unsafe {
        let queue = if matches!(event, Event::Visibility) {
            send!(class(c"NSOperationQueue"), c"mainQueue"; Id)
        } else {
            NIL
        };
        let object = if matches!(event, Event::ChangeParameters) {
            NIL
        } else {
            win
        };
        send!(center, c"addObserverForName:object:queue:usingBlock:", Id => name,
            Id => object, Id => queue, *const Observer => &block; Id);
    }
}

// The window may have opened already covered or without focus, in which
// case there is no change notification. Give the window server one second.
unsafe fn check_after_open(win: Id, view: Id, event: Event) {
    struct Check {
        win: Owned,
        view: Owned,
        event: Event,
    }
    unsafe extern "C" fn check(ptr: Id) {
        unsafe {
            let check = Box::from_raw(ptr.cast::<Check>());
            check.event.handle(check.win.0, check.view.0);
        }
    }
    unsafe {
        let job = Box::new(Check {
            win: Owned(objc_retain(win)),
            view: Owned(objc_retain(view)),
            event,
        });
        dispatch_after_f(
            dispatch_time(0, 1_000_000_000),
            (&raw const _dispatch_main_q).cast_mut().cast(),
            Box::into_raw(job).cast(),
            check,
        );
    }
}

pub(crate) unsafe fn occlusion(win: Id) {
    unsafe {
        let center = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        observe(
            center,
            NSWindowDidChangeOcclusionStateNotification,
            win,
            NIL,
            Event::Visibility,
        );
        check_after_open(win, NIL, Event::Visibility);
    }
}

pub(crate) unsafe fn lifecycle(win: Id, view: Id) {
    unsafe {
        let center = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        for (name, event) in [
            (NSWindowDidChangeScreenNotification, Event::ChangeScreen),
            (
                NSApplicationDidChangeScreenParametersNotification,
                Event::ChangeParameters,
            ),
            (NSWindowWillEnterFullScreenNotification, Event::WillEnter),
            (NSWindowWillExitFullScreenNotification, Event::WillExit),
            (NSWindowDidEnterFullScreenNotification, Event::DidEnter),
            (NSWindowDidExitFullScreenNotification, Event::DidExit),
            (NSWindowDidResignKeyNotification, Event::ResignKey),
            (NSWindowDidBecomeKeyNotification, Event::BecomeKey),
            (NSWindowDidMiniaturizeNotification, Event::Minimize),
            (NSWindowDidDeminiaturizeNotification, Event::Restore),
        ] {
            observe(center, name, win, view, event);
        }
        check_after_open(win, view, Event::InitialFocus);
        // The host orders the window to the front before installing observers.
        display_awake(i32::from(send!(win, c"isKeyWindow"; bool)));
        input_sync(
            i32::from(send!(win, c"isKeyWindow"; bool)),
            i32::from(send!(win, c"isMiniaturized"; bool)),
            modal(),
        );
    }
}
