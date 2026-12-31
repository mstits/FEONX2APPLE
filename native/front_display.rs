// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mac display capabilities, compositing and app-only fullscreen mode changes.
//! AppKit observers and configuration run on the main thread. The presenter
//! reads only atomics and queues work without waiting for a display change.
use crate::{
    front::{Rect, Size, class, layer, ns, win},
    front_hdr::{hdr_menu_screen, hdr_screen},
    metal_library::{Id, Owned, objc_msgSend, sel_registerName, send},
};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    rc::Rc,
    sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering::SeqCst},
};

type Ref = *const c_void;
type Text = *const c_char;
type Job = unsafe extern "C" fn(Id);
const NATIVE: u32 = 0x0200_0000; // kDisplayModeNativeFlag
const FULL_SCREEN: usize = 1 << 14; // NSWindowStyleMaskFullScreen
const APP_ONLY: u32 = 0; // kCGConfigureForAppOnly
const SETTLE: f64 = 5.0;
const BOUNCES: i32 = 2;

unsafe extern "C" {
    fn objc_retain(object: Id) -> Id;
    fn dm_log(format: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn mtl_link_vrr_120_hz(hz: i32) -> i32;
    // The Mac presentation policy is shared with the Metal host (present.rs).
    fn front_mac_composited_mode(env: Text) -> i32;
    fn front_mac_layer_opaque(mode: i32, full: i32, mirrored: i32) -> i32;
    fn front_mac_layer_opaque_why(mode: i32, full: i32, mirrored: i32) -> Text;
    fn front_mac_screen_match_mode(env: Text) -> i32;
    fn front_mac_keep_vrr(mode: i32, vrr: i32, want: i32, pick: i32, link: i32) -> i32;
    fn CACurrentMediaTime() -> f64;
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: Id, context: Id, run: Job);
    fn dispatch_after_f(when: u64, queue: Id, context: Id, run: Job);
    fn dispatch_time(when: u64, delta: i64) -> u64;

    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFRelease(object: Ref);
    static kCGDisplayShowDuplicateLowResolutionModes: Ref;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayIsBuiltin(display: u32) -> u32;
    fn CGDisplayIsInMirrorSet(display: u32) -> u32;
    fn CGDisplayCopyDisplayMode(display: u32) -> Ref;
    fn CGDisplayCopyAllDisplayModes(display: u32, options: Ref) -> Ref;
    fn CGDisplayModeRetain(mode: Ref) -> Ref;
    fn CGDisplayModeRelease(mode: Ref);
    fn CGDisplayModeGetPixelWidth(mode: Ref) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: Ref) -> usize;
    fn CGDisplayModeGetWidth(mode: Ref) -> usize;
    fn CGDisplayModeGetHeight(mode: Ref) -> usize;
    fn CGDisplayModeGetIOFlags(mode: Ref) -> u32;
    fn CGDisplayModeGetIODisplayModeID(mode: Ref) -> i32;
    fn CGDisplayModeGetRefreshRate(mode: Ref) -> f64;
    fn CGDisplayModeIsUsableForDesktopGUI(mode: Ref) -> bool;
    fn CGBeginDisplayConfiguration(config: *mut Id) -> i32;
    fn CGConfigureDisplayWithDisplayMode(config: Id, display: u32, mode: Ref, options: Ref) -> i32;
    fn CGCompleteDisplayConfiguration(config: Id, option: u32) -> i32;
    fn CGCancelDisplayConfiguration(config: Id) -> i32;
}

#[unsafe(no_mangle)]
pub(crate) static G_FULLSCREEN: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub(crate) static G_HAS_WINDOW: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub(crate) static G_FS_ENTERING: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub(crate) static G_FS_EXITING: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub(crate) static G_FS_STARTING: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub(crate) static G_WINDOW_COVERED: AtomicI32 = AtomicI32::new(0);
static ASKED: AtomicU64 = AtomicU64::new(0);
static SWITCHED: AtomicU64 = AtomicU64::new(0);
static FPS: AtomicI32 = AtomicI32::new(0);
static NATIVE_FPS: AtomicI32 = AtomicI32::new(0);
static DISPLAY: AtomicU32 = AtomicU32::new(0);
static VRR: AtomicI32 = AtomicI32::new(0);
static BUILTIN: AtomicI32 = AtomicI32::new(1);
static WANT: AtomicI32 = AtomicI32::new(0);
static PENDING: AtomicI32 = AtomicI32::new(0);

#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_screen_max_fps() -> i32 {
    FPS.load(SeqCst)
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_screen_capable_fps() -> i32 {
    let hz = NATIVE_FPS.load(SeqCst);
    if hz > 0 { hz } else { front_screen_max_fps() }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_screen_variable_refresh() -> i32 {
    VRR.load(SeqCst)
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_screen_builtin() -> i32 {
    BUILTIN.load(SeqCst)
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_window_covered() -> i32 {
    G_WINDOW_COVERED.load(SeqCst)
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_fullscreen() -> i32 {
    G_FULLSCREEN.load(SeqCst)
}

fn now() -> f64 {
    unsafe { CACurrentMediaTime() }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn start_fullscreen() {
    ASKED.store(now().to_bits(), SeqCst);
    G_FS_STARTING.store(1, SeqCst);
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_screen_settling() -> i32 {
    let t = now();
    if G_FS_STARTING.load(SeqCst) != 0
        && front_fullscreen() == 0
        && t - f64::from_bits(ASKED.load(SeqCst)) < SETTLE
    {
        return 1;
    }
    if PENDING.load(SeqCst) > 0 && front_fullscreen() != 0 {
        return 1;
    }
    let switched = f64::from_bits(SWITCHED.load(SeqCst));
    i32::from(switched > 0.0 && t - switched < 1.0)
}

fn current_display() -> u32 {
    match DISPLAY.load(SeqCst) {
        0 => unsafe { CGMainDisplayID() },
        id => id,
    }
}

unsafe fn display_id(screen: Id) -> u32 {
    if screen.is_null() {
        return 0;
    }
    unsafe {
        let description = send!(screen, c"deviceDescription"; Id);
        let number =
            send!(description, c"objectForKeyedSubscript:", Id => ns(c"NSScreenNumber"); Id);
        send!(number, c"unsignedIntValue"; u32)
    }
}

// Copies and retained original modes own a reference. Candidates are borrowed
// from the array until the configuration transaction is finished.
struct Mode(Ref);
impl Drop for Mode {
    fn drop(&mut self) {
        unsafe { CGDisplayModeRelease(self.0) }
    }
}
fn current_mode(id: u32) -> Option<Mode> {
    let mode = unsafe { CGDisplayCopyDisplayMode(id) };
    (!mode.is_null()).then(|| Mode(mode))
}

struct Modes(Ref);
impl Drop for Modes {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}
impl Modes {
    fn all(id: u32) -> Self {
        unsafe {
            let yes = send!(class(c"NSNumber"), c"numberWithBool:", bool => true; Id);
            let options = send!(class(c"NSDictionary"), c"dictionaryWithObject:forKey:", Id => yes, Ref => kCGDisplayShowDuplicateLowResolutionModes; Id);
            Self(CGDisplayCopyAllDisplayModes(id, options))
        }
    }
    fn iter(&self) -> impl Iterator<Item = Ref> + '_ {
        let n = if self.0.is_null() {
            0
        } else {
            unsafe { CFArrayGetCount(self.0) }
        };
        (0..n).map(|i| unsafe { CFArrayGetValueAtIndex(self.0, i) })
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn front_display_pixels(w: *mut i32, h: *mut i32) -> i32 {
    let Some(mode) = current_mode(current_display()) else {
        return 0;
    };
    unsafe {
        let width = CGDisplayModeGetPixelWidth(mode.0) as i32;
        let height = CGDisplayModeGetPixelHeight(mode.0) as i32;
        if width <= 0 || height <= 0 {
            return 0;
        }
        *w = width;
        *h = height;
        1
    }
}

pub(crate) unsafe fn screen_native_pixels(screen: Id) -> Size {
    let id = unsafe { display_id(screen) };
    let mut size = Size::default();
    if id == 0 {
        return size;
    }
    let modes = Modes::all(id);
    if modes.0.is_null() {
        return size;
    }
    unsafe {
        // The desktop backing store can exceed the panel size in a scaled
        // HiDPI mode. Choose a native size, then follow AppKit's rotation.
        for mode in modes.iter() {
            if CGDisplayModeGetIOFlags(mode) & NATIVE == 0 {
                continue;
            }
            let width = CGDisplayModeGetPixelWidth(mode) as f64;
            let height = CGDisplayModeGetPixelHeight(mode) as f64;
            if width * height > size.width * size.height {
                size = Size { width, height };
            }
        }
        let frame = send!(screen, c"frame"; Rect).size;
        if (frame.width < frame.height) != (size.width < size.height) {
            std::mem::swap(&mut size.width, &mut size.height);
        }
    }
    size
}

#[derive(Clone)]
struct Switch {
    id: u32,
    original: Rc<Mode>,
    original_vrr: i32,
    pick: i32,
    pick_vrr: i32,
    time: f64,
}

// Main thread only. Never hold a mutable borrow over a call into Core Graphics,
// which can run the event loop and post another screen notification.
thread_local! {
    static ACTIVE: RefCell<Option<Switch>> = const { RefCell::new(None) };
    static COMPOSITE: Cell<Option<i32>> = const { Cell::new(None) };
    static OPAQUE: Cell<i32> = const { Cell::new(-1) };
    static POLICY: Cell<Option<i32>> = const { Cell::new(None) };
    static KEPT: Cell<(u32, i32)> = const { Cell::new((0, 0)) };
    static LAST_WANT: Cell<i32> = const { Cell::new(0) };
    static UNDONE: Cell<f64> = const { Cell::new(0.0) };
    static BOUNCE_COUNT: Cell<i32> = const { Cell::new(0) };
    static BOUNCED: Cell<bool> = const { Cell::new(false) };
    static RECHECK: Cell<bool> = const { Cell::new(false) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static AGAIN: Cell<bool> = const { Cell::new(false) };
}

fn active() -> Option<Switch> {
    ACTIVE.with_borrow(Clone::clone)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn screen_refresh(screen: Id) {
    if screen.is_null() {
        return;
    }
    unsafe {
        let fps = send!(screen, c"maximumFramesPerSecond"; isize) as i32;
        FPS.store(fps, SeqCst);
        let id = display_id(screen);
        DISPLAY.store(id, SeqCst);
        BUILTIN.store(i32::from(id == 0 || CGDisplayIsBuiltin(id) != 0), SeqCst);
        let min = send!(screen, c"minimumRefreshInterval"; f64);
        VRR.store(
            i32::from(min > 0.0 && send!(screen, c"maximumRefreshInterval"; f64) > min),
            SeqCst,
        );
        // NSScreen may still advertise the previous VRR range or refresh rate.
        if let Some(s) = active().filter(|s| s.id == id) {
            if let Some(cur) = current_mode(id)
                && CGDisplayModeGetIODisplayModeID(cur.0) == s.pick
            {
                VRR.store(s.pick_vrr, SeqCst);
                let hz = mode_hz(cur.0);
                if hz > 0.0 {
                    FPS.store(hz.round() as i32, SeqCst);
                }
            }
        } else {
            NATIVE_FPS.store(fps, SeqCst);
        }
        hdr_screen(screen);
        hdr_menu_screen();
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn layer_opaque_sync(screen: Id, fullscreen: i32) {
    let layer = layer();
    if layer.is_null() {
        return;
    }
    unsafe {
        let mode = COMPOSITE.get().unwrap_or_else(|| {
            let env = getenv(c"DM_MAC_COMPOSITED".as_ptr());
            let mode = front_mac_composited_mode(env);
            COMPOSITE.set(Some(mode));
            if !env.is_null()
                && mode == 0
                && !matches!(CStr::from_ptr(env).to_bytes(), b"" | b"auto")
            {
                dm_log(
                    c"[dm] [RED] DM_MAC_COMPOSITED=%s: 1, 0 or auto; using auto".as_ptr(),
                    env,
                );
            }
            mode
        });
        let id = if screen.is_null() {
            current_display()
        } else {
            display_id(screen)
        };
        let mirrored = i32::from(id != 0 && CGDisplayIsInMirrorSet(id) != 0);
        let opaque = front_mac_layer_opaque(mode, fullscreen, mirrored);
        let previous = OPAQUE.replace(opaque);
        if previous == opaque {
            return;
        }
        send!(layer, c"setOpaque:", bool => opaque != 0; ());
        let why = front_mac_layer_opaque_why(mode, fullscreen, mirrored);
        if opaque == 0 {
            let tip = if mode == 0 {
                c"; DM_MAC_COMPOSITED=0 keeps opaque"
            } else {
                c""
            };
            dm_log(
                c"[dm] front end: Metal layer non-opaque (%s%s)".as_ptr(),
                why,
                tip.as_ptr(),
            );
        } else if previous >= 0 || mode == -1 {
            dm_log(c"[dm] front end: Metal layer opaque (%s)".as_ptr(), why);
        }
    }
}

unsafe fn full_style(window: Id) -> bool {
    unsafe { send!(window, c"styleMask"; usize) & FULL_SCREEN != 0 }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn win_fullscreen(window: Id) -> i32 {
    i32::from(front_fullscreen() != 0 || unsafe { full_style(window) })
}

fn mode_hz(mode: Ref) -> f64 {
    unsafe { CGDisplayModeGetRefreshRate(mode).max(0.0) }
}

fn multiple(hz: f64, want: i32) -> bool {
    let ratio = hz / f64::from(want);
    let k = ratio.round();
    k >= 1.0 && (ratio - k).abs() < 0.01
}

fn set_mode(id: u32, mode: Ref) -> bool {
    unsafe {
        let mut config = null_mut();
        if CGBeginDisplayConfiguration(&mut config) != 0 {
            return false;
        }
        if CGConfigureDisplayWithDisplayMode(config, id, mode, null()) != 0 {
            CGCancelDisplayConfiguration(config);
            return false;
        }
        if CGCompleteDisplayConfiguration(config, APP_ONLY) != 0 {
            return false;
        }
        SWITCHED.store(now().to_bits(), SeqCst);
        true
    }
}

fn own_rate(hz: f64, vrr: i32) {
    if hz > 0.0 {
        NATIVE_FPS.store(hz.round() as i32, SeqCst);
        FPS.store(hz.round() as i32, SeqCst);
    }
    VRR.store(vrr, SeqCst);
}

fn restore(s: Switch, same_screen: bool, undone: bool) {
    let hz = mode_hz(s.original.0);
    let ok = set_mode(s.id, s.original.0);
    let action = if ok {
        c"back at"
    } else {
        c"could not be switched back to"
    };
    unsafe {
        dm_log(
            c"[dm] front end: screen %s %.0f Hz".as_ptr(),
            action.as_ptr(),
            hz,
        )
    };
    if ok && same_screen {
        own_rate(hz, s.original_vrr);
    }
    ACTIVE.replace(None);
    if undone {
        UNDONE.set(now());
    }
}

fn policy() -> i32 {
    POLICY.get().unwrap_or_else(|| unsafe {
        let mode = front_mac_screen_match_mode(getenv(c"DM_SCREEN_MATCH".as_ptr()));
        POLICY.set(Some(mode));
        match mode {
            0 => dm_log(c"[dm] front end: the screen keeps its refresh rate in fullscreen too (DM_SCREEN_MATCH=0)".as_ptr()),
            1 => dm_log(c"[dm] front end: a variable-refresh screen goes to a fixed-rate mode in fullscreen too (DM_SCREEN_MATCH=1)".as_ptr()),
            _ => {}
        }
        mode
    })
}

fn main_queue() -> Id {
    (&raw const _dispatch_main_q).cast_mut().cast()
}

unsafe extern "C" fn recheck(_: Id) {
    RECHECK.set(false);
    unsafe { screen_match_apply() }
}

fn recheck_later(since: f64) {
    if !RECHECK.replace(true) {
        let ns = ((SETTLE - since) * 1e9) as i64 + 10_000_000;
        unsafe { dispatch_after_f(dispatch_time(0, ns), main_queue(), null_mut(), recheck) }
    }
}

fn mode_vrr(switch: Option<&Switch>, id: i32) -> i32 {
    match switch {
        None => front_screen_variable_refresh(),
        Some(s) if s.pick == id => s.pick_vrr,
        Some(s) if unsafe { CGDisplayModeGetIODisplayModeID(s.original.0) } == id => s.original_vrr,
        _ => 0,
    }
}

fn candidate(modes: &Modes, cur: Ref, cur_id: i32, hz: f64, vrr: i32, want: i32) -> (Ref, f64) {
    unsafe {
        let w = CGDisplayModeGetWidth(cur);
        let h = CGDisplayModeGetHeight(cur);
        let pw = CGDisplayModeGetPixelWidth(cur);
        let ph = CGDisplayModeGetPixelHeight(cur);
        let mut best = (null(), 0.0);
        for m in modes.iter() {
            let rate = mode_hz(m);
            if CGDisplayModeGetWidth(m) != w
                || CGDisplayModeGetHeight(m) != h
                || CGDisplayModeGetPixelWidth(m) != pw
                || CGDisplayModeGetPixelHeight(m) != ph
                || !CGDisplayModeIsUsableForDesktopGUI(m)
            {
                continue;
            }
            // On a VRR screen the mode at its own top rate is variable too.
            if vrr != 0
                && (CGDisplayModeGetIODisplayModeID(m) == cur_id
                    || (hz > 0.0 && (rate - hz).abs() < 0.5))
            {
                continue;
            }
            if multiple(rate, want) && rate > best.1 {
                best = (m, rate);
            }
        }
        best
    }
}

fn bounce() -> bool {
    // A multi-display setup can move the window back and forth during a
    // switch. Stop after two reversals until fullscreen or the target changes.
    let undone = UNDONE.get();
    let count = if undone > 0.0 && now() - undone < SETTLE {
        BOUNCE_COUNT.get() + 1
    } else {
        0
    };
    BOUNCE_COUNT.set(count);
    BOUNCED.set(count >= BOUNCES);
    count >= BOUNCES
}

fn save_switch(old: Option<Switch>, id: u32, cur: Ref, vrr: i32, pick: Ref, rate: f64) {
    let time = now();
    let (original, original_vrr) = match old {
        Some(s) => (s.original, s.original_vrr),
        None => (Rc::new(Mode(unsafe { CGDisplayModeRetain(cur) })), vrr),
    };
    let pick = unsafe { CGDisplayModeGetIODisplayModeID(pick) };
    let pick_vrr = if pick == unsafe { CGDisplayModeGetIODisplayModeID(original.0) } {
        original_vrr
    } else {
        0
    };
    ACTIVE.replace(Some(Switch {
        id,
        original,
        original_vrr,
        pick,
        pick_vrr,
        time,
    }));
    FPS.store(rate.round() as i32, SeqCst);
    VRR.store(pick_vrr, SeqCst);
}

fn match_once() {
    let policy = policy();
    let window = win();
    // Restoring a previous display can spin the event loop and change
    // window.screen. Keep this invocation's screen alive across the call.
    let retained = unsafe { Owned(objc_retain(send!(window, c"screen"; Id))) };
    let screen = retained.0;
    let want = WANT.load(SeqCst);
    let full = unsafe { full_style(window) };
    let id = unsafe { display_id(screen) };
    if let Some(s) = active().filter(|s| !full || id != s.id) {
        let same = id == s.id;
        restore(s, same, full);
    }
    if !full {
        KEPT.set((0, 0));
    }
    if !full || want != LAST_WANT.get() {
        if BOUNCED.replace(false) && full {
            unsafe {
                dm_log(
                    c"[dm] front end: the screen's rate is matched again for %d fps".as_ptr(),
                    want,
                )
            }
        }
        LAST_WANT.set(want);
        UNDONE.set(0.0);
        BOUNCE_COUNT.set(0);
    }
    if policy == 0 || BOUNCED.get() || !full || want <= 0 || screen.is_null() {
        return;
    }
    let Some(current) = current_mode(id) else {
        return;
    };
    let cur = current.0;
    let mut old = active();
    if old.is_none() {
        unsafe { screen_refresh(screen) }
    }
    let cur_id = unsafe { CGDisplayModeGetIODisplayModeID(cur) };
    if let Some(s) = old.as_ref()
        && cur_id == unsafe { CGDisplayModeGetIODisplayModeID(s.original.0) }
        && cur_id != s.pick
    {
        let since = now() - s.time;
        if since < SETTLE {
            drop(current);
            recheck_later(since);
            return;
        }
        let hz = mode_hz(cur);
        unsafe {
            dm_log(c"[dm] front end: screen at its own %.0f Hz again %.1f s after this host switched it".as_ptr(), hz, since)
        }
        own_rate(hz, s.original_vrr);
        ACTIVE.replace(None);
        old = None;
        UNDONE.set(now());
    }
    let hz = mode_hz(cur);
    let vrr = mode_vrr(old.as_ref(), cur_id);
    if vrr == 0 && (hz <= 0.0 || multiple(hz, want)) {
        if old.is_some() {
            if hz > 0.0 {
                FPS.store(hz.round() as i32, SeqCst);
            }
            VRR.store(0, SeqCst);
        }
        return;
    }

    let modes = Modes::all(id);
    let (pick, rate) = candidate(&modes, cur, cur_id, hz, vrr, want);
    let fps = front_screen_max_fps();
    unsafe {
        let link = mtl_link_vrr_120_hz(fps);
        if front_mac_keep_vrr(policy, vrr, want, rate.round() as i32, link) != 0 {
            if KEPT.replace((id, fps)) != (id, fps) {
                dm_log(c"[dm] front end: variable-refresh screen at %d Hz keeps its mode in fullscreen (DM_SCREEN_MATCH=1 switches it to a fixed-rate mode)".as_ptr(), fps);
            }
        } else if pick.is_null() {
            let reason = if vrr != 0 && (hz <= 0.0 || multiple(hz, want)) {
                c"[dm] front end: variable-refresh screen at %.0f Hz has no fixed-rate mode of this size at a multiple of %d Hz: it keeps its rate"
            } else {
                c"[dm] front end: screen at %.0f Hz has no mode of this size at a multiple of %d Hz: frames are paced on the nearest refreshes"
            };
            dm_log(reason.as_ptr(), hz, want);
        } else if bounce() {
            dm_log(c"[dm] front end: screen at %.0f Hz keeps its rate until fullscreen is left or the frame rate changes: the screens took the switch back %d times in a row, and switching it again moves the screens about (DM_SCREEN_MATCH=0 keeps it from the start)".as_ptr(), hz, BOUNCE_COUNT.get());
        } else {
            let ok = set_mode(id, pick);
            let prefix = if vrr != 0 { c"variable-refresh " } else { c"" };
            let action = if ok {
                c"switched to"
            } else {
                c"could not be switched to"
            };
            let fixed = if vrr != 0 { c"fixed " } else { c"" };
            dm_log(c"[dm] front end: %sscreen at %.0f Hz %s %s%.0f Hz for %d fps in fullscreen (DM_SCREEN_MATCH=0 keeps it)".as_ptr(),
                prefix.as_ptr(), hz, action.as_ptr(), fixed.as_ptr(), rate, want);
            if ok {
                save_switch(old, id, cur, vrr, pick, rate);
            }
        }
    }
}

unsafe extern "C" fn apply_pending(_: Id) {
    unsafe { screen_match_apply() }
    PENDING.fetch_sub(1, SeqCst);
}

fn queue_match() {
    PENDING.fetch_add(1, SeqCst);
    unsafe { dispatch_async_f(main_queue(), null_mut(), apply_pending) }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn screen_match_apply() {
    if BUSY.replace(true) {
        AGAIN.set(true);
        return;
    }
    match_once();
    BUSY.set(false);
    if AGAIN.replace(false) {
        queue_match();
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn front_screen_match(fps: i32) {
    if !layer().is_null() && WANT.load(SeqCst) != fps {
        WANT.store(fps, SeqCst);
        queue_match();
    }
}
