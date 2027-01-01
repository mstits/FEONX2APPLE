// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Frame feedback from the graphics and compute queues shares one published
//! ring. Tags guard slot reuse. Each completion reserves its own pair of
//! timestamps and releases its pending count after publishing the pair.
//! Segment clocks use the replay clock's separate, fence-ordered timeline.
use core::sync::atomic::{
    AtomicI32, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst},
    fence,
};

const RING: usize = 1024;
const INTERVALS: usize = 32;
const SEGMENTS: usize = 1024;

#[repr(C)]
struct Frame {
    tag: AtomicU64,
    elapsed: AtomicU64,
    first: AtomicU64,
    last: AtomicU64,
    commit: AtomicU64,
    samples: [[AtomicU64; 2]; INTERVALS],
    count: AtomicU32,
    pending: AtomicI32,
}

#[repr(C)]
struct Clock {
    refs: AtomicI32,
    pairs: [[AtomicU64; 2]; SEGMENTS],
    boundaries: u32,
    count: u32,
    markers: [u16; SEGMENTS + 1],
    commands: [u16; SEGMENTS],
    begin: u64,
}

const _: () = {
    assert!(size_of::<Frame>() == 560);
    assert!(core::mem::offset_of!(Frame, pending) == 556);
    assert!(size_of::<Clock>() == 20512);
    assert!(core::mem::offset_of!(Clock, commands) == 18450);
};

unsafe extern "C" {
    static feo_gpu_frames: [Frame; RING];
    fn CACurrentMediaTime() -> f64;
    fn guest_ns_at_host_time(host: u64) -> u64;
    fn guest_ns() -> u64;
}

impl Frame {
    fn slot(frame: u64) -> (&'static Self, u64) {
        (
            unsafe { &feo_gpu_frames[frame as usize & (RING - 1)] },
            frame.wrapping_add(1),
        )
    }

    fn published(&self, tag: u64) -> bool {
        self.tag.load(Acquire) == tag
    }

    fn ready(&self, tag: u64) -> bool {
        self.published(tag) && self.pending.load(Acquire) == 0
    }

    fn duration(&self, tag: u64) -> Option<u64> {
        if !self.ready(tag) {
            return None;
        }
        let n = self.count.load(Relaxed) as usize;
        if n <= 1 || n > INTERVALS {
            let mut ns = self.elapsed.load(Relaxed);
            if n > INTERVALS {
                // Above the bounded interval count, cap the sum at the
                // enclosing span to exclude impossible double counting.
                let start = self.first.load(Relaxed);
                let end = self.last.load(Relaxed);
                if end > start {
                    ns = ns.min(end - start);
                }
            }
            return self.published(tag).then_some(ns);
        }
        let mut pairs = [(0u64, 0u64); INTERVALS];
        let pairs = &mut pairs[..n];
        for (slot, sample) in pairs.iter_mut().zip(&self.samples) {
            *slot = (sample[0].load(Relaxed), sample[1].load(Relaxed));
        }
        fence(Acquire);
        if !self.published(tag) {
            return None;
        }
        // Completions normally arrive in order. A late buffer from a
        // different queue only needs to move over its immediate successors.
        for i in 1..n {
            let pair = pairs[i];
            if pair.0 < pairs[i - 1].0 {
                let mut j = i;
                while j != 0 && pairs[j - 1].0 > pair.0 {
                    pairs[j] = pairs[j - 1];
                    j -= 1;
                }
                pairs[j] = pair;
            }
        }
        let mut busy = 0;
        let mut end = 0;
        for &(lo, hi) in pairs.iter() {
            busy += hi.saturating_sub(lo.max(end));
            end = end.max(hi);
        }
        Some(busy)
    }
}

#[unsafe(no_mangle)]
extern "C" fn gpu_tag_begin(frame: u64) {
    let (s, tag) = Frame::slot(frame);
    if s.tag.load(Relaxed) != tag {
        s.tag.store(0, Release);
        s.elapsed.store(0, Relaxed);
        s.first.store(u64::MAX, Relaxed);
        s.last.store(0, Relaxed);
        s.commit.store(u64::MAX, Relaxed);
        s.count.store(0, Relaxed);
        s.pending.store(1, Relaxed);
        s.tag.store(tag, Release);
    } else {
        s.pending.fetch_add(1, AcqRel);
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_gpu_commit(tag: u64, ns: u64) {
    if tag != 0 {
        let (s, _) = Frame::slot(tag - 1);
        if s.published(tag) {
            s.commit.fetch_min(ns, Relaxed);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn gpu_time_valid(start: f64, end: f64) -> i32 {
    i32::from(
        start.is_finite()
            && end.is_finite()
            && start > 0.0
            && end > start
            && end <= unsafe { CACurrentMediaTime() },
    )
}

#[unsafe(no_mangle)]
extern "C" fn gpu_tag_done(frame: u64, start: f64, end: f64) {
    let (s, tag) = Frame::slot(frame);
    if !s.published(tag) {
        return;
    }
    if gpu_time_valid(start, end) != 0 {
        s.elapsed.fetch_add(((end - start) * 1e9) as u64, Relaxed);
        let lo = (start * 1e9) as u64;
        let hi = (end * 1e9) as u64;
        let index = s.count.fetch_add(1, Relaxed);
        if let Some(pair) = s.samples.get(index as usize) {
            pair[0].store(lo, Relaxed);
            pair[1].store(hi, Relaxed);
        }
        s.first.fetch_min(lo, Relaxed);
        s.last.fetch_max(hi, Relaxed);
    }
    s.pending.fetch_sub(1, Release);
}

#[unsafe(no_mangle)]
extern "C" fn mtl_gpu_ms(frame: u64) -> f64 {
    let (s, tag) = Frame::slot(frame);
    s.duration(tag).map_or(-1.0, |ns| ns as f64 / 1e6)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_span(frame: u64, first: *mut u64, last: *mut u64) -> i32 {
    let (s, tag) = Frame::slot(frame);
    if !s.ready(tag) {
        return 0;
    }
    let lo = s.first.load(Relaxed);
    let hi = s.last.load(Relaxed);
    if !s.published(tag) {
        return 0;
    }
    unsafe {
        first.write(lo);
        last.write(hi);
    }
    i32::from(hi >= lo && hi != 0)
}

#[unsafe(no_mangle)]
extern "C" fn mtl_gpu_queue_ms(frame: u64) -> f64 {
    let (s, tag) = Frame::slot(frame);
    if !s.ready(tag) {
        return -1.0;
    }
    let start = s.first.load(Relaxed);
    let at = s.commit.load(Relaxed);
    if s.published(tag) && start != u64::MAX && at != u64::MAX && start >= at {
        (start - at) as f64 / 1e6
    } else {
        -1.0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_done(frame: u64, end: *mut u64) -> i32 {
    let (s, tag) = Frame::slot(frame);
    if !s.published(tag) {
        return -1;
    }
    let pending = s.pending.load(Acquire);
    let last = s.last.load(Relaxed);
    if !s.published(tag) {
        return -1;
    }
    if pending != 0 {
        return 0;
    }
    unsafe {
        end.write(last);
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn gpu_s_guest_ns_at(seconds: f64, now: u64) -> u64 {
    if !(seconds > 0.0 && seconds < 9e9) {
        return 0;
    }
    let guest = unsafe { guest_ns_at_host_time(now) };
    let stamp = (seconds * 1e9).round() as u64;
    // Metal reports doubles. Permit two representable steps of rounding
    // before treating an apparent future timestamp as invalid.
    if stamp > now && stamp - now > ((seconds.next_up() - seconds) * 2e9) as u64 + 1 {
        return 0;
    }
    guest.saturating_sub(now.saturating_sub(stamp))
}

impl Clock {
    fn idle(&self, ns: u64, start: u64) -> u64 {
        let mut idle = 0u64;
        let commands = &self.commands[..self.count as usize];
        for (i, &id) in commands.iter().enumerate() {
            let end = self.pairs[id as usize][1].load(SeqCst);
            let next = commands
                .get(i + 1)
                .map_or(start, |&j| self.pairs[j as usize][0].load(SeqCst));
            if end != 0 && next > end && ns >= end + (next - end) / 2 {
                idle = idle.wrapping_add(next - end);
            }
        }
        idle
    }
}

#[repr(C)]
struct Timeline {
    fence: u64,
    end: u64,
}

// The post mutex serializes placement in fence order. Missing feedback is
// permissible and leaves that segment on the original guest timeline.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gpu_place(
    line: &mut Timeline,
    sc: *const Clock,
    mode: i32,
    value: u64,
    ready: u64,
    c0: u64,
    c1: u64,
) -> u64 {
    if mode != 1 || value <= line.fence {
        return 0;
    }
    let (first, gaps) = match unsafe { sc.as_ref() } {
        Some(s) if s.count != 0 => (
            s.pairs[s.commands[0] as usize][0].load(SeqCst),
            s.idle(c1, c0),
        ),
        _ => (c0, 0),
    };
    let mut end = if c1 != 0 { c1 } else { unsafe { guest_ns() } };
    if gaps < end {
        end -= gaps;
    }
    let mut offset = 0;
    if ready != 0 && first != 0 && c1 >= first {
        offset = first.saturating_sub(ready.max(line.end));
        end = end.wrapping_sub(offset);
    }
    line.end = line.end.max(end);
    line.fence = value;
    offset
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gpu_report(
    sc: *const Clock,
    mode: extern "C" fn() -> i32,
    seg: u32,
    last: u32,
    top: i32,
    sample: u64,
    c0: u64,
    c1: u64,
    offset: u64,
) -> u64 {
    let clock = unsafe { sc.as_ref() };
    let mut ns = sample;
    if let Some(s) = clock {
        if ns != 0 && s.begin != 0 && ns.wrapping_add(500_000) < s.begin {
            ns = 0;
        }
        if ns == 0 && seg < last && (seg as usize) < SEGMENTS {
            ns = s.pairs[seg as usize][usize::from(top == 0)].load(SeqCst);
        }
    }
    if ns == 0 {
        ns = if top == 0 { c1 } else { c0 };
    }
    if ns == 0 {
        return 0;
    }
    let mode = mode();
    let mut back = offset;
    if let Some(s) = clock
        && matches!(mode, 1 | 3)
    {
        back = back.wrapping_add(s.idle(ns, c0));
    }
    if back < ns { ns - back } else { ns }
}
