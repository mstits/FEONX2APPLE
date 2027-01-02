// SPDX-License-Identifier: MIT
//! Per-session frame step control. The menu never touches the renderer or
//! the frame-step page. The presenting thread samples the requested mode.
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const RATE: u32 = 0xff;
const SELECTED: u32 = 1 << 8;
const APPLIED: u32 = 1 << 9;

// A zero word means that this program has no switchable frame-step target.
// All state fits in one atomic. No other data is published through it.
static STATE: AtomicU32 = AtomicU32::new(0);

pub(crate) fn reset() {
    STATE.store(0, Relaxed);
}

pub(crate) fn configure(target: i32, profile: i32, ticks_120: bool) {
    let restore = if target == 0 { profile } else { target };
    let rate = match restore {
        30 | 60 => restore as u32,
        40 if ticks_120 => 40,
        40 => 30,
        _ => 0,
    };
    let flags = if rate > 0 && target > 0 {
        SELECTED | APPLIED
    } else {
        0
    };
    STATE.store(rate | flags, Relaxed);
}

pub(crate) fn status() -> Option<bool> {
    let state = STATE.load(Relaxed);
    (state != 0).then_some(state & SELECTED != 0)
}

pub(crate) fn toggle() -> Option<bool> {
    let mut old = STATE.load(Relaxed);
    loop {
        if old == 0 {
            return None;
        }
        match STATE.compare_exchange_weak(old, old ^ SELECTED, Relaxed, Relaxed) {
            Ok(_) => break,
            Err(now) => old = now,
        }
    }
    let enabled = old & SELECTED == 0;
    #[cfg(feo_host_msl)]
    {
        unsafe extern "C" {
            fn dm_log(format: *const std::ffi::c_char, ...);
        }
        // SAFETY: the format is a static C string and the argument is int.
        unsafe {
            dm_log(
                c"[dm] host frame cap requested from Settings: %d fps (0 uses game timing)"
                    .as_ptr(),
                if enabled { (old & RATE) as i32 } else { 0 },
            );
        }
    }
    Some(enabled)
}

// Consume an actual edge only. Two clicks between presents cancel each
// other without resetting a valid pacing sample. No writes on steady frames.
#[inline]
pub(crate) fn pending() -> Option<u32> {
    let mut state = STATE.load(Relaxed);
    loop {
        let selected = state & SELECTED != 0;
        if selected == (state & APPLIED != 0) {
            return None;
        }
        match STATE.compare_exchange_weak(state, state ^ APPLIED, Relaxed, Relaxed) {
            Ok(_) => return Some(if selected { state & RATE } else { 0 }),
            Err(now) => state = now,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_frame_cap_tracks_the_selected_program_and_coalesces_requests() {
        for i in 0..256 {
            reset();
            assert_eq!(toggle(), None);
            assert_eq!(pending(), None);
            let ticks = i & 1 != 0;
            let (profile, rate) = match (i >> 1) % 4 {
                0 => (30, 30),
                1 => (40, if ticks { 40 } else { 30 }),
                2 => (60, 60),
                _ => (120, 0),
            };
            let configured = i & 8 != 0;
            configure(if configured { rate } else { 0 }, profile, ticks);
            if rate == 0 {
                assert_eq!(status(), None);
                assert_eq!(toggle(), None);
                continue;
            }
            assert_eq!(status(), Some(configured));
            assert_eq!(pending(), None);
            for _ in 0..(i % 11 + 1) {
                assert_eq!(toggle(), Some(!configured));
                assert_eq!(toggle(), Some(configured));
                assert_eq!(pending(), None);
            }
            let active = rate as u32;
            for next in [!configured, configured] {
                assert_eq!(toggle(), Some(next));
                assert_eq!(pending(), Some(if next { active } else { 0 }));
                assert_eq!(pending(), None);
                assert_eq!(status(), Some(next));
            }
            toggle();
            reset();
            assert_eq!(pending(), None);
            assert_eq!(status(), None);
        }
    }
}
