// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Detect callbacks lost during device changes and keep the output moving
// on the silent sink until the AudioUnit responds (hle_audio.c).
const WATCHDOG_TICK_NS: u64 = 50_000_000;
const WATCHDOG_STALL_NS: u64 = 200_000_000;
const ROUTE_MAX_IDLE_NS: u64 = 500_000_000;
const FIRST_CALLBACK_NS: u64 = 1_000_000_000;

// Both consumers (watchdog and Close) own AOS_LOCK. The render callback
// publishes one report at a time and may reuse it only after our release.
unsafe fn stats_take(a: *mut Aout) -> Option<Report> {
    unsafe {
        if !(*a).st_pending.load(Acquire) {
            return None;
        }
        let report = Report {
            stats: (*a).report,
            id: (*a).id,
            ch: (*a).ch,
            rate: if (*a).rate == 0 { RATE } else { (*a).rate },
        };
        (*a).st_pending.store(false, Release);
        Some(report)
    }
}

fn stats_log(report: Report) {
    let s = report.stats;
    let avg = s.qsum as f64 / s.count as f64;
    let silent_ms =
        s.zero_bytes as f64 / (2.0 * f64::from(report.ch)) / (f64::from(report.rate) / 1000.0);
    unsafe {
        log!(
            c"audio #%d device callbacks %llu: %u–%u frames each, %.1f blocks queued on average at callback; in these %llu, %llu underruns, %.1f ms zero-padded",
            report.id, s.calls, s.fmin, s.fmax, avg, s.count, s.underruns, silent_ms
        );
    }
}

// No references to the outputs escape the lock. A slow log must not keep
// a device alive or block a concurrent start, stop or route change.
fn stats_drain() {
    let reports = unsafe {
        let _guard = lock(&raw mut AOS_LOCK);
        AOS.map(|a| if a.is_null() { None } else { stats_take(a) })
    };
    for report in reports.into_iter().flatten() {
        stats_log(report);
    }
}

unsafe fn au_route_recover(a: *mut Aout) {
    unsafe {
        log!(
            c"audio #%d: restarting the AudioUnit for the new output route",
            (*a).id
        );
        au_halt(a);
        if (*a).backend == BK_NONE {
            null_start(a);
        }
        au_request_start(a);
    }
}

// The caller holds AOS_LOCK. A watchdog tick that itself arrived late
// restarts the observation interval instead of reporting a device stall.
unsafe fn au_watchdog_output(a: *mut Aout, now: u64, gap: u64) {
    unsafe {
        if PAUSED {
            return;
        }
        let callbacks = (*a).cb_n.load(Relaxed);
        let advanced = callbacks != (*a).wd_n;
        let late = gap > 4 * WATCHDOG_TICK_NS;
        let idle = now.wrapping_sub((*a).wd_t);
        let route_stalled = (*a).route_until != 0
            && idle > WATCHDOG_STALL_NS
            && (now >= (*a).route_until || idle >= ROUTE_MAX_IDLE_NS);

        if (*a).start_phase == AU_WAIT_CALLBACK {
            if advanced {
                // Transfer the single consumer only after a real callback.
                null_stop(a);
                (*a).hold_device.store(false, Release);
                if (*a).stalled {
                    log!(c"audio #%d: AudioUnit restarted", (*a).id);
                }
                (*a).backend = BK_AU;
                (*a).start_phase = AU_IDLE;
                (*a).stalled = false;
                (*a).retry_ms = 0;
                (*a).wd_n = callbacks;
                (*a).wd_t = now;
            } else if late {
                (*a).wd_t = now;
            } else if route_stalled {
                au_route_recover(a);
            } else if idle >= FIRST_CALLBACK_NS {
                if !(*a).stalled {
                    log!(c"[RED] audio #%d: no device callback after start; continuing on the silent sink", (*a).id);
                }
                au_retry(a, now);
                au_request_stop(a);
            }
            return;
        }

        if (*a).backend == BK_NULL {
            if (*a).route_until != 0 && (*a).start_phase == AU_IDLE {
                au_route_recover(a);
            } else if now >= (*a).retry_at {
                au_request_start(a);
            }
            return;
        }
        if (*a).backend != BK_AU {
            return;
        }
        if late || advanced {
            if advanced && now >= (*a).route_until {
                (*a).route_until = 0;
            }
            (*a).wd_n = callbacks;
            (*a).wd_t = now;
        } else if (*a).route_until != 0 {
            // Core Audio may briefly hold callbacks during an output move.
            // Keep the queued samples intact until the grace period expires.
            if route_stalled {
                au_route_recover(a);
            }
        } else if idle > WATCHDOG_STALL_NS {
            log!(c"[RED] audio #%d: the device has not called back for %.0f ms while playing: the silent sink stands in, retrying the AudioUnit",
                (*a).id, idle as f64 / 1e6);
            (*a).backend = BK_NONE;
            null_start(a);
            au_retry(a, now);
            au_request_stop(a);
        }
    }
}

unsafe extern "C" fn au_watchdog(_: Ptr) -> Ptr {
    unsafe {
        let mut last = now_ns();
        loop {
            let start = now_ns();
            let guard = lock(&raw mut AOS_LOCK);
            if !WD_STOP {
                let delay = WATCHDOG_TICK_NS.saturating_sub(now_ns().wrapping_sub(start));
                pthread_cond_timedwait_relative_np(
                    (&raw mut AOS_CV).cast(),
                    (&raw mut AOS_LOCK).cast(),
                    &[0, delay as i64],
                );
            }
            if WD_STOP {
                break;
            }
            // Start workers update wd_t under this same lock. An earlier
            // timestamp could yield a spurious unsigned idle-time overflow.
            let now = now_ns();
            let gap = now.wrapping_sub(last);
            last = now;
            for a in AOS {
                if !a.is_null() && !(*a).au.is_null() {
                    au_watchdog_output(a, now, gap);
                }
            }
            drop(guard);
            stats_drain();
        }
        null_mut()
    }
}
