// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Windowed startup. The Cocoa entry point creates NSApplication and owns
//! the run loop. Setup and all the window policy callbacks run on its thread.
use crate::{
    front::{Point, Rect, Size, app, class, ns, win},
    front_cursor, front_devices,
    front_display::{G_HAS_WINDOW, layer_opaque_sync, screen_refresh},
    front_fullscreen,
    front_hdr::front_hdr_layer_apply,
    front_hud::{dm_mac_fps_init, dm_mac_hud_init},
    front_input::G_FOCUS_KEEP,
    front_lifecycle, front_menu, front_screen,
    front_view::{guest_tramp, register_view_classes},
    game_profile::dm_game_cur,
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::atomic::Ordering,
};

type Text = *const c_char;
type Guest = extern "C" fn();
const NIL: Id = null_mut();
const ALL_SPACES: i32 = 2; // FRONT_MAC_TOP_SPACES
const FLOATING: isize = 3;
const NORMAL: isize = 0;
const RECT: Rect = Rect {
    origin: Point { x: 0., y: 0. },
    size: Size {
        width: 1280.,
        height: 720.,
    },
};

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn getenv(key: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn objc_retain(value: Id) -> Id;
    fn MTLCreateSystemDefaultDevice() -> Id;
    fn front_mac_window_top(value: Text) -> i32;
    fn front_mac_want_fullscreen(value: Text, top: i32) -> i32;
    fn feo_front_set_layer(layer: Id);
    fn feo_front_set_window(window: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn feo_sync_panel_level();
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: Id, context: Id, callback: unsafe extern "C" fn(Id));
    fn pthread_attr_init(attr: Id) -> i32;
    fn pthread_attr_setstacksize(attr: Id, size: usize) -> i32;
    fn pthread_attr_destroy(attr: Id) -> i32;
    fn pthread_create(
        thread: *mut Id,
        attr: *const c_void,
        start: unsafe extern "C" fn(Id) -> Id,
        arg: Id,
    ) -> i32;
}

// Both delegate properties are weak. Keep the layer alive independently of
// the view as well, since the render thread reads a borrowed pointer to it.
// No borrow spans a message send, which can trigger another AppKit callback.
thread_local! {
    static APP_DELEGATE: Cell<Option<Owned>> = const { Cell::new(None) };
    static WIN_DELEGATE: Cell<Option<Owned>> = const { Cell::new(None) };
    static WINDOW: Cell<Option<Owned>> = const { Cell::new(None) };
    static LAYER: Cell<Option<Owned>> = const { Cell::new(None) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sync_keep_on_top(on: bool) {
    let window = win();
    if window.is_null() {
        return;
    }
    unsafe {
        send!(window, c"setLevel:", isize => if on { FLOATING } else { NORMAL }; ());
        feo_sync_panel_level();
        dm_log(
            c"[dm] front end: keep window on top: %s".as_ptr(),
            if on { c"on" } else { c"off" }.as_ptr(),
        );
    }
}

fn env(key: &CStr) -> Text {
    unsafe { getenv(key.as_ptr()) }
}

fn enabled(key: &CStr) -> bool {
    let value = env(key);
    !value.is_null() && unsafe { atoi(value) } != 0
}

fn nonempty(key: &CStr) -> bool {
    let value = env(key);
    !value.is_null() && unsafe { *value != 0 }
}

unsafe fn configure_view(window: Id, view: Id, top: i32) -> bool {
    // An explicit value (including "0") overrides background input policy.
    let focus = env(c"DM_FOCUS_KEEP");
    let strict = if focus.is_null() {
        nonempty(c"DM_KEYS") || nonempty(c"DM_CTL") || enabled(c"DM_PAD_BACKGROUND")
    } else {
        unsafe { atoi(focus) != 0 }
    };
    let pause = !strict && enabled(c"DM_PAUSE_ON_FOCUS_LOSS");
    unsafe {
        send!(window, c"setContentView:", Id => view; ());
        send!(view, c"setPauseOnFocusLoss:", bool => pause; ());
        G_FOCUS_KEEP = i32::from(strict || (!pause && focus.is_null()));
        if G_FOCUS_KEEP != 0 {
            dm_log(c"[dm] front end: keeping guest focus while the game window is up".as_ptr());
        }
        send!(view, c"setKeepOnTop:", bool => top != 0; ());
    }
    strict
}

unsafe fn screen(window: Id) -> Id {
    unsafe {
        let screen = send!(window, c"screen"; Id);
        if screen.is_null() {
            send!(class(c"NSScreen"), c"mainScreen"; Id)
        } else {
            screen
        }
    }
}

unsafe fn attach_layer(window: Id, view: Id, fullscreen: i32) {
    unsafe {
        send!(view, c"setWantsLayer:", bool => true; ());
        let layer = send!(class(c"CAMetalLayer"), c"layer"; Id);
        LAYER.set(Some(Owned(objc_retain(layer))));
        feo_front_set_layer(layer);
        // Metal returns a retained device. The layer retains its device too.
        let device = Owned(MTLCreateSystemDefaultDevice());
        send!(layer, c"setDevice:", Id => device.0; ());
        front_hdr_layer_apply(layer, 0);
        let scale = send!(window, c"backingScaleFactor"; f64);
        send!(layer, c"setContentsScale:", f64 => scale; ());
        layer_opaque_sync(screen(window), fullscreen);
        dm_mac_hud_init(layer);
        send!(view, c"setLayer:", Id => layer; ());
        send!(view, c"fitDrawable"; ());
    }
}

unsafe extern "C" fn activate(_: Id) {
    unsafe { send!(app(), c"activateIgnoringOtherApps:", bool => true; ()) };
}

unsafe fn show(window: Id, view: Id, top: i32, fullscreen: i32, asked: bool) {
    unsafe {
        send!(window, c"center"; ());
        front_screen::place(window, view);
        send!(window, c"makeKeyAndOrderFront:", Id => NIL; ());
        screen_refresh(screen(window));
        layer_opaque_sync(screen(window), fullscreen);
        // The published pointer is borrowed. Keep the window alive across
        // event pools, including while hidden or switching Spaces.
        WINDOW.set(Some(Owned(objc_retain(window))));
        feo_front_set_window(window);
        G_HAS_WINDOW.store(1, Ordering::SeqCst);
        dm_mac_fps_init();

        // Defer activation until the main loop to avoid flashing a hidden cursor.
        dispatch_async_f(
            (&raw const _dispatch_main_q).cast_mut().cast(),
            NIL,
            activate,
        );
        if top == 0 {
            return;
        }
        send!(window, c"orderFrontRegardless"; ());
        if top == ALL_SPACES {
            dm_log(
                c"[dm] front end: window kept in front, on every Space (DM_WINDOW_TOP=spaces)"
                    .as_ptr(),
            );
            if asked {
                dm_log(
                    c"[dm] front end: ignoring DM_FULLSCREEN while DM_WINDOW_TOP=spaces".as_ptr(),
                );
            }
        } else {
            dm_log(
                c"[dm] front end: window kept in front, fullscreen still allowed (DM_WINDOW_TOP=1)"
                    .as_ptr(),
            );
        }
    }
}

unsafe extern "C" fn begin(context: Id) -> Id {
    // Move the callback into the guest stack. The caller can return from
    // setup before this thread has started.
    let guest = unsafe { *Box::from_raw(context.cast::<Guest>()) };
    unsafe { guest_tramp((&raw const guest).cast_mut().cast()) }
}

unsafe fn spawn(guest: Guest) {
    // Size and alignment of macOS pthread_attr_t are checked by front_window.sh.
    let mut attrs = [0_u64; 8];
    let attr = attrs.as_mut_ptr().cast();
    unsafe {
        if pthread_attr_init(attr) != 0 || pthread_attr_setstacksize(attr, 64 << 20) != 0 {
            dm_log(c"[dm] FATAL configure guest stack".as_ptr());
            std::process::abort();
        }
        let mut thread = NIL;
        let arg = Box::into_raw(Box::new(guest));
        let status = pthread_create(&mut thread, attr, begin, arg.cast());
        pthread_attr_destroy(attr);
        if status != 0 {
            drop(Box::from_raw(arg));
            dm_log(c"[dm] FATAL pthread_create guest".as_ptr());
            std::process::abort();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_front_window(guest: Guest) {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        send!(class(c"NSApplication"), c"sharedApplication"; Id);
        feo_front_setup(guest);
        send!(app(), c"run"; ());
        objc_autoreleasePoolPop(pool);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_front_setup(guest: Guest) {
    // NSWindowStyleMaskTitled | Closable | Resizable and NSBackingStoreBuffered.
    const STYLE: usize = 11;
    const BACKING: usize = 2;
    const PRIMARY: usize = 1 << 7;
    const AUXILIARY_ALL_SPACES: usize = (1 << 8) | 1;
    unsafe {
        register_view_classes();
        let app = app();
        let (idle, hidden) = front_cursor::prepare();
        send!(app, c"setActivationPolicy:", isize => 0; bool);
        let delegate = Owned(send!(class(c"DmAppDelegate"), c"new"; Id));
        send!(app, c"setDelegate:", Id => delegate.0; ());
        APP_DELEGATE.set(Some(delegate));

        let alloc = send!(class(c"NSWindow"), c"alloc"; Id);
        let owner = Owned(
            send!(alloc, c"initWithContentRect:styleMask:backing:defer:",
            Rect => RECT, usize => STYLE, usize => BACKING, bool => false; Id),
        );
        let window = owner.0;
        let delegate = Owned(send!(class(c"DmWinDelegate"), c"new"; Id));
        send!(window, c"setDelegate:", Id => delegate.0; ());
        WIN_DELEGATE.set(Some(delegate));
        let name = (*dm_game_cur()).name;
        let title = if name.is_null() {
            NIL
        } else {
            ns(CStr::from_ptr(name))
        };
        let title = if title.is_null() { ns(c"Game") } else { title };
        send!(window, c"setTitle:", Id => title; ());
        let black = send!(class(c"NSColor"), c"blackColor"; Id);
        send!(window, c"setBackgroundColor:", Id => black; ());

        let top = front_mac_window_top(env(c"DM_WINDOW_TOP"));
        let fs = env(c"DM_FULLSCREEN");
        let asked = front_mac_want_fullscreen(fs, 0) != 0;
        let fullscreen = front_mac_want_fullscreen(fs, top);
        // AppKit forbids FullScreenPrimary together with CanJoinAllSpaces.
        let behavior = if top == ALL_SPACES {
            AUXILIARY_ALL_SPACES
        } else {
            PRIMARY
        };
        send!(window, c"setCollectionBehavior:", usize => behavior; ());
        if top != 0 {
            send!(window, c"setLevel:", isize => FLOATING; ());
        }
        let alloc = send!(class(c"DmGameView"), c"alloc"; Id);
        let view = Owned(send!(alloc, c"initWithFrame:", Rect => RECT; Id));
        let strict = configure_view(window, view.0, top);
        attach_layer(window, view.0, fullscreen);
        show(window, view.0, top, fullscreen, asked);
        front_lifecycle::occlusion(window);
        front_menu::setup(app, view.0, title, top, strict.into());
        if fullscreen != 0 {
            front_fullscreen::startup(window);
        }
        front_cursor::install(window, idle, hidden);
        front_devices::setup(window);
        front_lifecycle::lifecycle(window, view.0);
        spawn(guest);
    }
}
