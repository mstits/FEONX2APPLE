// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! AppKit content view, window and application delegates from front_mac.m.
//! View and input state belong to the main thread. The present thread may
//! publish a picture shape and the guest may complete a pending quit.
use crate::{
    front::{
        Point, Rect, Size, app, class, fs_exit_failed, fs_failed, sync_hold, sync_keep_on_top,
    },
    front_display::{G_FS_ENTERING, G_FS_EXITING, screen_native_pixels, win_fullscreen},
    front_hdr::mute_save_choice,
    front_input::{keyboard_enabled, merged, pads_reassign},
    metal_library::{Id, objc_msgSend, sel_registerName, send},
};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst},
};

type Text = *const c_char;
const NIL: Id = null_mut();
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Touch {
    id: u32,
    x: f32,
    y: f32,
}

unsafe extern "C" {
    fn dm_audio_muted() -> i32;
    fn dm_audio_mute_set(on: i32);
    fn dm_stick_motion_enabled() -> i32;
    fn dm_stick_motion_set(on: i32);
    fn front_controllers_mouse(point: *const Touch);
    fn dm_touch_set(points: *const Touch, count: i32);
    fn front_mac_drawable_scale(full: i32, hidpi: i32, w: f64, h: f64, nw: f64, nh: f64) -> f64;
    fn dm_fstep_settle();
    fn dm_log(fmt: Text, ...);
    fn dm_oe_request_exit(done: Option<unsafe extern "C" fn()>) -> i32;

    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn objc_getProtocol(name: Text) -> Id;
    fn class_addProtocol(class: Id, proto: Id) -> bool;
    fn class_addMethod(class: Id, selector: Id, imp: *const c_void, types: Text) -> bool;
    fn class_getMethodImplementation(class: Id, selector: Id) -> *const c_void;
    fn objc_getAssociatedObject(object: Id, key: *const c_void) -> Id;
    fn objc_setAssociatedObject(object: Id, key: *const c_void, value: Id, policy: usize);
}

// Use per-instance flags. The presence of an immortal class object means YES.
// Associated object keys are private static addresses, shared by getter/setter.
static PAUSE: u8 = 0;
static ON_TOP: u8 = 0;

unsafe extern "C" fn pause_on_focus_loss(view: Id, _: Id) -> bool {
    unsafe { !objc_getAssociatedObject(view, (&raw const PAUSE).cast()).is_null() }
}
unsafe extern "C" fn keep_on_top(view: Id, _: Id) -> bool {
    unsafe { !objc_getAssociatedObject(view, (&raw const ON_TOP).cast()).is_null() }
}
unsafe fn set_flag(view: Id, key: *const u8, value: bool) {
    let mark = if value { class(c"NSObject") } else { NIL };
    unsafe { objc_setAssociatedObject(view, key.cast(), mark, 0) }
}
unsafe extern "C" fn set_pause(view: Id, _: Id, value: bool) {
    unsafe { set_flag(view, &raw const PAUSE, value) }
}
unsafe extern "C" fn set_top(view: Id, _: Id, value: bool) {
    unsafe { set_flag(view, &raw const ON_TOP, value) }
}
unsafe fn check(item: Id, on: bool) {
    unsafe { send!(item, c"setState:", isize => isize::from(on); ()) }
}
unsafe extern "C" fn toggle_pause(view: Id, _: Id, item: Id) {
    unsafe {
        let on = !pause_on_focus_loss(view, NIL);
        set_pause(view, NIL, on);
        check(item, on);
        sync_hold();
    }
}
unsafe extern "C" fn toggle_top(view: Id, _: Id, item: Id) {
    unsafe {
        let on = !keep_on_top(view, NIL);
        set_top(view, NIL, on);
        check(item, on);
        sync_keep_on_top(on);
    }
}
unsafe extern "C" fn toggle_mute(_: Id, _: Id, item: Id) {
    unsafe {
        let on = dm_audio_muted() == 0;
        dm_audio_mute_set(i32::from(on));
        check(item, on);
        mute_save_choice(i32::from(on));
    }
}
unsafe extern "C" fn toggle_motion(_: Id, _: Id, item: Id) {
    unsafe {
        let on = dm_stick_motion_enabled() == 0;
        dm_stick_motion_set(i32::from(on));
        check(item, on);
    }
}
unsafe extern "C" fn reassign(_: Id, _: Id, _: Id) {
    unsafe { pads_reassign() }
}
unsafe extern "C" fn validate(view: Id, _: Id, item: Id) -> bool {
    unsafe {
        let action = send!(item, c"action"; Id);
        if action == sel_registerName(c"toggleKeepOnTop:".as_ptr()) {
            check(item, keep_on_top(view, NIL));
        } else if action == sel_registerName(c"toggleMuteSound:".as_ptr()) {
            check(item, dm_audio_muted() != 0);
        } else if action == sel_registerName(c"toggleStickMotion:".as_ptr()) {
            check(item, dm_stick_motion_enabled() != 0);
        } else if action == sel_registerName(c"reassignPlayers:".as_ptr()) {
            return !merged();
        }
        true
    }
}

static PICTURE_ASPECT: AtomicU64 = AtomicU64::new((16.0_f64 / 9.0).to_bits());

#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_picture_shape(w: i32, h: i32) {
    if w > 0 && h > 0 {
        PICTURE_ASPECT.store((f64::from(w) / f64::from(h)).to_bits(), SeqCst);
    }
}

// Match fmin(fmax(...)) even for an invalid event coordinate.
fn bounded(x: f64, low: f64, high: f64) -> f64 {
    if x.is_nan() { low } else { x.clamp(low, high) }
}

unsafe extern "C" fn touch_point(view: Id, _: Id, event: Id, out: *mut Touch) -> bool {
    unsafe {
        let p = send!(event, c"locationInWindow"; Point);
        let p = send!(view, c"convertPoint:fromView:", Point => p, Id => NIL; Point);
        let b = send!(view, c"bounds"; Rect).size;
        let (mut w, mut h) = (b.width, b.height);
        if w <= 0. || h <= 0. {
            return false;
        }
        let aspect = f64::from_bits(PICTURE_ASPECT.load(SeqCst));
        if w / h > aspect {
            w = h * aspect;
        } else {
            h = w / aspect;
        }
        // AppKit's origin is bottom-left. The touchscreen starts at the
        // top-left of the centered picture and excludes its far edge.
        let x = (p.x - (b.width - w) / 2.) / w;
        let y = 1. - (p.y - (b.height - h) / 2.) / h;
        out.write(Touch {
            id: 0,
            x: bounded(x, 0., 0.999) as f32,
            y: bounded(y, 0., 0.999) as f32,
        });
        true
    }
}

// The first gesture owns the touches until it ends or input is detached.
const LEFT: i32 = 1;
const RIGHT: i32 = 2;
const PINCH: i32 = 3;
pub(crate) static mut G_MOUSE_DOWN: i32 = 0;
static mut PINCH_CENTRE: Touch = Touch {
    id: 0,
    x: 0.,
    y: 0.,
};
static mut PINCH_SCALE: f64 = 1.;

unsafe extern "C" fn touch_mouse(view: Id, _: Id, event: Id, n: i32) {
    unsafe {
        if !keyboard_enabled()
            || (G_MOUSE_DOWN != 0 && G_MOUSE_DOWN != n)
            || !matches!(n, LEFT | RIGHT)
        {
            return;
        }
        let mut p = Touch::default();
        if !touch_point(view, NIL, event, &mut p) {
            return;
        }
        G_MOUSE_DOWN = n;
        if n == LEFT {
            front_controllers_mouse(&p);
        } else {
            let mirror = Touch {
                id: 1,
                x: (1. - p.x).min(0.999),
                y: (1. - p.y).min(0.999),
            };
            dm_touch_set([p, mirror].as_ptr(), 2);
        }
    }
}

unsafe extern "C" fn magnify(view: Id, _: Id, event: Id) {
    const BEGAN: usize = 1;
    const ENDED: usize = 1 << 3;
    const CANCELLED: usize = 1 << 4;
    unsafe {
        if !keyboard_enabled() {
            return;
        }
        let phase = send!(event, c"phase"; usize);
        if phase == BEGAN {
            if G_MOUSE_DOWN != 0 || !touch_point(view, NIL, event, &raw mut PINCH_CENTRE) {
                return;
            }
            PINCH_SCALE = 1.;
            G_MOUSE_DOWN = PINCH;
        }
        if G_MOUSE_DOWN != PINCH {
            return;
        }
        if matches!(phase, ENDED | CANCELLED) {
            G_MOUSE_DOWN = 0;
            dm_touch_set(null(), 0);
            return;
        }
        let delta = send!(event, c"magnification"; f64);
        PINCH_SCALE = bounded(PINCH_SCALE * (1. + delta), 0.2, 4.);
        let d = (0.08 * PINCH_SCALE) as f32;
        let Touch { x, y, .. } = PINCH_CENTRE;
        let fingers = [
            Touch {
                id: 0,
                x: (x - d).max(0.),
                y,
            },
            Touch {
                id: 1,
                x: (x + d).min(0.999),
                y,
            },
        ];
        dm_touch_set(fingers.as_ptr(), 2);
    }
}

unsafe extern "C" fn down<const N: i32>(view: Id, _: Id, event: Id) {
    unsafe { touch_mouse(view, NIL, event, N) }
}
unsafe extern "C" fn drag<const N: i32>(view: Id, _: Id, event: Id) {
    unsafe {
        if G_MOUSE_DOWN == N {
            touch_mouse(view, NIL, event, N);
        }
    }
}
unsafe extern "C" fn up<const N: i32>(_: Id, _: Id, _: Id) {
    unsafe {
        if G_MOUSE_DOWN == N {
            G_MOUSE_DOWN = 0;
            if N == LEFT {
                front_controllers_mouse(null());
            } else {
                dm_touch_set(null(), 0);
            }
        }
    }
}

unsafe extern "C" fn fit_drawable(view: Id, _: Id) {
    unsafe {
        let layer = send!(view, c"layer"; Id);
        if !send!(layer, c"isKindOfClass:", Id => class(c"CAMetalLayer"); bool) {
            return;
        }
        let window = send!(view, c"window"; Id);
        if window.is_null() {
            return;
        }
        let backing = send!(window, c"backingScaleFactor"; f64);
        send!(layer, c"setContentsScale:", f64 => backing; ());
        let size = send!(view, c"bounds"; Rect).size;
        let mut px = send!(view, c"convertSizeToBacking:", Size => size; Size);
        if px.width < 1. || px.height < 1. {
            return;
        }
        let full = win_fullscreen(window);
        let hidpi = backing > 1.;
        let native = if full != 0 && hidpi {
            screen_native_pixels(send!(window, c"screen"; Id))
        } else {
            Size::default()
        };
        let scale = front_mac_drawable_scale(
            full,
            i32::from(hidpi),
            px.width,
            px.height,
            native.width,
            native.height,
        );
        if scale < 1. {
            px.width = (px.width * scale).round().max(1.);
            px.height = (px.height * scale).round().max(1.);
        }
        if send!(layer, c"drawableSize"; Size) != px {
            send!(layer, c"setDrawableSize:", Size => px; ());
            dm_fstep_settle();
            dm_log(
                c"[dm] front end: drawable %.0fx%.0f".as_ptr(),
                px.width,
                px.height,
            );
        }
    }
}

// Call the NSView implementation first. The changed bounds and backing
// scale determine the drawable, including after crossing displays.
unsafe extern "C" fn frame_size(view: Id, sel: Id, size: Size) {
    unsafe {
        let base: unsafe extern "C" fn(Id, Id, Size) =
            std::mem::transmute(class_getMethodImplementation(class(c"NSView"), sel));
        base(view, sel, size);
        fit_drawable(view, NIL);
    }
}
unsafe extern "C" fn backing_changed(view: Id, sel: Id) {
    unsafe {
        let base: unsafe extern "C" fn(Id, Id) =
            std::mem::transmute(class_getMethodImplementation(class(c"NSView"), sel));
        base(view, sel);
        fit_drawable(view, NIL);
    }
}

// -terminate: can nest a run loop while waiting for the guest. The main
// dispatch queue can be occupied for that whole interval. Use a copied
// no-capture stack block in common run-loop modes for both requests/replies.
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(Id),
    descriptor: *const [usize; 2],
}

unsafe extern "C" {
    static _NSConcreteStackBlock: [Id; 32];
    static kCFRunLoopCommonModes: Id;
    fn CFRunLoopGetMain() -> Id;
    fn CFRunLoopPerformBlock(run_loop: Id, mode: Id, block: *const Block);
    fn CFRunLoopWakeUp(run_loop: Id);
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: Id, context: Id, handler: unsafe extern "C" fn(Id));
    fn pause() -> i32;
}

unsafe fn on_main(invoke: unsafe extern "C" fn(Id)) {
    static DESCRIPTOR: [usize; 2] = [0, size_of::<Block>()];
    let block = Block {
        isa: (&raw const _NSConcreteStackBlock).cast(),
        flags: 0,
        reserved: 0,
        invoke,
        descriptor: &DESCRIPTOR,
    };
    unsafe {
        let run_loop = CFRunLoopGetMain();
        CFRunLoopPerformBlock(run_loop, kCFRunLoopCommonModes, &block);
        CFRunLoopWakeUp(run_loop);
    }
}

pub(crate) unsafe fn request_app_terminate() {
    unsafe extern "C" fn terminate(_: Id) {
        unsafe { send!(app(), c"terminate:", Id => NIL; ()) }
    }
    unsafe { on_main(terminate) }
}
unsafe extern "C" fn should_close(_: Id, _: Id, _: Id) -> bool {
    unsafe { request_app_terminate() }
    false
}
unsafe extern "C" fn enter_failed(_: Id, _: Id, _: Id) {
    G_FS_ENTERING.store(0, SeqCst);
    unsafe { fs_failed() }
}
unsafe extern "C" fn exit_failed(_: Id, _: Id, _: Id) {
    G_FS_EXITING.store(0, SeqCst);
    unsafe { fs_exit_failed() }
}

#[unsafe(no_mangle)]
pub(crate) static G_QUIT_WAITING: AtomicI32 = AtomicI32::new(0);
static QUIT_REPLIED: AtomicBool = AtomicBool::new(false);

unsafe fn quit_reply() {
    unsafe extern "C" fn reply(_: Id) {
        unsafe { send!(app(), c"replyToApplicationShouldTerminate:", bool => true; ()) }
    }
    if !QUIT_REPLIED.swap(true, SeqCst) {
        unsafe { on_main(reply) }
    }
}
unsafe extern "C" fn quit_after_unlock() {
    unsafe { quit_reply() }
    // The main thread owns termination. Resuming the guest would start a
    // second teardown, even if the timeout already supplied the reply.
    loop {
        unsafe { pause() };
    }
}
unsafe extern "C" fn timeout(_: Id) {
    if !QUIT_REPLIED.load(SeqCst) {
        unsafe {
            dm_log(c"[dm] [RED] oe: the game did not leave the exit request handling section within 15 s of message 4: quitting anyway, as Horizon ends it".as_ptr());
            quit_reply();
        }
    }
}
unsafe extern "C" fn should_terminate(_: Id, _: Id, _: Id) -> usize {
    const NOW: usize = 1;
    const LATER: usize = 2;
    const USER_INITIATED: isize = 0x19;
    unsafe {
        if QUIT_REPLIED.load(SeqCst) || dm_oe_request_exit(Some(quit_after_unlock)) == 0 {
            return NOW;
        }
        if G_QUIT_WAITING.swap(1, SeqCst) == 0 {
            // Release the pause/minimize hold so the guest can process Exit.
            sync_hold();
            dispatch_after_f(
                dispatch_time(0, 15_000_000_000),
                dispatch_get_global_queue(USER_INITIATED, 0),
                NIL,
                timeout,
            );
        }
    }
    LATER
}

// Called from the Mac front end before allocating any delegate or game view.
// Encodings describe the Apple silicon ABI, including BOOL and NSSize.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn register_view_classes() {
    unsafe {
        if !class(c"DmGameView").is_null() {
            return;
        }
        let subclass = |base: &CStr, name: &CStr| {
            let cls = objc_allocateClassPair(class(base), name.as_ptr(), 0);
            assert!(!cls.is_null());
            cls
        };
        let add = |cls: Id, name: &CStr, imp: *const c_void, types: &CStr| {
            assert!(class_addMethod(
                cls,
                sel_registerName(name.as_ptr()),
                imp,
                types.as_ptr()
            ));
        };
        let view = subclass(c"NSView", c"DmGameView");
        let window = subclass(c"NSObject", c"DmWinDelegate");
        let application = subclass(c"NSObject", c"DmAppDelegate");
        for (cls, name) in [
            (window, c"NSWindowDelegate"),
            (application, c"NSApplicationDelegate"),
        ] {
            let proto = objc_getProtocol(name.as_ptr());
            if !proto.is_null() {
                class_addProtocol(cls, proto);
            }
        }
        add(view, c"pauseOnFocusLoss", pause_on_focus_loss as _, c"B@:");
        add(view, c"setPauseOnFocusLoss:", set_pause as _, c"v@:B");
        add(view, c"keepOnTop", keep_on_top as _, c"B@:");
        add(view, c"setKeepOnTop:", set_top as _, c"v@:B");
        add(view, c"validateMenuItem:", validate as _, c"B@:@");
        add(view, c"touchPoint:into:", touch_point as _, c"B@:@^{?=Iff}");
        add(view, c"touchMouse:fingers:", touch_mouse as _, c"v@:@i");
        add(view, c"fitDrawable", fit_drawable as _, c"v@:");
        add(view, c"setFrameSize:", frame_size as _, c"v@:{CGSize=dd}");
        add(
            view,
            c"viewDidChangeBackingProperties",
            backing_changed as _,
            c"v@:",
        );
        let action = |name: &CStr, f: unsafe extern "C" fn(Id, Id, Id)| {
            add(view, name, f as _, c"v@:@");
        };
        action(c"togglePauseOnFocusLoss:", toggle_pause);
        action(c"toggleKeepOnTop:", toggle_top);
        action(c"toggleMuteSound:", toggle_mute);
        action(c"toggleStickMotion:", toggle_motion);
        action(c"reassignPlayers:", reassign);
        action(c"magnifyWithEvent:", magnify);
        action(c"mouseDown:", down::<LEFT>);
        action(c"mouseDragged:", drag::<LEFT>);
        action(c"mouseUp:", up::<LEFT>);
        action(c"rightMouseDown:", down::<RIGHT>);
        action(c"rightMouseDragged:", drag::<RIGHT>);
        action(c"rightMouseUp:", up::<RIGHT>);
        add(
            window,
            c"windowDidFailToEnterFullScreen:",
            enter_failed as _,
            c"v@:@",
        );
        add(
            window,
            c"windowDidFailToExitFullScreen:",
            exit_failed as _,
            c"v@:@",
        );
        add(window, c"windowShouldClose:", should_close as _, c"B@:@");
        add(
            application,
            c"applicationShouldTerminate:",
            should_terminate as _,
            c"Q@:@",
        );
        objc_registerClassPair(view);
        objc_registerClassPair(window);
        objc_registerClassPair(application);
    }
}

#[repr(C)]
struct Stack {
    base: Id,
    size: usize,
    flags: i32,
}
unsafe extern "C" {
    fn sigaltstack(action: *const Stack, previous: *mut Stack) -> i32;
    fn exit(status: i32) -> !;
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn guest_tramp(context: Id) -> Id {
    // front_run starts one guest thread and passes the address of its
    // process-lifetime guest function slot. Alternate stacks are per-thread.
    static mut ALT: [u8; 65_536] = [0; 65_536];
    let stack = Stack {
        base: (&raw mut ALT).cast(),
        size: 65_536,
        flags: 0,
    };
    unsafe {
        sigaltstack(&stack, null_mut());
        let guest = context.cast::<unsafe extern "C" fn()>().read();
        guest();
        dm_log(c"[dm] guest thread finished".as_ptr());
        exit(0)
    }
}
