// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Late presentation policy shared by Metal's normal, Metal 4 and capture
//! paths. The VI answer is latched with the queued frame. Its decode must
//! survive later display changes, even if the next drawable has a new format.

use std::{
    ffi::{CStr, c_char, c_void},
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicU32, AtomicU64,
        Ordering::{Relaxed, SeqCst},
    },
};

type Text = *const c_char;
type Handle = *mut c_void;
const SECOND: u64 = 1_000_000_000;
const WHITE: f64 = 203.0;
const PQ_LIMIT: f64 = 10_000.0;
const RGBA8: usize = 70;
const RGBA8_SRGB: usize = 71;
const BGRA8: usize = 80;
const BGRA8_SRGB: usize = 81;
const RGB10: usize = 90;
const BGR10: usize = 94;
const RGBA16F: usize = 115;
const COPY: i32 = 0;
const ITM: i32 = 1;
const PQ_LINEAR: i32 = 2;
const PQ_SDR: i32 = 3;

// These are pointers to the same host globals reset in nvn_teardown.inc.
// The first three are atomic. The display measurements use the host mutex.
#[repr(C)]
struct Hdr {
    requested: *const AtomicI32,
    native: *const AtomicI32,
    answer: *const AtomicI32,
    mutex: Handle,
    potential: *mut f32,
    live: *mut f32,
    pushed: *mut i32,
    capable: *mut i32,
    raw: *mut i32,
    since: *mut u64,
    smoothed_at: *mut u64,
    smoothed: *mut f64,
    test_peak: *const f64,
}

unsafe extern "C" {
    #[link_name = "feo_metal_hdr"]
    static HDR: Hdr;
    fn getenv(name: Text) -> *mut c_char;
    fn dm_log(fmt: Text, ...);
    fn dm_game_imports(prefix: Text) -> i32;
    fn now_ns() -> u64;
    fn pthread_mutex_lock(m: Handle) -> i32;
    fn pthread_mutex_unlock(m: Handle) -> i32;
    fn feo_hdr_unsupported();
    fn feo_up_mfx_ab() -> i32;
    fn memmem(start: *const c_void, len: usize, key: *const c_void, count: usize) -> Handle;
}

unsafe extern "C-unwind" {
    fn front_edr_poll();
    fn front_layer_hdr(mode: i32);
    fn feo_fx_supported() -> i32;
    fn feo_fx_generated() -> i32;
    fn feo_up_mfx_keys() -> i32;
}

macro_rules! mlog {
    ($message:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $message, "\0").as_ptr().cast() $(, $arg)*)
    };
}

#[unsafe(no_mangle)]
extern "C" fn mtl_hdr_requested() -> i32 {
    unsafe {
        let requested = (*HDR.requested).load(Relaxed);
        if requested >= 0 {
            return requested;
        }
        let e = getenv(c"DM_HDR".as_ptr());
        if e.is_null() {
            return 0;
        }
        match CStr::from_ptr(e).to_bytes() {
            b"1" => 1,
            b"2" => 2,
            _ => 0,
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_hdr_set_requested(mode: i32) {
    unsafe { (*HDR.requested).store(if (0..=2).contains(&mode) { mode } else { 0 }, Relaxed) };
}

#[unsafe(no_mangle)]
extern "C" fn mtl_hdr_game_native() -> i32 {
    unsafe {
        let native = &*HDR.native;
        let cached = native.load(SeqCst);
        if cached >= 0 {
            return cached;
        }
        let v = (dm_game_imports(c"_ZN2nn2vi21QueryDisplayHdrStatus".as_ptr()) != 0) as i32;
        let _ = native.compare_exchange(-1, v, SeqCst, SeqCst);
        native.load(SeqCst)
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_hdr_mode_shown(requested: i32, native: i32) -> i32 {
    match requested {
        2 if native == 0 => 1,
        0..=2 => requested,
        _ => 0,
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_hdr_mode_allowed(mode: i32, native: i32, edr: i32) -> i32 {
    (mode == 0 || (edr != 0 && (mode == 1 || (mode == 2 && native != 0)))) as i32
}

#[unsafe(no_mangle)]
extern "C" fn mtl_hdr_mode_next(shown: i32, native: i32, edr: i32) -> i32 {
    if edr != 0 {
        for step in 1..=3 {
            let mode = shown.wrapping_add(step) % 3;
            if mtl_hdr_mode_allowed(mode, native, edr) != 0 {
                return mode;
            }
        }
    }
    shown
}

#[unsafe(no_mangle)]
extern "C" fn mtl_hdr_vi_answer() -> i32 {
    unsafe { (*HDR.answer).load(Relaxed) }
}

fn frame_hdr(answer: i32) -> bool {
    if answer >= 0 {
        answer != 0
    } else {
        mtl_hdr_vi_answer() != 0
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_hdr_route(src: usize, dst: usize, answer: i32) -> i32 {
    let pq = matches!(src, RGB10 | BGR10) && frame_hdr(answer);
    if src == RGBA16F && mtl_hdr_requested() != 0 {
        unsafe { feo_hdr_unsupported() };
    }
    match (pq, dst == RGBA16F) {
        (false, false) => COPY,
        (false, true) => ITM,
        (true, false) => PQ_SDR,
        (true, true) => PQ_LINEAR,
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_present_edr(potential: f32, live: f32) {
    unsafe {
        pthread_mutex_lock(HDR.mutex);
        let changed = *HDR.pushed == 0 || (potential > 1.0) != (*HDR.potential > 1.0);
        *HDR.potential = potential;
        *HDR.live = live;
        *HDR.pushed = 1;
        pthread_mutex_unlock(HDR.mutex);
        if changed && mtl_hdr_requested() != 0 {
            mlog!(
                "HDR: the screen's EDR headroom is %.2f at most, %.2f now",
                potential as f64,
                live as f64
            );
        }
    }
}

// A new screen's capability must persist for a second. Until the first
// measurement, report SDR without starting the debounce interval.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hdr_capable_locked(now: u64) -> i32 {
    unsafe {
        if *HDR.pushed == 0 {
            return 0;
        }
        let raw = (*HDR.potential > 1.0) as i32;
        if *HDR.capable < 0 || raw != *HDR.raw {
            *HDR.raw = raw;
            *HDR.since = now;
        }
        if *HDR.capable < 0 {
            *HDR.capable = raw;
        } else if raw != *HDR.capable && now.wrapping_sub(*HDR.since) >= SECOND {
            *HDR.capable = raw;
            let change = if raw != 0 { c"has" } else { c"has no" };
            mlog!(
                "HDR: the screen %s EDR headroom (%.2f at most)",
                change.as_ptr(),
                *HDR.potential as f64
            );
        }
        *HDR.capable
    }
}

// A falling peak must take effect immediately to avoid clipping. Smooth
// rises with a 125 ms time constant and round down to five-percent steps.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hdr_headroom_locked(now: u64) -> f64 {
    static LOGGED_AT: AtomicU64 = AtomicU64::new(0);
    static LOGGED: AtomicU64 = AtomicU64::new((-1.0f64).to_bits());
    unsafe {
        let live = f64::from(*HDR.live).max(1.0);
        let mut s = *HDR.smoothed;
        let at = *HDR.smoothed_at;
        if at == 0 || live <= s {
            s = live;
        } else {
            let dt = now.wrapping_sub(at) as f64 / 1e9;
            s += (live - s) * (1.0 - (-dt / 0.125).exp());
            if live - s < live * 0.005 {
                s = live;
            }
        }
        *HDR.smoothed = s;
        *HDR.smoothed_at = now;
        let q = 1.05f64.powf((s.ln() / 1.05f64.ln() + 1e-9).floor());
        if q != f64::from_bits(LOGGED.load(Relaxed))
            && now.wrapping_sub(LOGGED_AT.load(Relaxed)) >= SECOND
            && mtl_hdr_requested() != 0
        {
            mlog!(
                "HDR: headroom taken as %.2f (the screen's now %.2f)",
                q,
                live
            );
            LOGGED.store(q.to_bits(), Relaxed);
            LOGGED_AT.store(now, Relaxed);
        }
        q
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_hdr_vi(peak: *mut u16) -> i32 {
    unsafe {
        peak.write(0);
        let mut edr = 0;
        let mut nits = 0.0;
        if mtl_hdr_requested() == 2 {
            pthread_mutex_lock(HDR.mutex);
            let now = now_ns();
            edr = feo_hdr_capable_locked(now);
            if edr != 0 {
                nits = feo_hdr_headroom_locked(now) * WHITE;
            }
            pthread_mutex_unlock(HDR.mutex);
        }
        (*HDR.answer).store(edr, Relaxed);
        if edr != 0 {
            peak.write((nits.round() as u16).clamp(1, 10_000));
        }
        edr
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_hdr_itm_lhdr() -> f64 {
    unsafe {
        let mut h = *HDR.test_peak;
        if h <= 0.0 || h.is_nan() {
            pthread_mutex_lock(HDR.mutex);
            h = feo_hdr_headroom_locked(now_ns());
            pthread_mutex_unlock(HDR.mutex);
        }
        (h.max(1.0) * WHITE).min(PQ_LIMIT)
    }
}

// present.metal takes normalized crop edges, texel-center clamps, BT.2446
// parameters and SDR white in nits, padded to sixteen floats.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hdr_uniforms(
    out: *mut [f32; 16],
    width: usize,
    height: usize,
    rect: *const [usize; 4],
    flipped: i32,
    route: i32,
) {
    static LOGGED_AT: AtomicU64 = AtomicU64::new(0);
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    let [x, y, w, h] = unsafe { rect.read() };
    let (tw, th) = (width as f32, height as f32);
    let mut u = [0.0; 16];
    u[0] = x as f32 / tw;
    u[1] = y as f32 / th;
    u[2] = w as f32 / tw;
    u[3] = h as f32 / th;
    u[4] = (x as f32 + 0.5) / tw;
    u[5] = (y as f32 + 0.5) / th;
    u[6] = (x.wrapping_add(w) as f32 - 0.5) / tw;
    u[7] = (y.wrapping_add(h) as f32 - 0.5) / th;
    if flipped != 0 {
        u[1] += u[3];
        u[3] = -u[3];
    }
    if route == ITM {
        let l = feo_hdr_itm_lhdr();
        let p = 1.0 + 32.0 * (l / PQ_LIMIT).powf(1.0 / 2.4);
        let now = unsafe { now_ns() };
        if l as u32 != LOGGED.load(SeqCst) && now.wrapping_sub(LOGGED_AT.load(SeqCst)) >= SECOND {
            LOGGED.store(l as u32, SeqCst);
            LOGGED_AT.store(now, SeqCst);
            let source = if l >= PQ_LIMIT {
                c"the PQ limit of 10000 nits"
            } else {
                c"the screen's headroom x 203"
            };
            unsafe {
                mlog!(
                    "HDR: BT.2446 inverse tone map, L_HDR %.0f nits (white at %.2f x SDR white; %s)",
                    l,
                    l / WHITE,
                    source.as_ptr()
                )
            };
        }
        u[8] = l as f32;
        u[9] = p as f32;
        u[10] = p.log2() as f32;
        u[11] = (1.0 / (p - 1.0)) as f32;
    }
    u[12] = WHITE as f32;
    unsafe { out.write(u) };
}

// Present is serialized, but can move between the display link and the
// present thread. Never hold the screen lock during a front-end callback.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_hdr_layer(src: usize, answer: i32) {
    static ASKED: AtomicI32 = AtomicI32::new(0);
    static LAST: AtomicI32 = AtomicI32::new(0);
    static ROUTE: AtomicI32 = AtomicI32::new(-1);
    static SDR_TOLD: AtomicBool = AtomicBool::new(false);
    static NATIVE_TOLD: AtomicBool = AtomicBool::new(false);
    static POLLS: AtomicU32 = AtomicU32::new(0);
    static EIGHT_BIT: AtomicU32 = AtomicU32::new(0);
    unsafe {
        let on = mtl_hdr_requested() != 0;
        if on && POLLS.fetch_add(1, Relaxed).is_multiple_of(32) {
            front_edr_poll();
        }
        if on && !NATIVE_TOLD.swap(true, Relaxed) {
            let (support, mode) = if mtl_hdr_game_native() != 0 {
                (c"imports", c"Game's HDR offered")
            } else {
                (c"does not import", c"Game's HDR runs as BT.2446")
            };
            mlog!(
                "HDR: the game %s nn::vi::QueryDisplayHdrStatus: %s",
                support.as_ptr(),
                mode.as_ptr()
            );
        }
        if mtl_hdr_requested() == 2
            && frame_hdr(answer)
            && matches!(src, RGBA8 | RGBA8_SRGB | BGRA8 | BGRA8_SRGB)
        {
            if EIGHT_BIT.fetch_add(1, Relaxed) == 599 && !SDR_TOLD.swap(true, Relaxed) {
                mlog!(
                    "HDR: Game's HDR, but the game still presents an 8-bit window 600 presents after vi reported HDR: that window takes the inverse tone map"
                );
            }
        } else {
            EIGHT_BIT.store(0, Relaxed);
        }
        let want = if on && mtl_hdr_requested() != 0 {
            pthread_mutex_lock(HDR.mutex);
            let capable = feo_hdr_capable_locked(now_ns());
            pthread_mutex_unlock(HDR.mutex);
            capable
        } else {
            0
        };
        let again = LAST.swap(want, Relaxed) == want;
        let route = if want != 0 {
            feo_hdr_route(src, RGBA16F, answer)
        } else {
            -1
        };
        if ROUTE.swap(route, Relaxed) != route && route >= 0 {
            let label = if route == PQ_LINEAR {
                c"the PQ route (PQ decode, BT.2020 to BT.709)"
            } else {
                c"the BT.2446 inverse tone map"
            };
            mlog!("HDR: the window (format %lu) takes %s", src, label.as_ptr());
        }
        if again && ASKED.load(Relaxed) != want {
            let layer = if want != 0 {
                c"RGBA16Float, extended range, extended linear sRGB"
            } else {
                c"BGRA8, SDR"
            };
            mlog!("HDR: the layer %s (window format %lu)", layer.as_ptr(), src);
            ASKED.store(want, Relaxed);
            front_layer_hdr(want);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_present_raw_pf(format: usize) -> usize {
    match format {
        RGBA8_SRGB => RGBA8,
        BGRA8_SRGB => BGRA8,
        _ => 0,
    }
}

#[repr(C)]
struct Viewport {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    near: f64,
    far: f64,
}

// The VI layer supplies the aspect ratio. The source crop only picks texels.
static LAYER: AtomicU64 = AtomicU64::new(0);

#[unsafe(no_mangle)]
extern "C" fn mtl_present_layer(width: u32, height: u32) {
    LAYER.store(width as u64 | (height as u64) << 32, SeqCst);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_present_shape(w: *mut f64, h: *mut f64) {
    let shape = LAYER.load(SeqCst);
    unsafe {
        w.write(if shape == 0 {
            1920.0
        } else {
            shape as u32 as f64
        });
        h.write(if shape == 0 {
            1080.0
        } else {
            (shape >> 32) as f64
        });
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_present_viewport(pw: f64, ph: f64, dw: f64, dh: f64) -> Viewport {
    // Ignore a sub-percent aspect mismatch from resolution quantization.
    // Round before centering to avoid moving the first column offscreen.
    let (x, y, width, height) = if ((dw / dh) / (pw / ph) - 1.0).abs() < 0.01 {
        (0.0, 0.0, dw, dh)
    } else {
        let scale = (dw / pw).min(dh / ph);
        let w = (pw * scale).round();
        let h = (ph * scale).round();
        (((dw - w) / 2.0).floor(), ((dh - h) / 2.0).floor(), w, h)
    };
    Viewport {
        x,
        y,
        width,
        height,
        near: 0.0,
        far: 1.0,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_present_crop(
    width: usize,
    height: usize,
    crop: *const [i32; 4],
    out: *mut [usize; 4],
) -> i32 {
    unsafe {
        out.write([0, 0, width, height]);
        if crop.is_null() {
            return 1;
        }
        let [x, y, w, h] = crop.read();
        if w == 0 && h == 0 {
            return 1;
        }
        if x < 0
            || y < 0
            || w <= 0
            || h <= 0
            || x as usize + w as usize > width
            || y as usize + h as usize > height
        {
            mlog!(
                "[RED] present crop out of bounds: %d,%d %dx%d / source texture %lux%lu",
                x,
                y,
                w,
                h,
                width,
                height
            );
            return 0;
        }
        out.write([x as usize, y as usize, w as usize, h as usize]);
        1
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_fx_wanted(vp: Viewport, cw: usize, ch: usize) -> i32 {
    let (w, h) = (vp.width as usize, vp.height as usize);
    (cw != 0 && ch != 0 && w >= cw && h >= ch && (w > cw || h > ch)) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_fx_mode(cached: *mut i32) -> i32 {
    unsafe {
        if *cached >= 0 {
            return *cached;
        }
        let e = getenv(c"DM_PRESENT_UPSCALE".as_ptr());
        let mut enabled = false;
        if !e.is_null() {
            match CStr::from_ptr(e).to_bytes() {
                b"metalfx" | b"1" => enabled = true,
                b"off" | b"0" | b"" => (),
                _ => mlog!(
                    "[RED] DM_PRESENT_UPSCALE=%s: metalfx or off; keeping %s",
                    e,
                    c"off".as_ptr()
                ),
            }
        }
        if !enabled && feo_fx_generated() != 0 {
            enabled = true;
            mlog!(
                "present upscaling: metalfx, as frame generation scales its frames below shown size (DM_FRAMEGEN_SCALE)"
            );
        }
        if enabled && feo_fx_supported() == 0 {
            mlog!(
                "present upscaling: this GPU has no Metal 4 MetalFX spatial scaler; the present scales bilinearly"
            );
            enabled = false;
        }
        let label = if enabled {
            c"metalfx, MetalFX's spatial scaler where the picture is shown larger than the game renders it"
        } else {
            c"off, bilinear"
        };
        mlog!("present upscaling (DM_PRESENT_UPSCALE): %s", label.as_ptr());
        *cached = enabled as i32;
        *cached
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_up_mfx_on(cached: *mut i32, mode: *mut i32) -> i32 {
    unsafe {
        if *cached >= 0 {
            return *cached;
        }
        let e = getenv(c"DM_UPSCALER".as_ptr());
        let value = if e.is_null() {
            &[][..]
        } else {
            CStr::from_ptr(e).to_bytes()
        };
        *mode = match value {
            b"metalfx" => 1,
            b"game" | b"" => 0,
            [b'a', b'b', ..] => feo_up_mfx_ab(),
            _ => {
                mlog!(
                    "[RED] DM_UPSCALER=%s: metalfx or game; keeping the game's",
                    e
                );
                0
            }
        };
        *cached = (*mode != 0) as i32;
        if *cached != 0 && feo_fx_supported() == 0 {
            mlog!(
                "upscaler: this GPU has no Metal 4 MetalFX spatial scaler; the game's own upscaler draws"
            );
            *cached = 0;
            *mode = 0;
        }
        if *cached != 0 {
            let phase = if *mode >= 2 {
                c" in the DM_AB phases it is on"
            } else {
                c""
            };
            mlog!(
                "upscaler (DM_UPSCALER): %s, the game's upscaler shaders (%d, from the shader map) are drawn by MetalFX's spatial scaler%s",
                e,
                feo_up_mfx_keys(),
                phase.as_ptr()
            );
        }
        *cached
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_pf_unorm_color(format: usize) -> i32 {
    (matches!(format as u32 as usize, RGBA8 | BGRA8 | RGB10 | BGR10)) as i32
}

// The push constants contain an origin and the inclusive last texel relative
// to that origin. Validate the widened lengths before narrowing to NVN ints.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_up_mfx_rect(
    v: *const [u32; 4],
    width: usize,
    height: usize,
    out: *mut [i32; 6],
) -> i32 {
    let [x, y, dx, dy] = unsafe { v.read() }.map(|n| n as usize);
    let (w, h) = (dx + 1, dy + 1);
    if x.max(y).max(w).max(h) > i32::MAX as usize || x + w > width || y + h > height {
        return 0;
    }
    unsafe { out.write([x as i32, y as i32, 0, w as i32, h as i32, 1]) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_up_mfx_bindings(
    bindings: *const [u8; 28],
    n: i32,
    tex: *mut i32,
    img: *mut i32,
) -> i32 {
    let (mut t, mut o) = (-1, -1);
    unsafe {
        for i in 0..n {
            match (*bindings.add(i as usize))[0] {
                3 if t < 0 => t = i,
                4 if o < 0 => o = i,
                3 | 4 => return 0,
                _ => (),
            }
        }
        if t < 0 || o < 0 {
            return 0;
        }
        if !tex.is_null() {
            tex.write(t);
        }
        if !img.is_null() {
            img.write(o);
        }
    }
    1
}

const LINEAR: i32 = 1;
const SRGB: i32 = 2;
const KEEP: i32 = 3;
const ROOT: i32 = 4;
const SAME: i32 = 5;

// Count unaligned, non-overlapping occurrences. The threshold separates a
// repeated curve coefficient from chance matches in a shader's byte stream.
fn hits(code: &[u8], key: &[u8]) -> u8 {
    let mut p = code.as_ptr();
    let mut len = code.len();
    for count in 0..8 {
        if len < key.len() {
            return count;
        }
        unsafe {
            let found = memmem(p.cast(), len, key.as_ptr().cast(), key.len()).cast::<u8>();
            if found.is_null() {
                return count;
            }
            let next = found.add(key.len());
            len -= next.offset_from_unsigned(p);
            p = next;
        }
    }
    8
}

// Classify an upscaler's input/output transfer functions before replacing
// it with MetalFX. Scan each coefficient once, then inspect each complete
// sixteen-byte Ampere instruction once if the constants are inconclusive.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_up_mfx_color(code: *const u8, len: usize) -> i32 {
    if len == 0 {
        return KEEP;
    }
    let bytes = unsafe { std::slice::from_raw_parts(code, len) };
    let full = [0.0031308f32, 1.0 / 2.4, 0.04045, 2.4, 12.92, 1.0 / 12.92]
        .map(|f| hits(bytes, &f.to_le_bytes()));
    // IEEE half encodings of the two roundings of 1/2.4, then 0.04043579,
    // 2.3984375, 0.07745361 and 12.92 rounded to half precision.
    let half =
        [0x36aa_u16, 0x36ab, 0x292d, 0x40cc, 0x2cf5, 0x4a76].map(|f| hits(bytes, &f.to_le_bytes()));
    let enc32 = full[0] == 8 && full[1] == 8;
    let dec32 = full[2] == 8 && full[3] == 8;
    let enc16 = half[0] == 8 || half[1] == 8;
    let dec16 = half[2..5] == [8; 3];
    if enc32 && dec32 && !enc16 && !dec16 {
        return LINEAR;
    }
    if dec16 && !enc16 && !enc32 && !dec32 {
        return SRGB;
    }
    if full.contains(&8) || half.contains(&8) {
        return KEEP;
    }
    let mut matrix = false;
    let mut plain = full == [0; 6];
    let mut squares = 0usize;
    for inst in bytes.as_chunks::<16>().0 {
        let lo = u64::from_le_bytes(inst[..8].try_into().unwrap());
        let hi = u64::from_le_bytes(inst[8..].try_into().unwrap());
        if lo & 0x1ff == 0x108 {
            match (hi >> 10) & 0x3f {
                2 | 3 => return KEEP, // MUFU.EX2 or LG2 implies a power.
                5 | 8 => plain = false,
                _ => (),
            }
        }
        let op = lo & 0xfff;
        if op == 0x23c {
            matrix = true;
        }
        let a = (lo >> 24) & 0xff;
        let b = (lo >> 32) & 0xff;
        if matches!(op, 0x220 | 0x232) && a == b {
            plain = false;
            // x * abs(x) in FMUL or HMUL2. Half lanes must match.
            if a != 0xff
                && (hi >> 9) & 1 != (lo >> 62) & 1
                && (op != 0x232 || (hi >> 10) & 3 == (lo >> 60) & 3)
            {
                squares += 1;
            }
        }
    }
    if squares >= 8 {
        ROOT
    } else if plain && matrix {
        SAME
    } else {
        KEEP
    }
}
