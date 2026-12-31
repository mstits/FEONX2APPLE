// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Guest yields, clock and event polling, and short lock waits.
//! A thread owns its run history and lock cache. Diagnostics read only the
//! atomic counters and site. Never borrow a whole Thread across a wait.
use super::*;
use core::ffi::CStr;

const DEFAULT_CAP: u64 = 250_000;
const DEFAULT_START: u64 = 2_000_000;
const SPIN_GAP_NS: u64 = 20_000;
const CLOCK_MARGIN: u64 = 150_000;
const CLOCK_TOLERANCE: u64 = 250_000;

// Written once by svc_thread_main_init before guest threads are started.
// Keep the defaults for hosts that do not run the full initialization.
static BO_CAP: AtomicU64 = AtomicU64::new(DEFAULT_CAP);
static BO_START: AtomicU64 = AtomicU64::new(DEFAULT_START);
static YIELD_PRI: AtomicI32 = AtomicI32::new(1);
static YIELD_CLOCK: AtomicI32 = AtomicI32::new(2);
static SPIN_ON: AtomicI32 = AtomicI32::new(1);
static SPIN_POLL_NS: AtomicU64 = AtomicU64::new(DEFAULT_START);
static LOCK_SPIN_NS: AtomicU64 = AtomicU64::new(20_000);
static LOCK_SPIN_AB: AtomicI32 = AtomicI32::new(0);
static MAIN_YIELD_N: AtomicU64 = AtomicU64::new(0);
static MAIN_YIELD_NS: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    fn mtl_sw_mode(name: Text, default: i32) -> i32;
    fn mtl_sw_on(mode: i32) -> i32;
    fn strtoull(value: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn thread_switch(thread: u32, option: i32, ms: u32) -> i32;
    fn dm_detclock_enabled() -> i32;
    fn pthread_cond_timedwait_relative_np(cv: Ptr, mutex: Ptr, ts: *const [i64; 2]) -> i32;
}

// Each counter has one writer. A relaxed load/store avoids a contended RMW.
#[inline]
fn count(counter: &AtomicU64) {
    counter.store(counter.load(Relaxed).wrapping_add(1), Relaxed);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_main_yield_stats(n: *mut u64, ns: *mut u64) {
    unsafe {
        n.write(MAIN_YIELD_N.load(Relaxed));
        ns.write(MAIN_YIELD_NS.load(Relaxed));
    }
}

// Only called at startup, while the host environment is stable.
unsafe fn setting(name: &CStr) -> &CStr {
    unsafe {
        let value = getenv(name.as_ptr());
        if value.is_null() {
            c""
        } else {
            CStr::from_ptr(value)
        }
    }
}

// Keep the parser independent of errno and reject negative zero as well.
// C isspace also accepts a vertical tab.
fn micros(text: &str) -> Option<u64> {
    let us = text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
    let ns = us.parse::<u64>().ok()?.checked_mul(1000)?;
    (ns <= i64::MAX as u64).then_some(ns)
}

fn backoff_setting(value: &CStr) -> Option<(u64, u64)> {
    let text = value.to_str().ok()?;
    match text.split_once(':') {
        Some((cap, start)) => Some((micros(cap)?, micros(start)?)),
        None => Some((micros(text)?, DEFAULT_START)),
    }
}

pub(super) unsafe fn yield_spin_init() {
    unsafe {
        let value = setting(c"DM_YIELD_BACKOFF");
        let (cap, start) = if value.is_empty() {
            (DEFAULT_CAP, DEFAULT_START)
        } else if let Some((cap, start)) = backoff_setting(value) {
            if cap == 0 {
                dm_log(c"[dm] DM_YIELD_BACKOFF=0: no back-off on repeated yields (plain sched_yield spin)".as_ptr());
            } else {
                dm_log(c"[dm] DM_YIELD_BACKOFF: back off after %lld µs of repeated yields, sleeping at most %lld µs at a time".as_ptr(), (start/1000) as i64, (cap/1000) as i64);
            }
            (cap, start)
        } else {
            dm_log(
                c"[dm] DM_YIELD_BACKOFF: invalid value; using default 250:2000 microseconds"
                    .as_ptr(),
            );
            (DEFAULT_CAP, DEFAULT_START)
        };
        BO_CAP.store(cap, Relaxed);
        BO_START.store(start, Relaxed);

        let value = setting(c"DM_YIELD_PRI");
        let pri = if value.to_bytes().starts_with(b"ab") {
            mtl_sw_mode(c"DM_YIELD_PRI".as_ptr(), 0)
        } else {
            i32::from(value.is_empty() || atoi(value.as_ptr()) != 0)
        };
        YIELD_PRI.store(pri, Relaxed);
        if pri >= 2 {
            dm_log(
                c"[dm] DM_YIELD_PRI=%s: guest yields alternate with the DM_AB phases".as_ptr(),
                value.as_ptr(),
            );
        } else if pri == 0 {
            dm_log(c"[dm] DM_YIELD_PRI=0: guest yields are sched_yield, which lowers the thread's priority for up to a scheduler quantum when the core is wanted".as_ptr());
        }
        let value = setting(c"DM_YIELD_CLOCK");
        let clock = if value.is_empty() {
            2
        } else {
            atoi(value.as_ptr())
        };
        YIELD_CLOCK.store(clock, Relaxed);
        if clock != 2 {
            let label = if clock != 0 {
                c"back off from their start, with no sleep to a predicted end"
            } else {
                c"back off after the start, as other yields"
            };
            dm_log(
                c"[dm] DM_YIELD_CLOCK=%d: yield loops that read the clock %s".as_ptr(),
                clock,
                label.as_ptr(),
            );
        }
        let value = setting(c"DM_SPIN");
        let poll = setting(c"DM_SPIN_POLL");
        let ns = if poll.is_empty() {
            DEFAULT_START
        } else {
            strtoull(poll.as_ptr(), core::ptr::null_mut(), 10).wrapping_mul(1000)
        };
        let on = value.is_empty() || atoi(value.as_ptr()) != 0;
        SPIN_ON.store(i32::from(on), Relaxed);
        SPIN_POLL_NS.store(ns, Relaxed);
        if !on {
            dm_log(c"[dm] DM_SPIN=0: spin waits do not yield or sleep".as_ptr());
        } else if !poll.is_empty() {
            dm_log(
                c"[dm] DM_SPIN_POLL: spin waits poll for %llu µs, then yield".as_ptr(),
                ns / 1000,
            );
        }
    }
}

pub(super) unsafe fn lock_spin_init() {
    unsafe {
        let value = setting(c"DM_LOCK_SPIN");
        let mut ns = 20_000;
        let mut ab = 0;
        let mut custom = false;
        if value.to_bytes().starts_with(b"ab") {
            let mode = mtl_sw_mode(c"DM_LOCK_SPIN".as_ptr(), 0);
            if mode >= 2 {
                ab = mode;
            } else if mode == 0 {
                ns = 0;
            }
        } else if !value.is_empty() {
            if let Some(v) = value.to_str().ok().and_then(micros) {
                ns = v;
                custom = true;
            } else {
                dm_log(c"[dm] DM_LOCK_SPIN: invalid value; using default 20 microseconds".as_ptr());
            }
        }
        LOCK_SPIN_NS.store(ns, Relaxed);
        LOCK_SPIN_AB.store(ab, Relaxed);
        if ab != 0 {
            dm_log(c"[dm] DM_LOCK_SPIN=%s: contended lock polling alternates with the DM_AB phases (%llu µs)".as_ptr(), value.as_ptr(), ns/1000);
        } else if ns == 0 {
            dm_log(
                c"[dm] DM_LOCK_SPIN=0: a contended lock is waited for asleep from the start"
                    .as_ptr(),
            );
        } else if custom {
            dm_log(
                c"[dm] DM_LOCK_SPIN: a contended lock is polled for up to %llu µs before the wait"
                    .as_ptr(),
                ns / 1000,
            );
        }
    }
}

// The caller holds G. Remember eligibility per owner until the thread epoch
// changes. Same-core handoffs and QoS loans always use the blocking path.
pub(super) unsafe fn lock_spin_note(t: T, o: T, owner: u32) {
    unsafe {
        let index = (owner & 7) as usize;
        let mask = (*t).mask.load(Relaxed);
        let handoff = (*t).prio < (*o).prio
            && mask == 1u64.wrapping_shl((*o).core.load(Relaxed) as u32)
            && (*o).mask.load(Relaxed) & !mask == 0;
        let lend = QOS_MAP != 0 && qos((*t).prio) > qos((*o).prio);
        let epoch = THR_EPOCH.load(Relaxed);
        let pair = &mut (*t).lspin[index];
        let found = pair.iter().position(|entry| entry.owner == owner);
        if handoff || lend || CORE_PREEMPT != 0 || t == o || (*o).exited != 0 {
            if let Some(i) = found {
                pair[i].owner = 0;
            }
            return;
        }
        let slot = found
            .or_else(|| pair.iter().position(|e| e.owner == 0 || e.epoch != epoch))
            .unwrap_or_else(|| {
                let next = &mut (*t).lspin_next[index];
                let i = *next & 1;
                *next ^= 1;
                usize::from(i)
            });
        if pair[slot].owner != owner || pair[slot].epoch != epoch {
            pair[slot] = Lspin {
                owner,
                epoch,
                lost: 0,
                skip: 0,
            };
        }
    }
}

// Read the clock only once per sixteen passes. The first batch usually
// catches an unlock without touching the clock.
unsafe fn lock_spin(addr: u64, want: u32, limit: u64) -> bool {
    let mut start = 0;
    loop {
        for _ in 0..16 {
            if unsafe { ld32(addr) } != want {
                return true;
            }
            core::hint::spin_loop();
        }
        let now = unsafe { now_ns() };
        if start == 0 {
            start = now;
        } else if now.wrapping_sub(start) >= limit {
            return false;
        }
    }
}

pub(super) unsafe fn try_spin(t: T, addr: u64, owner: u32) -> bool {
    let limit = LOCK_SPIN_NS.load(Relaxed);
    if owner == 0 || limit == 0 {
        return false;
    }
    unsafe {
        let pair = &mut (*t).lspin[(owner & 7) as usize];
        let Some(entry) = pair.iter_mut().find(|e| e.owner == owner) else {
            return false;
        };
        let ab = LOCK_SPIN_AB.load(Relaxed);
        if entry.epoch != THR_EPOCH.load(Acquire) || (ab != 0 && mtl_sw_on(ab) == 0) {
            return false;
        }
        if entry.skip != 0 {
            entry.skip -= 1;
        } else if lock_spin(addr, owner | WAITERS_BIT, limit) {
            entry.lost = 0;
            count(&(*t).nlspin);
            return true;
        } else {
            count(&(*t).nlspin_lost);
            entry.lost += 1;
            if entry.lost >= 2 {
                entry.lost = 0;
                entry.skip = 8;
            }
        }
        false
    }
}

pub(super) fn yield_backoff_cap() -> u64 {
    BO_CAP.load(Relaxed)
}

fn backoff_ns(run: u64, clock: bool) -> u64 {
    if !clock && run < BO_START.load(Relaxed) {
        return 0;
    }
    (run / 8).max(10_000).min(yield_backoff_cap())
}

fn sleep_ns(ns: u64) {
    let ts = [(ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64];
    unsafe {
        nanosleep(&ts, null_mut());
    }
}

// Darwin timers allow slack. Close most of the gap each time and avoid
// spinning during the last few microseconds of longer sleeps.
fn sleep_precise(deadline: u64) {
    for _ in 0..16 {
        if TEARDOWN_PARK.load(SeqCst) != 0 {
            return;
        }
        let now = unsafe { now_ns() };
        if now.wrapping_add(20_000) >= deadline {
            return;
        }
        let rem = deadline.wrapping_sub(now);
        sleep_ns(if rem < 100_000 { rem } else { rem - rem / 4 });
    }
}

unsafe fn backoff_sleep(me: T, ns: u64) {
    unsafe {
        count(&(*me).nbackoff);
        (*me).sleeping.store(1, SeqCst);
        sleep_ns(ns);
        (*me).sleeping.store(0, SeqCst);
    }
}

// Only YieldToAnyThread temporarily depresses the caller's priority.
// SWITCH_OPTION_NONE = 0, SWITCH_OPTION_DEPRESS = 1 for at most 1 ms.
fn yield_cpu(any: bool) {
    unsafe {
        let pri = YIELD_PRI.load(Relaxed);
        if pri == 0 || (pri >= 2 && mtl_sw_on(pri) == 0) {
            sched_yield();
        } else {
            thread_switch(0, i32::from(any), u32::from(any));
        }
    }
}

unsafe fn yield_for(me: T, run: u64, clock: bool, any: bool) {
    let delay = backoff_ns(run, clock);
    if delay == 0 {
        yield_cpu(any);
    } else {
        unsafe { backoff_sleep(me, delay) };
    }
}

#[inline]
pub(super) fn fnv_mix(sig: u64, value: u64) -> u64 {
    (sig ^ value).wrapping_mul(0x100000001b3)
}

const FNV_OFFSET: u64 = 0xcbf29ce484222325;

// x19-x28 are callee-saved and distinguish progressing work from a poll.
unsafe fn yield_sig(regs: *const u64) -> u64 {
    let mut sig = FNV_OFFSET;
    for i in 19..=28 {
        sig = fnv_mix(sig, unsafe { *regs.add(i) });
    }
    sig
}

// Timing the yield itself can leave a live tick value in one of the
// registers. Keep a second history with the four recent ticks masked.
unsafe fn yield_sig_ticks(regs: *const u64) -> (u64, bool) {
    unsafe {
        let ticks = *tlv!("dm_clock_ticks", [u64; 4]);
        let mut sig = FNV_OFFSET;
        let mut masked = false;
        for i in 19..=28 {
            let mut v = *regs.add(i);
            if v != 0 && ticks.contains(&v) {
                masked = true;
                v = 0x5449434b5449434b;
            }
            sig = fnv_mix(sig, v);
        }
        (sig, masked)
    }
}

// Distinct signatures in most-recently-used order. A repeated signature
// moves to the front without evicting the loop's other yield sites.
fn remember(entries: &mut [u64], count: &mut u8, same: bool, sig: u64) -> bool {
    let n = if same {
        usize::from(*count).min(entries.len())
    } else {
        0
    };
    let found = entries[..n].iter().position(|&v| v == sig);
    let end = match found {
        Some(i) => i,
        None => {
            let len = (n + 1).min(entries.len());
            *count = len as u8;
            len - 1
        }
    };
    entries.copy_within(..end, 1);
    entries[0] = sig;
    found.is_some()
}

pub(super) unsafe fn thr_yield(me: T, regs: *const u64) {
    unsafe {
        let any = *regs as i64 == -2;
        if me.is_null() {
            yield_cpu(any);
            return;
        }
        let start = now_ns();
        let sig = yield_sig(regs);
        let reads = *tlv!("dm_clock_reads", u64);
        let clk_read = reads != (*me).yrun_clk;
        let (tsig, masked) = if clk_read {
            yield_sig_ticks(regs)
        } else {
            (sig, false)
        };
        let svc = (*me).nsvc.load(Relaxed);
        let same = (*me).yrun_svc.wrapping_add(1) == svc;
        let hit = remember(&mut (*me).yrun_sigs, &mut (*me).yrun_nsig, same, sig);
        let thit = remember(&mut (*me).yrun_tsigs, &mut (*me).yrun_ntsig, same, tsig);
        let tick_poll = same && !hit && masked && thit;
        let moved = same && !hit && !tick_poll;
        let mode = YIELD_CLOCK.load(Relaxed);
        let clock =
            mode != 0 && svc != 0 && (*me).yrun_yield == svc && clk_read && !(moved || tick_poll);
        count(&(*me).nyield);
        if !same || moved {
            (*me).yrun_t0 = start;
        }
        (*me).yrun_svc = svc;
        (*me).yrun_yield = svc.wrapping_add(1);
        (*me).yrun_clk = reads;
        if clock {
            count(&(*me).nclkyield);
            clock_wait(me, sig, start, mode == 2 && dm_detclock_enabled() == 0);
        } else if !moved {
            yield_for(
                me,
                start.wrapping_sub((*me).yrun_t0),
                tick_poll && mode != 0,
                any,
            );
        }
        let end = if moved { start } else { now_ns() };
        (*me).poll_ret = end;
        if clock && sig == (*me).cw_sig {
            (*me).cw_last = end;
        }
        if (*me).handle == 0x1001 {
            MAIN_YIELD_NS.store(
                MAIN_YIELD_NS
                    .load(Relaxed)
                    .wrapping_add(end.wrapping_sub(start)),
                Relaxed,
            );
            count(&MAIN_YIELD_N);
        }
    }
}

// One loop per thread learns the interval between completed waits. A
// prediction ending at the first poll may be late. Correct the period once,
// then discard confidence if this happens twice in succession.
unsafe fn learn_period(me: T) {
    unsafe {
        if (*me).cw_pred != 0 && (*me).cw_after == 0 {
            if (*me).cw_trip != 0 || (*me).cw_per < 4 * CLOCK_MARGIN {
                (*me).cw_ok = 0;
                (*me).cw_trip = 0;
            } else {
                (*me).cw_trip = 1;
                (*me).cw_per -= 2 * CLOCK_MARGIN;
                (*me).cw_per2 = 0;
            }
        } else if (*me).cw_end != 0 {
            (*me).cw_trip = 0;
            let period = (*me).cw_last.wrapping_sub((*me).cw_end);
            let previous = (*me).cw_per;
            (*me).cw_ok = if previous != 0
                && period.wrapping_add(CLOCK_TOLERANCE) > previous
                && period < previous.wrapping_add(CLOCK_TOLERANCE)
            {
                ((*me).cw_ok + 1).min(3)
            } else {
                0
            };
            (*me).cw_per2 = previous;
            (*me).cw_per = period;
        }
        (*me).cw_end = (*me).cw_last;
    }
}

unsafe fn clock_wait(me: T, sig: u64, now: u64, predict: bool) {
    unsafe {
        let run = now.wrapping_sub((*me).yrun_t0);
        if (*me).cw_run != (*me).yrun_t0 {
            if (*me).cw_sig == sig {
                learn_period(me);
            } else {
                // A different clock loop cannot displace the active one
                // until its last yield is at least one second old.
                if (*me).cw_sig != 0 && now.wrapping_sub((*me).cw_last) < 1_000_000_000 {
                    yield_for(me, run, true, false);
                    return;
                }
                (*me).cw_sig = sig;
                (*me).cw_end = 0;
                (*me).cw_per = 0;
                (*me).cw_per2 = 0;
                (*me).cw_ok = 0;
                (*me).cw_trip = 0;
            }
            (*me).cw_run = (*me).yrun_t0;
            (*me).cw_pred = 0;
            (*me).cw_after = 0;
            if predict && (*me).cw_ok >= 3 {
                let mut period = (*me).cw_per;
                if (*me).cw_per2 != 0 {
                    period = period.min((*me).cw_per2);
                }
                let deadline = (*me).cw_end.wrapping_add(period);
                if deadline > now.wrapping_add(2 * CLOCK_MARGIN) {
                    count(&(*me).nbackoff);
                    count(&(*me).ncwpred);
                    (*me).sleeping.store(1, SeqCst);
                    sleep_precise(deadline.wrapping_sub(CLOCK_MARGIN));
                    (*me).sleeping.store(0, SeqCst);
                    (*me).cw_pred = 1;
                    (*me).cw_wake = now_ns();
                    return;
                }
            }
        } else if (*me).cw_pred != 0 {
            (*me).cw_after = (*me).cw_after.wrapping_add(1);
            let past = now.saturating_sub((*me).cw_wake);
            if past < 2 * CLOCK_MARGIN {
                yield_cpu(false);
            } else {
                yield_for(me, past - 2 * CLOCK_MARGIN, true, false);
            }
            return;
        }
        yield_for(me, run, true, false);
    }
}

unsafe fn check_parking(me: T) {
    if !me.is_null() && TEARDOWN_PARK.load(SeqCst) != 0 {
        unsafe {
            g_lock();
            teardown_exit(me);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_spin_wait(gate: u64, site: u64) {
    unsafe {
        let me = current();
        if me.is_null() {
            return;
        }
        check_parking(me);
        let now = now_ns();
        let svc = (*me).nsvc.load(Relaxed);
        if (*me).srun_svc != svc || now.wrapping_sub((*me).spin_ret) > SPIN_GAP_NS {
            (*me).srun_t0 = now;
        }
        (*me).srun_svc = svc;
        if (*me).spin_site.load(Relaxed) != site || (*me).spin_mod.load(Relaxed).is_null() {
            let module = module_of(gate as *const c_void).cast::<Module>();
            let name = if module.is_null() {
                c"?".as_ptr().cast_mut()
            } else {
                (&raw mut (*module).name).cast::<c_char>()
            };
            (*me).spin_mod.store(name, Relaxed);
            (*me).spin_site.store(site, Relaxed);
        }
        // Publish a non-null module before diagnostics can observe the pass.
        (*me)
            .nspin
            .store((*me).nspin.load(Relaxed).wrapping_add(1), Release);
        let run = now.wrapping_sub((*me).srun_t0);
        if SPIN_ON.load(Relaxed) != 0 && run >= SPIN_POLL_NS.load(Relaxed) {
            count(&(*me).nyield);
            yield_for(me, run, false, false);
        }
        (*me).spin_ret = now_ns();
    }
}

// A pure clock loop has no yield SVC. Reject site changes, guest work
// and intervening SVCs before computing any register signature.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_clock_poll(site: u64, regs: *const u64) {
    const POLL_MIN: u32 = 16;
    if YIELD_CLOCK.load(Relaxed) == 0 || yield_backoff_cap() == 0 {
        return;
    }
    unsafe {
        let me = current();
        if me.is_null() {
            return;
        }
        let now = now_ns();
        let svc = (*me).nsvc.load(Relaxed);
        if site != (*me).clk_site
            || svc != (*me).clk_svc
            || now < (*me).clk_ret
            || now - (*me).clk_ret > 10_000
        {
            (*me).clk_site = site;
            (*me).clk_svc = svc;
            (*me).clk_run = 0;
            (*me).clk_ret = now;
            return;
        }
        let sig = fnv_mix(yield_sig_ticks(regs).0, *regs.add(29));
        if (*me).clk_run == 0 || (*me).clk_sig != sig {
            (*me).clk_sig = sig;
            (*me).clk_t0 = now;
            (*me).clk_run = 1;
            (*me).clk_ret = now;
            return;
        }
        if (*me).clk_run < POLL_MIN {
            (*me).clk_run += 1;
        }
        if (*me).clk_run >= POLL_MIN && dm_detclock_enabled() == 0 {
            count(&(*me).nyield);
            count(&(*me).nclkyield);
            yield_for(me, now.wrapping_sub((*me).clk_t0), true, false);
            (*me).clk_ret = now_ns();
        } else {
            (*me).clk_ret = now;
        }
    }
}

// Positive short waits and SleepThread share a run. Their SDK frames
// contain changing remaining-time values, so only use the SVC and gap.
unsafe fn poll_step(me: T) -> u64 {
    unsafe {
        let now = now_ns();
        let svc = (*me).nsvc.load(Relaxed);
        if (*me).yrun_svc.wrapping_add(1) != svc || now.wrapping_sub((*me).poll_ret) > SPIN_GAP_NS {
            (*me).yrun_t0 = now;
            (*me).yrun_nsig = 0;
            (*me).yrun_ntsig = 0;
        }
        (*me).yrun_svc = svc;
        backoff_ns(now.wrapping_sub((*me).yrun_t0), false)
    }
}

pub(super) unsafe fn poll_wait_begin(me: T, ns: i64) -> i64 {
    if me.is_null() || !(1..20_000).contains(&ns) {
        return ns;
    }
    unsafe {
        let delay = poll_step(me) as i64;
        if delay <= ns {
            return ns;
        }
        count(&(*me).nyield);
        count(&(*me).nbackoff);
        delay
    }
}

// Never enqueue a zero-timeout poll. Sleep only after the kernel has
// answered TimedOut, so neither a wake nor cancellation is consumed.
pub(super) unsafe fn poll_wait_end(me: T, ns: i64, r: i64, regs: *const u64, target_sig: u64) {
    if me.is_null() || !(0..20_000).contains(&ns) {
        return;
    }
    unsafe {
        if r != R_TIMEOUT {
            (*me).yrun_svc = 0;
            return;
        }
        if ns == 0 {
            let now = now_ns();
            let sig = fnv_mix(yield_sig(regs), target_sig);
            let svc = (*me).nsvc.load(Relaxed);
            let same = (*me).yrun_svc != 0
                && (*me).yrun_svc.wrapping_add(1) == svc
                && now >= (*me).poll_ret
                && now - (*me).poll_ret <= SPIN_GAP_NS;
            let sigs = &mut (*me).yrun_sigs;
            if !remember(&mut sigs[..2], &mut (*me).yrun_nsig, same, sig) {
                (*me).yrun_t0 = now;
            }
            (*me).yrun_svc = svc;
            let delay = backoff_ns(now.wrapping_sub((*me).yrun_t0), false);
            if delay != 0 {
                count(&(*me).nyield);
                backoff_sleep(me, delay);
            }
        }
        (*me).poll_ret = now_ns();
    }
}

pub(super) unsafe fn poll_sleep(me: T, ns: i64) {
    unsafe {
        let delay = poll_step(me);
        if delay > ns as u64 {
            count(&(*me).nyield);
            backoff_sleep(me, delay);
        } else {
            dm_guest_sleep_ns(ns);
        }
        (*me).poll_ret = now_ns();
    }
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn dm_guest_sleep_ns(ns: i64) {
    unsafe {
        let me = current();
        check_parking(me);
        if ns <= 0 {
            return;
        }
        if !me.is_null() {
            (*me).sleeping.store(1, SeqCst);
        }
        if ns < 100_000 {
            sleep_ns(ns as u64);
        } else {
            sleep_precise(now_ns().wrapping_add(ns as u64));
        }
        if !me.is_null() {
            (*me).sleeping.store(0, SeqCst);
            check_parking(me);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_cond_wait_ns(cv: Ptr, mutex: Ptr, ns: i64) {
    unsafe {
        let me = current();
        if !me.is_null() {
            (*me).sleeping.store(1, SeqCst);
        }
        let timeout = [ns / 1_000_000_000, ns % 1_000_000_000];
        pthread_cond_timedwait_relative_np(cv, mutex, &timeout);
        if !me.is_null() {
            (*me).sleeping.store(0, SeqCst);
        }
    }
}
