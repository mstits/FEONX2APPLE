// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Monitor scheduled display slots immediately and Metal's on-screen
//! intervals eight presents later, once the presentation callbacks arrive.

use core::{
    ffi::{CStr, c_char},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

const LAG: u64 = 8;
const WINDOW: u32 = 300;

// The presentation thread writes these host-owned rings. The host's summary
// resets the count at each reporting boundary and slow-frame logging reads
// the latest expected interval, including for a discarded present.
#[repr(C)]
struct History {
    count: *mut u32,
    expected: *mut f64,
    interval: *mut f64,
    last: *mut f64,
}

unsafe extern "C" {
    fn feo_nvn_present_row(frame: u64, name: *const c_char, value: f64);
    static mut g_t0_ns: u64;
    fn feo_nvn_present_record() -> i32;
    fn feo_nvn_pd_storage() -> *const History;
    fn feo_nvn_pd_expected(n: u64) -> f64;
    fn feo_nvn_pd_tsv() -> i32;
    fn feo_nvn_pd_slow() -> i32;
    fn feo_nvn_pd_emit(frame: u64);
    fn mtl_presented_time(ticket: u64) -> f64;
    fn mtl_ub_present(interval: f64);
    fn dm_perf_present(interval: f64);
    fn mtl_present_queue_ms(n: u64, ms: *mut f64) -> i32;
    fn mtl_link_tick(
        n: u64,
        target: *mut f64,
        lead: *mut f64,
        ticks: *mut i32,
        gap: *mut f64,
    ) -> i32;
}

// The diagnostic ring retains the name pointer until the frame is judged.
#[inline]
fn row(frame: u64, name: &'static CStr, value: f64) {
    unsafe { feo_nvn_present_row(frame, name.as_ptr(), value) };
}

#[inline]
fn since_start_ms(seconds: f64) -> f64 {
    let start = unsafe { g_t0_ns } as f64 / 1e6;
    // Match Clang's fused multiply-subtract on Apple silicon.
    seconds.mul_add(1e3, -start)
}

unsafe fn completed(frame: u64, n: u64) {
    let shown = unsafe { mtl_presented_time(n) };
    let previous = unsafe { mtl_presented_time(n - 1) };
    let interval = if shown < 0.0 {
        row(frame, c"@presented_ms", -1.0);
        -1.0
    } else if shown > 0.0 && previous > 0.0 {
        let ms = (shown - previous) * 1e3;
        row(frame, c"@presented_ms", ms);
        ms
    } else {
        // No measurement yet. Keep a zero in the ring and omit the row.
        0.0
    };

    unsafe {
        let expected = feo_nvn_pd_expected(n);
        let history = &*feo_nvn_pd_storage();
        let count = history.count.read();
        let index = (count % WINDOW) as usize;
        history.last.write(expected);
        history.expected.add(index).write(expected);
        history.interval.add(index).write(interval);
        history.count.write(count.wrapping_add(1));
        mtl_ub_present(interval);
        dm_perf_present(interval);
    }

    if shown > 0.0 {
        row(frame, c"@pres_at_ms", since_start_ms(shown));
    }
    let mut queue_ms = 0.0;
    if unsafe { feo_nvn_present_record() != 0 && mtl_present_queue_ms(n, &mut queue_ms) != 0 } {
        row(frame, c"@pres_q_ms", queue_ms);
    }
    let (mut target, mut lead, mut ticks, mut gap) = (0.0, 0.0, 0, 0.0);
    if unsafe {
        feo_nvn_pd_tsv() != 0 && mtl_link_tick(n, &mut target, &mut lead, &mut ticks, &mut gap) != 0
    } {
        row(frame, c"@link_target_ms", since_start_ms(target));
        row(frame, c"@link_lead_ms", lead);
        row(frame, c"@link_ticks", f64::from(ticks));
        row(frame, c"@link_gap_ms", gap);
    }
}

/// Called by the serialized presentation path after updating texture availability.
pub(crate) unsafe fn observe(f: u64, slot: u64, period: u64) {
    static PREV_SLOT: AtomicU64 = AtomicU64::new(0);
    let previous = PREV_SLOT.load(Relaxed);
    if previous != 0 && period != 0 {
        row(f, c"@display_ms", slot.wrapping_sub(previous) as f64 / 1e6);
    }
    PREV_SLOT.store(slot, Relaxed);

    // Presents start at one. Two timestamps are needed to form an interval,
    // but the slow-frame path can already report frame zero after eight frames.
    let pn = f.wrapping_add(1);
    if pn > LAG + 1 {
        unsafe { completed(f - LAG, pn - LAG) };
    }
    if f >= LAG && unsafe { feo_nvn_pd_slow() != 0 } {
        unsafe { feo_nvn_pd_emit(f - LAG) };
    }
}
