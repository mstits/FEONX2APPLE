// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// GPU clock keeper policy for the Metal present path. Periods are seconds,
// GPU samples are milliseconds, and the host supplies nanosecond timestamps.
// metal_m8_snap drives this state from the host clock and thermal signals.

const SETTLE: u32 = 30;
const SECOND: u64 = 1_000_000_000;
const HOLD_NS: u64 = 4 * SECOND;
const PROBE_NS: u64 = 4 * SECOND;
const COOL_NS: u64 = 8 * SECOND;
const TRIES: i32 = 4;
const LIGHT_NS: u64 = 3 * SECOND;
pub(crate) const RELAPSE_NS: u64 = 10 * SECOND;
pub(crate) const ARMED_NS: u64 = 60 * SECOND;
pub(crate) const SUSTAIN_TRIES: i32 = 2;
const SUSTAIN_COOL_NS: u64 = 60 * SECOND;

// The host inspects the state directly and switches on the event returned by step.
const IDLE: i32 = 0;
pub(crate) const PROBE: i32 = 1;
const COOL: i32 = 2;
pub(crate) const DONE: i32 = 3;
pub(crate) const SUSTAIN: i32 = 4;

#[repr(i32)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    None,
    Start,
    Won,
    Lost,
    Stopped,
    Scripted,
    Sustain,
    SustainEnd,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct Keeper {
    p_min: f64,
    p_cap: f64,
    pub(crate) period: f64,
    run: f64,
    run_n: u32,
    t_short: u64,
    short_n: u32,
    pub(crate) state: i32,
    pub(crate) cap_raised: i32,
    losses: i32,
    pub(crate) t_state: u64,
    cool_ns: u64,
    pub(crate) probes: u32,
    pub(crate) won: u32,
    pub(crate) lost: u32,
    pub(crate) sustain: i32,
    t_light: u64,
    pub(crate) sustains: u32,
    pub(crate) armed: i32,
    t_won: u64,
    t_armed: u64,
    fails: i32,
    pub(crate) t_block: u64,
    pub(crate) block_ns: u64,
    pub(crate) relapses: u32,
    pub(crate) relapse_s: f64,
    lapsed: i32,
    pub(crate) rearms: u32,
}

const _: () = {
    use core::mem::offset_of;
    assert!(size_of::<Keeper>() == 176 && align_of::<Keeper>() == 8);
    assert!(offset_of!(Keeper, state) == 52 && offset_of!(Keeper, sustain) == 92);
    assert!(offset_of!(Keeper, t_block) == 136 && offset_of!(Keeper, rearms) == 172);
};

fn backoff(current: u64, initial: u64) -> u64 {
    if current == 0 {
        initial
    } else {
        current.wrapping_mul(2)
    }
}

impl Keeper {
    pub(crate) fn minimum(&self) -> f64 {
        // A cap alone cannot establish a baseline before the first steady run.
        if self.p_min > 0.0 && self.p_cap > self.p_min {
            self.p_cap
        } else {
            self.p_min
        }
    }

    pub(crate) fn longer(&self) -> bool {
        let min = self.minimum();
        min > 0.0 && self.period > min * 1.5
    }

    pub(crate) fn scripted(&self) -> bool {
        let min = self.minimum();
        min > 0.0 && self.period >= min * 2.5
    }

    pub(crate) fn spin(&self) -> bool {
        matches!(self.state, PROBE | SUSTAIN)
    }

    pub(crate) fn cap(&mut self, period: f64) {
        let old = self.minimum();
        self.p_cap = if period > 0.0 { period } else { 0.0 };
        let new = self.minimum();
        if new > old * 1.01 {
            if self.spin() {
                self.cap_raised = 1;
            }
            self.t_won = 0;
            self.t_light = 0;
            self.armed = 0;
            self.lapsed = 0;
        } else if new < old * 0.99 {
            self.cap_raised = 0;
        }
    }

    fn try_clear(&mut self, now: u64) {
        // A brief return to the short period or a long pause with few presents
        // leaves the loss count and cooldown intact.
        if self.short_n >= SETTLE && now.saturating_sub(self.t_short) >= HOLD_NS {
            self.losses = 0;
            self.cool_ns = 0;
            if matches!(self.state, COOL | DONE) {
                self.state = IDLE;
            }
        }
    }

    pub(crate) fn present(&mut self, period: f64, now: u64) {
        if period <= 0.0 || period.is_nan() {
            return;
        }
        self.period = period;
        if self.run > 0.0 && period > self.run * 0.99 && period < self.run * 1.01 {
            self.run_n = self.run_n.saturating_add(1);
        } else {
            self.run = period;
            self.run_n = 1;
        }
        if self.run_n >= SETTLE
            && (self.p_min <= 0.0 || self.p_min.is_nan() || self.run < self.p_min * 0.99)
        {
            self.p_min = self.run;
        }
        if self.longer() {
            self.short_n = 0;
        } else if self.minimum() > 0.0 {
            if self.short_n == 0 {
                self.t_short = now;
            }
            self.short_n = self.short_n.saturating_add(1);
            self.try_clear(now);
        }
    }

    fn sustain_start(&mut self, now: u64) {
        self.state = SUSTAIN;
        self.t_state = now;
        self.t_light = 0;
        self.t_armed = now;
        self.sustains = self.sustains.wrapping_add(1);
    }

    fn sustain_end(&mut self, now: u64) -> Event {
        self.state = IDLE;
        self.t_armed = now;
        Event::SustainEnd
    }

    fn at_short_hold(&mut self, now: u64, gpu_ms: f64, allowed: bool) -> Event {
        if self.state == PROBE {
            self.won = self.won.wrapping_add(1);
            self.state = IDLE;
            // A lapsed arming remembers the earlier relapse across a quiet scene.
            if self.sustain != 0
                && allowed
                && self.lapsed != 0
                && self.armed == 0
                && now >= self.t_block
            {
                self.armed = 1;
                self.lapsed = 0;
                self.rearms = self.rearms.wrapping_add(1);
            }
            if self.sustain != 0 && allowed && self.armed != 0 {
                self.t_won = 0;
                self.sustain_start(now);
            } else {
                self.t_won = now.max(1);
            }
            self.try_clear(now);
            return Event::Won;
        }
        self.try_clear(now);
        if self.sustain == 0 || self.armed == 0 {
            return Event::None;
        }
        match self.state {
            SUSTAIN => {
                if !allowed {
                    return self.sustain_end(now);
                }
                if gpu_ms < 0.0 || gpu_ms >= 0.4 * self.minimum() * 1e3 {
                    self.t_light = 0;
                } else if self.t_light == 0 {
                    self.t_light = now.max(1);
                } else if now.saturating_sub(self.t_light) >= LIGHT_NS {
                    self.fails = 0;
                    self.block_ns = 0;
                    return self.sustain_end(now);
                }
            }
            IDLE => {
                if now.saturating_sub(self.t_armed) >= ARMED_NS {
                    self.armed = 0;
                    self.lapsed = 1;
                } else if allowed && gpu_ms > 0.6 * self.minimum() * 1e3 {
                    self.sustain_start(now);
                    return Event::Sustain;
                }
            }
            _ => {}
        }
        Event::None
    }

    fn sustain_fallback(&mut self, now: u64) -> Event {
        // A scripted hold ends sustain without changing consecutive failures.
        if !self.scripted() {
            if now >= self.t_state && now - self.t_state < RELAPSE_NS {
                self.fails = self.fails.saturating_add(1);
                if self.fails >= SUSTAIN_TRIES {
                    self.armed = 0;
                    self.lapsed = 0;
                    self.fails = 0;
                    self.block_ns = backoff(self.block_ns, SUSTAIN_COOL_NS);
                    self.t_block = now.wrapping_add(self.block_ns);
                }
            } else {
                self.fails = 0;
            }
        }
        self.t_won = 0;
        self.sustain_end(now)
    }

    pub(crate) fn step(&mut self, now: u64, gpu_ms: f64, allowed: bool) -> Event {
        // A slower cap can make a running probe appear successful. Consume the
        // cap change before attributing any transition to GPU load.
        if core::mem::take(&mut self.cap_raised) != 0 {
            match self.state {
                PROBE => {
                    self.state = IDLE;
                    return Event::Stopped;
                }
                SUSTAIN => return self.sustain_end(now),
                _ => {}
            }
        }
        if !self.longer() {
            return self.at_short_hold(now, gpu_ms, allowed);
        }
        if self.state == SUSTAIN {
            return self.sustain_fallback(now);
        }

        // Only the first return to a longer interval after a win can arm
        // sustain. The caller may still prevent the next probe from starting.
        let busy = !self.scripted() && gpu_ms > 0.6 * self.minimum() * 1e3;
        let won = core::mem::take(&mut self.t_won);
        if won != 0
            && self.sustain != 0
            && self.armed == 0
            && busy
            && now >= won
            && now - won < RELAPSE_NS
            && now >= self.t_block
        {
            self.armed = 1;
            self.lapsed = 0;
            self.t_armed = now;
            self.relapses = self.relapses.wrapping_add(1);
            self.relapse_s = (now - won) as f64 / 1e9;
        }
        match self.state {
            IDLE if allowed && busy => {
                self.state = PROBE;
                self.t_state = now;
                self.probes = self.probes.wrapping_add(1);
                Event::Start
            }
            PROBE if !allowed => {
                self.state = IDLE;
                Event::Stopped
            }
            PROBE if self.scripted() => {
                self.state = IDLE;
                Event::Scripted
            }
            PROBE if now.saturating_sub(self.t_state) >= PROBE_NS => {
                self.lost = self.lost.wrapping_add(1);
                self.losses = self.losses.saturating_add(1);
                self.t_state = now;
                self.cool_ns = backoff(self.cool_ns, COOL_NS);
                self.state = if self.losses >= TRIES { DONE } else { COOL };
                Event::Lost
            }
            COOL if now >= self.t_state && now - self.t_state >= self.cool_ns => {
                self.state = IDLE;
                Event::None
            }
            _ => Event::None,
        }
    }
}

// Option<&T> and Option<&mut T> use the nullable C pointer ABI. The host
// serializes mutations under its mutex and reads either there or from a snapshot.
#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_min(k: Option<&Keeper>) -> f64 {
    k.map_or(0.0, Keeper::minimum)
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_longer(k: Option<&Keeper>) -> i32 {
    i32::from(k.is_some_and(Keeper::longer))
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_scripted(k: Option<&Keeper>) -> i32 {
    i32::from(k.is_some_and(Keeper::scripted))
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_spin(k: Option<&Keeper>) -> i32 {
    i32::from(k.is_some_and(Keeper::spin))
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_sustain_start(k: Option<&mut Keeper>, now: u64) {
    if let Some(k) = k {
        k.sustain_start(now);
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_sustain_end(k: Option<&mut Keeper>, now: u64) {
    if let Some(k) = k {
        k.sustain_end(now);
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_cap(k: Option<&mut Keeper>, period: f64) {
    if let Some(k) = k {
        k.cap(period);
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_try_clear(k: Option<&mut Keeper>, now: u64) {
    if let Some(k) = k {
        k.try_clear(now);
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_period(k: Option<&mut Keeper>, period: f64, now: u64) {
    if let Some(k) = k {
        k.present(period, now);
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_gpu_keep_step(
    k: Option<&mut Keeper>,
    now: u64,
    gpu_ms: f64,
    allowed: i32,
) -> i32 {
    k.map_or(Event::None, |k| k.step(now, gpu_ms, allowed != 0)) as i32
}
