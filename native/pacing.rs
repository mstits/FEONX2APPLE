// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Policy used by the Metal display-link callback and acquire path. The host
// owns the clock and the queue. Only the fallback clock uses nanoseconds.
// All display-link timestamps, gaps and periods are in seconds.

const GIVE_UP: u32 = 8;
const PROBE: u64 = 64;
const MARGIN: f64 = 0.002;
const MIN_TAKES: i32 = 30;
const DRAIN_SECS: f64 = 2.0;
const REQUEST_LATCH: i32 = 0x100;
const KEEP: u32 = 600;
const MAX_BACKOFF: u32 = 4;

#[repr(C)]
struct Pacer {
    target: u64,
}

#[repr(C)]
struct Health {
    prev: i32,
    skips: u32,
    clean: u32,
}

#[repr(C)]
struct Drain {
    run: i32,
    since: f64,
    min_age: f64,
    early: i32,
    min_woke: i32,
    early_since: f64,
    backoff: u32,
    active: i32,
    standing: u32,
    held: u32,
    drains: u64,
    entries: u64,
}

const _: () = {
    assert!(size_of::<Pacer>() == 8 && size_of::<Health>() == 12);
    assert!(size_of::<Drain>() == 72 && core::mem::offset_of!(Drain, drains) == 56);
};

// All writable pointers are uniquely owned, initialized C records for the
// duration of the call. Their layouts are also checked on the C side.
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_pace(p: *mut Pacer, now: u64, period: u64) -> u64 {
    let Some(p) = (unsafe { p.as_mut() }) else {
        return 0;
    };
    let next = p.target.wrapping_add(period);
    // Small overruns retain phase. A lost period starts a new cadence and
    // never schedules a burst of catch-up presents.
    p.target = if period == 0 || p.target == 0 || now.saturating_sub(next) >= period {
        now
    } else {
        next
    };
    p.target.saturating_sub(now)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_pace_follow(p: *mut Pacer, now: u64) {
    if let Some(p) = unsafe { p.as_mut() } {
        p.target = now
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_link_tick_period(rate: i32, virtual_period: f64, screen: i32, vrr: i32) -> f64 {
    if virtual_period > 0.0 {
        return virtual_period;
    }
    if rate <= 0 {
        return 0.0;
    }
    if screen > 0 && screen < rate {
        return 1.0 / f64::from(screen);
    }
    if vrr == 0 && screen > rate && screen % rate != 0 {
        return f64::from((screen as u32).div_ceil(rate as u32)) / f64::from(screen);
    }
    1.0 / f64::from(rate)
}

#[unsafe(no_mangle)]
extern "C" fn nvn_screen_too_slow(target: i32, screen: i32) -> i32 {
    i32::from(screen > 0 && target / 2 >= screen)
}

#[unsafe(no_mangle)]
extern "C" fn nvn_period_hz(period: f64) -> i32 {
    if period > 0.0 {
        (1.0 / period + 0.5) as i32
    } else {
        0
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_link_latch_reach(room: f64, period: f64) -> f64 {
    if period <= 0.0 || !period.is_finite() || !room.is_finite() {
        return 0.0;
    }
    // Preserve an eighth of a period for encoding, even at frame latency 2.
    (room.min(period) - period / 8.0).max(0.0)
}

#[unsafe(no_mangle)]
extern "C" fn nvn_link_latch_wait(
    callback: f64,
    target: f64,
    period: f64,
    misses: u32,
    woken: u64,
    drain_end: i32,
) -> f64 {
    if misses >= GIVE_UP && drain_end == 0 && !woken.is_multiple_of(PROBE) {
        return 0.0;
    }
    nvn_link_latch_reach(target - callback, period)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_link_latch_check(
    h: *mut Health,
    gap: f64,
    period: f64,
    late_gpu: i32,
    fresh: i32,
) -> i32 {
    let Some(h) = (unsafe { h.as_mut() }) else {
        return 0;
    };
    if late_gpu != 0 || h.prev == 0 {
        h.skips = 0;
        h.clean = 0;
        return i32::from(late_gpu != 0);
    }
    let threshold = 1.35 * period;
    if period > 0.0 && gap > threshold && gap < 0.25 {
        h.skips = h.skips.saturating_add(1);
        h.clean = 0;
        if fresh != 0 || h.skips >= 2 {
            h.skips = 0;
            return 1;
        }
    } else if period > 0.0 && gap > 0.0 && gap <= threshold {
        h.clean = h.clean.saturating_add(1);
        if h.clean >= GIVE_UP {
            h.skips = 0
        }
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn nvn_link_drain_spare(age: f64, tick: f64) -> i32 {
    if tick > 0.0 && age > MARGIN {
        ((age - MARGIN) / tick).floor() as i32
    } else {
        0
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_link_latch_spare(age: f64, lead: f64, gpu: f64, room: f64, tick: f64) -> i32 {
    let limit = (room / 2.0).min(nvn_link_latch_reach(room, tick) - tick / 8.0);
    if tick <= 0.0
        || room <= 0.0
        || lead < 0.0
        || lead >= limit
        || (gpu >= 0.0 && gpu >= room - tick / 8.0)
    {
        return -1;
    }
    ((age + lead) / tick + 0.5).floor() as i32
}

impl Drain {
    // A short-lived latch suggests the queue was hiding longer frames.
    // Increase the next observation time until a latch holds for 600 frames.
    fn observe(&mut self, age: f64, room: f64) {
        if self.active == 0 {
            return;
        }
        if room <= 0.0 {
            self.active = 0
        } else if age < 0.0 {
            self.standing = 0;
            self.held = self.held.saturating_add(1);
            if self.held == KEEP {
                self.backoff = 0
            }
        } else if self.held == 0 && self.standing != 0 {
            self.standing -= 1;
        } else {
            if self.held < KEEP && self.backoff < MAX_BACKOFF {
                self.backoff += 1
            }
            self.active = 0;
        }
    }

    fn request(&mut self, now: f64, tick: f64) -> i32 {
        let required = DRAIN_SECS * f64::from(1u32 << self.backoff.min(MAX_BACKOFF));
        let ticks = if self.early >= MIN_TAKES && now - self.early_since >= required {
            self.entries = self.entries.wrapping_add(1);
            self.active = 1;
            self.standing = self.min_woke as u32;
            self.held = 0;
            self.min_woke | REQUEST_LATCH
        } else if self.run >= MIN_TAKES && now - self.since >= DRAIN_SECS {
            nvn_link_drain_spare(self.min_age, tick)
        } else {
            0
        };
        if ticks < 1 {
            return 0;
        }
        self.run = 0;
        self.early = 0;
        self.drains = self.drains.wrapping_add(1);
        ticks
    }
}

// Track a standing queue separately from presents that could have been
// latched on the tick that woke them. A frame may qualify for only one run.
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_link_drain_next(
    state: *mut Drain,
    now: f64,
    age: f64,
    tick: f64,
    blocked: f64,
    ok: i32,
    lead: f64,
    gpu: f64,
    room: f64,
) -> i32 {
    let Some(d) = (unsafe { state.as_mut() }) else {
        return 0;
    };
    d.observe(age, room);
    let good = ok != 0 && blocked >= (0.15 * tick).max(MARGIN);
    let early = if good {
        nvn_link_latch_spare(age, lead, gpu, room, tick)
    } else {
        0
    };
    if !good || nvn_link_drain_spare(age, tick) < 1 {
        d.run = 0;
    } else {
        if d.run == 0 {
            d.since = now;
            d.min_age = age
        } else {
            d.min_age = d.min_age.min(age)
        }
        d.run = d.run.saturating_add(1);
    }
    if early < 1 {
        d.early = 0;
    } else {
        if d.early == 0 {
            d.early_since = now;
            d.min_woke = early
        } else {
            d.min_woke = d.min_woke.min(early)
        }
        d.early = d.early.saturating_add(1);
    }
    d.request(now, tick)
}
