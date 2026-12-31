// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mac screenshot capture, prepare progress and offline-page placement.
//! AppKit state stays on the main thread. Capture callbacks can arrive on
//! any thread, including synchronously when a new request cancels its elder.
use crate::{
    front::{Point, Rect, Size, class, layer, ns, win},
    front_home::{fade, hq_fade},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, null, null_mut},
    rc::Rc,
};

type Text = *const c_char;
type Ref = *const c_void;
type Task = unsafe extern "C" fn(Id);
type ProgressHook = unsafe extern "C" fn(Text, i64, i64);
const NIL: Id = null_mut();
const RESIZE_BOTH: usize = 2 | 16;
const CENTER_BOX: usize = 1 | 4 | 8 | 32;
const ALIGN_CENTER: isize = 1; // NSTextAlignmentCenter on Apple silicon

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn dm_game_app_title_id() -> Text;
    fn dm_gfx_capture_next(cb: unsafe extern "C" fn(Id, Id), ctx: Id) -> u64;
    fn dm_gfx_capture_cancel(id: u64);
    fn getenv(key: Text) -> *mut c_char;
    fn link(src: Text, dst: Text) -> i32;
    fn unlink(path: Text) -> i32;
    fn __error() -> *mut i32;
    fn feo_hq_label(text: Id, size: f64, weight: f64, color: Id, wrap: i32) -> Id;
    fn feo_hq_glyph(symbol: Id, fallback: Id, size: f64, color: Id) -> Id;

    static _dispatch_main_q: u8;
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_async_f(queue: Id, data: Id, handler: Task);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: Id, data: Id, handler: Task);
    fn objc_allocateClassPair(base: Id, name: Text, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn class_addMethod(cls: Id, sel: Id, imp: Ref, types: Text) -> bool;
    fn objc_retain(obj: Id) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);

    static NSFontWeightSemibold: f64;
    static NSFontWeightRegular: f64;
    static UTTypePNG: Id;
    fn NSHomeDirectory() -> Id;
    fn CGImageRetain(img: Ref) -> Ref;
    fn CGImageRelease(img: Ref);
    fn CGImageGetWidth(img: Ref) -> usize;
    fn CGImageGetHeight(img: Ref) -> usize;
    fn CFURLCreateFromFileSystemRepresentation(
        alloc: Ref,
        path: *const u8,
        n: isize,
        dir: u8,
    ) -> Ref;
    fn CGImageDestinationCreateWithURL(url: Ref, format: Ref, count: usize, options: Ref) -> Ref;
    fn CGImageDestinationAddImage(dst: Ref, img: Ref, properties: Ref);
    fn CGImageDestinationFinalize(dst: Ref) -> bool;
    fn CFRelease(value: Ref);
}

fn main_queue() -> Id {
    (&raw const _dispatch_main_q).cast_mut().cast()
}
unsafe fn later(delay: i64, data: Id, job: Task) {
    unsafe { dispatch_after_f(dispatch_time(0, delay), main_queue(), data, job) }
}
unsafe fn framed(cls: Id, frame: Rect) -> Owned {
    unsafe {
        let obj = send!(cls, c"alloc"; Id);
        Owned(send!(obj, c"initWithFrame:", Rect => frame; Id))
    }
}
unsafe fn background(view: Id, color: Id) -> Id {
    unsafe {
        send!(view, c"setWantsLayer:", bool => true; ());
        let layer = send!(view, c"layer"; Id);
        let cg = send!(color, c"CGColor"; Id);
        send!(layer, c"setBackgroundColor:", Id => cg; ());
        layer
    }
}
unsafe fn gray(value: f64, alpha: f64) -> Id {
    unsafe { send!(class(c"NSColor"), c"colorWithWhite:alpha:", f64 => value, f64 => alpha; Id) }
}

thread_local! {
    static SEQUENCE: Cell<usize> = const { Cell::new(0) };
    // Borrowed until the timer releases its own +1 reference.
    static TOAST: Cell<Id> = const { Cell::new(NIL) };
    static PROGRESS: RefCell<Option<Rc<Progress>>> = const { RefCell::new(None) };
}

unsafe extern "C" fn ignore_hit(_: Id, _: Id, _: Point) -> Id {
    NIL
}

unsafe fn overlay_class() -> Id {
    unsafe {
        let name = c"DmShotOverlay";
        let existing = class(name);
        if !existing.is_null() {
            return existing;
        }
        let cls = objc_allocateClassPair(class(c"NSView"), name.as_ptr(), 0);
        assert!(class_addMethod(
            cls,
            sel_registerName(c"hitTest:".as_ptr()),
            ignore_hit as Ref,
            c"@@:{CGPoint=dd}".as_ptr()
        ));
        objc_registerClassPair(cls);
        cls
    }
}

unsafe fn array(values: &[Id]) -> Id {
    unsafe {
        send!(class(c"NSArray"), c"arrayWithObjects:count:", *const Id => values.as_ptr(), usize => values.len(); Id)
    }
}

unsafe fn inset(a: Id, b: Id, gap: f64) -> Id {
    unsafe { send!(a, c"constraintEqualToAnchor:constant:", Id => b, f64 => gap; Id) }
}

unsafe fn lay_out(row: Id, pill: Id, cv: Id, k: f64) {
    unsafe {
        let pad = 16.0 * k;
        let left = send!(pill, c"leadingAnchor"; Id);
        let constraints = array(&[
            inset(send!(row, c"leadingAnchor"; Id), left, pad),
            inset(
                send!(row, c"trailingAnchor"; Id),
                send!(pill, c"trailingAnchor"; Id),
                -pad,
            ),
            send!(send!(row, c"centerYAnchor"; Id), c"constraintEqualToAnchor:", Id => send!(pill, c"centerYAnchor"; Id); Id),
            send!(send!(pill, c"heightAnchor"; Id), c"constraintEqualToConstant:", f64 => 40.0 * k; Id),
            inset(left, send!(cv, c"leadingAnchor"; Id), pad),
            inset(
                send!(pill, c"bottomAnchor"; Id),
                send!(cv, c"bottomAnchor"; Id),
                -pad,
            ),
        ]);
        send!(class(c"NSLayoutConstraint"), c"activateConstraints:", Id => constraints; ());
    }
}

unsafe extern "C" fn expire_toast(view: Id) {
    let pill = Owned(view);
    if TOAST.get() == pill.0 {
        TOAST.set(NIL);
        unsafe { hq_fade(pill.0, false) };
    }
}

unsafe fn toast(text: &CStr, flash: bool) {
    unsafe {
        let cv = send!(win(), c"contentView"; Id);
        if cv.is_null() {
            return;
        }
        let cls = overlay_class();
        let bounds = send!(cv, c"bounds"; Rect);
        let white = send!(class(c"NSColor"), c"whiteColor"; Id);
        if flash {
            let f = framed(cls, bounds);
            background(f.0, white);
            send!(f.0, c"setAlphaValue:", f64 => 0.55; ());
            send!(f.0, c"setAutoresizingMask:", usize => RESIZE_BOTH; ());
            send!(cv, c"addSubview:", Id => f.0; ());
            fade(f.0, false, 0.35);
        }
        send!(TOAST.get(), c"removeFromSuperview"; ());
        let k = (bounds.size.height / 720.0).clamp(1.0, 2.0);
        let t = feo_hq_label(ns(text), 15.0 * k, NSFontWeightSemibold, white, 0);
        let icon = feo_hq_glyph(ns(c"camera.fill"), ns(c"camera"), 15.0 * k, white);
        let row = send!(class(c"NSStackView"), c"stackViewWithViews:", Id => array(&[icon, t]); Id);
        send!(row, c"setSpacing:", f64 => 8.0 * k; ());
        send!(row, c"setTranslatesAutoresizingMaskIntoConstraints:", bool => false; ());
        // Transfer ownership of this new view to expire_toast. Even if replaced
        // by another toast before then, its address cannot be reused.
        let pill = send!(cls, c"new"; Id);
        let layer = background(pill, gray(0.0, 0.7));
        send!(layer, c"setCornerRadius:", f64 => 20.0 * k; ());
        send!(pill, c"setTranslatesAutoresizingMaskIntoConstraints:", bool => false; ());
        send!(pill, c"addSubview:", Id => row; ());
        send!(cv, c"addSubview:", Id => pill; ());
        lay_out(row, pill, cv, k);
        TOAST.set(pill);
        hq_fade(pill, true);
        later(2_200_000_000, pill, expire_toast);
    }
}

unsafe fn shot_dir() -> Id {
    unsafe {
        let env = getenv(c"DM_ALBUM_DIR".as_ptr());
        if !env.is_null() && *env != 0 {
            return ns(CStr::from_ptr(env));
        }
        let base = send!(NSHomeDirectory(), c"stringByAppendingString:", Id => ns(c"/Pictures/nxnative/"); Id);
        send!(base, c"stringByAppendingString:", Id => ns(CStr::from_ptr(dm_game_app_title_id())); Id)
    }
}
unsafe fn mkdir(fm: Id, dir: Id) -> bool {
    unsafe {
        send!(fm, c"createDirectoryAtPath:withIntermediateDirectories:attributes:error:", Id => dir, bool => true, Id => NIL, Id => NIL; bool)
    }
}
unsafe fn path_string(path: Id) -> Text {
    unsafe { send!(path, c"fileSystemRepresentation"; Text) }
}
unsafe fn path(dir: Id, file: Id) -> Id {
    unsafe { send!(dir, c"stringByAppendingPathComponent:", Id => file; Id) }
}
unsafe fn encode_png(src: Text, img: Ref) -> bool {
    unsafe {
        let len = CStr::from_ptr(src).count_bytes() as isize;
        let url = CFURLCreateFromFileSystemRepresentation(null(), src.cast(), len, 0);
        if url.is_null() {
            return false;
        }
        let png = send!(UTTypePNG, c"identifier"; Id);
        let dst = CGImageDestinationCreateWithURL(url, png, 1, null());
        let mut wrote = false;
        if !dst.is_null() {
            CGImageDestinationAddImage(dst, img, null());
            wrote = CGImageDestinationFinalize(dst);
            CFRelease(dst);
        }
        CFRelease(url);
        wrote
    }
}

unsafe fn publish(dir: Id, src: Text) -> Id {
    const EEXIST: i32 = 17;
    unsafe {
        let formatter = Owned(send!(class(c"NSDateFormatter"), c"new"; Id));
        send!(formatter.0, c"setDateFormat:", Id => ns(c"yyyy-MM-dd 'at' HH.mm.ss"); ());
        let locale =
            send!(class(c"NSLocale"), c"localeWithLocaleIdentifier:", Id => ns(c"en_US_POSIX"); Id);
        send!(formatter.0, c"setLocale:", Id => locale; ());
        let date = send!(class(c"NSDate"), c"date"; Id);
        let stamp = send!(formatter.0, c"stringFromDate:", Id => date; Id);
        // link publishes only complete images and never overwrites a prior
        // capture. This handles simultaneous writers with the same timestamp.
        for n in 1..=999 {
            let suffix = if n == 1 {
                ns(c".png")
            } else {
                ns(&CString::new(format!("-{n}.png")).unwrap())
            };
            let name = send!(stamp, c"stringByAppendingString:", Id => suffix; Id);
            let dst = path(dir, name);
            if link(src, path_string(dst)) == 0 {
                return dst;
            }
            if *__error() != EEXIST {
                break;
            }
        }
        NIL
    }
}

unsafe fn save_image(img: Ref) -> bool {
    unsafe {
        let w = CGImageGetWidth(img);
        let h = CGImageGetHeight(img);
        let dir = shot_dir();
        let fm = Owned(send!(class(c"NSFileManager"), c"new"; Id));
        if send!(dir, c"length"; usize) == 0 || !mkdir(fm.0, dir) {
            let name = path_string(dir);
            dm_log(
                c"[dm] [RED] front end: screenshot failed: cannot create folder %s".as_ptr(),
                if name.is_null() {
                    c"(empty)".as_ptr()
                } else {
                    name
                },
            );
            return false;
        }
        let uuid = send!(send!(class(c"NSUUID"), c"UUID"; Id), c"UUIDString"; Id);
        let stem = send!(ns(c".dm-shot-"), c"stringByAppendingString:", Id => uuid; Id);
        let tmp = path(
            dir,
            send!(stem, c"stringByAppendingString:", Id => ns(c".tmp.png"); Id),
        );
        let src = path_string(tmp);
        if src.is_null() || !encode_png(src, img) {
            if !src.is_null() {
                unlink(src);
            }
            dm_log(
                c"[dm] [RED] front end: screenshot PNG encode failed (%zux%zu)".as_ptr(),
                w,
                h,
            );
            return false;
        }
        let saved = publish(dir, src);
        unlink(src);
        if saved.is_null() {
            dm_log(
                c"[dm] [RED] front end: screenshot failed to publish in %s".as_ptr(),
                path_string(dir),
            );
            return false;
        }
        dm_log(
            c"[dm] front end: screenshot (%zux%zu) → %s".as_ptr(),
            w,
            h,
            path_string(saved),
        );
        true
    }
}

unsafe extern "C" fn saved_toast(result: Id) {
    let text = if result.is_null() {
        c"Screenshot not saved"
    } else {
        c"Screenshot saved"
    };
    unsafe { toast(text, false) }
}

unsafe extern "C" fn save_on_worker(image: Id) {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let saved = save_image(image);
        let result = ptr::without_provenance_mut(usize::from(saved));
        dispatch_async_f(main_queue(), result, saved_toast);
        CGImageRelease(image);
        objc_autoreleasePoolPop(pool);
    }
}
unsafe extern "C" fn capture_failed(seq: Id) {
    if SEQUENCE.get() == seq.addr() {
        unsafe { saved_toast(NIL) }
    }
}
unsafe extern "C" fn captured(image: Id, seq: Id) {
    unsafe {
        if image.is_null() {
            dispatch_async_f(main_queue(), seq, capture_failed);
        } else {
            let queue = dispatch_get_global_queue(0x19, 0); // QOS_CLASS_USER_INITIATED
            dispatch_async_f(queue, CGImageRetain(image).cast_mut(), save_on_worker);
        }
    }
}
unsafe extern "C" fn cancel_capture(id: Id) {
    unsafe { dm_gfx_capture_cancel(id.addr() as u64) }
}
unsafe extern "C" fn take_on_main(_: Id) {
    unsafe {
        if win().is_null() {
            return;
        }
        let seq = SEQUENCE.get().wrapping_add(1);
        SEQUENCE.set(seq);
        toast(c"Saving screenshot…", true);
        let cap = dm_gfx_capture_next(captured, ptr::without_provenance_mut(seq));
        if cap != 0 {
            later(
                3_000_000_000,
                ptr::without_provenance_mut(cap as usize),
                cancel_capture,
            );
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_mac_screenshot_take() {
    unsafe {
        if send!(class(c"NSThread"), c"isMainThread"; bool) {
            take_on_main(NIL);
        } else {
            dispatch_async_f(main_queue(), NIL, take_on_main);
        }
    }
}

unsafe extern "C" fn take_screenshot(_: Id, _: Id, _: Id) {
    unsafe { front_mac_screenshot_take() }
}
unsafe extern "C" fn show_screenshots(_: Id, _: Id, _: Id) {
    unsafe {
        let dir = shot_dir();
        mkdir(send!(class(c"NSFileManager"), c"defaultManager"; Id), dir);
        let workspace = send!(class(c"NSWorkspace"), c"sharedWorkspace"; Id);
        let url = send!(class(c"NSURL"), c"fileURLWithPath:", Id => dir; Id);
        send!(workspace, c"openURL:", Id => url; bool);
    }
}

/// The menu target is kept alive by the front end. Return it at +0.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn shot_target() -> Id {
    unsafe {
        let name = c"DmShotTarget";
        let mut cls = class(name);
        if cls.is_null() {
            cls = objc_allocateClassPair(class(c"NSObject"), name.as_ptr(), 0);
            for (action, imp) in [
                (c"takeScreenshot:", take_screenshot as Ref),
                (c"showScreenshots:", show_screenshots as Ref),
            ] {
                assert!(class_addMethod(
                    cls,
                    sel_registerName(action.as_ptr()),
                    imp,
                    c"v@:@".as_ptr()
                ));
            }
            objc_registerClassPair(cls);
        }
        send!(send!(cls, c"new"; Id), c"autorelease"; Id)
    }
}

// The prepare thread lends its title for one call. Capture the immutable
// string and the current hook before queuing the update, as front.h requires.
#[unsafe(no_mangle)]
pub(crate) static mut front_progress_hook: Option<ProgressHook> = None;
struct Update {
    hook: Option<ProgressHook>,
    title: Owned,
    done: i64,
    total: i64,
}
struct Progress {
    view: Owned,
    title: Owned,
    count: Owned,
    bar: Owned,
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size { width, height },
    }
}
unsafe fn progress_label(frame: Rect, size: f64, weight: f64, color: Id) -> Owned {
    unsafe {
        let label = send!(class(c"NSTextField"), c"labelWithString:", Id => ns(c""); Id);
        send!(label, c"setFrame:", Rect => frame; ());
        send!(label, c"setAlignment:", isize => ALIGN_CENTER; ());
        send!(label, c"setTextColor:", Id => color; ());
        let font = send!(class(c"NSFont"), c"monospacedDigitSystemFontOfSize:weight:", f64 => size, f64 => weight; Id);
        send!(label, c"setFont:", Id => font; ());
        Owned(objc_retain(label))
    }
}
unsafe fn decimal(n: i64) -> Id {
    unsafe {
        let value = send!(class(c"NSNumber"), c"numberWithLong:", i64 => n; Id);
        send!(class(c"NSNumberFormatter"), c"localizedStringFromNumber:numberStyle:", Id => value, usize => 1; Id)
    }
}
impl Progress {
    unsafe fn new() -> Self {
        unsafe {
            let cv = send!(win(), c"contentView"; Id);
            let bounds = send!(cv, c"bounds"; Rect);
            let view = framed(class(c"NSView"), bounds);
            send!(view.0, c"setAutoresizingMask:", usize => RESIZE_BOTH; ());
            background(view.0, gray(0.06, 0.94));
            let x = ((bounds.size.width - 400.0) / 2.0).floor();
            let y = ((bounds.size.height - 96.0) / 2.0).floor();
            let panel = framed(class(c"NSView"), rect(x, y, 400.0, 96.0));
            send!(panel.0, c"setAutoresizingMask:", usize => CENTER_BOX; ());
            let title = progress_label(
                rect(0.0, 62.0, 400.0, 30.0),
                20.0,
                NSFontWeightSemibold,
                send!(class(c"NSColor"), c"whiteColor"; Id),
            );
            let bar = framed(class(c"NSProgressIndicator"), rect(20.0, 36.0, 360.0, 20.0));
            send!(bar.0, c"setStyle:", usize => 0; ());
            send!(bar.0, c"setIndeterminate:", bool => false; ());
            send!(bar.0, c"setMinValue:", f64 => 0.0; ());
            let count = progress_label(
                rect(0.0, 4.0, 400.0, 22.0),
                13.0,
                NSFontWeightRegular,
                gray(0.72, 1.0),
            );
            for child in [title.0, bar.0, count.0] {
                send!(panel.0, c"addSubview:", Id => child; ());
            }
            send!(view.0, c"addSubview:", Id => panel.0; ());
            send!(cv, c"addSubview:", Id => view.0; ());
            Self {
                view,
                title,
                count,
                bar,
            }
        }
    }
    unsafe fn update(&self, title: Id, done: i64, total: i64) {
        unsafe {
            send!(self.title.0, c"setStringValue:", Id => title; ());
            send!(self.bar.0, c"setMaxValue:", f64 => total.max(1) as f64; ());
            send!(self.bar.0, c"setDoubleValue:", f64 => done as f64; ());
            let prefix = send!(decimal(done), c"stringByAppendingString:", Id => ns(c" of "); Id);
            let text = send!(prefix, c"stringByAppendingString:", Id => decimal(total); Id);
            send!(self.count.0, c"setStringValue:", Id => text; ());
        }
    }
}
unsafe extern "C" fn progress_main(data: Id) {
    unsafe {
        let update = Box::from_raw(data.cast::<Update>());
        let title = update.title.0;
        if let Some(hook) = update.hook {
            hook(send!(title, c"UTF8String"; Text), update.done, update.total);
        } else if title.is_null() {
            if let Some(old) = PROGRESS.take() {
                send!(old.view.0, c"removeFromSuperview"; ());
            }
        } else {
            let progress = PROGRESS.with_borrow(Clone::clone).unwrap_or_else(|| {
                let p = Rc::new(Progress::new());
                PROGRESS.set(Some(p.clone()));
                p
            });
            progress.update(title, update.done, update.total);
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_progress(title: Text, done: i64, total: i64) {
    if layer().is_null() {
        return;
    }
    unsafe {
        let title = if title.is_null() {
            NIL
        } else {
            let obj = send!(class(c"NSString"), c"alloc"; Id);
            send!(obj, c"initWithUTF8String:", Text => title; Id)
        };
        let update = Box::new(Update {
            hook: front_progress_hook,
            title: Owned(title),
            done,
            total,
        });
        dispatch_async_f(main_queue(), Box::into_raw(update).cast(), progress_main);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_web_attach(view: Id) {
    unsafe {
        let cv = send!(win(), c"contentView"; Id);
        send!(view, c"setFrame:", Rect => send!(cv, c"bounds"; Rect); ());
        send!(cv, c"addSubview:", Id => view; ());
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_web_detach(view: Id) {
    unsafe {
        let window = send!(view, c"window"; Id);
        if !window.is_null() {
            let cv = send!(window, c"contentView"; Id);
            if send!(window, c"firstResponder"; Id) != cv {
                send!(window, c"makeFirstResponder:", Id => cv; bool);
            }
        }
    }
}
