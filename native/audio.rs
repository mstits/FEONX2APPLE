//! FEONX2APPLE audio renderer and device conversion paths, for Apple silicon.
//!
//! The host owns the queue and renderer state. There are no heap allocations,
//! locks, logging, lazy coefficient generation or system calls in these kernels.
//! Derived from nxnative hle_audio.c and hle_audren.c (see LICENSE and NOTICE).

use core::{arch::aarch64::*, ptr};

const MAX_FRAMES: usize = 1024;
const CHANNELS: usize = 8;
const HISTORY: usize = 15;
const FRAME_32K: usize = MAX_FRAMES * 2 / 3 - 1;
type Frame = [i32; CHANNELS];

// Normalized, 16-tap Blackman-windowed sinc, cutoff 0.9 Nyquist. Sample k in
// phase p has x = p/3 + 7 - k and t = (x + 8)/16. Use the pinned host's
// float32 coefficients to avoid trigonometry on the first renderer callback.
#[allow(clippy::excessive_precision)]
#[rustfmt::skip]
const COEFF: [[f32; 16]; 3] = [
    [0.000538189372, -0.00335270539, 0.0109560117, -0.0257331375,
     0.0476232842, -0.0723679885, 0.0923183411, 0.900036037,
     0.0923183411, -0.0723679885, 0.0476232842, -0.0257331375,
     0.0109560117, -0.00335270539, 0.000538189372, 3.24576031e-19],
    [0.000260887056, -0.00179041526, 0.00456094043, -0.00629877625,
     -6.46053469e-17, 0.029666679, -0.125322402, 0.767216086,
     0.441534221, -0.159943312, 0.0715268701, -0.0286566745,
     0.0088736238, -0.00164768798, -9.46899497e-19, 1.99093265e-05],
    [1.99093265e-05, -9.46899497e-19, -0.00164768798, 0.0088736238,
     -0.0286566745, 0.0715268701, -0.159943312, 0.441534221,
     0.767216086, -0.125322402, 0.029666679, -6.46053469e-17,
     -0.00629877625, 0.00456094043, -0.00179041526, 0.000260887056],
];

// Stereo fold before clipping, retaining 64-bit headroom for a full-scale mix.
#[inline(always)]
fn fold([fl, fr, center, lfe, bl, br]: [i32; 6]) -> [i32; 2] {
    let both = i64::from(center) * 23167 + i64::from(lfe) * 8224;
    let side =
        |front: i32, back: i32| front.wrapping_add(((both + i64::from(back) * 23167) >> 15) as i32);
    [side(fl, bl), side(fr, br)]
}

// Match lrintf and subsequent int32 truncation even if ringing goes beyond
// +/- 2^31. Converting to i32 directly would saturate instead of wrapping.
#[inline(always)]
fn rounded(v: float32x4_t) -> int32x4_t {
    unsafe {
        let v = vrndxq_f32(v);
        let half = |x| vmovn_s64(vcvtq_s64_f64(vcvt_f64_f32(x)));
        vcombine_s32(half(vget_low_f32(v)), half(vget_high_f32(v)))
    }
}

// Advance one output frame. All eight channels share phase and tap weights.
// Feed both vectors in tap order to preserve the upstream FMA rounding.
#[inline(always)]
unsafe fn filter(input: *const i32, taps: &[f32; 16]) -> Frame {
    unsafe {
        let mut lo = vdupq_n_f32(0.);
        let mut hi = vdupq_n_f32(0.);
        for (i, &tap) in taps.iter().enumerate() {
            let row = input.add(i * CHANNELS);
            lo = vfmaq_n_f32(lo, vcvtq_f32_s32(vld1q_s32(row)), tap);
            hi = vfmaq_n_f32(hi, vcvtq_f32_s32(vld1q_s32(row.add(4))), tap);
        }
        let mut result = [0; CHANNELS];
        vst1q_s32(result.as_mut_ptr(), rounded(lo));
        vst1q_s32(result.as_mut_ptr().add(4), rounded(hi));
        result
    }
}

#[inline(always)]
unsafe fn resample(
    history: *mut i32,
    phase: *mut u32,
    n: usize,
    channels: usize,
    mut emit: impl FnMut(usize, Frame),
) -> u32 {
    // History starts with the previous 15 rows, followed by the new input.
    // The next position is in thirds of a sample, one output every 2/3.
    unsafe {
        let mut pos = phase.read() as usize;
        let mut count = 0;
        while pos < 3 * n {
            let row = history.add(pos / 3 * channels);
            let taps = &COEFF[pos % 3];
            let frame = if channels == CHANNELS {
                filter(row, taps)
            } else {
                let mut f = [0; CHANNELS];
                for (j, sample) in f.iter_mut().enumerate().take(channels) {
                    let mut v = 0.0;
                    for (k, &tap) in taps.iter().enumerate() {
                        v = tap.mul_add(row.add(k * channels + j).read() as f32, v);
                    }
                    *sample = v.round_ties_even() as i64 as i32;
                }
                f
            };
            emit(count, frame);
            count += 1;
            pos += 2;
        }
        phase.write((pos - 3 * n) as u32);
        ptr::copy(history.add(n * channels), history, HISTORY * channels);
        count as u32
    }
}

/// # Safety
/// Provide exclusive renderer history of (15+n)*channels words, phase, and
/// buffers of n input and ceil(3*n/2) output frames. Input may equal output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_audio_resample(
    history: *mut i32,
    phase: *mut u32,
    src: *const i32,
    n: u32,
    dst: *mut i32,
    channels: u32,
) -> u32 {
    let n = n as usize;
    let channels = channels as usize;
    if n > FRAME_32K
        || !(1..=CHANNELS).contains(&channels)
        || history.is_null()
        || phase.is_null()
        || src.is_null()
        || dst.is_null()
    {
        return 0;
    }
    unsafe {
        if phase.read() > 1 {
            return 0;
        }
        ptr::copy_nonoverlapping(src, history.add(HISTORY * channels), n * channels);
        resample(history, phase, n, channels, |i, frame| {
            ptr::copy_nonoverlapping(frame.as_ptr(), dst.add(i * channels), channels);
        })
    }
}

// k=1 maps to duplicate mono. As in the renderer, intermediate layouts
// (three through five inputs) use the first two channels.
#[inline(always)]
unsafe fn mix<const SURROUND: bool>(
    ch: [*const i32; 6],
    n: usize,
    mut emit: impl FnMut(usize, Frame),
) {
    for i in 0..n {
        let read = |c: usize| unsafe { ch[c].add(i).read_unaligned() };
        let (l, r) = (read(0), read(1));
        if SURROUND {
            let (c, f, b1, b2) = (read(2), read(3), read(4), read(5));
            let [left, right] = fold([l, r, c, f, b1, b2]);
            emit(i, [l, r, c, f, b1, b2, left, right]);
        } else {
            emit(i, [l, r, 0, 0, 0, 0, l, r]);
        }
    }
}

/// # Safety
/// The caller supplies k valid read-only channel pointers, each with n words,
/// an exclusive 8-channel renderer history, a phase word and a loud flag.
/// dst holds at least 1024 eight-channel frames. May read duplicate channels.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_audio_sink(
    planes: *const *const i32,
    k: u32,
    n: u32,
    rate: u32,
    history: *mut i32,
    phase: *mut u32,
    dst: *mut i16,
    loud: *mut u32,
) -> u32 {
    let n = n as usize;
    if !(1..=6).contains(&k)
        || n > MAX_FRAMES
        || planes.is_null()
        || dst.is_null()
        || loud.is_null()
    {
        return 0;
    }
    let mut ch = [ptr::null(); 6];
    unsafe {
        for (j, channel) in ch.iter_mut().enumerate().take(k as usize) {
            *channel = planes.add(j).read();
            if channel.is_null() {
                return 0;
            }
        }
        if k == 1 {
            ch[1] = ch[0]
        }
        let mut bits = vdupq_n_s16(0);
        let mut write = |i: usize, frame: Frame| {
            let lo = vqmovn_s32(vld1q_s32(frame.as_ptr()));
            let pcm = vqmovn_high_s32(lo, vld1q_s32(frame.as_ptr().add(4)));
            bits = vorrq_s16(bits, pcm);
            vst1q_s16(dst.add(i * CHANNELS), pcm);
        };
        let out = match rate {
            48000 => {
                if k == 6 {
                    mix::<true>(ch, n, &mut write)
                } else {
                    mix::<false>(ch, n, &mut write)
                }
                n as u32
            }
            32000
                if n <= FRAME_32K
                    && !history.is_null()
                    && !phase.is_null()
                    && phase.read() <= 1 =>
            {
                let stage = |i: usize, f: Frame| history.cast::<Frame>().add(HISTORY + i).write(f);
                if k == 6 {
                    mix::<true>(ch, n, stage)
                } else {
                    mix::<false>(ch, n, stage)
                }
                resample(history, phase, n, CHANNELS, write)
            }
            _ => return 0,
        };
        loud.write((vmaxvq_u16(vreinterpretq_u16_s16(bits)) != 0) as u32);
        out
    }
}

/// # Safety
/// src has n frames of [FL,FR,C,LFE,BL,BR,L,R], dst has disjoint storage for
/// n frames of two or six channels. The renderer has already folded the stereo.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_audio_route(src: *const i16, dst: *mut i16, n: usize, channels: u32) {
    if src.is_null() || dst.is_null() || n > MAX_FRAMES {
        return;
    }
    unsafe {
        match channels {
            2 => {
                let mut i = 0;
                while i + 4 <= n {
                    let lanes = vld4q_s32(src.add(i * 8).cast());
                    vst1q_s32(dst.add(i * 2).cast(), lanes.3);
                    i += 4;
                }
                for j in i..n {
                    ptr::copy_nonoverlapping(src.add(j * 8 + 6), dst.add(j * 2), 2);
                }
            }
            6 => {
                for i in 0..n {
                    ptr::copy_nonoverlapping(src.add(i * 8), dst.add(i * 6), 6);
                }
            }
            _ => {}
        }
    }
}

/// # Safety
/// src has n interleaved 5.1 frames, dst has disjoint space for n stereo frames.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_audio_fold(src: *const i16, dst: *mut i16, n: usize) {
    if n > MAX_FRAMES || src.is_null() || dst.is_null() {
        return;
    }
    unsafe {
        let mut i = 0;
        // Four frames, with each stereo pair packed in one 32-bit lane.
        // Only non-front terms enter the Q15 sum, keeping it in i32 range.
        while i + 4 <= n {
            let packed = vld3q_s32(src.add(6 * i).cast());
            let front = vreinterpretq_s16_s32(packed.0);
            let back = vreinterpretq_s16_s32(packed.2);
            let c = vshrq_n_s32::<16>(vshlq_n_s32::<16>(packed.1));
            let lfe = vshrq_n_s32::<16>(packed.1);
            let shared = vmlaq_n_s32(vmulq_n_s32(c, 23167), lfe, 8224);
            let pair = |x, y, both| {
                let delta = vshrq_n_s32::<15>(vmlal_n_s16(both, y, 23167));
                vqmovn_s32(vaddw_s16(delta, x))
            };
            let lo = pair(
                vget_low_s16(front),
                vget_low_s16(back),
                vzip1q_s32(shared, shared),
            );
            let hi = pair(
                vget_high_s16(front),
                vget_high_s16(back),
                vzip2q_s32(shared, shared),
            );
            vst1q_s16(dst.add(i * 2), vcombine_s16(lo, hi));
            i += 4;
        }
        for j in i..n {
            let f = src.cast::<[i16; 6]>().add(j).read().map(i32::from);
            for (k, v) in fold(f).into_iter().enumerate() {
                dst.add(j * 2 + k).write(v.clamp(-32768, 32767) as i16);
            }
        }
    }
}

/// # Safety
/// data provides n writable initialized PCM16 samples.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_audio_gain(data: *mut i16, n: usize, gain: f32) {
    if data.is_null() {
        return;
    }
    for i in 0..n {
        unsafe {
            let p = data.add(i);
            p.write((f32::from(p.read()) * gain) as i16);
        }
    }
}

/// # Safety
/// src and dst address disjoint buffers of n float and PCM16 samples.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_audio_pcm(src: *const f32, dst: *mut i16, n: usize) {
    if src.is_null() || dst.is_null() {
        return;
    }
    for i in 0..n {
        unsafe {
            dst.add(i)
                .write((src.add(i).read_unaligned() * 32767.) as i16);
        }
    }
}
