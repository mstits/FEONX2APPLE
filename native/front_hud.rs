// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal HUD startup policy and the main-thread frame counter.
use crate::{
    front::{Point, Rect, Size, class, layer, ns, win},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    rc::Rc,
};

type Text = *const c_char;
const NIL: Id = null_mut();
unsafe extern "C" {
    fn getenv(key: Text) -> *mut c_char;
    fn setenv(key: Text, value: Text, overwrite: i32) -> i32;
    fn atoi(value: Text) -> i32;
    fn dm_log(format: Text, ...);
    fn mtl_present_count() -> u64;
    fn CACurrentMediaTime() -> f64;
    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn class_addMethod(cls: Id, sel: Id, imp: *const c_void, types: Text) -> bool;
    fn objc_retain(obj: Id) -> Id;
    static NSFontWeightSemibold: f64;
    static NSRunLoopCommonModes: Id;
}

fn enabled(key: &CStr) -> bool {
    unsafe {
        let value = getenv(key.as_ptr());
        !value.is_null() && atoi(value) != 0
    }
}

// Metal samples these flags at first device creation, potentially before
// front_run. Preserve the pinned constructor's Mach-O initialization order.
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static HUD_INIT: unsafe extern "C" fn() = dm_mac_hud_env_init;

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_hud_env_init() {
    // Before the first Metal device, prime the HUD for live toggling in a
    // window. Even an empty external setting prevents the per-layer default.
    unsafe {
        let per_layer = getenv(c"MTL_HUD_ENABLED".as_ptr()).is_null() && enabled(c"DM_WINDOW");
        if enabled(c"DM_METAL_HUD") || per_layer {
            setenv(c"MTL_HUD_ENABLED".as_ptr(), c"1".as_ptr(), 0);
            setenv(c"MTL_HUD_HIDE_METALFX_METRICS".as_ptr(), c"1".as_ptr(), 0);
        }
        if per_layer {
            setenv(c"DM_HUD_PER_LAYER".as_ptr(), c"1".as_ptr(), 0);
        }
    }
}

thread_local! {
    static HUD_ON: Cell<bool> = const { Cell::new(false) };
    static FPS_ON: Cell<bool> = const { Cell::new(false) };
    static BADGE: RefCell<Option<Rc<Badge>>> = const { RefCell::new(None) };
    static TIMER: Cell<Option<Owned>> = const { Cell::new(None) };
    static SAMPLE: Cell<(u64, f64)> = const { Cell::new((0, 0.0)) };
}

pub(crate) unsafe fn hud_live_available() -> bool {
    enabled(c"DM_HUD_PER_LAYER") || enabled(c"MTL_HUD_ENABLED")
}

pub(crate) unsafe fn hud_on() -> bool {
    HUD_ON.get()
}

unsafe fn apply_mode(target: Id, on: bool) {
    unsafe {
        let mode = ns(if on { c"default" } else { c"disabled" });
        let props = send!(class(c"NSDictionary"), c"dictionaryWithObject:forKey:", Id => mode, Id => ns(c"mode"); Id);
        send!(target, c"setDeveloperHUDProperties:", Id => props; ());
    }
}

pub(crate) unsafe fn set_hud(on: bool) {
    HUD_ON.set(on);
    let target = layer();
    if !target.is_null() {
        unsafe { apply_mode(target, on) };
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_hud_init(layer: Id) {
    unsafe {
        let metal = enabled(c"MTL_HUD_ENABLED");
        let setting = getenv(c"DM_METAL_HUD".as_ptr());
        let explicit = !setting.is_null() && *setting != 0;
        let on = if explicit {
            atoi(setting) != 0
        } else {
            !enabled(c"DM_HUD_PER_LAYER") && metal
        };
        HUD_ON.set(on);
        if !on && metal {
            apply_mode(layer, false);
        }
        if explicit && on {
            dm_log(c"[dm] front end: Metal performance HUD on (DM_METAL_HUD)".as_ptr());
        }
    }
}

struct Badge {
    view: Owned,
    label: Owned,
}

unsafe extern "C" fn ignore_hit(_: Id, _: Id, _: Point) -> Id {
    NIL
}

unsafe extern "C" fn update(_: Id, _: Id, _: Id) {
    unsafe {
        let n = mtl_present_count();
        let now = CACurrentMediaTime();
        let (previous, start) = SAMPLE.replace((n, now));
        let dt = now - start;
        if dt > 0.05
            && dt < 1.5
            && n >= previous
            && let Some(badge) = BADGE.with_borrow(Clone::clone)
            && !badge.label.0.is_null()
        {
            // NSString uses a variadic call, with a different arm64 ABI from
            // a method that takes a fixed double argument.
            let format: unsafe extern "C" fn(Id, Id, Id, ...) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let text = format(
                class(c"NSString"),
                sel_registerName(c"stringWithFormat:".as_ptr()),
                ns(c"%.0f fps"),
                (n - previous) as f64 / dt,
            );
            send!(badge.label.0, c"setStringValue:", Id => text; ());
        }
    }
}

unsafe fn badge_class() -> Id {
    unsafe {
        let name = c"DmFpsBadgeView";
        let existing = class(name);
        if !existing.is_null() {
            return existing;
        }
        let cls = objc_allocateClassPair(class(c"NSView"), name.as_ptr(), 0);
        assert!(class_addMethod(
            cls,
            sel_registerName(c"hitTest:".as_ptr()),
            ignore_hit as *const c_void,
            c"@@:{CGPoint=dd}".as_ptr()
        ));
        assert!(class_addMethod(
            cls,
            sel_registerName(c"updateFps:".as_ptr()),
            update as *const c_void,
            c"v@:@".as_ptr()
        ));
        objc_registerClassPair(cls);
        cls
    }
}

unsafe fn new_badge(content: Id) -> Rc<Badge> {
    const TOP_LEFT: usize = 4 | 8; // NSViewMaxXMargin | NSViewMinYMargin
    const CENTER: isize = 1; // NSTextAlignmentCenter on arm64
    unsafe {
        let bounds = send!(content, c"bounds"; Rect);
        let frame = Rect {
            origin: Point {
                x: 12.,
                y: bounds.size.height - 36.,
            },
            size: Size {
                width: 76.,
                height: 24.,
            },
        };
        let alloc = send!(badge_class(), c"alloc"; Id);
        let view = Owned(send!(alloc, c"initWithFrame:", Rect => frame; Id));
        send!(view.0, c"setAutoresizingMask:", usize => TOP_LEFT; ());
        send!(view.0, c"setWantsLayer:", bool => true; ());
        let back = send!(view.0, c"layer"; Id);
        let black = send!(class(c"NSColor"), c"colorWithWhite:alpha:", f64 => 0., f64 => 0.52; Id);
        send!(back, c"setBackgroundColor:", Id => send!(black, c"CGColor"; Id); ());
        send!(back, c"setCornerRadius:", f64 => 6.; ());
        send!(back, c"setMasksToBounds:", bool => true; ());
        let label = send!(class(c"NSTextField"), c"labelWithString:", Id => ns(c"-- fps"); Id);
        let font = send!(class(c"NSFont"), c"monospacedDigitSystemFontOfSize:weight:", f64 => 13., f64 => NSFontWeightSemibold; Id);
        send!(label, c"setFont:", Id => font; ());
        send!(label, c"setTextColor:", Id => send!(class(c"NSColor"), c"whiteColor"; Id); ());
        send!(label, c"setAlignment:", isize => CENTER; ());
        let frame = Rect {
            origin: Point { x: 0., y: 3. },
            size: Size {
                width: 76.,
                height: 18.,
            },
        };
        send!(label, c"setFrame:", Rect => frame; ());
        send!(view.0, c"addSubview:", Id => label; ());
        Rc::new(Badge {
            view,
            label: Owned(objc_retain(label)),
        })
    }
}

pub(crate) unsafe fn fps_on() -> bool {
    FPS_ON.get()
}

pub(crate) unsafe fn fps_overlay_set(on: bool) {
    unsafe {
        FPS_ON.set(on);
        if let Some(timer) = TIMER.take() {
            send!(timer.0, c"invalidate"; ());
        }
        let window = win();
        if !on || window.is_null() {
            if let Some(badge) = BADGE.take() {
                send!(badge.view.0, c"removeFromSuperview"; ());
            }
            return;
        }
        let content = send!(window, c"contentView"; Id);
        if content.is_null() {
            return;
        }
        // Clone the owner before calling AppKit so no borrow spans a callback.
        let badge = BADGE.with_borrow(Clone::clone).unwrap_or_else(|| {
            let badge = new_badge(content);
            BADGE.set(Some(badge.clone()));
            badge
        });
        if send!(badge.view.0, c"superview"; Id) != content {
            send!(content, c"addSubview:", Id => badge.view.0; ());
        }
        send!(badge.label.0, c"setStringValue:", Id => ns(c"-- fps"); ());
        SAMPLE.set((mtl_present_count(), CACurrentMediaTime()));
        let timer = send!(class(c"NSTimer"), c"timerWithTimeInterval:target:selector:userInfo:repeats:",
            f64 => 1., Id => badge.view.0, Id => sel_registerName(c"updateFps:".as_ptr()), Id => NIL, bool => true; Id);
        let run = send!(class(c"NSRunLoop"), c"mainRunLoop"; Id);
        send!(run, c"addTimer:forMode:", Id => timer, Id => NSRunLoopCommonModes; ());
        TIMER.set(Some(Owned(objc_retain(timer))));
        dm_log(c"[dm] front end: frame-rate counter on".as_ptr());
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_mac_fps_init() {
    if enabled(c"DM_SHOW_FPS") {
        unsafe { fps_overlay_set(true) };
    }
}
