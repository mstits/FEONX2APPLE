//! Decoder timing, VideoToolbox suspension and libvpx support shared by
//! nn::movie and nn::codec. Derived from nxnative hle_movie.c (LICENSE, NOTICE).
use crate::video::{Picture, feo_video_nv12, feo_video_rgba};
use core::{
    ffi::{c_char, c_void},
    sync::atomic::{AtomicI32, AtomicU64, Ordering::Relaxed},
};
use std::sync::{Condvar, LazyLock, Mutex};

type Ptr = *mut c_void;

unsafe extern "C" {
    fn now_ns() -> u64;
    fn dm_log(format: *const c_char, ...);
    fn sysconf(name: i32) -> i64;
    fn vpx_codec_vp8_dx() -> Ptr;
    fn vpx_codec_vp9_dx() -> Ptr;
    fn vpx_codec_dec_init_ver(
        ctx: Ptr,
        iface: Ptr,
        cfg: *const DecoderConfig,
        flags: i64,
        version: i32,
    ) -> i32;
    fn vpx_codec_control_(ctx: Ptr, id: i32, ...) -> i32;
}

// Keep the cancellation word in the caller's movie_vt_control. Both the
// worker and Stop/Flush touch it only while holding the activity lock.
static ACTIVE: Mutex<bool> = Mutex::new(true);
static WAKE: Condvar = Condvar::new();

#[unsafe(no_mangle)]
extern "C" fn dm_movie_active(active: i32) {
    *ACTIVE.lock().unwrap() = active != 0;
    WAKE.notify_all();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn movie_vt_cancel(control: Ptr) {
    let _guard = ACTIVE.lock().unwrap();
    unsafe { control.cast::<i32>().write(1) };
    WAKE.notify_all();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn movie_vt_continue(control: Ptr) {
    let _guard = ACTIVE.lock().unwrap();
    unsafe { control.cast::<i32>().write(0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn movie_vt_wait(control: Ptr) -> i32 {
    i32::from(unsafe { movie_vt_wait_unavailable(control) } >= 0)
}

// A null control permits uncancellable waits. An active app's decoder
// creation failure (0) must be distinguished from resuming after a wait (1).
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_vt_wait_unavailable(control: Ptr) -> i32 {
    let mut active = ACTIVE.lock().unwrap();
    let inactive = !*active;
    loop {
        if !control.is_null() && unsafe { control.cast::<i32>().read() } != 0 {
            return -1;
        }
        if *active {
            return i32::from(inactive);
        }
        active = WAKE.wait(active).unwrap();
    }
}

const PLAYING_NS: u64 = 500_000_000;
const GAPS: usize = 7; // Eight pictures smooth out timestamps rounded to milliseconds.

#[derive(Default, Clone, Copy)]
struct Sample {
    ts: i64,
    wall: u64,
    presents: u64,
    decode: u64,
}

#[derive(Default, Clone, Copy)]
struct Slot {
    decoder: usize, // Identity only. A slot never borrows the decoder or its name.
    unknown_hz: i32,
    last: Sample,
    gaps: [Sample; GAPS],
    count: usize,
    rate: i32,
    logged_rate: i32,
    starved: bool,
    pictures: u32,
    base: Sample,
    pace: u32,
}

static PRESENTS: AtomicU64 = AtomicU64::new(0);
static TARGET: AtomicI32 = AtomicI32::new(0);
static SLOTS: LazyLock<Mutex<[Slot; 8]>> = LazyLock::new(|| Mutex::new(Default::default()));

#[unsafe(no_mangle)]
extern "C" fn dm_movie_present(presents: u64, target: i32) {
    PRESENTS.store(presents, Relaxed);
    TARGET.store(target, Relaxed);
}

pub(crate) fn reset_pacing() {
    SLOTS.lock().unwrap().fill(Slot::default());
    dm_movie_present(0, 0);
}

// Discard one hitch (first longest gap, including ties). A slow decoder,
// a player taking two frames per present and a stalled presenter must not
// trigger the cap lift.
fn starvation(gaps: &[Sample; GAPS]) -> Option<(f64, u64)> {
    let mut skip = 0;
    for (i, gap) in gaps.iter().enumerate() {
        if gap.wall > gaps[skip].wall {
            skip = i;
        }
    }
    let mut sum = Sample::default();
    for (i, gap) in gaps.iter().enumerate() {
        if i != skip {
            sum.ts += gap.ts;
            sum.wall += gap.wall;
            sum.presents = sum.presents.wrapping_add(gap.presents);
            sum.decode = sum.decode.wrapping_add(gap.decode);
        }
    }
    if sum.wall != 0
        && sum.presents != 0
        && (sum.presents as i32).wrapping_add(1) >= (GAPS - 1) as i32
        && sum.ts * 4 < sum.wall as i64 * 3
        && sum.decode.wrapping_mul(2) < sum.wall
    {
        Some((sum.ts as f64 / sum.wall as f64, sum.presents))
    } else {
        None
    }
}

impl Slot {
    fn hz(&self, now: u64, target: i32) -> i32 {
        if self.decoder == 0 || now.wrapping_sub(self.last.wall) >= PLAYING_NS {
            return 0;
        }
        let rate = if self.rate == 0 && self.pictures >= 3 {
            self.unknown_hz
        } else {
            self.rate
        };
        if (1..50).contains(&target) && rate >= 50 && !self.starved {
            return 0;
        }
        rate
    }

    fn update_rate(&mut self, next: Sample, dt: i64) {
        let wall = next.wall.checked_sub(self.last.wall).unwrap_or(PLAYING_NS);
        if !(4_000_001..200_000_000).contains(&dt) || wall >= PLAYING_NS {
            // Preserve the previous estimate across seeks, loops and pauses.
            self.count = 0;
            return;
        }
        if self.count == GAPS {
            self.gaps.copy_within(1.., 0);
            self.count -= 1;
        }
        self.gaps[self.count] = Sample {
            ts: dt,
            wall,
            presents: next.presents.saturating_sub(self.last.presents),
            decode: next.decode,
        };
        self.count += 1;
        let span: i64 = self.gaps[..self.count].iter().map(|g| g.ts).sum();
        self.rate = ((self.count as i64 * 1_000_000_000 + span / 2) / span) as i32;
    }
}

// The decoder must provide a NUL-terminated library name for this call.
// Logging never retains it past the return to the caller.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_movie_picture(
    decoder: *const c_void,
    lib: *const c_char,
    ts: i64,
    unknown_hz: i32,
    decode: u64,
) {
    let next = Sample {
        ts,
        wall: unsafe { now_ns() },
        presents: PRESENTS.load(Relaxed),
        decode,
    };
    let target = TARGET.load(Relaxed);
    let mut slots = SLOTS.lock().unwrap();
    let id = decoder.addr();
    let slot = if let Some(s) = slots.iter_mut().find(|s| s.decoder == id) {
        s
    } else {
        // Prefer a vacant slot, then evict the decoder idle longest.
        let spare = slots
            .iter_mut()
            .min_by_key(|s| (s.decoder != 0, s.last.wall))
            .unwrap();
        *spare = Slot {
            decoder: id,
            unknown_hz,
            ..Slot::default()
        };
        spare
    };

    let dt = if slot.pictures == 0 {
        0
    } else {
        ts.wrapping_sub(slot.last.ts)
    };
    slot.update_rate(next, dt);
    if slot.count == GAPS
        && (1..50).contains(&target)
        && slot.rate >= 50
        && !slot.starved
        && let Some((speed, presents)) = starvation(&slot.gaps)
    {
        slot.starved = true;
        unsafe {
            dm_log(
                c"[dm] [movie] %s decoder %p: %d pictures a second playing at %.2f× (%d pictures in %llu presents): lifting the %d fps cap".as_ptr(),
                lib, decoder, slot.rate, speed, (GAPS - 1) as i32, presents, target,
            );
        }
    }

    if slot.pictures == 0 || !(0..=1_000_000_000).contains(&dt) {
        slot.base = next;
        slot.pace = 0;
    } else {
        slot.pace += 1;
        if slot.pace == 600 {
            unsafe {
                dm_log(
                    c"[dm] [movie] %s decoder %p: %.2f s of pictures in %.2f s (%d pictures a second)".as_ptr(),
                    lib, decoder, ts.wrapping_sub(slot.base.ts) as f64 / 1e9,
                    next.wall.wrapping_sub(slot.base.wall) as f64 / 1e9, slot.rate,
                );
            }
            slot.base = next;
            slot.pace = 0;
        }
    }
    if slot.count == GAPS && slot.rate.abs_diff(slot.logged_rate) > 1 {
        unsafe {
            dm_log(
                c"[dm] [movie] %s decoder %p: %d pictures a second".as_ptr(),
                lib,
                decoder,
                slot.rate,
            );
        }
        slot.logged_rate = slot.rate;
    }
    slot.last = next;
    slot.pictures = slot.pictures.wrapping_add(1);
}

#[unsafe(no_mangle)]
extern "C" fn dm_movie_stopped(decoder: *const c_void) {
    for slot in SLOTS.lock().unwrap().iter_mut() {
        if slot.decoder == decoder.addr() {
            *slot = Slot::default();
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_movie_hz() -> i32 {
    let now = unsafe { now_ns() };
    let target = TARGET.load(Relaxed);
    SLOTS
        .lock()
        .unwrap()
        .iter()
        .fold(0, |hz, slot| hz.max(slot.hz(now, target)))
}

pub(crate) fn vp8_size(packet: &[u8]) -> Option<(i32, i32)> {
    let &[tag, _, _, 0x9d, 1, 0x2a, x, xx, y, yy, ..] = packet else {
        return None;
    };
    let width = u16::from_le_bytes([x, xx]) & 0x3fff;
    let height = u16::from_le_bytes([y, yy]) & 0x3fff;
    (tag & 1 == 0 && width != 0 && height != 0).then_some((width.into(), height.into()))
}

pub(crate) fn vp9_size(packet: &[u8]) -> Option<(i32, i32)> {
    // The uncompressed header is MSB first, except the profile's low bit
    // precedes its high bit. The reader visits at most ten bytes.
    let mut bit = 0;
    let mut read = |count: usize| -> Option<i32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = *packet.get(bit / 8)?;
            value = (value << 1) | i32::from(byte >> (7 - bit % 8) & 1);
            bit += 1;
        }
        Some(value)
    };
    if read(2)? != 2 {
        return None;
    }
    let profile = read(1)? | (read(1)? << 1);
    if profile == 3 {
        read(1)?;
    }
    if read(2)? != 0 {
        // show_existing_frame or inter frame
        return None;
    }
    read(2)?; // show_frame, error_resilient_mode
    if read(24)? != 0x498342 {
        return None;
    }
    if profile >= 2 {
        read(1)?; // bit depth
    }
    let rgb = read(3)? == 7;
    if !rgb {
        read(1)?; // range
    }
    if profile & 1 != 0 {
        read(if rgb { 1 } else { 3 })?;
    }
    Some((read(16)? + 1, read(16)? + 1))
}

#[repr(C)]
struct DecoderConfig {
    threads: u32,
    width: u32,
    height: u32,
}

pub(crate) fn md_threads() -> i32 {
    const SC_NPROCESSORS_ONLN: i32 = 58; // Darwin unistd.h
    if unsafe { sysconf(SC_NPROCESSORS_ONLN) } >= 8 {
        4
    } else {
        2
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn md_vpx_open(ctx: Ptr, vp9: i32, width: u32, height: u32) -> i32 {
    const VPX_DECODER_ABI_VERSION: i32 = 12;
    const VP9D_SET_ROW_MT: i32 = 268;
    let config = DecoderConfig {
        threads: md_threads() as u32,
        width,
        height,
    };
    unsafe {
        let iface = if vp9 != 0 {
            vpx_codec_vp9_dx()
        } else {
            vpx_codec_vp8_dx()
        };
        let error = vpx_codec_dec_init_ver(ctx, iface, &config, 0, VPX_DECODER_ABI_VERSION);
        if error == 0 && vp9 != 0 {
            vpx_codec_control_(ctx, VP9D_SET_ROW_MT, 1i32);
        }
        error
    }
}

// vpx_image_t through stride[]. The allocation and ownership suffix is
// private to libvpx. The image and its planes are borrowed for one conversion.
#[repr(C)]
pub(crate) struct VpxImage {
    pub(crate) fmt: u32,
    pub(crate) cs: u32,
    pub(crate) range: u32,
    storage: [u32; 3],
    pub(crate) d_w: u32,
    pub(crate) d_h: u32,
    render: [u32; 2],
    subsample: [u32; 2],
    pub(crate) planes: [*const u8; 4],
    pub(crate) stride: [i32; 4],
}
const _: () = assert!(size_of::<VpxImage>() == 96 && size_of::<DecoderConfig>() == 12);

impl VpxImage {
    fn picture(&self, height: i32) -> Picture {
        Picture {
            planes: [self.planes[0], self.planes[1], self.planes[2]],
            stride: [self.stride[0], self.stride[1], self.stride[2]],
            width: self.d_w,
            height: self.d_h,
            full: i32::from(self.range == 1),
            bt709: i32::from(self.cs == 2 || (self.cs == 0 && height >= 720)),
        }
    }
}

// The caller supplies disjoint writable output (w*h*3/2 or w*h*4 bytes)
// and readable, possibly cropped I420 planes for the NEON kernels.
#[unsafe(no_mangle)]
unsafe extern "C" fn md_nv12(image: *const VpxImage, dst: *mut u8, w: i32, h: i32) {
    let Some(image) = (unsafe { image.as_ref() }) else {
        return;
    };
    if dst.is_null() || w <= 0 || h <= 0 {
        return;
    }
    let pic = image.picture(h);
    unsafe { feo_video_nv12(&pic, dst, dst.add(w as usize * h as usize), w, h) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn md_rgba(image: *const VpxImage, dst: *mut u8, w: i32, h: i32) {
    let Some(image) = (unsafe { image.as_ref() }) else {
        return;
    };
    if dst.is_null() || w <= 0 || h <= 0 {
        return;
    }
    let pic = image.picture(h);
    unsafe { feo_video_rgba(&pic, dst, w, h, w as usize * 4) };
}
