// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Per-present frame step, movie cadence and diagnostic options. Window
//! recreation restarts its local count. Movies use the host-wide sequence,
//! which the owner resets during graphics teardown.
use core::{
    ffi::{c_char, c_void},
    ptr,
    sync::atomic::{
        AtomicI32, AtomicU32,
        Ordering::{Relaxed, Release},
    },
};
use std::sync::OnceLock;

type Ptr = *mut c_void;
type Text = *const c_char;

unsafe extern "C" {
    static mut dm_fps_state: *mut u8;
    fn dm_ue_cvar_tick();
    fn dm_movie_present(presents: u64, target: i32);
    fn dm_movie_hz() -> i32;
    fn dm_fps_lock_tick();
    fn mtl_has_window() -> i32;
    fn front_screen_max_fps() -> i32;
    fn nvn_queue_finish(queue: Ptr);
    fn dm_log(format: Text, ...);

    fn feo_nvn_pc_movie_next() -> u64;
    fn feo_nvn_pc_fps_high() -> i32;
    fn feo_nvn_pc_high_cap_tick();
    fn feo_nvn_pc_fps_step_cap() -> i32;
    fn feo_nvn_pc_thermal_capped() -> i32;
    fn feo_nvn_pc_fstep_kmax(cap: i32, why: *mut Text) -> i32;
    fn feo_nvn_pc_fstep_t120() -> i32;
    fn feo_nvn_pc_fstep_tick(window: Ptr, cap: i32);
    fn feo_nvn_pc_present_cfg(window: Ptr);
    fn feo_nvn_restart_step(window: Ptr) -> *const AtomicI32;

    fn getenv(name: Text) -> *mut c_char;
    fn atoi(text: Text) -> i32;
    fn snprintf(out: *mut c_char, size: usize, format: Text, ...) -> i32;
    fn sscanf(text: Text, format: Text, ...) -> i32;
    fn strchr(text: Text, ch: i32) -> *mut c_char;
    fn usleep(microseconds: u32) -> i32;
}

// nvn_fstep.h places the float target and the movie marker in adjacent
// aligned words. Other threads sample these as independent relaxed atomics.
#[inline]
unsafe fn target(page: *mut u8) -> f32 {
    let bits = unsafe { AtomicU32::from_ptr(page.cast()).load(Relaxed) };
    f32::from_bits(bits)
}

// Only the presenting thread consumes menu requests. The loader validates
// these aligned words and keeps the page mapped until all guests stop.
// +0x24 (the game's override), +0x30 (elapsed units) and +0x38 (the
// stub's unit for the entire run) remain owned by the game and loader.
#[cold]
unsafe fn change_target(window: Ptr, page: *mut u8, rate: u32) {
    unsafe {
        let ticks = AtomicU32::from_ptr(page.add(0x38).cast()).load(Relaxed) == 120;
        if !matches!(rate, 0 | 30 | 40 | 60)
            || (rate == 40 && !ticks)
            || target(page) == rate as f32
        {
            return;
        }
        let clock = feo_nvn_restart_step(window);
        crate::nvn_scheduler::restart_frame_step();
        // Zero is the stubs' undecided step until the first fresh tick.
        AtomicU32::from_ptr(page.add(0x20).cast()).store(0, Relaxed);
        if !clock.is_null() {
            // Uncapped game intervals always use 60 Hz vsyncs. An explicit
            // DM_PRESENT_HZ (including zero) remains in effect in both modes.
            (*clock).store(if ticks && rate != 0 { 120 } else { 60 }, Relaxed);
        }
        AtomicU32::from_ptr(page.cast()).store((rate as f32).to_bits(), Release);
    }
}

#[cold]
unsafe fn cap_changed(page: *mut u8, presents: u64, movie: i32, old: i32, cap: i32) {
    let mut reason = [0 as c_char; 64];
    let mut hold = [0 as c_char; 256];
    let why = reason.as_mut_ptr();
    unsafe {
        if movie != 0 {
            snprintf(
                why,
                reason.len(),
                c" (a movie of %d pictures a second)".as_ptr(),
                movie,
            );
        } else if cap == 30 && old > 30 {
            if feo_nvn_pc_thermal_capped() != 0 {
                snprintf(why, reason.len(), c" (thermal state serious)".as_ptr());
            } else if mtl_has_window() != 0
                && front_screen_max_fps() > 0
                && front_screen_max_fps() <= 30
            {
                snprintf(
                    why,
                    reason.len(),
                    c" (screen runs at %d Hz)".as_ptr(),
                    front_screen_max_fps(),
                );
            } else if target(page) > 30.0 {
                snprintf(
                    why,
                    reason.len(),
                    c" (40 fps not shown here: the line above)".as_ptr(),
                );
            }
        }

        if cap != 0 {
            let mut explanation = ptr::null();
            let max = feo_nvn_pc_fstep_kmax(cap, &mut explanation);
            let unit = if feo_nvn_pc_fstep_t120() != 0 {
                c"ticks of 1/120 s"
            } else {
                c"vsyncs"
            };
            snprintf(
                hold.as_mut_ptr(),
                hold.len(),
                c": hold at most %d %s, %s".as_ptr(),
                max,
                unit.as_ptr(),
                explanation,
            );
        }
        dm_log(
            c"[dm] [nvn] frame step cap %d → %d fps at present %llu%s%s".as_ptr(),
            old,
            cap,
            presents,
            reason.as_ptr(),
            hold.as_ptr(),
        );
    }
}

#[derive(Default, Clone, Copy)]
struct Lag {
    every: u64,
    run: u64,
    millis: i32,
}

// Each rule is every,milliseconds[,run]. Retain the driver's scanf semantics
// for missing run lengths and stop at the first malformed interval.
#[cold]
fn lag_rules() -> [Lag; 4] {
    let mut rules = [Lag::default(); 4];
    unsafe {
        let mut text = getenv(c"DM_TEST_PRESENT_LAG".as_ptr());
        for rule in &mut rules {
            if text.is_null() || *text == 0 {
                break;
            }
            let (mut every, mut millis, mut run) = (0i32, 0i32, 1i32);
            let fields = sscanf(
                text,
                c"%d,%d,%d".as_ptr(),
                &raw mut every,
                &raw mut millis,
                &raw mut run,
            );
            if fields < 2 || every <= 0 {
                break;
            }
            let run = if fields == 3 { run.max(1) } else { 1 };
            *rule = Lag {
                every: every as u64,
                run: run as u64,
                millis,
            };
            dm_log(c"[dm] DM_TEST_PRESENT_LAG: every %d presents, sleep an extra %d ms (%d presents in a row)".as_ptr(),
                every, millis, run);
            let separator = strchr(text, i32::from(b';'));
            if separator.is_null() {
                break;
            }
            text = separator.add(1);
        }
    }
    rules
}

#[inline]
fn lag(presents: u64) {
    static RULES: OnceLock<[Lag; 4]> = OnceLock::new();
    let mut delay = 0i32;
    for rule in RULES.get_or_init(lag_rules) {
        if rule.every == 0 {
            break;
        }
        if presents % rule.every < rule.run {
            delay = delay.wrapping_add(rule.millis);
        }
    }
    if delay != 0 {
        unsafe { usleep((delay as u32).wrapping_mul(1000)) };
    }
}

// SAFETY: the caller owns a live on-screen window. Loader state remains
// mapped while presents are active. Never keep a page borrow across a tick.
pub(crate) unsafe fn begin(window: Ptr, presents: u64) {
    static LAST_CAP: AtomicI32 = AtomicI32::new(0);
    unsafe {
        dm_ue_cvar_tick();
        let sequence = feo_nvn_pc_movie_next();
        let page = dm_fps_state;
        let rate = if !page.is_null() {
            if let Some(rate) = crate::frame_cap::pending() {
                change_target(window, page, rate);
            }
            target(page) as i32
        } else if feo_nvn_pc_fps_high() != 0 {
            120
        } else {
            0
        };
        dm_movie_present(sequence, rate);
        if feo_nvn_pc_fps_high() != 0 {
            feo_nvn_pc_high_cap_tick();
        }
        let movie = dm_movie_hz();
        let page = dm_fps_state;
        if !page.is_null() {
            AtomicU32::from_ptr(page.add(4).cast()).store(u32::from(movie != 0), Relaxed);
        }
        let cap = feo_nvn_pc_fps_step_cap();
        let page = dm_fps_state;
        if !page.is_null() && LAST_CAP.load(Relaxed) != cap {
            let old = LAST_CAP.swap(cap, Relaxed);
            if old != cap {
                cap_changed(page, presents, movie, old, cap);
            }
        }
        if cap != 0 {
            feo_nvn_pc_fstep_tick(window, cap);
        }
        // The 120 Hz limiter follows this frame's hold decision.
        dm_fps_lock_tick();
        feo_nvn_pc_present_cfg(window);
    }
    lag(presents);
}

// SAFETY: the caller supplies a live queue after leaving the graphics scope.
pub(crate) unsafe fn finish(queue: Ptr) {
    static FINISH: OnceLock<bool> = OnceLock::new();
    if *FINISH.get_or_init(|| unsafe {
        let setting = getenv(c"DM_NVN_PRESENT_FINISH".as_ptr());
        let enabled = !setting.is_null() && atoi(setting) != 0;
        if enabled {
            dm_log(
                c"[dm] DM_NVN_PRESENT_FINISH: every frame waited for at present (diagnostic)"
                    .as_ptr(),
            );
        }
        enabled
    }) {
        unsafe { nvn_queue_finish(queue) };
    }
}
