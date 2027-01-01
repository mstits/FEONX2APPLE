// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Phase-based render diagnostics. The game thread publishes frame
//! boundaries while GPU reports can arrive later on the completion thread.
//! Disabled switches take a constant fast path and do not acquire the lock.
use core::ffi::{CStr, c_char};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicI64, Ordering},
};

unsafe extern "C" {
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atol(s: *const c_char) -> i64;
    fn atoi(s: *const c_char) -> i32;
    fn dm_log(fmt: *const c_char, ...);
}

static LENGTH: OnceLock<i64> = OnceLock::new();
static PHASE: AtomicI64 = AtomicI64::new(0);

#[unsafe(no_mangle)]
extern "C" fn feo_m2_ab_len() -> i64 {
    *LENGTH.get_or_init(||unsafe{
        let p=getenv(c"DM_AB".as_ptr());
        let value=if p.is_null() {0} else {atol(p).max(0)};
        if value>0 {
            dm_log(c"[dm] [nvn-mtl] DM_AB: switches set to ab alternate every %ld frames (phase 0 with all of them off)".as_ptr(),value);
        }
        value
    })
}

fn phases(value: &CStr) -> (i32, i32) {
    let raw = value.to_bytes();
    if raw.starts_with(b"ab:")
        && let Some(end) = raw.iter().position(|&b| b == b'/')
    {
        // Preserve the host parser's handling of whitespace and empty fields.
        // Every pointer is a suffix of the original NUL-terminated value.
        let count = unsafe { atoi(value.as_ptr().add(end + 1)) };
        let mut mask = 0;
        let mut start = 3;
        while start < end {
            let i = unsafe { atoi(value.as_ptr().add(start)) };
            if (0..15).contains(&i) {
                mask |= 1 << i
            }
            let Some(comma) = raw[start..end].iter().position(|&b| b == b',') else {
                break;
            };
            start += comma + 1;
        }
        if (2..=15).contains(&count) && mask != 0 && mask < (1 << count) {
            return (count, mask);
        }
    }
    (2, 2)
}

fn enabled(mode: i32, phase: i64) -> i32 {
    if mode < 2 {
        return mode;
    }
    let period = (mode - 2) & 15;
    if period == 0 {
        return 0;
    }
    let bit = (phase % i64::from(period)) as u32;
    ((mode - 2) >> 4).wrapping_shr(bit) & 1
}

#[unsafe(no_mangle)]
extern "C" fn mtl_sw_on(mode: i32) -> i32 {
    enabled(mode, PHASE.load(Ordering::Relaxed))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_sw_mode(name: *const c_char, default: i32) -> i32 {
    let value = unsafe { getenv(name) };
    let mut period = 2;
    let mut mask = 2;
    let mut mode = default;
    if !value.is_null() {
        let text = unsafe { CStr::from_ptr(value) };
        if text.to_bytes().starts_with(b"ab") {
            (period, mask) = phases(text);
            mode = if feo_m2_ab_len() != 0 {
                2 + period + 16 * mask
            } else {
                unsafe {
                    dm_log(
                        c"[dm] [nvn-mtl] [RED] %s=%s needs DM_AB=<frames>: the switch is off"
                            .as_ptr(),
                        name,
                        value,
                    )
                }
                0
            }
        } else {
            mode = i32::from(unsafe { atoi(value) } != 0);
        }
    }
    if mode >= 2 {
        unsafe {
            dm_log(c"[dm] [nvn-mtl] %s: on in the DM_AB phases whose number modulo %d is in the set %#x".as_ptr(),name,period,mask)
        }
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if state.switches.len() < 8 {
            let raw = unsafe { CStr::from_ptr(name) }.to_bytes();
            let short = raw
                .strip_prefix(b"DM_NVN_")
                .or_else(|| raw.strip_prefix(b"DM_"))
                .unwrap_or(raw);
            state.switches.push((short.to_vec(), mode));
        }
    }
    mode
}

#[derive(Default, Clone, Copy)]
struct Counters {
    frame: u64,
    load: u64,
    store: u64,
    passes: u64,
}

#[derive(Default)]
struct State {
    switches: Vec<(Vec<u8>, i32)>,
    boundary: Counters,
    start: Counters,
    reported: Option<i64>,
    gpu: Vec<f32>,
    frame: Vec<f32>,
}

static STATE: Mutex<State> = Mutex::new(State {
    switches: Vec::new(),
    boundary: Counters {
        frame: 0,
        load: 0,
        store: 0,
        passes: 0,
    },
    start: Counters {
        frame: 0,
        load: 0,
        store: 0,
        passes: 0,
    },
    reported: None,
    gpu: Vec::new(),
    frame: Vec::new(),
});

#[unsafe(no_mangle)]
extern "C" fn feo_m2_ab_frame(frame: u64, load: u64, store: u64, passes: u64) {
    let length = feo_m2_ab_len() as u64;
    if length == 0 {
        return;
    }
    let phase = (frame / length) as i64;
    if PHASE.load(Ordering::SeqCst) != phase || frame.is_multiple_of(length) {
        STATE.lock().unwrap_or_else(|e| e.into_inner()).boundary = Counters {
            frame,
            load,
            store,
            passes,
        };
    }
    PHASE.store(phase, Ordering::SeqCst);
}

struct Report {
    phase: i64,
    active: [u8; 160],
    samples: i32,
    gpu: [f64; 3],
    frame: [f64; 3],
    rates: [f64; 3],
}

fn stats(data: &mut [f32]) -> [f64; 3] {
    let mean = data.iter().map(|&x| f64::from(x)).sum::<f64>() / data.len() as f64;
    // Both order statistics refer to the same sorted sample. Keep that
    // property without allocating or sorting the discarded warm-up frames.
    let middle = data.len() / 2;
    let upper = data.len() * 9 / 10;
    let (lower, p90, _) = data.select_nth_unstable_by(upper, f32::total_cmp);
    let (_, p50, _) = lower.select_nth_unstable_by(middle, f32::total_cmp);
    [f64::from(*p50), f64::from(*p90), mean]
}

impl State {
    fn report(&mut self) -> Option<Report> {
        let phase = self.reported?;
        let skip = self.gpu.len() / 4;
        let n = self.gpu.len() - skip;
        if n < 10 {
            return None;
        }
        let mut active = [0u8; 160];
        let mut used = 0;
        for (name, mode) in &self.switches {
            if enabled(*mode, phase) == 0 || used == 159 {
                continue;
            }
            if used != 0 {
                active[used] = b',';
                used += 1
            }
            let count = name.len().min(159 - used);
            active[used..used + count].copy_from_slice(&name[..count]);
            used += count;
        }
        if used == 0 {
            active[..4].copy_from_slice(b"base")
        }
        let last = self.boundary;
        let first = self.start;
        let frames = last.frame.saturating_sub(first.frame).max(1) as f64;
        Some(Report {
            phase,
            active,
            samples: n as i32,
            gpu: stats(&mut self.gpu[skip..]),
            frame: stats(&mut self.frame[skip..]),
            rates: [
                last.load.wrapping_sub(first.load) as f64 / frames / 1048576.,
                last.store.wrapping_sub(first.store) as f64 / frames / 1048576.,
                last.passes.wrapping_sub(first.passes) as f64 / frames,
            ],
        })
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_ab_gpu(frame: u64, gpu_ms: f64, frame_ms: f64) {
    let length = feo_m2_ab_len() as u64;
    if length == 0 {
        return;
    }
    let phase = (frame / length) as i64;
    let report = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let report = if state.reported != Some(phase) {
            let report = state.report();
            state.reported = Some(phase);
            state.start = state.boundary;
            state.gpu.clear();
            state.frame.clear();
            report
        } else {
            None
        };
        if state.gpu.len() < 4096 {
            state.gpu.push(gpu_ms as f32);
            state.frame.push(frame_ms as f32);
        }
        report
    };
    // Logging can take the shared diagnostics lock. Never nest it inside
    // the frame-state lock.
    if let Some(r) = report {
        unsafe {
            dm_log(c"[dm] [nvn-mtl] [ab] phase %ld %s: %d frames, GPU p50 %.2f / p90 %.2f / mean %.2f ms, frame p50 %.2f / p90 %.2f / mean %.2f ms; per frame: attachments load %.0f MB store %.0f MB, passes %.1f".as_ptr(),
            r.phase,r.active.as_ptr(),r.samples,r.gpu[0],r.gpu[1],r.gpu[2],r.frame[0],r.frame[1],r.frame[2],r.rates[0],r.rates[1],r.rates[2])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn switch_cycles() {
        for n in 2..=15 {
            for k in 0..n {
                let value = std::ffi::CString::new(format!("ab:{k}/{n}")).unwrap();
                assert_eq!(phases(&value), (n, 1 << k));
                for phase in 0..128 {
                    assert_eq!(
                        enabled(2 + n + 16 * (1 << k), phase),
                        i32::from(phase as i32 % n == k)
                    );
                }
            }
        }
        assert_eq!(phases(c"ab:1,4/4"), (2, 2));
        assert_eq!(phases(c"ab:0,3/4"), (4, 9));
    }
    #[test]
    fn percentiles_match_sorted_frames() {
        for n in 10..340 {
            let mut samples: Vec<_> = (0..n).map(|i| ((i * 83 + 23) % 129) as f32 / 7.).collect();
            let mut sorted = samples.clone();
            sorted.sort_unstable_by(f32::total_cmp);
            let [middle, upper, _] = stats(&mut samples);
            assert_eq!(middle, sorted[n / 2] as f64);
            assert_eq!(upper, sorted[n * 9 / 10] as f64);
        }
    }
}
