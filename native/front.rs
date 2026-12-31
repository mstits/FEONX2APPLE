// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! macOS host lifecycle and shared types for the native front end.
//! The AppKit bootstrap owns the window and layer for the process lifetime.
//! Its setup and notification callbacks, including all focus changes, run
//! on the main thread. The rendering thread can read the layer without ARC.
use crate::{
    front_home::{bg_active, dc_paused},
    front_view::G_QUIT_WAITING,
    metal_library::{Id, objc_getClass, objc_msgSend, sel_registerName, send, string},
};
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::atomic::{AtomicI32, AtomicPtr, Ordering},
};

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Point {
    pub(crate) x: f64,
    pub(crate) y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Size {
    pub(crate) width: f64,
    pub(crate) height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Rect {
    pub(crate) origin: Point,
    pub(crate) size: Size,
}

type Callback = Option<unsafe extern "C" fn()>;
unsafe extern "C" {
    static NSApp: Id;
    static mach_task_self_: u32;
    fn task_policy_set(task: u32, flavor: i32, policy: *mut i32, count: u32) -> i32;
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
    fn getenv(key: *const c_char) -> *mut c_char;
    fn dm_log(format: *const c_char, ...);
    fn dm_lan_apply_saved_peers();
    fn dm_lan_discovery_start();
    fn dm_haptics_apple_hold(hold: i32);
    fn dm_gfx_suspend(on: i32);
    fn dm_audio_suspend(on: i32);
    fn dm_audio_pause(on: i32);
    fn dm_audren_pause(on: i32);
    fn guest_clock_freeze_for(reason: i32, on: i32);

    fn feo_front_power_observe();
    fn feo_front_window(guest: extern "C" fn());
    pub(crate) fn sync_keep_on_top(on: bool);
    pub(crate) fn fs_failed();
    pub(crate) fn fs_exit_failed();
    pub(crate) fn fs_cancel();
    pub(crate) fn set_fs_failed(cb: Callback);
    pub(crate) fn set_fs_exit_failed(cb: Callback);
}

pub(crate) fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}
pub(crate) fn ns(name: &CStr) -> Id {
    unsafe { string(name) }
}
pub(crate) fn app() -> Id {
    unsafe { NSApp }
}

static LAYER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static MODAL: AtomicI32 = AtomicI32::new(0);

#[unsafe(no_mangle)]
extern "C" fn feo_front_set_layer(layer: Id) {
    LAYER.store(layer, Ordering::Release);
}
#[unsafe(no_mangle)]
extern "C" fn feo_front_set_window(win: Id) {
    WINDOW.store(win, Ordering::Release);
}
#[unsafe(no_mangle)]
extern "C" fn front_metal_layer() -> Id {
    layer()
}

pub(crate) fn layer() -> Id {
    LAYER.load(Ordering::Acquire)
}
pub(crate) fn win() -> Id {
    WINDOW.load(Ordering::Acquire)
}
#[unsafe(export_name = "feo_front_modal")]
pub(crate) extern "C" fn modal() -> i32 {
    MODAL.load(Ordering::Relaxed)
}
pub(crate) fn set_modal(value: i32) {
    MODAL.store(value, Ordering::Relaxed);
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Hold {
    Running,
    Minimized,
    Paused,
}

fn window_hold(pause: bool, key: bool, mini: bool, dialog: bool, exit: bool) -> Hold {
    if exit {
        Hold::Running
    } else if pause && (mini || !(key || dialog)) {
        Hold::Paused
    } else if mini {
        Hold::Minimized
    } else {
        Hold::Running
    }
}

// Main-thread state. Do not borrow across Objective-C or host calls. Either
// can reenter the window notifications while another change is in progress.
thread_local! {
    static HOLD: Cell<Hold> = const { Cell::new(Hold::Running) };
    static ACTIVITY: Cell<Id> = const { Cell::new(null_mut()) };
}

unsafe fn game_activity(on: bool) {
    const USER_INITIATED: u64 = 0x00ff_ffff;
    const LATENCY_CRITICAL: u64 = 0xff_0000_0000;
    unsafe {
        if on != ACTIVITY.get().is_null() {
            return;
        }
        let process = send!(class(c"NSProcessInfo"), c"processInfo"; Id);
        if on {
            ACTIVITY.set(objc_retain(
                send!(process, c"beginActivityWithOptions:reason:", u64 => USER_INITIATED | LATENCY_CRITICAL, Id => ns(c"game"); Id),
            ));
        } else {
            let token = ACTIVITY.replace(null_mut());
            send!(process, c"endActivity:", Id => token; ());
            objc_release(token);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sync_window_hold(pause: bool, key: bool, mini: bool) {
    const MAC_FOCUS: i32 = 6;
    unsafe {
        if bg_active() || dc_paused() {
            return;
        }
        let next = window_hold(
            pause,
            key,
            mini,
            modal() != 0,
            G_QUIT_WAITING.load(Ordering::SeqCst) != 0,
        );
        let old = HOLD.replace(next);
        if next == old {
            return;
        }

        // Stop the motors before suspending the guest. Keep the silent audio
        // sink alive while minimized even when the focus pause is released.
        if old == Hold::Running || next == Hold::Running {
            dm_haptics_apple_hold(i32::from(next != Hold::Running));
        }
        if next == Hold::Minimized {
            dm_audio_suspend(1);
        }
        if old == Hold::Running {
            dm_gfx_suspend(1);
        }
        if next == Hold::Paused {
            dm_audren_pause(1);
            dm_audio_pause(1);
            guest_clock_freeze_for(MAC_FOCUS, 1);
            game_activity(false);
            dm_log(c"[dm] front end: Mac focus pause: paused".as_ptr());
        } else if old == Hold::Paused {
            game_activity(true);
            if next == Hold::Running {
                dm_gfx_suspend(0);
            }
            guest_clock_freeze_for(MAC_FOCUS, 0);
            dm_audio_pause(0);
            dm_audren_pause(0);
            dm_log(c"[dm] front end: Mac focus pause: resumed".as_ptr());
        } else if next == Hold::Running {
            dm_gfx_suspend(0);
        }
        if old == Hold::Minimized {
            dm_audio_suspend(0);
        }
    }
}

pub(crate) unsafe fn sync_hold() {
    unsafe {
        let w = win();
        if !w.is_null() {
            let view = send!(w, c"contentView"; Id);
            feo_sync_window_hold(
                send!(view, c"pauseOnFocusLoss"; bool),
                send!(w, c"isKeyWindow"; bool),
                send!(w, c"isMiniaturized"; bool),
            );
        }
    }
}

fn setting(key: &CStr, value: &CStr) -> bool {
    unsafe {
        let p = getenv(key.as_ptr());
        !p.is_null() && CStr::from_ptr(p) == value
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn front_run(guest: extern "C" fn()) {
    unsafe {
        feo_front_power_observe();
        if setting(c"DM_NETWORK", c"lan") {
            dm_lan_apply_saved_peers();
            dm_lan_discovery_start();
        }
        game_activity(true);
        // The presence of DM_WINDOW selects the AppKit path, including "0".
        if !getenv(c"DM_WINDOW".as_ptr()).is_null() {
            feo_front_window(guest);
            return;
        }
        if setting(c"DM_WINDOWLESS_ROLE", c"0") {
            dm_log(c"[dm] front end: kept the existing task role (DM_WINDOWLESS_ROLE=0)".as_ptr());
        } else {
            const TASK_CATEGORY_POLICY: i32 = 1;
            let mut role = 7; // TASK_DEFAULT_APPLICATION
            let status = task_policy_set(mach_task_self_, TASK_CATEGORY_POLICY, &mut role, 1);
            if status == 0 {
                dm_log(c"[dm] front end: applied the default application task role for windowless play".as_ptr());
            } else {
                dm_log(c"[dm] front end: could not apply the default application task role (Mach error %d)".as_ptr(), status);
            }
        }
        guest();
    }
}
