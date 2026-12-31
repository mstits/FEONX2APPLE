// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Application operating environment. Front-end transitions invalidate
//! queries through a shared notification queue. The guest waits through
//! its own SDK event so suspension still sees the caller's stack.
use crate::{
    control_path::control_path,
    force::{Entry, service},
    game_profile::{dm_game_by_program, dm_game_cur, dm_game_program_count},
};
use std::{
    cell::UnsafeCell,
    env,
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::File,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::FileExt},
    ptr,
    sync::{
        Arc, Condvar, Mutex, Once,
        atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering::SeqCst},
    },
};

type Text = *const c_char;
type Ptr = *mut c_void;
type Done = unsafe extern "C" fn();
unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn dm_touch_mode_change();
    fn dm_hid_opmode_changed();
    fn now_ns() -> u64;
    fn dm_vi_docked_res(w: *mut i32, h: *mut i32) -> i32;
    fn dm_sdk_ounce() -> i32;
    fn guest_clock_freeze_for(reason: i32, on: i32);
    fn dm_audio_suspend(on: i32);
    fn dm_gfx_suspend(on: i32);
    fn guest_sym(name: Text) -> Ptr;
    fn hle_bind_system_event(event: Ptr, auto: i32);
    fn hle_clear_system_event(event: Ptr);
    fn hle_signal_system_event(event: Ptr);
    fn hle_destroy_system_event(event: Ptr);
    fn atoi(value: Text) -> i32;
    fn strtof(s: Text, end: *mut *mut c_char) -> f32;
    fn strtoul(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn sscanf(s: Text, fmt: Text, ...) -> i32;
}

fn env_var(key: &CStr) -> Option<CString> {
    let bytes = env::var_os(OsStr::from_bytes(key.to_bytes()))?;
    CString::new(bytes.as_bytes()).ok()
}

fn fatal(message: &CStr) -> ! {
    unsafe { dm_log(c"[dm] FATAL %s".as_ptr(), message.as_ptr()) }
    std::process::abort()
}

// Only state invalidations coalesce. The startup logo and exit messages
// represent occurrences and retain their position even when repeated.
const EXIT: u32 = 4;
const FOCUS: u32 = 15;
const MODE: u32 = 30;
const PERFORMANCE: u32 = 31;
const LOGO: u32 = 95;
const CAPACITY: usize = 32;
#[repr(align(16))]
struct Event(UnsafeCell<[u8; 128]>);
// SAFETY: the kernel event helpers own synchronization of these opaque
// bytes. Rust only hands out the address and manages the allocation.
unsafe impl Sync for Event {}
impl Event {
    fn address(&self) -> Ptr {
        self.0.get().cast()
    }
}
struct Mailbox {
    slots: [u32; CAPACITY],
    head: usize,
    len: usize,
    event: Option<Arc<Event>>,
}
impl Mailbox {
    const EMPTY: Self = Self {
        slots: [0; CAPACITY],
        head: 0,
        len: 0,
        event: None,
    };
    // Keep the event synchronized under the queue lock. Even an empty
    // nonblocking read must clear a signal left over from a prior wait.
    fn sync(&self) {
        if let Some(ev) = &self.event {
            unsafe {
                if self.len > 0 {
                    hle_signal_system_event(ev.address())
                } else {
                    hle_clear_system_event(ev.address())
                }
            }
        }
    }
    fn queued(&self, msg: u32) -> bool {
        matches!(msg, FOCUS | MODE | PERFORMANCE)
            && (0..self.len).any(|i| self.slots[(self.head + i) % CAPACITY] == msg)
    }
}
static MAILBOX: Mutex<Mailbox> = Mutex::new(Mailbox::EMPTY);
static READY: Condvar = Condvar::new();
fn push(msg: u32) {
    let mut mailbox = MAILBOX.lock().unwrap();
    if !mailbox.queued(msg) {
        if mailbox.len == CAPACITY {
            fatal(c"oe notification queue overflow (is the game not popping?)")
        }
        let tail = (mailbox.head + mailbox.len) % CAPACITY;
        mailbox.slots[tail] = msg;
        mailbox.len += 1;
        READY.notify_one();
    }
    mailbox.sync()
}
fn pop(wait: bool) -> Option<u32> {
    script_start();
    let mut mailbox = MAILBOX.lock().unwrap();
    while wait && mailbox.len == 0 {
        mailbox = READY.wait(mailbox).unwrap();
    }
    let message = (mailbox.len != 0).then(|| {
        let value = mailbox.slots[mailbox.head];
        mailbox.head = (mailbox.head + 1) % CAPACITY;
        mailbox.len -= 1;
        value
    });
    mailbox.sync();
    drop(mailbox);
    if let Some(v) = message {
        unsafe { dm_log(c"[dm] oe notification popped by the game: %u".as_ptr(), v) }
    }
    message
}
unsafe extern "C" fn try_pop(out: *mut u32) -> u32 {
    if let Some(message) = pop(false) {
        // SAFETY: SDK callers supply writable storage for a successful pop.
        unsafe { out.write_unaligned(message) }
        1
    } else {
        0
    }
}
#[unsafe(no_mangle)]
extern "C" fn arm32_pop_notification() -> u32 {
    pop(true).unwrap_or_else(|| fatal(c"blocking oe notification pop returned without a message"))
}
extern "C" fn get_event() -> Ptr {
    script_start();
    if let Some(event) = &MAILBOX.lock().unwrap().event {
        return event.address();
    }
    // The SDK can pause inside bind. Never hold the queue lock across it.
    let candidate = Arc::new(Event(UnsafeCell::new([0; 128])));
    unsafe { hle_bind_system_event(candidate.address(), 1) }
    let mut mailbox = MAILBOX.lock().unwrap();
    if let Some(winner) = &mailbox.event {
        let ptr = winner.address();
        drop(mailbox);
        unsafe { hle_destroy_system_event(candidate.address()) }
        ptr
    } else {
        let ptr = candidate.address();
        mailbox.event = Some(candidate);
        mailbox.sync();
        ptr
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_oe_wake_teardown() {
    let event = MAILBOX.lock().unwrap().event.clone();
    if let Some(event) = event {
        unsafe { hle_signal_system_event(event.address()) }
    }
}

// Direct PopNotificationMessage must call WaitSystemEvent on the original
// guest stack. The two nonblocking helpers still need the host stack, both
// here and when reached from their own registered symbols.
macro_rules! guarded {
    ($name:ident($($ty:ty),*) -> $out:ty, $target:ident) => {
        #[unsafe(naked)]
        unsafe extern "C" fn $name($(_: $ty),*) -> $out {
            core::arch::naked_asm!(
                "adrp x16, {function}@PAGE",
                "add x16, x16, {function}@PAGEOFF",
                "b {enter}",
                function = sym $target,
                enter = sym crate::force::dm_bigstack_enter,
            )
        }
    };
}
guarded!(guarded_pop(*mut u32) -> u32, try_pop);
guarded!(guarded_event()->Ptr, get_event);
unsafe extern "C" fn blocking_pop() -> u32 {
    let mut value = 0;
    // SAFETY: the runtime resolves the SDK's void WaitSystemEvent(SystemEvent*)
    // and the guarded entry binds its argument before the wait.
    unsafe {
        if guarded_pop(&mut value) != 0 {
            return value;
        }
        let event = guarded_event();
        let symbol = guest_sym(c"_ZN2nn2os15WaitSystemEventEPNS0_15SystemEventTypeE".as_ptr());
        if symbol.is_null() {
            fatal(c"nn::os::WaitSystemEvent missing")
        }
        let wait = std::mem::transmute::<Ptr, unsafe extern "C" fn(Ptr)>(symbol);
        loop {
            wait(event);
            if guarded_pop(&mut value) != 0 {
                return value;
            }
        }
    }
}

#[derive(Default)]
struct ExitState {
    depth: u32,
    asked: bool,
    done: Option<Done>,
    start: u64,
    logs: u8,
}
static EXIT_STATE: Mutex<ExitState> = Mutex::new(ExitState {
    depth: 0,
    asked: false,
    done: None,
    start: 0,
    logs: 0,
});

fn exit_section(enter: bool) {
    let mut state = EXIT_STATE.lock().unwrap();
    if enter {
        state.depth = state.depth.saturating_add(1)
    } else if state.depth == 0 {
        drop(state);
        unsafe {
            dm_log(c"[dm] oe: LeaveExitRequestHandlingSection called at depth 0 (ignored)".as_ptr())
        }
        return;
    } else {
        state.depth -= 1
    }
    let depth = state.depth;
    let log = state.logs < 8;
    state.logs += u8::from(log);
    let callback = if depth == 0 {
        state
            .done
            .take()
            .map(|cb| (cb, unsafe { now_ns() }.wrapping_sub(state.start)))
    } else {
        None
    };
    drop(state);
    if log {
        let action = if enter { c"entered" } else { c"left" };
        unsafe {
            dm_log(
                c"[dm] oe: exit request handling section %s (depth %d)".as_ptr(),
                action.as_ptr(),
                depth,
            )
        }
    }
    if let Some((done, elapsed)) = callback {
        // The front end may re-enter the host. Do not hold the state lock.
        unsafe {
            dm_log(c"[dm] oe: the game left the exit request handling section %.2f s after the exit request: quitting".as_ptr(),elapsed as f64/1e9);
            done();
        }
    }
}
extern "C" fn enter_exit() {
    exit_section(true)
}
extern "C" fn leave_exit() {
    exit_section(false)
}

#[unsafe(no_mangle)]
extern "C" fn dm_oe_request_exit(done: Option<Done>) -> i32 {
    let mut state = EXIT_STATE.lock().unwrap();
    if state.depth == 0 {
        return 0;
    }
    if !state.asked {
        state.asked = true;
        state.done = done;
        state.start = unsafe { now_ns() };
        drop(state);
        unsafe {
            dm_log(c"[dm] oe: quit requested while the game holds the exit lock: message 4 (Exit) queued, waiting for the game to leave the section".as_ptr())
        }
        push(EXIT)
    }
    1
}
static OPMODE: AtomicI32 = AtomicI32::new(-1);
static NOTIFY_MODE: AtomicU8 = AtomicU8::new(0);
static NOTIFY_PERF: AtomicU8 = AtomicU8::new(0);
#[unsafe(no_mangle)]
extern "C" fn dm_opmode() -> i32 {
    let current = OPMODE.load(SeqCst);
    if current >= 0 {
        return current;
    }
    let initial = env_var(c"DM_OPMODE").map_or_else(
        || unsafe { (*dm_game_cur()).opmode },
        |v| unsafe { atoi(v.as_ptr()) },
    );
    let _ = OPMODE.compare_exchange(-1, initial, SeqCst, SeqCst);
    OPMODE.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_set_opmode(mode: i32) {
    let old = dm_opmode();
    if old == mode {
        return;
    }
    // Flush handheld touches first. Publish the new pad styles before
    // invalidating the game's operation and performance mode queries.
    unsafe {
        dm_touch_mode_change();
        OPMODE.store(mode, SeqCst);
        dm_log(c"[dm] oe operation mode %d → %d".as_ptr(), old, mode);
        dm_hid_opmode_changed();
    }
    if NOTIFY_MODE.load(SeqCst) != 0 {
        push(MODE)
    }
    if NOTIFY_PERF.load(SeqCst) != 0 {
        push(PERFORMANCE)
    }
}
extern "C" fn mode_notify(on: u32) {
    NOTIFY_MODE.store(on as u8, SeqCst)
}
extern "C" fn perf_notify(on: u32) {
    NOTIFY_PERF.store(on as u8, SeqCst)
}
extern "C" fn perf_mode() -> i32 {
    if unsafe { (*dm_game_cur()).perf_boost } != 0 {
        1
    } else {
        dm_opmode()
    }
}

const CLOCK_APPLET: i32 = 5;
static WINDOW: AtomicI32 = AtomicI32::new(1);
static SEEN: AtomicI32 = AtomicI32::new(1);
static FOCUS_SINCE: AtomicU64 = AtomicU64::new(0);
static FOCUS_MODE: AtomicI32 = AtomicI32::new(-1);
static APPLETS: Mutex<i32> = Mutex::new(0);
fn focus_notifies() -> bool {
    !matches!(FOCUS_MODE.load(SeqCst), 0 | 3)
}
fn applet_suspend(active: bool) {
    unsafe {
        guest_clock_freeze_for(
            CLOCK_APPLET,
            i32::from(active && FOCUS_MODE.load(SeqCst) == 3),
        )
    }
}
fn focus_sync(delta: i32) {
    let mut applets = APPLETS.lock().unwrap();
    *applets += delta;
    if *applets < 0 {
        fatal(c"dm_applet_leave without dm_applet_enter")
    }
    let window = dm_focus_now();
    let state = if window == 1 && *applets != 0 {
        2
    } else {
        window
    };
    let changed = SEEN.swap(state, SeqCst) != state;
    if delta != 0 {
        applet_suspend(*applets > 0)
    }
    drop(applets);
    if changed {
        let suffix = match delta {
            1 => c" (library applet open)",
            -1 => c" (library applet closed)",
            _ => c"",
        };
        unsafe {
            dm_log(
                c"[dm] oe focus state → %d%s".as_ptr(),
                state,
                suffix.as_ptr(),
            )
        }
        if focus_notifies() {
            push(FOCUS)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_applet_enter(name: Text) {
    unsafe { dm_log(c"[dm] oe library applet: %s".as_ptr(), name) }
    focus_sync(1)
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_leave() {
    focus_sync(-1)
}
#[unsafe(no_mangle)]
extern "C" fn dm_focus_now() -> i32 {
    WINDOW.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_focus_seen() -> i32 {
    SEEN.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_focus_in_since() -> u64 {
    FOCUS_SINCE.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn dm_focus_set(state: i32) {
    if !(1..=3).contains(&state) {
        unsafe { dm_log(c"[dm] FATAL dm_focus_set: invalid state %d".as_ptr(), state) }
        std::process::abort()
    }
    if state == 1 {
        FOCUS_SINCE.store(unsafe { now_ns() }, SeqCst)
    }
    if WINDOW.swap(state, SeqCst) != state {
        focus_sync(0)
    }
}
extern "C" fn set_focus_mode(mode: i32) {
    let applets = APPLETS.lock().unwrap();
    FOCUS_MODE.store(mode, SeqCst);
    if *applets != 0 {
        applet_suspend(true)
    }
    drop(applets);
    let desc = if focus_notifies() {
        c"focus notifications"
    } else {
        c"no focus notifications"
    };
    unsafe {
        dm_log(
            c"[dm] oe::SetFocusHandlingMode %d (%s)".as_ptr(),
            mode,
            desc.as_ptr(),
        )
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_oe_teardown() {
    *EXIT_STATE.lock().unwrap() = ExitState::default();
    {
        let mut mailbox = MAILBOX.lock().unwrap();
        *mailbox = Mailbox::EMPTY;
        READY.notify_all();
    }
    OPMODE.store(-1, SeqCst);
    NOTIFY_MODE.store(0, SeqCst);
    NOTIFY_PERF.store(0, SeqCst);
    {
        let mut applets = APPLETS.lock().unwrap();
        *applets = 0;
        WINDOW.store(1, SeqCst);
        FOCUS_SINCE.store(0, SeqCst);
        FOCUS_MODE.store(-1, SeqCst);
        SEEN.store(1, SeqCst);
        applet_suspend(false);
    }
    INACTIVITY.store(0, SeqCst);
    NO_SLEEP.store(0, SeqCst);
    OVERCLOCK.store(0, SeqCst);
}

// The diagnostic script starts on the first notification poll or event
// lookup and remains process-once even after a shared host is torn down.
fn script_start() {
    static START: Once = Once::new();
    START.call_once(|| {
        if let Some(script) = env_var(c"DM_OE_SCRIPT")
            && std::thread::Builder::new()
                .spawn(move || run_script(&script))
                .is_err()
        {
            fatal(c"DM_OE_SCRIPT thread")
        }
    });
}
fn run_script(script: &CStr) {
    let start = unsafe { now_ns() };
    for entry in script
        .to_bytes()
        .split(|&c| c == b',')
        .filter(|t| !t.is_empty())
    {
        let entry = CString::new(entry).unwrap();
        let mut key = [0 as c_char; 16];
        let mut value: i32 = 0;
        let mut at: f64 = 0.0;
        // SAFETY: the format caps the key at 15 bytes plus a terminator.
        if unsafe {
            sscanf(
                entry.as_ptr(),
                c"%15[a-z]=%d@%lf".as_ptr(),
                key.as_mut_ptr(),
                &raw mut value,
                &raw mut at,
            )
        } != 3
        {
            unsafe {
                dm_log(
                    c"[dm] FATAL DM_OE_SCRIPT entry '%s' should be key=value@seconds".as_ptr(),
                    entry.as_ptr(),
                )
            }
            std::process::abort();
        }
        let due = start.saturating_add((at * 1e9) as u64);
        let now = unsafe { now_ns() };
        if due > now {
            std::thread::sleep(std::time::Duration::from_micros((due - now) / 1000))
        }
        match unsafe { CStr::from_ptr(key.as_ptr()) }.to_bytes() {
            b"focus" => dm_focus_set(value),
            b"opmode" => dm_set_opmode(value),
            b"bg" if value != 0 => unsafe {
                dm_focus_set(2);
                dm_focus_set(3);
                dm_audio_suspend(1);
                guest_clock_freeze_for(1, 1);
                dm_gfx_suspend(1);
            },
            b"bg" => unsafe {
                dm_gfx_suspend(0);
                guest_clock_freeze_for(1, 0);
                dm_audio_suspend(0);
                dm_focus_set(2);
                dm_focus_set(1);
            },
            _ => {
                unsafe {
                    dm_log(
                        c"[dm] FATAL DM_OE_SCRIPT unknown key '%s' (focus / opmode / bg)".as_ptr(),
                        key.as_ptr(),
                    )
                }
                std::process::abort()
            }
        }
    }
}

static INACTIVITY: AtomicI32 = AtomicI32::new(0);
static NO_SLEEP: AtomicI32 = AtomicI32::new(0);
static OVERCLOCK: AtomicU8 = AtomicU8::new(0);
extern "C" fn inactivity_extended(on: u32) {
    INACTIVITY.store(2 * (on & 1) as i32, SeqCst)
}
extern "C" fn inactivity_safe(on: u32) {
    INACTIVITY.store((on & 1) as i32, SeqCst)
}
extern "C" fn inactivity() -> i32 {
    INACTIVITY.load(SeqCst)
}
extern "C" fn extended() -> u32 {
    u32::from(inactivity() != 0)
}
extern "C" fn begin_sleep_lock() {
    NO_SLEEP.fetch_add(1, SeqCst);
}
extern "C" fn end_sleep_lock() {
    let _ = NO_SLEEP.try_update(SeqCst, SeqCst, |v| (v > 0).then_some(v.saturating_sub(1)));
}
extern "C" fn no_sleep() -> u32 {
    u32::from(NO_SLEEP.load(SeqCst) > 0)
}
extern "C" fn cpu() -> u32 {
    OVERCLOCK.load(SeqCst).into()
}
extern "C" fn set_cpu(on: u32) {
    OVERCLOCK.store(on as u8, SeqCst)
}
extern "C" fn gfx_scale() -> i32 {
    let v = env_var(c"DM_GFX_SCALE").map_or(0, |s| unsafe { atoi(s.as_ptr()) });
    if (0..=2).contains(&v) { v } else { 0 }
}
extern "C" fn frame_length(mode: i32) {
    static LAST: AtomicI32 = AtomicI32::new(-1);
    if LAST.swap(mode, SeqCst) != mode {
        unsafe {
            dm_log(
                c"[dm] gs: graphics frame length mode %d (0 auto, 1 30 fps, 2 60 fps, 3 120 fps)"
                    .as_ptr(),
                mode,
            )
        }
    }
}
unsafe extern "C" fn resolution(w: *mut i32, h: *mut i32) {
    let console = dm_opmode() == 1;
    let (mut width, mut height) = if console { (1920, 1080) } else { (1280, 720) };
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if console
        && unsafe { dm_sdk_ounce() != 0 && dm_vi_docked_res(&mut width, &mut height) != 0 }
        && !LOGGED.swap(true, SeqCst)
    {
        unsafe {
            dm_log(
                c"[dm] oe::GetDefaultDisplayResolution: %dx%d (docked, the Switch 2 TV tier)"
                    .as_ptr(),
                width,
                height,
            )
        }
    }
    if !w.is_null() {
        unsafe { w.write_unaligned(width) }
    }
    if !h.is_null() {
        unsafe { h.write_unaligned(height) }
    }
}
unsafe extern "C" fn resolution_event(ev: Ptr) {
    unsafe { hle_bind_system_event(ev, 0) }
}
extern "C" fn perf_config(mode: i32) -> i32 {
    0x10000 + i32::from(mode == 1)
}
extern "C" fn set_perf(mode: i32, cfg: i32) {
    unsafe {
        dm_log(
            c"[dm] oe::SetPerformanceConfiguration mode=%d cfg=%#x (ignored)".as_ptr(),
            mode,
            cfg,
        )
    }
}
extern "C" fn set_both(cfg: i32) {
    unsafe {
        dm_log(
            c"[dm] oe::SetPerformanceConfiguration cfg=%#x (ignored)".as_ptr(),
            cfg,
        )
    }
}
extern "C" fn no_op() {}
extern "C" fn ignore_u32(_: u32) {}
extern "C" fn ignore_i32(_: i32) {}
extern "C" fn ignore_overlay(_: i64, _: i64) {}
extern "C" fn ignore_buffer(_: Ptr, _: usize) {}
extern "C" fn ignore_image(_: *const c_void, _: usize, _: i32, _: i32, _: i32, _: i32, _: i32) {}
extern "C" fn unavailable() -> u32 {
    0
}
extern "C" fn aruid() -> u64 {
    crate::service::ARUID
}
extern "C" fn startup_logo() {
    push(LOGO)
}
extern "C" fn demo_exit() {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, SeqCst) {
        unsafe {
            dm_log(c"[dm] [RED] oe: ExitApplicationAndGoBackToInStoreDemoMenu called: ignored (no in-store demo menu)".as_ptr())
        }
    }
}

fn language() -> CString {
    if let Some(v) = env_var(c"DM_LANG").filter(|v| !v.is_empty()) {
        return v;
    }
    const ORDER: [&CStr; 18] = [
        c"en-US", c"en-GB", c"ja", c"fr", c"de", c"es-419", c"es", c"it", c"nl", c"fr-CA", c"pt",
        c"ru", c"ko", c"zh-Hant", c"zh-Hans", c"pt-BR", c"pl", c"th",
    ];
    let mut bytes = [0; 4];
    let mask = if File::open(control_path())
        .and_then(|f| f.read_exact_at(&mut bytes, 0x302c))
        .is_ok()
    {
        u32::from_le_bytes(bytes)
    } else {
        0
    };
    ORDER
        .get(mask.trailing_zeros() as usize)
        .copied()
        .unwrap_or(ORDER[0])
        .to_owned()
}
extern "C" fn lang_code() -> u64 {
    let text = language();
    let mut bytes = [0; 8];
    let len = text.as_bytes().len().min(7);
    bytes[..len].copy_from_slice(&text.as_bytes()[..len]);
    u64::from_le_bytes(bytes)
}
extern "C" fn region() -> i32 {
    let lang = language();
    let value = match lang.as_bytes() {
        [b'j', b'a', ..] => 0,
        [b'k', b'o', ..] | [b'z', b'h', ..] => 4,
        b"en-US" | b"fr-CA" | b"es-419" | b"pt-BR" => 1,
        _ => 2,
    };
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, SeqCst) {
        unsafe {
            dm_log(
                c"[dm] oe::GetRegionCode: %d for language %s".as_ptr(),
                value,
                lang.as_ptr(),
            )
        }
    }
    value
}
unsafe extern "C" fn device_id(out: *mut u8) {
    unsafe { ptr::copy_nonoverlapping(b"xbl\0SWNATIVE1001".as_ptr(), out, 16) }
}
extern "C" fn prev_program() -> i32 {
    env_var(c"DM_PREV_PROGRAM")
        .filter(|s| !s.is_empty())
        .map_or(-1, |v| unsafe { atoi(v.as_ptr()) })
}

// Preserve the host's 512-byte profile specification and 256-byte
// parameter limits. Hex fields can fill the remaining partial word.
fn profile_launch(spec: &CStr) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(256);
    let source = &spec.to_bytes()[..spec.to_bytes().len().min(511)];
    for token in source.split(|&c| c == b' ').filter(|t| !t.is_empty()) {
        if bytes.len() >= 248 {
            break;
        }
        if token == b"lang8" {
            bytes.extend_from_slice(&lang_code().to_le_bytes())
        } else if let Some(value) = token.strip_prefix(b"f32:") {
            let value = CString::new(value).unwrap();
            let v = unsafe { strtof(value.as_ptr(), ptr::null_mut()) };
            bytes.extend_from_slice(&v.to_le_bytes());
        } else if let Some(value) = token.strip_prefix(b"u32:") {
            let value = CString::new(value).unwrap();
            let v = unsafe { strtoul(value.as_ptr(), ptr::null_mut(), 0) } as u32;
            bytes.extend_from_slice(&v.to_le_bytes());
        } else if let Some(value) = token.strip_prefix(b"hex:") {
            for pair in value.as_chunks::<2>().0.iter().take(256 - bytes.len()) {
                let raw = [pair[0], pair[1], 0];
                let mut out = 0_u32;
                unsafe {
                    sscanf(raw.as_ptr().cast(), c"%2x".as_ptr(), &raw mut out);
                }
                bytes.push(out as u8);
            }
        } else {
            let name = CString::new(token).unwrap();
            unsafe {
                dm_log(
                    c"[dm] [RED] launch_param: field %s not understood".as_ptr(),
                    name.as_ptr(),
                )
            }
        }
    }
    bytes
}

unsafe extern "C" fn pop_launch(out: *mut usize, buffer: *mut u8, size: usize) -> u32 {
    // A Mac program handoff replaces the host process. As in the SDK, a
    // launch parameter can be claimed only once, even when its file is empty.
    static POPPED: AtomicBool = AtomicBool::new(false);
    if !out.is_null() {
        unsafe { out.write_unaligned(0) }
    }
    let file = env_var(c"DM_LAUNCH_PARAM").filter(|p| !p.is_empty());
    let profile = unsafe { (*dm_game_cur()).launch_param };
    if (file.is_none() && (profile.is_null() || unsafe { *profile == 0 }))
        || POPPED.swap(true, SeqCst)
    {
        return 0;
    }
    let bytes = if let Some(path) = file {
        let Ok(mut input) = File::open(OsStr::from_bytes(path.as_bytes())) else {
            unsafe {
                dm_log(
                    c"[dm] [RED] oe::TryPopLaunchParameter: cannot open DM_LAUNCH_PARAM %s"
                        .as_ptr(),
                    path.as_ptr(),
                )
            }
            return 0;
        };
        let mut total = 0;
        if !buffer.is_null() {
            // Use initialized host scratch for Read. The destination is
            // guest memory and may be uninitialized when handed to us.
            let mut block = [0u8; 4096];
            while total < size {
                let n = block.len().min(size - total);
                match input.read(&mut block[..n]) {
                    Ok(0) => break,
                    Ok(n) => {
                        unsafe { ptr::copy_nonoverlapping(block.as_ptr(), buffer.add(total), n) };
                        total += n;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        unsafe {
            dm_log(
                c"[dm] oe::TryPopLaunchParameter: %zu bytes from %s".as_ptr(),
                total,
                path.as_ptr(),
            )
        }
        if total == 0 {
            return 0;
        }
        total
    } else {
        let payload = profile_launch(unsafe { CStr::from_ptr(profile) });
        let len = payload.len().min(size);
        if len != 0 {
            if buffer.is_null() {
                return 0;
            }
            unsafe { ptr::copy_nonoverlapping(payload.as_ptr(), buffer, len) }
        }
        unsafe {
            dm_log(
                c"[dm] oe::TryPopLaunchParameter: %zu bytes from the profile (%s)".as_ptr(),
                len,
                profile,
            )
        }
        len
    };
    if !out.is_null() {
        unsafe { out.write_unaligned(bytes) }
    }
    1
}

// Build the entire Mac handoff before requesting shutdown. The callback
// can run on the deadline thread after guest memory has been parked.
mod launch {
    use super::*;
    use std::{
        collections::HashSet,
        ffi::OsStr,
        fs::{self, File},
        io::{self, Read, Write},
        os::{
            fd::{FromRawFd, IntoRawFd},
            unix::ffi::OsStrExt,
        },
        ptr::null,
    };

    unsafe extern "C" {
        fn mkstemp(template: *mut c_char) -> i32;
        fn close(fd: i32) -> i32;
        fn _NSGetExecutablePath(buf: *mut c_char, size: *mut u32) -> i32;
        fn front_fullscreen_handoff() -> i32;
        fn save_sync_choice_used() -> i32;
        fn dm_account_pushed_users() -> u32;
        fn front_before_exec();
        fn chdir(path: Text) -> i32;
        fn save_store_release_all();
        fn execve(path: Text, argv: *const Text, envp: *const Text) -> i32;
        fn dm_gfx_quit_begin();
        fn dm_host_shutdown(why: Text);
        fn dm_host_shutdown_then(why: Text, then: Option<unsafe extern "C" fn(Ptr)>, arg: Ptr);
        fn pause() -> i32;
    }

    fn write_launch_file(path: &[u8], param: &[u8]) -> io::Result<()> {
        let mut temp = path.to_owned();
        temp.extend_from_slice(b".XXXXXX\0");
        // SAFETY: Paths come from NUL-free program fields or the current directory.
        let fd = unsafe { mkstemp(temp.as_mut_ptr().cast()) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        temp.pop();
        let tmp = OsStr::from_bytes(&temp);
        // SAFETY: mkstemp returned a new, exclusively owned file. Report
        // failed close as well as failed writes before publishing the file.
        let mut file = unsafe { File::from_raw_fd(fd) };
        let result = (|| {
            file.write_all(param)?;
            if unsafe { close(file.into_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            fs::rename(tmp, OsStr::from_bytes(path))
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    // Keep C strings alive with their prebuilt, null-terminated vector.
    // Moving the plan transfers ownership without moving the strings.
    struct Words {
        _storage: Vec<CString>,
        ptrs: Vec<Text>,
    }
    impl Words {
        fn new(storage: Vec<CString>) -> Self {
            let ptrs = storage.iter().map(|s| s.as_ptr()).chain([null()]).collect();
            Self {
                _storage: storage,
                ptrs,
            }
        }
    }
    struct Plan {
        exe: CString,
        cwd: Option<CString>,
        argv: Words,
        env: Words,
    }
    fn current() -> i32 {
        // SAFETY: A host profile is active until the shutdown handoff.
        unsafe { ((*dm_game_cur()).program_id & 0xfff) as i32 }
    }

    fn number(line: &[u8]) -> i32 {
        line.iter()
            .take_while(|b| b.is_ascii_digit())
            .fold(0i64, |n, b| {
                n.saturating_mul(10).saturating_add(i64::from(b - b'0'))
            }) as i32
    }
    fn fields(row: &[u8]) -> impl Iterator<Item = &[u8]> {
        row.split(|&b| b == b'\t')
            .skip(1)
            .filter(|field| field.contains(&b'='))
    }

    fn plan(index: i32, param: &[u8], relaunch: bool) -> io::Result<Plan> {
        let cur = current();
        let table = env_var(c"DM_PROGRAMS").filter(|s| !s.as_bytes().is_empty());
        let data = match &table {
            Some(path) => {
                let file = File::open(OsStr::from_bytes(path.as_bytes()))?;
                let meta = file.metadata()?;
                if !meta.is_file() {
                    return Err(io::Error::other("DM_PROGRAMS requires a regular file"));
                }
                let mut bytes = Vec::new();
                if file.take(meta.len()).read_to_end(&mut bytes)? as u64 != meta.len() {
                    return Err(io::Error::other("incomplete DM_PROGRAMS table"));
                }
                bytes
            }
            None if !relaunch && index != cur => return Err(io::Error::other("no such program")),
            None => Vec::new(),
        };
        let rows: Vec<_> = data
            .split(|&b| b == 0)
            .next()
            .unwrap_or_default()
            .split(|&b| b == b'\n')
            .filter(|row| row.first().is_some_and(u8::is_ascii_digit))
            .take(64)
            .collect();
        let mut fallback = false;
        let target = if table.is_some() {
            let mut found = rows.iter().rev().find(|row| number(row) == index);
            if found.is_none() {
                fallback = true;
                unsafe {
                    dm_log(
                        c"[dm] [RED] oe: no such program here, trying the first program".as_ptr(),
                    );
                }
                found = rows.iter().rev().find(|row| number(row) == 0);
            }
            Some(*found.ok_or_else(|| io::Error::other("missing first program"))?)
        } else {
            None
        };

        // Strip keys assigned by *any* program, even a previous program
        // with settings that the destination does not define.
        let replaced: HashSet<&[u8]> = rows
            .iter()
            .flat_map(|r| fields(r))
            .filter_map(|f| f.split(|&b| b == b'=').next())
            .collect();
        let fullscreen = unsafe { front_fullscreen_handoff() };
        let choice_used = unsafe { save_sync_choice_used() != 0 };
        let mut env = Vec::new();
        let mut limit = 64;
        for (k, v) in std::env::vars_os() {
            limit += 1;
            let key = k.as_bytes();
            if matches!(
                key,
                b"DM_LAUNCH_PARAM" | b"DM_PREV_PROGRAM" | b"DM_RELAUNCH" | b"DM_OPEN_USERS"
            ) || (fullscreen >= 0 && key == b"DM_FULLSCREEN")
                || (choice_used && key == b"DM_SAVE_SYNC_CHOICE")
                || replaced.contains(key)
            {
                continue;
            }
            env.push(CString::new([key, b"=", v.as_bytes()].concat())?);
        }

        let (exe, cwd, args) = if let Some(row) = target {
            let (mut exe, mut arg, mut cwd) = (None, None, None);
            for field in fields(row) {
                if let Some(v) = field.strip_prefix(b"exe=") {
                    exe = Some(CString::new(v)?);
                } else if let Some(v) = field.strip_prefix(b"arg=") {
                    arg = Some(CString::new(v)?);
                } else if let Some(v) = field.strip_prefix(b"cwd=") {
                    cwd = Some(CString::new(v)?);
                } else if env.len() < limit {
                    env.push(CString::new(field)?);
                }
            }
            let (Some(exe), Some(arg), Some(cwd)) = (exe, arg, cwd) else {
                return Err(io::Error::other("DM_PROGRAMS row lacks exe, arg or cwd"));
            };
            let args = vec![exe.clone(), arg];
            (exe, Some(cwd), args)
        } else {
            let mut path = [0u8; 4096];
            let mut len = path.len() as u32;
            // SAFETY: dyld writes a terminated path only if the buffer fits.
            if unsafe { _NSGetExecutablePath(path.as_mut_ptr().cast(), &mut len) } != 0 {
                return Err(io::Error::other("host path does not fit"));
            }
            let exe = CStr::from_bytes_until_nul(&path)
                .map_err(io::Error::other)?
                .to_owned();
            let args = std::env::args_os()
                .map(|s| CString::new(s.as_bytes()))
                .collect::<Result<Vec<_>, _>>()?;
            (exe, None, args)
        };
        if relaunch {
            env.push(c"DM_RELAUNCH=1".to_owned());
        } else {
            let here;
            let directory = if let Some(path) = &cwd {
                path.as_bytes()
            } else {
                here = std::env::current_dir()?;
                here.as_os_str().as_bytes()
            };
            let file = [directory, b"/launch_param.bin"].concat();
            let users = if fallback {
                0
            } else {
                unsafe { dm_account_pushed_users() }
            };
            write_launch_file(&file, if fallback { &[] } else { param })?;
            env.push(CString::new(
                [b"DM_LAUNCH_PARAM=".as_slice(), &file].concat(),
            )?);
            env.push(CString::new(format!("DM_PREV_PROGRAM={cur}"))?);
            if users != 0 {
                env.push(CString::new(format!("DM_OPEN_USERS={users:x}"))?);
            }
        }
        if fullscreen >= 0 {
            env.push(
                if fullscreen == 0 {
                    c"DM_FULLSCREEN=0"
                } else {
                    c"DM_FULLSCREEN=1"
                }
                .to_owned(),
            );
        }
        if choice_used {
            env.push(c"DM_SAVE_SYNC_CHOICE=ask".to_owned());
        }
        Ok(Plan {
            exe,
            cwd,
            argv: Words::new(args),
            env: Words::new(env),
        })
    }

    unsafe extern "C" fn handoff(ptr: Ptr) {
        // SAFETY: lifecycle::finish chooses one caller (deadline or drain).
        // The boxed plan is immutable and owns every string until execve.
        unsafe {
            let plan = Box::from_raw(ptr.cast::<Plan>());
            front_before_exec();
            if let Some(cwd) = &plan.cwd
                && chdir(cwd.as_ptr()) != 0
            {
                dm_log(c"[dm] [RED] oe: cannot enter %s".as_ptr(), cwd.as_ptr());
            }
            save_store_release_all();
            execve(
                plan.exe.as_ptr(),
                plan.argv.ptrs.as_ptr(),
                plan.env.ptrs.as_ptr(),
            );
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
            dm_log(
                c"[dm] [RED] oe: cannot start %s (errno %d)".as_ptr(),
                plan.exe.as_ptr(),
                err,
            );
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Start {
        Execute,
        Restart,
        Relaunch,
    }

    // Preserve the file-record fallback for a host invoked by a wrapper
    // without an executable plan. macOS has no mobile handoff callback.
    fn record(index: i32, param: &[u8], kind: Start) -> io::Result<()> {
        if let Some(path) = env_var(c"DM_EXEC_OUT").filter(|p| !p.as_bytes().is_empty()) {
            let known = dm_game_program_count() > 1
                && unsafe { dm_game_by_program(index).as_ref() }.is_some_and(|g| !g.name.is_null());
            let mut output = File::create(OsStr::from_bytes(path.as_bytes()))?;
            output.write_all(&(if known { index } else { 0 }).to_ne_bytes())?;
            if known {
                output.write_all(param)?;
            }
        } else if kind == Start::Restart
            && let Some(path) = env_var(c"DM_RESTART_OUT").filter(|p| !p.as_bytes().is_empty())
        {
            write_launch_file(path.as_bytes(), param)?;
        }
        Ok(())
    }
    unsafe fn start(index: i32, param: *const c_void, n: usize, kind: Start) -> ! {
        let reason = match kind {
            Start::Execute => c"oe::ExecuteProgram",
            Start::Restart => c"oe::RestartProgram",
            Start::Relaunch => c"oe::RequestToRelaunchApplication",
        };
        // SAFETY: The guest supplies n readable bytes until the switch is
        // initiated. Neither a guest address nor a borrowed string escapes.
        let data = if n == 0 {
            &[][..]
        } else if param.is_null() || n > isize::MAX as usize {
            fatal(c"oe: invalid launch parameter");
        } else {
            unsafe { std::slice::from_raw_parts(param.cast(), n) }
        };
        unsafe {
            dm_gfx_quit_begin();
        }
        match plan(index, data, kind == Start::Relaunch) {
            Ok(p) => {
                unsafe {
                    dm_log(
                        c"[dm] %s: handing off to %s".as_ptr(),
                        reason.as_ptr(),
                        p.exe.as_ptr(),
                    )
                }
                let ptr = Box::into_raw(Box::new(p)).cast();
                unsafe {
                    dm_host_shutdown_then(reason.as_ptr(), Some(handoff), ptr);
                }
            }
            Err(err) => unsafe {
                let message = CString::new(err.to_string()).unwrap_or_default();
                dm_log(
                    c"[dm] [RED] %s: program %d handoff failed: %s".as_ptr(),
                    reason.as_ptr(),
                    index,
                    message.as_ptr(),
                );
                if record(index, data, kind).is_err() {
                    dm_log(c"[dm] [RED] oe: cannot record restart parameters".as_ptr());
                }
                dm_host_shutdown(reason.as_ptr());
            },
        }
        loop {
            unsafe {
                pause();
            }
        }
    }

    /// # Safety
    /// The caller supplies `n` readable launch bytes or null for zero bytes.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dm_oe_execute(index: i32, param: *const c_void, n: usize) {
        unsafe { start(index, param, n, Start::Execute) }
    }
    pub(super) unsafe extern "C" fn execute_program(index: i32, param: *const c_void, n: usize) {
        unsafe { dm_oe_execute(index, param, n) }
    }
    pub(super) unsafe extern "C" fn restart_program(param: *const c_void, n: usize) {
        unsafe { start(current(), param, n, Start::Restart) }
    }
    pub(super) unsafe extern "C" fn relaunch() {
        unsafe { start(0, null(), 0, Start::Relaunch) }
    }
}

use launch::{execute_program, relaunch, restart_program};
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_oe_services: [Entry; 67] = [
    service!(c"_ZN2nn2oe31EnterExitRequestHandlingSectionEv", c"exit request handling section (LockExit): a quit sends message 4 and waits for the game to leave it", enter_exit()),
    service!(c"_ZN2nn2oe31LeaveExitRequestHandlingSectionEv", c"exit request handling section (UnlockExit): after a quit's message 4, leaving it ends the program", leave_exit()),
    service!(c"_ZN2nn2oe17EnableCrashReportEv", c"Horizon crash-report service switch; no host service", no_op()),
    service!(c"_ZN2nn2oe18DisableCrashReportEv", c"Horizon crash-report service switch; no host service", no_op()),
    service!(c"_ZN2nn2oe20SwitchLcdBacklightOnEv", c"turn the handheld screen on (through am); the host has no Switch LCD", no_op()),
    service!(c"_ZN2nn2oe21SwitchLcdBacklightOffEv", c"turn the handheld screen off (through am); the host has no Switch LCD", no_op()),
    service!(c"_ZN2nn2oe32BeginPresentPhotographedContentsEv", c"photographed contents on screen: noted nowhere (no capture service)", no_op()),
    service!(c"_ZN2nn2oe30EndPresentPhotographedContentsEv", c"photographed contents off screen", no_op()),
    service!(c"_ZN2nn2oe41ExitApplicationAndGoBackToInStoreDemoMenuEv", c"the in-store demo's exit: the host runs no demo menu, the call is logged and ignored", demo_exit()),
    service!(c"_ZN2nn2oe17FinishStartupLogoEv", c"dismiss the system boot screen (through the am application proxy); the host has no boot screen", no_op()),
    service!(c"_ZN2nn2oe35EnableStartupLogoDisappearedMessageEv", c"startup logo is already absent: deliver its notification through the host's queue, without an am proxy", startup_logo()),
    service!(c"_ZN2nn2oe44SetUserInactivityDetectionTimeExtendedUnsafeEb", c"inactivity extension mode 2 or 0; the host never turns the screen off", inactivity_extended(u32)),
    service!(c"_ZN2nn2oe38SetUserInactivityDetectionTimeExtendedEb", c"inactivity extension mode 1 or 0; the host never turns the screen off", inactivity_safe(u32)),
    service!(c"_ZN2nn2oe43GetUserInactivityDetectionTimeExtensionModeEv", c"inactivity extension mode requested by the application", inactivity() -> i32),
    service!(c"_ZN2nn2oe15EnableRecordingEv", c"video recording switch; the host has no system recording", no_op()),
    service!(c"_ZN2nn6applet23GetAppletResourceUserIdEv", c"applet resource user ID; the host returns a fixed non-zero value", aruid() -> u64),
    service!(c"_ZN2nn2oe21TryPopLaunchParameterEPmPvm", c"launch parameter: what the program that started this one handed over, else the profile's launch_param; once", pop_launch(*mut usize, *mut u8, usize) -> u32),
    service!(c"_ZN2nn2oe23GetPreviousProgramIndexEv", c"previous program index: the program that started this one (DM_PREV_PROGRAM), else launched from HOME, -1", prev_program() -> i32),
    service!(c"_ZN2nn2oe14ExecuteProgramEiPKvm", c"end this program and start another of the application (DM_PROGRAMS on the Mac); never returns", execute_program(i32, *const c_void, usize)),
    service!(c"_ZN2nn2oe14RestartProgramEPKvm", c"restart the current program with its launch parameter; never returns", restart_program(*const c_void, usize)),
    service!(c"_ZN2nn2oe28RequestToRelaunchApplicationEv", c"end this application and start it again from its first program, no launch parameter (on the Mac an execve of the host); never returns", relaunch()),
    service!(c"_ZN2nn2oe23EnableGamePlayRecordingEPvm", c"start system video recording with a work buffer; the host has no system recording", ignore_buffer(Ptr, usize)),
    service!(c"_ZN2nn2oe16DisableRecordingEv", c"video recording switch; the host has no system recording", no_op()),
    service!(c"_ZN2nn2oe13MuteRecordingEv", c"mute the sound of system video recording; the host has no system recording", no_op()),
    service!(c"_ZN2nn2oe15UnmuteRecordingEv", c"unmute the sound of system video recording; the host has no system recording", no_op()),
    service!(c"_ZN2nn2oe16EnableScreenShotEv", c"screenshot switch; the host has no system screenshot", no_op()),
    service!(c"_ZN2nn2oe17DisableScreenShotEv", c"screenshot switch; the host has no system screenshot", no_op()),
    service!(c"_ZN2nn2oe23BeginBlockingHomeButtonEv", c"temporarily block the HOME button (through am); the host has no HOME button", no_op()),
    service!(c"_ZN2nn2oe21EndBlockingHomeButtonEv", c"restore the HOME button (through am)", no_op()),
    service!(c"_ZN2nn2oe29SetScreenShotImageOrientationENS_5album16ImageOrientationE", c"screenshot orientation (through am); the host has no system screenshot", ignore_i32(i32)),
    service!(c"_ZN2nn2oe29BeginAutoSleepDisabledSectionEv", c"open an auto-sleep disabled section (through am); the host never auto-sleeps, counted for the query", begin_sleep_lock()),
    service!(c"_ZN2nn2oe27EndAutoSleepDisabledSectionEv", c"close an auto-sleep disabled section (through am)", end_sleep_lock()),
    service!(c"_ZN2nn2oe19IsAutoSleepDisabledEv", c"whether an auto-sleep disabled section is open", no_sleep() -> u32),
    service!(c"_ZN2nn2oe37IsUserInactivityDetectionTimeExtendedEv", c"whether the application requested an inactivity extension", extended() -> u32),
    service!(c"_ZN2nn2oe30InitializeCopyrightFrameBufferEPvm", c"copyright overlay buffer (for screenshots / recording, through am); the host has no system screenshot", ignore_buffer(Ptr, usize)),
    service!(c"_ZN2nn2oe17SetCopyrightImageEPKvmiiiiNS0_16WindowOriginModeE", c"copyright overlay image; the host has no system screenshot", ignore_image(*const c_void, usize, i32, i32, i32, i32, i32)),
    service!(c"_ZN2nn2oe22SetCopyrightVisibilityEb", c"copyright overlay visibility; the host has no system screenshot", ignore_i32(i32)),
    service!(c"_ZN2nn2oe16GetOperationModeEv", c"operation mode query; a fixed value from DM_OPMODE", dm_opmode() -> i32),
    service!(c"_ZN2nn2oe18GetPerformanceModeEv", c"performance mode query; same as the operation mode (profile perf_mode boost: Boost)", perf_mode() -> i32),
    service!(c"_ZN2nn2oe21IsCpuOverclockEnabledEv", c"CPU overclock state (through apm): what SetCpuOverclockEnabled set, off at start", cpu() -> u32),
    service!(c"_ZN2nn2oe22SetCpuOverclockEnabledEb", c"CPU overclock switch (through apm); the host does not scale clocks", set_cpu(u32)),
    service!(c"_ZN2nn2oe23GetCurrentGraphicsScaleEv", c"graphics scale (Switch 2, through am): 0, the whole GPU (DM_GFX_SCALE sets 1 or 2)", gfx_scale() -> i32),
    service!(c"_ZN2nn2oe42SetGraphicsScaleChangedNotificationEnabledEb", c"graphics scale change notification (Switch 2, through am); the host's scale never changes", ignore_u32(u32)),
    service!(c"_ZN2nn2gs3sdk26SetGraphicsFrameLengthModeENS1_23GraphicsFrameLengthModeE", c"target frame length (Switch 2, gs): noted; the host paces by the present interval", frame_length(i32)),
    service!(c"_ZN2nn2oe27GetDefaultDisplayResolutionEPiS1_", c"default display resolution: docked 1920x1080 (a Switch 2 game: the TV tier, hle_vi.c), handheld 1280x720", resolution(*mut i32, *mut i32)),
    service!(c"_ZN2nn2oe38GetDefaultDisplayResolutionChangeEventEPNS_2os11SystemEventE", c"default display resolution change event: bound, never signaled (the operation mode notification carries the change)", resolution_event(Ptr)),
    service!(c"_ZN2nn2oe40SendServerMaintenanceOverlayNotificationENS_4time9PosixTimeES2_", c"server maintenance overlay (through am); the host has no system overlay", ignore_overlay(i64, i64)),
    service!(c"_ZN2nn2oe27GetPerformanceConfigurationENS0_15PerformanceModeE", c"query the CPU/GPU clock config (through apm); reports the default for the mode", perf_config(i32) -> i32),
    service!(c"_ZN2nn2oe24SetAlbumImageOrientationENS_5album16ImageOrientationE", c"screenshot orientation (through am); the host has no system screenshot", ignore_i32(i32)),
    service!(c"_ZN2nn2oe34DisableAlbumImageTakenNotificationEv", c"screenshot-taken notifications (through am); the host takes no system screenshots", no_op()),
    service!(c"_ZN2nn2oe33EnableAlbumImageTakenNotificationEv", c"screenshot-taken notifications (through am); the host takes no system screenshots", no_op()),
    service!(c"_ZN2nn2oe24IsInStoreDemoModeEnabledEv", c"retail store demo mode (through am); never", unavailable() -> u32),
    service!(c"_ZN2nn2oe27SetPerformanceConfigurationENS0_15PerformanceModeEi", c"set the CPU/GPU clock config; the host does not scale clocks", set_perf(i32, i32)),
    service!(c"_ZN2nn2oe27SetPerformanceConfigurationEi", c"set the CPU/GPU clock config of both modes (through apm); the host does not scale clocks", set_both(i32)),
    service!(c"_ZN2nn2oe20GetCurrentFocusStateEv", c"foreground / background state; the front end's dm_focus_set, out of focus while a library applet is open", dm_focus_seen() -> i32),
    service!(c"_ZN2nn2oe20SetFocusHandlingModeENS0_17FocusHandlingModeE", c"focus handling mode; 1 and 2 get focus notifications, 0 and 3 none (see g_focus_mode)", set_focus_mode(i32)),
    Entry::new(c"_ZN2nn2oe25TryPopNotificationMessageEPj", guarded_pop as *const c_void, c"system notification queue; front end state changes are queued"),
    Entry::new(c"_ZN2nn2oe27GetNotificationMessageEventEv", guarded_event as *const c_void, c"notification event: the host's auto-clear SystemEvent, signalled while the queue holds notifications"),
    Entry::new(c"_ZN2nn2oe22PopNotificationMessageEv", blocking_pop as *const c_void, c"system notification queue (blocking); waits through the SDK on the queue's event"),
    service!(c"_ZN2nn2oe28SetResumeNotificationEnabledEb", c"resume notification switch; the host expresses resume as focus notification 15", ignore_u32(u32)),
    service!(c"_ZN2nn2oe42SetOperationModeChangedNotificationEnabledEb", c"operation mode change notification switch", mode_notify(u32)),
    service!(c"_ZN2nn2oe44SetPerformanceModeChangedNotificationEnabledEb", c"performance mode change notification switch", perf_notify(u32)),
    service!(c"_ZN2nn2oe18GetDesiredLanguageEv", c"system language query; value from DM_LANG, else control.nacp", lang_code() -> u64),
    service!(c"_ZN2nn2oe13GetRegionCodeEv", c"console region (set:sys); from DM_LANG, else control.nacp", region() -> i32),
    service!(c"_ZN2nn2oe26IsLanguageSelectionLimitedEv", c"language selection limit (through am): none", unavailable() -> u32),
    service!(c"_ZN2nn2oe19IsTensorRtSupportedEv", c"TensorRT support: none on the host", unavailable() -> u32),
    service!(c"_ZN2nn2oe17GetPseudoDeviceIdEPNS_4util4UuidE", c"pseudo device ID; a fixed host value", device_id(*mut u8)),
];
