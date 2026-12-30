// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Guest display and layer services. NVN, Vulkan and EGL share the primary
//! layer's state. A recording layer gets a separate offscreen window and
//! cannot change the crop, pacing or size of the primary display.
use crate::force::{Entry, service};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
};

type Handle = *mut c_void;
type Input = *const c_void;
type Text = *const c_char;
const FAIL: u32 = 0x2a2;

unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn snprintf(buf: *mut c_char, len: usize, fmt: Text, ...) -> i32;
    fn dm_native_window_offscreen_handle() -> Handle;
    fn dm_sdk_ounce() -> i32;
    fn dm_opmode() -> i32;
    fn front_display_pixels(w: *mut i32, h: *mut i32) -> i32;
    fn guest_ns() -> u64;
    fn now_ns() -> u64;
    fn dm_nvn_frame_count() -> u64;
    fn mtl_present_layer(w: u32, h: u32);
    fn mtl_present_progress(queued: *mut u64, done: *mut u64);
    fn mtl_presented_time(ticket: u64) -> f64;
    fn mtl_gpu_done(frame: u64, end: *mut u64) -> i32;
    fn mtl_hdr_requested() -> i32;
    fn mtl_hdr_vi(peak: *mut u16) -> i32;
    fn nvn_vsync_hz() -> i32;
    fn nvn_vrr_available() -> i32;
    fn nvn_vrr_set(fps: i32);
    fn nvn_ext_swap_ticks_set(ticks: u32);
}

// The guest owns all non-null output buffers for the duration of the call.
// Some SDK layouts have less alignment than their individual fields.
unsafe fn put<T: Copy>(out: *mut T, value: T) {
    if !out.is_null() {
        unsafe { out.write_unaligned(value) };
    }
}

// Once the diagnostic is emitted, polling the service no longer writes
// the flag or takes ownership of its cache line.
fn first(flag: &AtomicBool) -> bool {
    !flag.load(Relaxed) && !flag.swap(true, Relaxed)
}

// Identity matters even when the underlying magic words match. A window
// has a native pointer at offset 8. Only opaque handles escape to the guest.
#[repr(C)]
struct Window {
    magic: u32,
    layer: Handle,
}
static mut DISPLAY: u32 = 0x5053_4944;
static mut LAYER: u32 = 0x5259_414c;
static mut RECORDING: u32 = 0x5259_414c;
static mut WINDOW: Window = Window {
    magic: 0x4e49_574e,
    layer: ptr::null_mut(),
};

fn recording(layer: Handle) -> bool {
    layer == (&raw mut RECORDING).cast()
}
extern "C" fn initialize() {}
extern "C" fn release(_: Handle) {}
unsafe extern "C" fn open_display(out: *mut Handle) -> u32 {
    unsafe { put(out, (&raw mut DISPLAY).cast()) };
    0
}
unsafe extern "C" fn open_named(out: *mut Handle, name: Text) -> u32 {
    if name.is_null() || unsafe { CStr::from_ptr(name) } != c"Default" {
        return FAIL;
    }
    unsafe { open_display(out) }
}
unsafe extern "C" fn create_layer(out: *mut Handle, _: Handle) -> u32 {
    unsafe { put(out, (&raw mut LAYER).cast()) };
    0
}

// Each group fits in one word. Readers need only a consistent snapshot
// and never use these words to publish any other state.
static SIZE: AtomicU32 = AtomicU32::new(0);
static CROP: AtomicU64 = AtomicU64::new(0);

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_vi_layer_size(w: *mut i32, h: *mut i32) {
    let size = SIZE.load(Relaxed);
    unsafe {
        put(w, (size & 0xffff) as i32);
        put(h, (size >> 16) as i32);
    }
}

fn valid_size(w: i32, h: i32) -> bool {
    (1..=0xffff).contains(&w) && (1..=0xffff).contains(&h)
}

unsafe extern "C" fn create_sized(out: *mut Handle, display: Handle, w: i32, h: i32) -> u32 {
    unsafe {
        dm_log(c"[dm] vi::CreateLayer %dx%d".as_ptr(), w, h);
        create_layer(out, display);
    }
    if valid_size(w, h) {
        SIZE.store(w as u32 | (h as u32) << 16, Relaxed);
        unsafe { mtl_present_layer(w as u32, h as u32) };
    }
    0
}

unsafe extern "C" fn create_settings(
    out: *mut Handle,
    display: Handle,
    settings: *const i32,
) -> u32 {
    let [w, h] = if settings.is_null() {
        [0, 0]
    } else {
        // LayerCreationSettings starts with signed width and height.
        unsafe { settings.cast::<[i32; 2]>().read_unaligned() }
    };
    unsafe { create_sized(out, display, w, h) }
}

unsafe extern "C" fn create_recording(out: *mut Handle, _: Handle, settings: *const i32) -> u32 {
    unsafe {
        if settings.is_null() {
            dm_log(c"[dm] vi::CreateRecordingLayer (off-screen)".as_ptr());
        } else {
            let [w, h] = settings.cast::<[i32; 2]>().read_unaligned();
            dm_log(
                c"[dm] vi::CreateRecordingLayer %dx%d (off-screen)".as_ptr(),
                w,
                h,
            );
        }
        put(out, (&raw mut RECORDING).cast());
    }
    0
}
extern "C" fn enable_recording(_: u32) -> u32 {
    0
}
extern "C" fn enable_composition(_: Handle, _: u32) {}
unsafe extern "C" fn native_window(out: *mut Handle, layer: Handle) -> u32 {
    if !out.is_null() {
        let window = if recording(layer) {
            unsafe { dm_native_window_offscreen_handle() }
        } else {
            (&raw mut WINDOW).cast()
        };
        unsafe { out.write_unaligned(window) };
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_vi_layer_crop(out: *mut i32) {
    let crop = CROP.load(Relaxed);
    let values: [i32; 4] = std::array::from_fn(|i| ((crop >> (16 * i)) & 0xffff) as i32);
    unsafe { put(out.cast(), values) };
}

extern "C" fn set_crop(layer: Handle, x: i32, y: i32, w: i32, h: i32) -> u32 {
    if recording(layer) {
        return 0;
    }
    let crop = if valid_size(w, h) && (0..=0xffff).contains(&x) && (0..=0xffff).contains(&y) {
        x as u64 | (y as u64) << 16 | (w as u64) << 32 | (h as u64) << 48
    } else {
        0
    };
    if CROP.swap(crop, Relaxed) != crop {
        unsafe { dm_log(c"[dm] vi::SetLayerCrop %d,%d %dx%d".as_ptr(), x, y, w, h) };
    }
    0
}
extern "C" fn set_scaling(_: Handle, mode: i32) -> u32 {
    unsafe { dm_log(c"[dm] vi::SetLayerScalingMode %d (ignored)".as_ptr(), mode) };
    0
}
unsafe extern "C" fn frame_number(out: *mut u64, _: Input) -> u32 {
    unsafe { put(out, dm_nvn_frame_count()) };
    0
}

// The game thread and queue worker can arrive in either order. A ticket
// of zero is an explicit handoff of a discarded frame, distinct from None.
const HISTORY: usize = 8;
#[derive(Clone, Copy, Default)]
struct Frame {
    number: u64,
    ticket: Option<u64>,
    queued: bool,
    queued_ns: u64,
    seen_ns: u64,
    present_ns: u64,
    grid: u64,
    tick: u64,
    vsync_ns: u64,
}
static FRAMES: Mutex<[Frame; HISTORY]> = Mutex::new(
    [Frame {
        number: 0,
        ticket: None,
        queued: false,
        queued_ns: 0,
        seen_ns: 0,
        present_ns: 0,
        grid: 0,
        tick: 0,
        vsync_ns: 0,
    }; HISTORY],
);

#[unsafe(no_mangle)]
extern "C" fn dm_vi_frame_queued(number: u64, at: u64, grid: u64, tick: u64) {
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    let frame = &mut frames[number as usize % HISTORY];
    *frame = Frame {
        number,
        ticket: if frame.number == number {
            frame.ticket
        } else {
            None
        },
        queued: true,
        queued_ns: unsafe { guest_ns() },
        present_ns: at,
        grid,
        tick,
        ..Frame::default()
    };
}

#[unsafe(no_mangle)]
extern "C" fn dm_vi_frame_ticket(number: u64, ticket: u64) {
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    let frame = &mut frames[number as usize % HISTORY];
    if frame.number < number {
        *frame = Frame {
            number,
            ..Frame::default()
        };
    }
    if frame.number == number {
        frame.ticket = Some(ticket);
    }
}

impl Frame {
    // The queue tags GPU work with the frame count before presentation.
    // Latch the first vsync that follows both present and GPU completion.
    fn shown_at(&mut self, done: u64, guest: u64, host: u64) -> u64 {
        let Some(ticket) = self.ticket.filter(|&t| t <= done) else {
            return 0;
        };
        let presented = if ticket != 0 {
            unsafe { mtl_presented_time(ticket) }
        } else {
            0.0
        };
        let at = if presented > 0.0 {
            (presented * 1e9) as u64
        } else if self.vsync_ns != 0 {
            self.vsync_ns
        } else if self.grid == 0 || self.tick == 0 {
            // No physical timestamp and no pacer grid. A frame the Mac
            // dropped must still complete the guest's presentation fence.
            if self.seen_ns == 0 {
                self.seen_ns = guest;
            }
            return self.seen_ns;
        } else {
            let mut end = 0;
            let state = unsafe { mtl_gpu_done(self.number - 1, &mut end) };
            if state == 0 {
                return 0;
            }
            let ready = if state > 0 {
                self.present_ns.max(end)
            } else {
                self.present_ns
            };
            let delta = ready.saturating_sub(self.grid);
            let ticks = delta.wrapping_add(self.tick - 1) / self.tick;
            let at = self.grid.wrapping_add(ticks.wrapping_mul(self.tick));
            if at > host {
                return 0;
            }
            self.vsync_ns = at;
            at
        };
        // Convert host time to the pausable guest domain. Zero is reserved
        // for unshown frames.
        guest.saturating_sub(host.saturating_sub(at)).max(1)
    }
}

unsafe extern "C" fn list_history(out: Handle, n: i32, _: Input) -> i32 {
    if out.is_null() || n <= 0 {
        return HISTORY as i32;
    }
    let (mut queued, mut done) = (0, 0);
    unsafe { mtl_present_progress(&mut queued, &mut done) };
    let (guest, host, latest) = unsafe { (guest_ns(), now_ns(), dm_nvn_frame_count()) };
    let ounce = unsafe { dm_sdk_ounce() != 0 };
    let ticks = |ns: u64| {
        if ounce {
            ns / 32
        } else {
            ns.wrapping_mul(12) / 625
        }
    };
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    let mut count = 0;
    for age in 0..latest.min(HISTORY as u64) {
        let number = latest - age;
        let frame = &mut frames[number as usize % HISTORY];
        if frame.number != number || !frame.queued {
            continue;
        }
        let shown = frame.shown_at(done, guest, host);
        let flip = ticks(shown);
        let record = [
            1 + u64::from(shown != 0),
            number,
            ticks(frame.queued_ns),
            flip,
            flip,
        ];
        // FrameInfo is five consecutive u64 fields, newest first.
        unsafe { out.cast::<[u64; 5]>().add(count).write_unaligned(record) };
        count += 1;
        if count == n as usize {
            break;
        }
    }
    drop(frames);
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if count != 0 && first(&LOGGED) {
        unsafe {
            dm_log(
                c"[dm] vi::ListFrameHistory: %d of the last %d presents returned \
                  (up to frame %llu, the present queue at %llu)"
                    .as_ptr(),
                count as i32,
                HISTORY as i32,
                latest,
                done,
            )
        };
    }
    count as i32
}

unsafe extern "C" fn panel_id(out: Handle) -> u32 {
    unsafe { put(out.cast(), [0u8; 24]) };
    0
}

const TIERS: [(i32, i32); 4] = [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)];
struct Resolution {
    tier: usize,
    display: (i32, i32),
    fixed: bool,
}
impl Resolution {
    const STANDARD: Self = Self {
        tier: 1,
        display: (0, 0),
        fixed: false,
    };

    fn query() -> Self {
        if unsafe { dm_opmode() } != 1 {
            return Self::STANDARD;
        }
        let value = unsafe { getenv(c"DM_DISPLAY_RES".as_ptr()) };
        if !value.is_null() {
            let selected = match unsafe { CStr::from_ptr(value) }.to_bytes() {
                b"720" => Some(0),
                b"1080" => Some(1),
                b"1440" => Some(2),
                b"2160" => Some(3),
                b"" | b"auto" => None,
                _ => {
                    static WARNED: AtomicBool = AtomicBool::new(false);
                    if first(&WARNED) {
                        unsafe {
                            dm_log(
                                c"[dm] [RED] DM_DISPLAY_RES=%s is not 720, 1080, 1440, \
                                  2160 or auto: using display size"
                                    .as_ptr(),
                                value,
                            )
                        };
                    }
                    None
                }
            };
            if let Some(tier) = selected {
                return Self {
                    tier,
                    fixed: true,
                    ..Self::STANDARD
                };
            }
        }
        let (mut w, mut h) = (0, 0);
        if unsafe { front_display_pixels(&mut w, &mut h) } == 0 {
            return Self {
                display: (w, h),
                ..Self::STANDARD
            };
        }
        if w < h {
            std::mem::swap(&mut w, &mut h);
        }
        let tier = TIERS
            .iter()
            .rposition(|&(x, y)| w >= x && h >= y)
            .unwrap_or(0);
        Self {
            tier,
            display: (w, h),
            fixed: false,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_vi_docked_res(w: *mut i32, h: *mut i32) -> i32 {
    if unsafe { dm_opmode() } != 1 {
        return 0;
    }
    let (width, height) = TIERS[Resolution::query().tier];
    unsafe {
        put(w, width);
        put(h, height);
    }
    1
}

unsafe extern "C" fn list_displays(out: *mut u8, n: i32) -> i32 {
    if n <= 0 || out.is_null() {
        return 0;
    }
    let res = if unsafe { dm_sdk_ounce() } != 0 {
        Resolution::query()
    } else {
        Resolution::STANDARD
    };
    let (w, h) = TIERS[res.tier];
    // DisplayInfo has a 64-byte name followed by a layer-limit flag,
    // padding, and three 64-bit values for layer count, width and height.
    let mut info = [0u8; 0x60];
    info[..7].copy_from_slice(b"Default");
    info[0x40] = 1;
    info[0x48] = 1;
    info[0x50..0x58].copy_from_slice(&(w as u64).to_le_bytes());
    info[0x58..].copy_from_slice(&(h as u64).to_le_bytes());
    unsafe { out.cast::<[u8; 0x60]>().write_unaligned(info) };
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if first(&LOGGED) {
        let suffix = if res.fixed { c" (DM_DISPLAY_RES)" } else { c"" };
        unsafe {
            dm_log(
                c"[dm] vi::ListDisplays: \"Default\", largest layer %dx%d%s".as_ptr(),
                w,
                h,
                suffix.as_ptr(),
            )
        };
    }
    1
}

unsafe extern "C" fn max_resolution(out: *mut u32, _: Input) -> u32 {
    let res = Resolution::query();
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if first(&LOGGED) {
        let (w, h) = TIERS[res.tier];
        unsafe {
            if res.fixed {
                dm_log(
                    c"[dm] vi::QueryDisplayBufferMaxResolution: %dx%d (docked, DM_DISPLAY_RES)"
                        .as_ptr(),
                    w,
                    h,
                );
            } else {
                let mode = if dm_opmode() == 1 {
                    c"docked"
                } else {
                    c"handheld"
                };
                dm_log(
                    c"[dm] vi::QueryDisplayBufferMaxResolution: %dx%d (%s, display %dx%d)".as_ptr(),
                    w,
                    h,
                    mode.as_ptr(),
                    res.display.0,
                    res.display.1,
                );
            }
        }
    }
    unsafe { put(out, res.tier as u32) };
    0
}

unsafe extern "C" fn refresh_rate(out: *mut u32, display: Input) -> u32 {
    if display != (&raw const DISPLAY).cast() {
        return 0x272;
    }
    if !out.is_null() {
        unsafe { out.write_unaligned(nvn_vsync_hz() as u32) };
    }
    0
}

unsafe extern "C" fn vrr_supported(out: *mut u8, _: Input) -> u32 {
    let vrr = unsafe { nvn_vrr_available() };
    static LAST: AtomicI32 = AtomicI32::new(-1);
    if LAST.swap(vrr, Relaxed) != vrr {
        let msg = if vrr != 0 {
            c"yes (DM_VRR)"
        } else {
            c"no (fixed refresh rate)"
        };
        unsafe {
            dm_log(
                c"[dm] vi::QueryDisplayVrrSupported: %s".as_ptr(),
                msg.as_ptr(),
            )
        };
    }
    unsafe { put(out, vrr as u8) };
    0
}

extern "C" fn set_vrr(_: Handle, on: u32) -> u32 {
    // The guest ABI leaves the upper bits of bool arguments unspecified.
    if on as u8 == 0 {
        unsafe { nvn_vrr_set(0) };
    }
    0
}

extern "C" fn set_interval(layer: Handle, interval: i32, base: i32) -> u32 {
    if recording(layer) {
        return 0;
    }
    let available = unsafe { nvn_vrr_available() != 0 };
    let fast = (61..=120).contains(&base) && interval > 0;
    let fps = if available && (fast || (interval == 1 && (1..=60).contains(&base))) {
        base / interval
    } else {
        0
    };
    // Keep 120 Hz ticks until the display rate is known. Rounding to 60 Hz
    // here would lose the distinction between (1,120) and (2,120).
    let ticks = if fast {
        (interval as u64 * 120).div_ceil(base as u64) as u32
    } else {
        0
    };
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if fps == 0 && ticks == 0 && first(&LOGGED) {
        let why = if available {
            c"an unknown form"
        } else {
            c"VRR off or unsupported on the host"
        };
        unsafe {
            dm_log(
                c"[dm] vi::SetLayerExtendedSwapInterval %d %d: not followed (%s), \
                  the NVN swap interval stays"
                    .as_ptr(),
                interval,
                base,
                why.as_ptr(),
            )
        };
    }
    unsafe {
        nvn_vrr_set(fps);
        nvn_ext_swap_ticks_set(ticks);
    }
    0
}

extern "C" fn clear_interval(layer: Handle) -> u32 {
    if !recording(layer) {
        unsafe {
            nvn_vrr_set(0);
            nvn_ext_swap_ticks_set(0);
        }
    }
    0
}

// HDR metadata is diagnostic. Keep each property's throttle independent,
// with no formatting or locking when HDR is disabled. Comparing float bits
// preserves identical NaNs and distinguishes +0 from -0.
struct HdrLog {
    last: Option<[u32; 3]>,
    at: u64,
    skipped: u32,
}
impl HdrLog {
    const fn new() -> Mutex<Self> {
        Mutex::new(Self {
            last: None,
            at: 0,
            skipped: 0,
        })
    }

    fn record(
        log: &Mutex<Self>,
        values: [u32; 3],
        name: &CStr,
        format: impl FnOnce(*mut c_char, usize),
    ) {
        if unsafe { mtl_hdr_requested() } == 0 {
            return;
        }
        let mut state = log.lock().unwrap_or_else(|e| e.into_inner());
        let now = unsafe { now_ns() };
        let changed = state.last != Some(values);
        state.last = Some(values);
        if state.at != 0 && now.wrapping_sub(state.at) < 1_000_000_000 {
            state.skipped = state.skipped.wrapping_add(u32::from(changed));
            return;
        }
        if !changed && state.skipped == 0 {
            return;
        }
        // A deferred change reported by an unchanged call counts as shown.
        let skipped = state.skipped - u32::from(!changed);
        state.skipped = 0;
        state.at = now;
        drop(state);
        let mut text = [0; 160];
        format(text.as_mut_ptr(), text.len());
        unsafe {
            let frame = dm_nvn_frame_count();
            if skipped == 0 {
                dm_log(
                    c"[dm] vi::%s: %s (frame %llu)".as_ptr(),
                    name.as_ptr(),
                    text.as_ptr(),
                    frame,
                );
            } else {
                dm_log(
                    c"[dm] vi::%s: %s (frame %llu; %u changes not logged since the last line)"
                        .as_ptr(),
                    name.as_ptr(),
                    text.as_ptr(),
                    frame,
                    skipped,
                );
            }
        }
    }
}

unsafe extern "C" fn hdr_status(on: *mut u8, format: *mut u32, peak: *mut u16, _: Input) -> u32 {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static LOG: Mutex<HdrLog> = HdrLog::new();
    // Headroom can change while the guest runs. Never cache this response.
    let mut nits = 0;
    let hdr = unsafe { mtl_hdr_vi(&mut nits) };
    let call = CALLS.fetch_add(1, Relaxed).wrapping_add(1);
    HdrLog::record(
        &LOG,
        [hdr as u32, nits as u32, 0],
        c"QueryDisplayHdrStatus",
        |dst, len| unsafe {
            let label = if hdr != 0 { c"HDR" } else { c"SDR" };
            snprintf(
                dst,
                len,
                c"%s, format %d, peak %u nits, call %llu".as_ptr(),
                label.as_ptr(),
                hdr,
                nits as u32,
                call,
            );
        },
    );
    unsafe {
        put(on, hdr as u8);
        put(format, hdr as u32);
        put(peak, nits);
    }
    0
}
unsafe extern "C" fn paper_white(nits: *mut u16, _: Input) -> u32 {
    // BT.2408 reference white, shared with MTL_HDR_PAPER_WHITE.
    unsafe { put(nits, 203) };
    0
}
extern "C" fn gamut(_: Handle, g: u32) -> u32 {
    static LOG: Mutex<HdrLog> = HdrLog::new();
    HdrLog::record(
        &LOG,
        [g, 0, 0],
        c"SetLayerNextHdrContentGamutMetadata",
        |dst, len| unsafe {
            snprintf(dst, len, c"gamut %u".as_ptr(), g);
        },
    );
    0
}
extern "C" fn tone_map(_: Handle, m: u32) -> u32 {
    static LOG: Mutex<HdrLog> = HdrLog::new();
    HdrLog::record(
        &LOG,
        [m, 0, 0],
        c"SetLayerNextHdrToSdrToneMappingMetadata",
        |dst, len| unsafe {
            snprintf(dst, len, c"tone mapping %u".as_ptr(), m);
        },
    );
    0
}
fn luminance(log: &Mutex<HdrLog>, name: &CStr, lo: u32, hi: u32) -> u32 {
    let (lo, hi) = (lo & 0xffff, hi & 0xffff);
    HdrLog::record(log, [lo, hi, 0], name, |dst, len| unsafe {
        snprintf(dst, len, c"min %u, max %u nits".as_ptr(), lo, hi);
    });
    0
}
extern "C" fn extended_luminance(_: Handle, lo: u32, hi: u32) -> u32 {
    static LOG: Mutex<HdrLog> = HdrLog::new();
    luminance(
        &LOG,
        c"SetLayerNextHdrExtendedContentLuminanceRangeMetadata",
        lo,
        hi,
    )
}
extern "C" fn standard_luminance(_: Handle, lo: u32, hi: u32) -> u32 {
    static LOG: Mutex<HdrLog> = HdrLog::new();
    luminance(
        &LOG,
        c"SetLayerNextHdrStandardContentLuminanceRangeMetadata",
        lo,
        hi,
    )
}
extern "C" fn bezier(_: Handle, a: f32, b: f32, c: f32) -> u32 {
    static LOG: Mutex<HdrLog> = HdrLog::new();
    HdrLog::record(
        &LOG,
        [a.to_bits(), b.to_bits(), c.to_bits()],
        c"SetLayerNextHdrAdjustableBezierMetadata",
        |dst, len| unsafe {
            snprintf(dst, len, c"%g %g %g".as_ptr(), a as f64, b as f64, c as f64);
        },
    );
    0
}
extern "C" fn clear_metadata(_: Handle) -> u32 {
    0
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_vi_services: [Entry;36] = [
    service!(
        c"_ZN2nn2vi10InitializeEv",
        c"display service init; the host has no vi service",
        initialize()
    ),
    service!(
        c"_ZN2nn2vi27InitializeWithVrrLfcEnabledEv",
        c"display service init with VRR low frame rate compensation; the host has no vi service and no VRR",
        initialize()
    ),
    service!(
        c"_ZN2nn2vi18OpenDefaultDisplayEPPNS0_7DisplayE",
        c"open default display; the host returns a static object",
        open_display(*mut Handle) -> u32
    ),
    service!(
        c"_ZN2nn2vi11OpenDisplayEPPNS0_7DisplayEPKc",
        c"open the named Default display; the host has no vi service",
        open_named(*mut Handle, Text) -> u32
    ),
    service!(
        c"_ZN2nn2vi11CreateLayerEPPNS0_5LayerEPNS0_7DisplayE",
        c"create layer; the host returns a static object",
        create_layer(*mut Handle, Handle) -> u32
    ),
    service!(
        c"_ZN2nn2vi11CreateLayerEPPNS0_5LayerEPNS0_7DisplayEii",
        c"create layer of a given size; the host returns a static object",
        create_sized(*mut Handle, Handle, i32, i32) -> u32
    ),
    service!(
        c"_ZN2nn2vi11CreateLayerEPPNS0_5LayerEPNS0_7DisplayEPKNS0_21LayerCreationSettingsE",
        c"create layer from creation settings (SDK 22); the host returns a static object",
        create_settings(*mut Handle, Handle, *const i32) -> u32
    ),
    service!(
        c"_ZN2nn2vi20CreateRecordingLayerEPPNS0_5LayerEPNS0_7DisplayEPKNS0_21LayerCreationSettingsE",
        c"create recording layer; returns an off-screen layer (the host has no system video recording)",
        create_recording(*mut Handle, Handle, *const i32) -> u32
    ),
    service!(
        c"_ZN2nn2vi24SetRecordingLayerEnabledEb",
        c"toggle recording layer; the host has no system video recording",
        enable_recording(u32) -> u32
    ),
    service!(
        c"_ZN2nn2vi35SetRecordingLayerCompositionEnabledEPNS0_5LayerEb",
        c"toggle recording layer composition; the host has no system video recording",
        enable_composition(Handle, u32)
    ),
    service!(
        c"_ZN2nn2vi15GetNativeWindowEPPvPNS0_5LayerE",
        c"native window handle, passed to the NVN window builder; the host returns a static object",
        native_window(*mut Handle, Handle) -> u32
    ),
    service!(
        c"_ZN2nn2vi12SetLayerCropEPNS0_5LayerEiiii",
        c"layer crop; the host records it and the present crops by it",
        set_crop(Handle, i32, i32, i32, i32) -> u32
    ),
    service!(
        c"_ZN2nn2vi19SetLayerScalingModeEPNS0_5LayerENS0_11ScalingModeE",
        c"layer scaling mode; the host present does its own scaling",
        set_scaling(Handle, i32) -> u32
    ),
    service!(
        c"_ZN2nn2vi20GetLatestFrameNumberEPmPKNS0_5LayerE",
        c"the layer's latest frame number: the frames presented so far",
        frame_number(*mut u64, Input) -> u32
    ),
    service!(
        c"_ZN2nn2vi16ListFrameHistoryEPNS0_9FrameInfoEiPKNS0_5LayerE",
        c"the layer's frame history: the last 8 presents, newest first, shown once the present queue handed them on",
        list_history(Handle, i32, Input) -> i32
    ),
    service!(
        c"_ZN2nn2vi32GetDefaultDisplayPanelIdentifierEPNS0_15PanelIdentifierE",
        c"built-in panel identity; the host has no panel: all zero",
        panel_id(Handle) -> u32
    ),
    service!(
        c"_ZN2nn2vi12ListDisplaysEPNS0_11DisplayInfoEi",
        c"list the Default display and its largest layer",
        list_displays(*mut u8, i32) -> i32
    ),
    service!(
        c"_ZN2nn2vi12DestroyLayerEPNS0_5LayerE",
        c"destroy layer; host static object",
        release(Handle)
    ),
    service!(
        c"_ZN2nn2vi12CloseDisplayEPNS0_7DisplayE",
        c"close display; host static object",
        release(Handle)
    ),
    service!(
        c"_ZN2nn2vi8FinalizeEv",
        c"display service shutdown; the host has no vi service",
        initialize()
    ),
    service!(
        c"_ZN2nn2vi21QueryDisplayHdrStatusEPbPNS0_15HdrOutputFormatEPtPKNS0_7DisplayE",
        c"display HDR status: HDR with DM_HDR=2 on a screen with EDR headroom, else SDR",
        hdr_status(*mut u8, *mut u32, *mut u16, Input) -> u32
    ),
    service!(
        c"_ZN2nn2vi25QueryDisplayHdrPaperWhiteEPtPKNS0_7DisplayE",
        c"display HDR paper white: 203 nits (BT.2408), read when HDR is reported on",
        paper_white(*mut u16, Input) -> u32
    ),
    service!(
        c"_ZN2nn2vi24QueryDisplayVrrSupportedEPbPKNS0_7DisplayE",
        c"display VRR: supported when DM_VRR is enabled on a >=120 Hz VRR Mac screen (or DM_VRR=force)",
        vrr_supported(*mut u8, Input) -> u32
    ),
    service!(
        c"_ZN2nn2vi23SetDisplayVrrCapabilityEPNS0_7DisplayEb",
        c"display VRR capability: off clears the extended swap interval rate",
        set_vrr(Handle, u32) -> u32
    ),
    service!(
        c"_ZN2nn2vi31QueryDisplayBufferMaxResolutionEPNS0_19BufferMaxResolutionEPKNS0_7DisplayE",
        c"largest display buffer: the Switch 2's screen handheld, DM_DISPLAY_RES or the host display's docked",
        max_resolution(*mut u32, Input) -> u32
    ),
    service!(
        c"_ZN2nn2vi30QueryDisplayCurrentRefreshRateEPNS0_11RefreshRateEPKNS0_7DisplayE",
        c"display refresh rate in Hz from guest vsync",
        refresh_rate(*mut u32, Input) -> u32
    ),
    service!(
        c"_ZN2nn2vi28SetLayerExtendedSwapIntervalEPNS0_5LayerEii",
        c"layer extended swap interval: paces VRR or fixed refresh in 120 Hz ticks",
        set_interval(Handle, i32, i32) -> u32
    ),
    service!(
        c"_ZN2nn2vi30ClearLayerExtendedSwapIntervalEPNS0_5LayerE",
        c"layer extended swap interval cleared: NVN's swap interval paces again",
        clear_interval(Handle) -> u32
    ),
    service!(
        c"_ZN2nn2vi35SetLayerNextHdrContentGamutMetadataEPNS0_5LayerENS0_15HdrContentGamutE",
        c"layer HDR metadata: nothing to apply (the HDR layer takes none); logged with DM_HDR set",
        gamut(Handle, u32) -> u32
    ),
    service!(
        c"_ZN2nn2vi39SetLayerNextHdrToSdrToneMappingMetadataEPNS0_5LayerENS0_14HdrToneMappingE",
        c"layer HDR metadata: nothing to apply (the HDR layer takes none); logged with DM_HDR set",
        tone_map(Handle, u32) -> u32
    ),
    service!(
        c"_ZN2nn2vi52SetLayerNextHdrExtendedContentLuminanceRangeMetadataEPNS0_5LayerEtt",
        c"layer HDR metadata: nothing to apply (the HDR layer takes none); logged with DM_HDR set",
        extended_luminance(Handle, u32, u32) -> u32
    ),
    service!(
        c"_ZN2nn2vi52SetLayerNextHdrStandardContentLuminanceRangeMetadataEPNS0_5LayerEtt",
        c"layer HDR metadata: nothing to apply (the HDR layer takes none); logged with DM_HDR set",
        standard_luminance(Handle, u32, u32) -> u32
    ),
    service!(
        c"_ZN2nn2vi39SetLayerNextHdrAdjustableBezierMetadataEPNS0_5LayerEfff",
        c"layer HDR metadata: nothing to apply (the HDR layer takes none); logged with DM_HDR set",
        bezier(Handle, f32, f32, f32) -> u32
    ),
    service!(
        c"_ZN2nn2vi41ClearLayerNextHdrAdjustableBezierMetadataEPNS0_5LayerE",
        c"layer HDR metadata cleared: nothing to apply",
        clear_metadata(Handle) -> u32
    ),
    service!(
        c"_ZN2nn2vi37ClearLayerNextHdrContentGamutMetadataEPNS0_5LayerE",
        c"layer HDR metadata cleared: nothing to apply",
        clear_metadata(Handle) -> u32
    ),
    service!(
        c"_ZN2nn2vi41ClearLayerNextHdrToSdrToneMappingMetadataEPNS0_5LayerE",
        c"layer HDR metadata cleared: nothing to apply",
        clear_metadata(Handle) -> u32
    ),
];
