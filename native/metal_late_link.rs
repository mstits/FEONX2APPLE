// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Screen pacing, ticket completion and display-link waits. The queue and
//! display callback still use their original pthread locks. A condition wait
//! temporarily releases its lock, so no borrow of a protected value spans a
//! wait. The host supplies a fixed table of addresses, never a snapshot.
use core::{
    ffi::{c_char, c_void},
    sync::atomic::{
        AtomicI32, AtomicU64,
        Ordering::{Relaxed, SeqCst},
    },
};

type Ptr = *mut c_void;
type Counter = *const AtomicU64;
type Flag = *const AtomicI32;
type Word = *mut u64;
type Int = *mut i32;
const FOREVER: u64 = u64::MAX;
const STALL: u64 = 100_000_000;
const RESCUE: u64 = 500_000_000;
const SILENT: u64 = 2_000_000_000;
const LATCH: i32 = 0x100;

#[repr(C)]
struct Shared {
    queue: Ptr,
    link: Ptr,
    discard: Flag,
    drain_req: Flag,
    rescue_mode: Flag,
    seen: Counter,
    recorded: Counter,
    shown: Counter,
    screen_n: Counter,
    screen_ns: Counter,
    screen_timeouts: Counter,
    blocked: Counter,
    drain_ns: Counter,
    drained: Counter,
    frame: Counter,
    silent: Int,
    depth: Int,
    waiter_end: Int,
    owns_layer: Int,
    inflight: Int,
    stall_red: Int,
    stall_logged: Int,
    request: Int,
    probe_pending: Int,
    silent_seen: Word,
    input: Word,
    read: Word,
    done: Word,
    tick: Word,
    started: Word,
    waiter: Word,
    tick_ns: Counter,
    probe_at: Word,
    probe_fail: Word,
    dropped: Word,
    stall_start: Word,
    stall_count: Word,
    stall_drop: Word,
    rescue_count: Word,
    back_at: Word,
    back_ns: Word,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Deadline {
    sec: i64,
    nsec: i64,
}

unsafe extern "C" {
    static feo_late_wait_state: Shared;
    fn feo_late_screen_on(ready: i32, period: f64) -> i32;
    fn feo_late_queue_wait(ns: u64);
    fn feo_late_deadline(ns: u64) -> Deadline;
    fn feo_late_expired(link: i32, deadline: Deadline) -> i32;
    fn feo_late_slow(hz: i32) -> i32;
    fn feo_late_watchdog() -> i32;
    fn feo_late_probe_ns() -> u64;
    fn feo_late_tick_period() -> f64;
    fn feo_late_ticket_stalled(ticket: u64) -> i32;
    fn feo_late_drop(ticket: u64);
    fn feo_late_clear_owe();
    fn feo_late_queue_wake();
    fn pthread_mutex_lock(mu: Ptr) -> i32;
    fn pthread_mutex_unlock(mu: Ptr) -> i32;
    fn dm_teardown_is_parking() -> i32;
    fn dm_focus_in_since() -> u64;
    fn dm_log(fmt: *const c_char, ...);
    fn mtl_link_active() -> i32;
    fn mtl_link_rate() -> i32;
    fn nvn_vsync_hz() -> i32;
    fn now_ns() -> u64;
}

struct Lock(Ptr);
impl Lock {
    unsafe fn take(mutex: Ptr) -> Self {
        unsafe { pthread_mutex_lock(mutex) };
        Self(mutex)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

impl Shared {
    fn stopped(&self) -> bool {
        unsafe { (*self.discard).load(SeqCst) != 0 || dm_teardown_is_parking() != 0 }
    }
    unsafe fn silent_screen(&self) -> bool {
        unsafe { *self.silent != 0 && (*self.seen).load(SeqCst) == *self.silent_seen }
    }
    unsafe fn caught_up(&self) -> bool {
        // Prefer the game's recorded frame number. The replay thread can be
        // several frames behind when acquisition is waiting on the screen.
        unsafe {
            let frame = (*self.recorded).load(SeqCst);
            let (want, have) = if frame != 0 {
                (frame, (*self.shown).load(SeqCst))
            } else {
                (*self.input, (*self.seen).load(SeqCst))
            };
            have >= want.saturating_sub(*self.depth as u64)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_screen_ready() -> i32 {
    unsafe {
        if feo_late_screen_on(1, 0.0) == 0 {
            return 1;
        }
        let st = &feo_late_wait_state;
        let _guard = Lock::take(st.queue);
        i32::from(st.silent_screen() || st.caught_up())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_screen_wait_timeout(
    period: f64,
    timeout: u64,
    waited: *mut u64,
) -> i32 {
    static WARNINGS: AtomicU64 = AtomicU64::new(0);
    unsafe {
        if !waited.is_null() {
            waited.write(0);
        }
        if feo_late_screen_on(0, period) == 0 {
            return 1;
        }
        let period = if period > 0.0 { period } else { 1.0 / 60.0 };
        let start = now_ns();
        let st = &feo_late_wait_state;
        let guard = Lock::take(st.queue);
        if st.silent_screen() {
            return 1;
        }
        let limit = (2.0 * period * 1e9) as u64;
        let stop = start.saturating_add(timeout.min(limit));
        let mut blocked = false;
        let (ok, silence) = loop {
            if st.caught_up() || st.stopped() {
                *st.silent = 0;
                break (1, None);
            }
            let now = now_ns();
            if now >= stop {
                // An earlier caller deadline cannot declare the screen silent.
                if timeout < limit {
                    break (0, None);
                }
                *st.silent = 1;
                *st.silent_seen = (*st.seen).load(SeqCst);
                break (1, Some((*st.input, *st.silent_seen)));
            }
            *st.silent = 0;
            blocked = true;
            feo_late_queue_wait(stop - now);
        };
        drop(guard);
        let elapsed = now_ns().wrapping_sub(start);
        if blocked {
            (*st.screen_n).fetch_add(1, SeqCst);
            (*st.screen_ns).fetch_add(elapsed, SeqCst);
            if !waited.is_null() {
                waited.write(elapsed);
            }
        }
        if let Some((input, seen)) = silence {
            (*st.screen_timeouts).fetch_add(1, SeqCst);
            if WARNINGS.fetch_add(1, Relaxed) < 3 {
                dm_log(c"[dm] [nvn-mtl] present: the screen reported no frame for %.0f ms while %llu presents wait (newest seen %llu); the acquire stops waiting for the screen until it reports again".as_ptr(),2.0*period*1e3,input,seen);
            }
        }
        ok
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_screen_wait(period: f64) -> u64 {
    let mut dt = 0;
    unsafe { mtl_present_screen_wait_timeout(period, FOREVER, &mut dt) };
    dt
}

// Called with the present queue locked. Drop only unread tickets, then wait
// for any earlier handoff before advancing the completion high-water mark.
unsafe fn drop_tickets(s: &Shared, ticket: u64, now: u64, last: u64, probe: u64) {
    unsafe {
        let count = ticket - *s.read;
        for k in *s.read + 1..=ticket {
            feo_late_drop(k);
        }
        *s.dropped = (*s.dropped).wrapping_add(count);
        *s.read = ticket;
        feo_late_clear_owe();
        while *s.inflight != 0 && !s.stopped() {
            feo_late_queue_wait(FOREVER);
        }
        *s.done = (*s.done).max(ticket);
        feo_late_queue_wake();
        if *s.stall_start == 0 {
            *s.stall_start = if last != 0 { last } else { now };
            *s.stall_drop = 0;
            *s.stall_red = 0;
            *s.stall_logged = 0;
            *s.stall_count = (*s.stall_count).wrapping_add(1);
        }
        *s.stall_drop = (*s.stall_drop).wrapping_add(count);
        let active = feo_late_watchdog() != 0;
        let since = dm_focus_in_since();
        if !active {
            return;
        }
        let elapsed = now.saturating_sub((*s.stall_start).max(since));
        let age = now.saturating_sub((*s.probe_at).max(since));
        let failed = *s.probe_at != 0 && age >= probe;
        if *s.stall_logged == 0 && elapsed >= STALL {
            *s.stall_logged = 1;
            dm_log(c"[dm] [nvn-mtl] display link silent for %.0f ms (active): dropping %llu queued frames not yet displayed, the game continues (stall #%llu; back to normal when the link returns)".as_ptr(),elapsed as f64/1e6,count,*s.stall_count);
        }
        if (*s.rescue_mode).load(SeqCst) == 0 && *s.request != 0 && (failed || elapsed >= RESCUE) {
            (*s.rescue_mode).store(*s.request, SeqCst);
            *s.rescue_count = (*s.rescue_count).wrapping_add(1);
            *s.back_at = now.wrapping_add(*s.back_ns);
            if failed {
                *s.probe_fail = (*s.probe_fail).wrapping_add(1);
                dm_log(c"[dm] [nvn-mtl] display link tried again and silent for %.0f ms: the present thread takes drawables again (rescue #%llu, %llu tries failed), the link is tried again in %.0f s".as_ptr(),age as f64/1e6,*s.rescue_count,*s.probe_fail,*s.back_ns as f64/1e9);
            } else {
                dm_log(c"[dm] [nvn-mtl] display link silent for %.0f ms while active: the present thread takes drawables itself (rescue #%llu), the link is tried again in %.0f s".as_ptr(),elapsed as f64/1e6,*s.rescue_count,*s.back_ns as f64/1e9);
            }
            *s.probe_pending = 0;
            *s.probe_at = 0;
            *s.back_ns = if *s.back_ns < 30_000_000_000 {
                *s.back_ns * 2
            } else {
                60_000_000_000
            };
        }
        if *s.stall_red == 0 && elapsed >= SILENT {
            *s.stall_red = 1;
            dm_log(c"[dm] [nvn-mtl] [RED] display link silent for %.1f s while active; presenting relies entirely on fallback frame drops, the picture is frozen".as_ptr(),elapsed as f64/1e9);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_wait_ticket(ticket: u64, timeout: u64, taken: i32) -> i32 {
    unsafe {
        let deadline = if timeout == FOREVER {
            FOREVER
        } else {
            now_ns().saturating_add(timeout)
        };
        let s = &feo_late_wait_state;
        let _guard = Lock::take(s.queue);
        while *s.done < ticket && !s.stopped() {
            if taken != 0 && *s.read >= ticket {
                break;
            }
            let mut left = FOREVER;
            if deadline != FOREVER {
                let now = now_ns();
                if now >= deadline {
                    return 0;
                }
                left = deadline - now;
            }
            if *s.owns_layer == 0 || *s.read >= ticket {
                feo_late_queue_wait(left);
                continue;
            }
            let probe = feo_late_probe_ns();
            let mut delay = STALL;
            if *s.probe_at != 0 && feo_late_watchdog() != 0 {
                let now = now_ns();
                let since = (*s.probe_at).max(dm_focus_in_since());
                delay = delay.min(probe.saturating_sub(now.saturating_sub(since)));
            }
            if *s.stall_start == 0 && left < delay {
                if feo_late_ticket_stalled(ticket) == 0 {
                    feo_late_queue_wait(left);
                    continue;
                }
                delay = 0;
            }
            let ts = feo_late_deadline(delay);
            if *s.stall_start == 0
                && delay != 0
                && (feo_late_expired(0, ts) == 0 || *s.done >= ticket)
            {
                continue;
            }
            let now = now_ns();
            let last = (*s.tick_ns).load(Relaxed);
            if deadline != FOREVER {
                left = deadline.saturating_sub(now);
            }
            if *s.read >= ticket {
                continue;
            }
            let active = feo_late_watchdog() != 0;
            let age = now.saturating_sub((*s.probe_at).max(dm_focus_in_since()));
            let failed = active && *s.probe_at != 0 && age >= probe;
            if !failed && now.saturating_sub(last) < STALL {
                if left == 0 {
                    return 0;
                }
                feo_late_queue_wait(left.min(if delay == 0 { STALL } else { delay }));
                continue;
            }
            if deadline != FOREVER && *s.inflight != 0 {
                if left == 0 {
                    return 0;
                }
                feo_late_queue_wait(left);
                continue;
            }
            drop_tickets(s, ticket, now, last, probe);
        }
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_wait_timeout(ticket: u64, timeout: u64) -> i32 {
    unsafe { feo_late_wait_ticket(ticket, timeout, 0) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_wait(ticket: u64) {
    unsafe { feo_late_wait_ticket(ticket, FOREVER, 0) };
}

fn frame_ticks(vsyncs: i32) -> Option<i32> {
    let n = vsyncs.max(1);
    unsafe {
        if mtl_link_active() == 0 || feo_late_slow(60 / n) != 0 {
            return None;
        }
        Some(match mtl_link_rate() {
            30 => n / 2 + n % 2,
            120 => n.saturating_mul(2),
            _ => n,
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_ready_ticks(ticks: i32) -> i32 {
    unsafe {
        if mtl_link_active() == 0 {
            return 1;
        }
        let s = &feo_late_wait_state;
        let _guard = Lock::take(s.link);
        i32::from(*s.tick >= (*s.started).wrapping_add(ticks.max(1) as u64))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_ready_tick(vsyncs: i32) -> i32 {
    frame_ticks(vsyncs).map_or(1, |n| unsafe { mtl_link_ready_ticks(n) })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_wait_tick(vsyncs: i32, timeout: u64) -> i32 {
    frame_ticks(vsyncs).map_or(0, |n| unsafe { mtl_link_wait_ticks(n, timeout) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_wait_ticks(ticks: i32, timeout: u64) -> i32 {
    unsafe {
        if mtl_link_active() == 0 {
            return 0;
        }
        let s = &feo_late_wait_state;
        let step = ticks.max(1) as u64;
        let req = (*s.drain_req).swap(0, SeqCst);
        let drain = req & (LATCH - 1);
        let guard = Lock::take(s.link);
        if *s.tick >= (*s.started).wrapping_add(step) {
            *s.started = *s.tick;
            drop(guard);
            (*s.blocked).store(0, SeqCst);
            return 1;
        }
        let start = now_ns();
        let deadline = feo_late_deadline(timeout);
        *s.waiter = if drain > 0 {
            0
        } else {
            (*s.started).wrapping_add(step)
        };
        let mut failed = false;
        while *s.tick < (*s.started).wrapping_add(step) && !s.stopped() {
            if feo_late_expired(1, deadline) != 0 {
                failed = true;
                break;
            }
        }
        *s.waiter = 0;
        if failed || s.stopped() {
            drop(guard);
            (*s.blocked).store(0, SeqCst);
            return 0;
        }
        let end = now_ns();
        (*s.blocked).store(end.wrapping_sub(start), SeqCst);
        let mut elapsed = 0;
        if drain > 0 {
            let until = (*s.tick).wrapping_add(drain as u64);
            let period = feo_late_tick_period();
            let span = drain as f64 * 2.0 * if period > 0.0 { period } else { 1.0 / 60.0 };
            let limit = feo_late_deadline((span.max(2.0 / 60.0) * 1e9) as u64);
            if req & LATCH != 0 {
                *s.waiter = until;
                *s.waiter_end = 1;
            }
            while *s.tick < until && !s.stopped() {
                if feo_late_expired(1, limit) != 0 {
                    break;
                }
            }
            *s.waiter = 0;
            *s.waiter_end = 0;
            elapsed = now_ns().wrapping_sub(end);
        }
        *s.started = *s.tick;
        drop(guard);
        if drain > 0 {
            (*s.drain_ns).fetch_add(elapsed, SeqCst);
            let n = (*s.drained).fetch_add(1, SeqCst).wrapping_add(1);
            if n <= 20 {
                let plural = if drain == 1 { c"" } else { c"s" };
                let suffix = if n == 20 {
                    c"; further drains only counted"
                } else {
                    c""
                };
                dm_log(c"[dm] [nvn-mtl] display link: frames stood in the present queue while the game kept up, the acquire waited %d more tick%s (%.1f ms) to let them out (drain #%llu, frame %llu%s)".as_ptr(),drain,plural.as_ptr(),elapsed as f64/1e6,n,(*s.frame).load(SeqCst),suffix.as_ptr());
            }
        }
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_drain_take_ns() -> u64 {
    unsafe { (*feo_late_wait_state.drain_ns).swap(0, SeqCst) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_wait_vsync(seen: *mut u64, timeout: u64) -> i32 {
    unsafe {
        let hz = nvn_vsync_hz();
        if mtl_link_active() == 0 || mtl_link_rate() == 30 || feo_late_slow(hz) != 0 {
            return 0;
        }
        let step = if mtl_link_rate() == 120 && hz != 120 {
            2
        } else {
            1
        };
        let s = &feo_late_wait_state;
        let _guard = Lock::take(s.link);
        if *seen > *s.tick || *s.tick > (*seen).wrapping_add(4 * step) {
            *seen = *s.tick;
        }
        let deadline = feo_late_deadline(timeout);
        while *s.tick < (*seen).wrapping_add(step) && !s.stopped() {
            if feo_late_expired(1, deadline) != 0 {
                return 0;
            }
        }
        if s.stopped() {
            return 0;
        }
        *seen = (*seen).wrapping_add(step);
        1
    }
}
