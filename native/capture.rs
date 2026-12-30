//! Silent until a platform stream feeds the callback. The C owner controls device
//! access, lifetime and notifications. This module never opens devices.
//!
//! One AUHAL producer and one consumer per stream. Acquire the opposite cursor
//! before touching its slots, release the local cursor only after the copy.
//! A stream can be stopped or have its gain changed between any two samples.

use core::{
    ptr, slice,
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
};

const MAX_STREAMS: usize = 8;
const STARTED: i32 = 2;
const MAX_CAPACITY: u32 = 96_000;

// Stack-only, non-owning view. The C snapshot remains pinned until this callback
// and the notification pass return. No references to the ring storage itself
// span concurrent accesses by the producer and consumer.
#[repr(C)]
pub struct Ring {
    pub(crate) samples: *mut i16,
    pub(crate) capacity: u32,
    pub(crate) mask: u32,
    pub(crate) head: *const AtomicU32,
    pub(crate) tail: *const AtomicU32,
}

#[repr(C)]
pub struct Stream {
    pub(crate) ring: Ring,
    pub(crate) state: *const AtomicI32,
    pub(crate) gain: *const AtomicU32,
    pub(crate) user_gain: *const AtomicU32,
    pub(crate) captured: *const AtomicU64,
    pub(crate) dropped: *const AtomicU64,
}

#[repr(C)]
pub struct Clock {
    pub(crate) rate: f64,
    pub(crate) next_output: f64,
    pub(crate) frame: u64,
    pub(crate) previous: f32,
    pub(crate) initialized: u32,
}

#[repr(C)]
pub struct Levels {
    pub(crate) samples: u64,
    pub(crate) pre_squares: u64,
    pub(crate) post_squares: u64,
    pub(crate) pre_peak: u32,
    pub(crate) post_peak: u32,
}

const _: () = {
    assert!(size_of::<Stream>() == 72 && size_of::<Ring>() == 32);
    assert!(size_of::<Clock>() == 32 && size_of::<Levels>() == 32);
    assert!(align_of::<AtomicU32>() == 4 && align_of::<AtomicU64>() == 8);
};

impl Ring {
    fn valid(&self) -> bool {
        (1..=MAX_CAPACITY).contains(&self.capacity)
            && self.mask == self.capacity.next_power_of_two() - 1
            && !self.samples.is_null()
            && !self.head.is_null()
            && !self.tail.is_null()
    }

    #[inline(always)]
    unsafe fn push(&self, value: f32) -> bool {
        unsafe {
            let tail = (*self.tail).load(Relaxed);
            let head = (*self.head).load(Acquire);
            if tail.wrapping_sub(head) >= self.capacity {
                return false;
            }
            let slot = (tail & self.mask) as usize;
            self.samples.add(slot).write((value * 32768.) as i16);
            (*self.tail).store(tail.wrapping_add(1), Release);
            true
        }
    }
}

/// Drain the consumer's portion of the ring and silence only its unfilled tail.
/// # Safety
/// The descriptor is pinned by the host. Samples must have mask+1 entries,
/// counters must be properly aligned C atomics, and dst must contain disjoint
/// writable space for len PCM16 samples. The guest byte buffer may be unaligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_capture_read(ring: *const Ring, dst: *mut u8, len: u32) -> u32 {
    if ring.is_null() || dst.is_null() {
        return 0;
    }
    unsafe {
        let r = &*ring;
        if !r.valid() || len > r.capacity {
            return 0;
        }
        let head = (*r.head).load(Relaxed);
        let tail = (*r.tail).load(Acquire);
        let available = tail.wrapping_sub(head);
        if available > r.capacity {
            ptr::write_bytes(dst, 0, len as usize * 2);
            return 0;
        }
        let n = available.min(len);
        let start = head & r.mask;
        let first = (r.mask + 1 - start).min(n);
        ptr::copy_nonoverlapping(
            r.samples.add(start as usize).cast::<u8>(),
            dst,
            first as usize * 2,
        );
        ptr::copy_nonoverlapping(
            r.samples.cast::<u8>(),
            dst.add(first as usize * 2),
            (n - first) as usize * 2,
        );
        ptr::write_bytes(dst.add(n as usize * 2), 0, (len - n) as usize * 2);
        (*r.head).store(head.wrapping_add(n), Release);
        n
    }
}

#[inline(always)]
fn limit(value: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    let magnitude = value.abs();
    if magnitude <= 0.98 {
        return value;
    }
    let excess = magnitude - 0.98;
    (0.98 + 0.02 * excess / (excess + 0.02)).copysign(value)
}

#[inline(always)]
fn measure(x: f32) -> (u32, u64) {
    let m = f64::from(x).abs();
    if m >= 4294.0 {
        (u32::MAX, u64::MAX / 4)
    } else {
        ((m * 1_000_000.) as u32, (m * m * 1_000_000.) as u64)
    }
}

#[inline(always)]
unsafe fn publish(value: f32, streams: &[Stream], levels: &mut [Levels]) {
    let value = if value.is_nan() { 0.0 } else { value };
    let (peak, square) = measure(value);
    for (s, meter) in streams.iter().zip(levels) {
        unsafe {
            if (*s.state).load(Relaxed) != STARTED {
                continue;
            }
            let user = f32::from_bits((*s.user_gain).load(Relaxed));
            let gain = f32::from_bits((*s.gain).load(Relaxed));
            let sample = limit(value * (user * gain).min(8.0));
            let (post_peak, post_square) = measure(sample);
            meter.samples = meter.samples.wrapping_add(1);
            meter.pre_peak = meter.pre_peak.max(peak);
            meter.post_peak = meter.post_peak.max(post_peak);
            meter.pre_squares = meter.pre_squares.wrapping_add(square);
            meter.post_squares = meter.post_squares.wrapping_add(post_square);
            (*s.captured).fetch_add(1, Relaxed);
            if !s.ring.push(sample) {
                (*s.dropped).fetch_add(1, Relaxed);
            }
        }
    }
}

/// Downmix planar input, interpolate to 48 kHz and publish to each stream.
/// # Safety
/// Caller holds the writer lifetime fence, guaranteeing that streams and
/// their counters, sample allocations, and gain values remain valid. Each
/// channel must have frames readable floats. Clock and levels are exclusive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_capture_process(
    state: *mut Clock,
    planes: *const *const f32,
    channels: u32,
    frames: u32,
    rate: f64,
    views: *const Stream,
    levels: *mut Levels,
    count: u32,
) {
    if state.is_null()
        || planes.is_null()
        || views.is_null()
        || levels.is_null()
        || !(1..=8).contains(&channels)
        || frames == 0
        || !(8000.0..=192000.0).contains(&rate)
        || count as usize > MAX_STREAMS
    {
        return;
    }
    unsafe {
        let clock = &mut *state;
        let inputs = slice::from_raw_parts(planes, channels as usize);
        let streams = slice::from_raw_parts(views, count as usize);
        let meters = slice::from_raw_parts_mut(levels, count as usize);
        if inputs.iter().any(|p| p.is_null())
            || streams.iter().any(|s| {
                !s.ring.valid()
                    || s.state.is_null()
                    || s.gain.is_null()
                    || s.user_gain.is_null()
                    || s.captured.is_null()
                    || s.dropped.is_null()
            })
        {
            return;
        }
        let step = rate / 48000.0;
        // Reject stale or corrupted interpolation state before it can turn a
        // callback into an unbounded catch-up loop. At 2^48 samples reset
        // long before f64 spacing can swallow a 1/6-frame step.
        let frame = clock.frame as f64;
        if clock.rate != rate
            || clock.frame >= 1 << 48
            || !(frame - 1.0..=frame + 4.0).contains(&clock.next_output)
        {
            clock.rate = rate;
            clock.initialized = 0;
        }
        for i in 0..frames as usize {
            let mut mono = 0.0;
            for &plane in inputs {
                mono += plane.add(i).read_unaligned();
            }
            mono /= channels as f32;
            if clock.initialized == 0 {
                publish(mono, streams, meters);
                clock.initialized = 1;
                clock.frame = 1;
                clock.next_output = step;
            } else {
                let t = clock.frame;
                clock.frame = t.wrapping_add(1);
                while clock.next_output <= t as f64 {
                    let f = clock.next_output - t.wrapping_sub(1) as f64;
                    if f >= 0.0 {
                        let value = (mono - clock.previous).mul_add(f as f32, clock.previous);
                        publish(value, streams, meters);
                    }
                    clock.next_output += step;
                }
            }
            clock.previous = mono;
        }
    }
}
