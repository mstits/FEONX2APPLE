// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Hardware Opus uses the host's private libopus. Guest modules may export
//! incompatible decoder symbols. A C++ object shares its embedded C decoder
//! with callers of the C API. SDK 21 adds a synchronous batch and event API.
use crate::force::{Entry, service};
use std::{
    collections::VecDeque,
    ffi::{CStr, c_char, c_void},
    ptr::{self, NonNull},
    sync::{
        Arc, Mutex, MutexGuard, Once, Weak,
        atomic::{AtomicU32, Ordering},
    },
};

type Ptr = *mut c_void;
type Input = *const u8;
const INVALID_DATA: i32 = 6;
const INSUFFICIENT: i32 = 7;
const INVALID_WORK: i32 = 8;
const INVALID_MAPPING: i32 = 11;
const UNAVAILABLE: i32 = 0x3a6f;
const SINGLE: u32 = 0x4f50_5531;
const MULTI: u32 = 0x4f50_5532;
const RESET: i32 = 4028;
const MAX_PACKET: usize = 0x1800;
const MAX_PCM: usize = 960 * 2 * 2 * 3;

unsafe extern "C" {
    fn dm_bigstack_enter_n();
    fn dm_log(format: *const c_char, ...);
    fn objmap_get(key: *const c_void) -> Ptr;
    fn objmap_put(key: *const c_void, value: Ptr);
    fn objmap_del(key: *const c_void) -> Ptr;
    fn hle_bind_system_event(event: Ptr, auto: i32);
    fn hle_system_event_binding(event: Ptr) -> u64;
    fn hle_signal_system_event_binding(binding: u64) -> i32;

    fn opus_decoder_get_size(channels: i32) -> i32;
    fn opus_multistream_decoder_get_size(streams: i32, stereo: i32) -> i32;
    fn opus_decoder_create(rate: i32, channels: i32, error: *mut i32) -> Ptr;
    fn opus_multistream_decoder_create(
        rate: i32,
        channels: i32,
        streams: i32,
        stereo: i32,
        mapping: Input,
        error: *mut i32,
    ) -> Ptr;
    fn opus_decoder_destroy(dec: Ptr);
    fn opus_multistream_decoder_destroy(dec: Ptr);
    fn opus_decoder_ctl(dec: Ptr, request: i32, ...) -> i32;
    fn opus_multistream_decoder_ctl(dec: Ptr, request: i32, ...) -> i32;
    fn opus_packet_get_nb_samples(input: Input, len: i32, rate: i32) -> i32;
    fn opus_decode(dec: Ptr, input: Input, len: i32, output: *mut i16, max: i32, fec: i32) -> i32;
    fn opus_multistream_decode(
        dec: Ptr,
        input: Input,
        len: i32,
        output: *mut i16,
        max: i32,
        fec: i32,
    ) -> i32;
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cold]
fn fatal(message: &CStr, key: Ptr) -> ! {
    unsafe { dm_log(message.as_ptr(), key) };
    std::process::abort()
}

#[derive(Clone, Copy)]
struct Format {
    rate: i32,
    channels: i32,
    streams: i32,
    stereo: i32,
}

impl Format {
    fn single(rate: i32, channels: i32) -> Self {
        Self {
            rate,
            channels,
            streams: 0,
            stereo: 0,
        }
    }

    fn size(self, kind: u32) -> usize {
        let Self {
            rate,
            channels,
            streams,
            stereo,
        } = self;
        if !matches!(rate, 8000 | 12000 | 16000 | 24000 | 48000) {
            return 0;
        }
        let size = if kind == SINGLE {
            if !matches!(channels, 1 | 2) {
                return 0;
            }
            unsafe { opus_decoder_get_size(channels) }
        } else {
            if !(1..=255).contains(&channels)
                || !(1..=255).contains(&streams)
                || !(0..=streams).contains(&stereo)
                || streams + stereo > 255
            {
                return 0;
            }
            unsafe { opus_multistream_decoder_get_size(streams, stereo) }
        };
        size.max(0) as usize
    }
}

struct Decoder {
    state: NonNull<c_void>,
    format: Format,
    scratch: Vec<i16>,
}
// SAFETY: libopus keeps the state in one owned allocation. Each decoder
// is accessed exclusively under its mutex and has no thread affinity.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            if self.format.streams == 0 {
                opus_decoder_destroy(self.state.as_ptr());
            } else {
                opus_multistream_decoder_destroy(self.state.as_ptr());
            }
        }
    }
}

impl Decoder {
    // The caller validates the format via size before constructing a decoder.
    unsafe fn new(format: Format, mapping: Input) -> Result<Self, i32> {
        let Format {
            rate,
            channels,
            streams,
            stereo,
        } = format;
        let mut error = 0;
        let raw = if streams == 0 {
            unsafe { opus_decoder_create(rate, channels, &mut error) }
        } else {
            if mapping.is_null() {
                return Err(INVALID_MAPPING);
            }
            // The guest supplies one channel index per output. Index 255 mutes it.
            let map = unsafe { std::slice::from_raw_parts(mapping, channels as usize) };
            if map
                .iter()
                .any(|&i| i != 255 && i32::from(i) >= streams + stereo)
            {
                return Err(INVALID_MAPPING);
            }
            unsafe {
                opus_multistream_decoder_create(
                    rate, channels, streams, stereo, mapping, &mut error,
                )
            }
        };
        if error == -7 {
            // OPUS_ALLOC_FAIL is fatal, as in the host allocator.
            let msg = if streams == 0 {
                c"[dm] FATAL Opus decoder calloc"
            } else {
                c"[dm] FATAL Opus multi-stream decoder calloc"
            };
            unsafe { dm_log(msg.as_ptr()) };
            std::process::abort();
        }
        let state = NonNull::new(raw).ok_or(INVALID_WORK)?;
        Ok(Self {
            state,
            format,
            scratch: Vec::new(),
        })
    }

    fn reset(&mut self) {
        unsafe {
            if self.format.streams == 0 {
                opus_decoder_ctl(self.state.as_ptr(), RESET);
            } else {
                opus_multistream_decoder_ctl(self.state.as_ptr(), RESET);
            }
        }
    }

    // Input starts with a big-endian payload length and four bytes of final
    // range. Decode one packet only, even when the next packet follows it.
    unsafe fn decode(
        &mut self,
        out: *mut i16,
        bytes: usize,
        input: Input,
        len: usize,
    ) -> Result<(usize, i32), i32> {
        if input.is_null() || len < 8 {
            return Err(INVALID_DATA);
        }
        let size = i32::from_be(unsafe { input.cast::<i32>().read_unaligned() });
        if size <= 0 || size as usize > len - 8 {
            return Err(INVALID_DATA);
        }
        let payload = unsafe { input.add(8) };
        let samples = unsafe { opus_packet_get_nb_samples(payload, size, self.format.rate) };
        if samples <= 0 {
            return Err(INVALID_DATA);
        }
        let capacity = (bytes / (2 * self.format.channels as usize)).min(i32::MAX as usize) as i32;
        if out.is_null() || capacity < samples {
            return Err(INSUFFICIENT);
        }
        let state = self.state.as_ptr();
        // SAFETY: The guest provides non-overlapping packet and PCM ranges.
        // Capacity is in complete frames, including for multi-stream output.
        let n = unsafe {
            if self.format.streams == 0 {
                opus_decode(state, payload, size, out, capacity, 0)
            } else {
                opus_multistream_decode(state, payload, size, out, capacity, 0)
            }
        };
        match n {
            -3 => Err(9), // OPUS_INTERNAL_ERROR -> broken data
            -5 => Err(5), // OPUS_UNIMPLEMENTED
            -4 => Err(INVALID_DATA),
            ..0 => Err(4),
            _ => Ok((size as usize + 8, n)),
        }
    }
}

unsafe fn store<T>(out: *mut T, value: T) {
    if !out.is_null() {
        unsafe { out.write_unaligned(value) };
    }
}

#[repr(C)]
struct Direct {
    kind: u32,
    decoder: Mutex<Decoder>,
}

fn body(object: Ptr) -> Ptr {
    if object.is_null() {
        object
    } else {
        object.wrapping_byte_add(8)
    }
}

// Guest object lifetime rules exclude concurrent initialization/finalization
// of the same key. Only the host puts Direct and Managed boxes in these slots.
unsafe fn direct_kind(raw: Ptr) -> u32 {
    if raw.is_null() {
        0
    } else {
        unsafe { raw.cast::<u32>().read_unaligned() }
    }
}

unsafe fn remove(hw: Ptr, kind: Option<u32>) {
    let raw = unsafe { objmap_del(hw) };
    if raw.is_null() {
        return;
    }
    let actual = unsafe { direct_kind(raw) };
    if let Some(expected) = kind {
        if expected != actual {
            fatal(
                if expected == MULTI {
                    c"[dm] FATAL Opus multi-stream decoder %p has wrong kind"
                } else {
                    c"[dm] FATAL Opus decoder %p has wrong kind"
                },
                hw,
            )
        }
        unsafe { hw.cast::<u64>().write_unaligned(0) };
    } else if !matches!(actual, SINGLE | MULTI) {
        unsafe {
            dm_log(
                c"[dm] FATAL Opus decoder %p has unknown kind %#x".as_ptr(),
                raw,
                actual,
            )
        };
        std::process::abort();
    }
    drop(unsafe { Box::from_raw(raw.cast::<Direct>()) });
}

unsafe fn initialize(
    hw: Ptr,
    kind: u32,
    format: Format,
    mapping: Input,
    buf: Ptr,
    size: usize,
) -> i32 {
    let need = format.size(kind);
    if hw.is_null() || buf.is_null() || need == 0 || size < need {
        return INVALID_WORK;
    }
    let decoder = match unsafe { Decoder::new(format, mapping) } {
        Ok(decoder) => decoder,
        Err(e) => return e,
    };
    let object = Box::new(Direct {
        kind,
        decoder: Mutex::new(decoder),
    });
    unsafe {
        remove(hw, None);
        objmap_put(hw, Box::into_raw(object).cast());
        // SDK IsInitialized can also read this flag inline.
        hw.cast::<u64>().write_unaligned(1);
    }
    0
}

unsafe fn with_decoder<T>(hw: Ptr, kind: u32, f: impl FnOnce(&mut Decoder) -> T) -> T {
    if kind == SINGLE
        && let Some(managed) = unsafe { managed(hw) }
    {
        return f(&mut lock(&managed.channel).decoder);
    }
    let raw = unsafe { objmap_get(hw) };
    if unsafe { direct_kind(raw) } != kind {
        fatal(
            if kind == MULTI {
                c"[dm] FATAL Opus multi-stream decoder %p was not initialized by the host"
            } else {
                c"[dm] FATAL Opus decoder %p was not initialized by the host"
            },
            hw,
        );
    }
    let direct = unsafe { &*raw.cast::<Direct>() };
    f(&mut lock(&direct.decoder))
}

extern "C" fn work_size(rate: i32, channels: i32, _: i32) -> usize {
    work_size2(rate, channels)
}
extern "C" fn work_size2(rate: i32, channels: i32) -> usize {
    Format::single(rate, channels).size(SINGLE)
}
extern "C" fn ms_work_size(rate: i32, channels: i32, streams: i32, stereo: i32) -> usize {
    Format {
        rate,
        channels,
        streams,
        stereo,
    }
    .size(MULTI)
}
extern "C" fn ms_work_size5(rate: i32, channels: i32, streams: i32, stereo: i32, _: i32) -> usize {
    ms_work_size(rate, channels, streams, stereo)
}
extern "C" fn cpp_work_size(_: Ptr, rate: i32, channels: i32) -> usize {
    work_size2(rate, channels)
}
extern "C" fn ms_cpp_work_size(
    _: Ptr,
    rate: i32,
    channels: i32,
    streams: i32,
    stereo: i32,
) -> usize {
    ms_work_size(rate, channels, streams, stereo)
}
unsafe extern "C" fn init(hw: Ptr, rate: i32, channels: i32, buf: Ptr, size: usize, _: i32) -> i32 {
    unsafe {
        initialize(
            hw,
            SINGLE,
            Format::single(rate, channels),
            ptr::null(),
            buf,
            size,
        )
    }
}
unsafe extern "C" fn ms_init(
    hw: Ptr,
    rate: i32,
    channels: i32,
    streams: i32,
    stereo: i32,
    mapping: Input,
    buf: Ptr,
    size: usize,
    _: i32,
) -> i32 {
    unsafe {
        initialize(
            hw,
            MULTI,
            Format {
                rate,
                channels,
                streams,
                stereo,
            },
            mapping,
            buf,
            size,
        )
    }
}
unsafe extern "C" fn cpp_init(object: Ptr, rate: i32, channels: i32, buf: Ptr, size: usize) -> i32 {
    unsafe { init(body(object), rate, channels, buf, size, 0) }
}
unsafe extern "C" fn ms_cpp_init(
    object: Ptr,
    rate: i32,
    channels: i32,
    streams: i32,
    stereo: i32,
    mapping: Input,
    buf: Ptr,
    size: usize,
) -> i32 {
    unsafe {
        ms_init(
            body(object),
            rate,
            channels,
            streams,
            stereo,
            mapping,
            buf,
            size,
            0,
        )
    }
}
extern "C" fn time(_: Ptr) -> i64 {
    0
}

unsafe extern "C" fn fini(hw: Ptr) {
    let raw = unsafe { objmap_del(manager_key(hw)) };
    if raw.is_null() {
        unsafe { remove(hw, Some(SINGLE)) };
    } else {
        let managed = unsafe { Box::from_raw(raw.cast::<Managed>()) };
        managed.clear(true);
    }
}
unsafe extern "C" fn ms_fini(hw: Ptr) {
    unsafe { remove(hw, Some(MULTI)) }
}
unsafe extern "C" fn reset(hw: Ptr) {
    if let Some(managed) = unsafe { managed(hw) } {
        managed.clear(false);
    } else {
        unsafe { with_decoder(hw, SINGLE, Decoder::reset) }
    }
}
unsafe extern "C" fn ms_reset(hw: Ptr) {
    unsafe { with_decoder(hw, MULTI, Decoder::reset) }
}

macro_rules! getter {
    ($getter:ident, $member:ident, $kind:ident, $field:ident) => {
        unsafe extern "C" fn $getter(hw: Ptr) -> i32 {
            unsafe { with_decoder(hw, $kind, |d| d.format.$field) }
        }
        unsafe extern "C" fn $member(object: Ptr) -> i32 {
            unsafe { $getter(body(object)) }
        }
    };
}
getter!(rate, cpp_rate, SINGLE, rate);
getter!(ch, cpp_ch, SINGLE, channels);
getter!(ms_rate, ms_cpp_rate, MULTI, rate);
getter!(ms_ch, ms_cpp_ch, MULTI, channels);
getter!(ms_total, ms_cpp_total, MULTI, streams);
getter!(ms_stereo, ms_cpp_stereo, MULTI, stereo);

macro_rules! decoder_api {
    ($kind:ident, $is_init:ident, $fini:ident, $cpp_fini:ident, $reset:ident, $cpp_reset:ident,
     $decode:ident, $interleaved:ident, $planar:ident, $context:ident, $warning:expr) => {
        unsafe extern "C" fn $is_init(object: Ptr) -> i32 {
            i32::from(
                !object.is_null() && unsafe { direct_kind(objmap_get(body(object))) } == $kind,
            )
        }
        unsafe extern "C" fn $cpp_fini(object: Ptr) {
            if !object.is_null() {
                unsafe { $fini(body(object)) };
            }
        }
        unsafe extern "C" fn $cpp_reset(object: Ptr) {
            unsafe { $reset(body(object)) }
        }
        unsafe extern "C" fn $decode(
            hw: Ptr,
            consumed: *mut usize,
            samples: *mut i32,
            out: *mut i16,
            bytes: usize,
            input: Input,
            len: usize,
        ) -> i32 {
            unsafe {
                with_decoder(hw, $kind, |d| match d.decode(out, bytes, input, len) {
                    Ok((used, n)) => {
                        store(consumed, used);
                        store(samples, n);
                        0
                    }
                    Err(e) => e,
                })
            }
        }
        unsafe extern "C" fn $interleaved(
            object: Ptr,
            consumed: *mut usize,
            samples: *mut i32,
            out: *mut i16,
            bytes: usize,
            input: Input,
            len: usize,
        ) -> i32 {
            unsafe { $decode(body(object), consumed, samples, out, bytes, input, len) }
        }
        unsafe extern "C" fn $planar(
            object: Ptr,
            consumed: *mut usize,
            samples: *mut i32,
            planes: *mut *mut i16,
            channels: i32,
            bytes: usize,
            input: Input,
            len: usize,
        ) -> i32 {
            unsafe {
                with_decoder(body(object), $kind, |d| {
                    if planes.is_null() || channels < d.format.channels || bytes == 0 {
                        return INSUFFICIENT;
                    }
                    let count = d.format.channels as usize;
                    let total = bytes.min(5760 * 2) * count;
                    // Reuse the scratch space after the first planar frame.
                    d.scratch.resize(total / 2, 0);
                    let pcm = d.scratch.as_mut_ptr();
                    let (used, n) = match d.decode(pcm, total, input, len) {
                        Ok(result) => result,
                        Err(e) => return e,
                    };
                    // The SDK consumes a valid packet before checking each plane.
                    store(consumed, used);
                    let outputs = std::slice::from_raw_parts(planes, count);
                    if outputs.iter().any(|p| p.is_null()) {
                        return INSUFFICIENT;
                    }
                    for (i, frame) in d.scratch.chunks_exact(count).take(n as usize).enumerate() {
                        for (&out, &value) in outputs.iter().zip(frame) {
                            out.add(i).write_unaligned(value);
                        }
                    }
                    store(samples, n);
                    0
                })
            }
        }
        unsafe extern "C" fn $context(object: Ptr, _: Input, size: usize) -> i32 {
            static WARNING: Once = Once::new();
            WARNING.call_once(|| unsafe { dm_log($warning.as_ptr(), size) });
            let hw = body(object);
            if !object.is_null() && !unsafe { objmap_get(hw) }.is_null() {
                unsafe { with_decoder(hw, $kind, Decoder::reset) };
            }
            0
        }
    };
}
decoder_api!(SINGLE, cpp_is_init, fini, cpp_fini, reset, cpp_reset, decode, cpp_decode_interleaved, cpp_decode_planar, cpp_set_context,
    c"[dm] [RED] codec: HardwareOpusDecoder::SetContext called (%zu bytes); resetting host decoder state");
decoder_api!(MULTI, ms_cpp_is_init, ms_fini, ms_cpp_fini, ms_reset, ms_cpp_reset, ms_decode, ms_cpp_decode_interleaved, ms_cpp_decode_planar, ms_cpp_set_context,
    c"[dm] [RED] codec: HardwareOpusMultiStreamDecoder::SetContext called (%zu bytes); resetting host decoder state");

// The manager and its guest decoders can be finalized in either order.
// While both exist, take the manager lock before a channel lock. Direct
// decoding on a managed decoder needs only its channel lock.
struct Channel {
    decoder: Decoder,
    waiting: VecDeque<Vec<u8>>,
    done: VecDeque<Vec<i16>>,
}
struct Manager {
    event: usize,
    io_total: i32,
    io_used: i32,
    dec_total: i32,
    channels: Vec<Arc<Mutex<Channel>>>,
}
struct Managed {
    owner: Weak<Mutex<Manager>>,
    channel: Arc<Mutex<Channel>>,
}

impl Managed {
    fn clear(&self, detach: bool) {
        let owner = self.owner.upgrade();
        let mut manager = owner.as_deref().map(lock);
        let mut channel = lock(&self.channel);
        if let Some(m) = manager.as_mut() {
            m.io_used -= (channel.waiting.len() + channel.done.len()) as i32;
            if detach
                && let Some(i) = m
                    .channels
                    .iter()
                    .position(|c| Arc::ptr_eq(c, &self.channel))
            {
                m.channels.swap_remove(i);
            }
        }
        if !detach {
            channel.waiting.clear();
            channel.done.clear();
            channel.decoder.reset();
        }
    }
}

fn manager_key(hw: Ptr) -> Ptr {
    hw.wrapping_byte_add(1)
}

unsafe fn managed<'a>(hw: Ptr) -> Option<&'a Managed> {
    unsafe { objmap_get(manager_key(hw)).cast::<Managed>().as_ref() }
}

unsafe fn required<'a>(hw: Ptr) -> &'a Managed {
    unsafe { managed(hw) }.unwrap_or_else(|| {
        fatal(
            c"[dm] FATAL Opus decoder %p was not initialized by the host",
            hw,
        )
    })
}

type Owner = Arc<Mutex<Manager>>;
unsafe fn manager<'a>(gm: Ptr) -> &'a Owner {
    let raw = unsafe { gm.cast::<*mut Owner>().read_unaligned() };
    unsafe { raw.as_ref() }.unwrap_or_else(|| {
        fatal(
            c"[dm] FATAL Opus decoder manager %p was not initialized by the host",
            gm,
        )
    })
}

extern "C" fn mgr_work_size(_: i32, _: i32, _: i64, _: i32, _: i32) -> usize {
    0x1000
}

unsafe extern "C" fn mgr_init(
    gm: Ptr,
    event: Ptr,
    _: i32,
    _: i32,
    _: i64,
    decoders: i32,
    io: i32,
    _: Ptr,
    _: usize,
) -> i32 {
    let owner = Arc::new(Mutex::new(Manager {
        event: event as usize,
        io_total: io,
        io_used: 0,
        dec_total: decoders.max(1),
        channels: Vec::new(),
    }));
    unsafe {
        hle_bind_system_event(event, 1);
        gm.cast::<*mut Owner>()
            .write_unaligned(Box::into_raw(Box::new(owner)));
    }
    0
}

unsafe extern "C" fn mgr_fini(gm: Ptr) {
    let slot = gm.cast::<*mut Owner>();
    let raw = unsafe { slot.read_unaligned() };
    if !raw.is_null() {
        unsafe {
            slot.write_unaligned(ptr::null_mut());
            drop(Box::from_raw(raw));
        }
    }
}

macro_rules! pool_count {
    ($name:ident, $m:ident, $expr:expr) => {
        unsafe extern "C" fn $name(gm: Ptr) -> i32 {
            let $m = lock(unsafe { manager(gm) });
            $expr
        }
    };
}
pool_count!(mgr_total_io, m, m.io_total);
pool_count!(mgr_free_io, m, m.io_total - m.io_used);
pool_count!(mgr_using_io, m, m.io_used);
pool_count!(mgr_total_dec, m, m.dec_total);
pool_count!(
    mgr_free_dec,
    m,
    (m.dec_total - m.channels.len() as i32).max(0)
);
pool_count!(mgr_using_dec, m, m.channels.len() as i32);

unsafe extern "C" fn mgr_dec_init(hw: Ptr, rate: i32, channels: i32, _: i64, gm: Ptr) -> i32 {
    let owner = unsafe { manager(gm) };
    let format = Format::single(rate, channels);
    if format.size(SINGLE) == 0 {
        return INVALID_WORK;
    }
    let Ok(decoder) = (unsafe { Decoder::new(format, ptr::null()) }) else {
        return INVALID_WORK;
    };
    let channel = Arc::new(Mutex::new(Channel {
        decoder,
        waiting: VecDeque::new(),
        done: VecDeque::new(),
    }));
    let key = manager_key(hw);
    let old = unsafe { objmap_del(key) };
    if !old.is_null() {
        let old = unsafe { Box::from_raw(old.cast::<Managed>()) };
        old.clear(true);
    }
    lock(owner).channels.push(channel.clone());
    let slot = Box::new(Managed {
        owner: Arc::downgrade(owner),
        channel,
    });
    unsafe { objmap_put(key, Box::into_raw(slot).cast()) };
    0
}

unsafe extern "C" fn enqueue(hw: Ptr, consumed: *mut usize, input: Input, len: usize) -> i32 {
    let d = unsafe { required(hw) };
    unsafe { store(consumed, 0) };
    let Some(owner) = d.owner.upgrade() else {
        return UNAVAILABLE;
    };
    if !(8..=MAX_PACKET).contains(&len) || input.is_null() {
        unsafe {
            dm_log(
                c"[dm] [RED] codec: Opus packet of %zu bytes enqueued".as_ptr(),
                len,
            )
        };
        return UNAVAILABLE;
    }
    let mut m = lock(&owner);
    if m.io_used >= m.io_total {
        return UNAVAILABLE;
    }
    let packet = unsafe { std::slice::from_raw_parts(input, len) }.to_vec();
    lock(&d.channel).waiting.push_back(packet);
    m.io_used += 1;
    unsafe { store(consumed, len) };
    0
}

impl Channel {
    fn execute(&mut self) {
        static WARNINGS: AtomicU32 = AtomicU32::new(0);
        let channels = self.decoder.format.channels as usize;
        while let Some(packet) = self.waiting.pop_front() {
            let mut pcm = Vec::with_capacity(MAX_PCM / 2);
            // SAFETY: The decoder receives the full capacity in bytes and
            // initializes exactly the complete interleaved frames returned.
            let result = unsafe {
                self.decoder
                    .decode(pcm.as_mut_ptr(), MAX_PCM, packet.as_ptr(), packet.len())
            };
            match result {
                Ok((_, samples)) if samples > 0 => {
                    unsafe { pcm.set_len(samples as usize * channels) };
                }
                failure => {
                    if WARNINGS.fetch_add(1, Ordering::Relaxed) < 4 {
                        unsafe {
                            dm_log(c"[dm] [RED] codec: host Opus decode of a %zu-byte packet failed (%#x), silence instead".as_ptr(), packet.len(), failure.err().unwrap_or(0))
                        };
                    }
                    // Rejected packets still complete with 960 silent frames.
                    pcm.resize(960 * channels, 0);
                }
            }
            self.done.push_back(pcm);
        }
    }
}

unsafe extern "C" fn execute(gm: Ptr) -> i32 {
    let m = lock(unsafe { manager(gm) });
    let mut any = false;
    for channel in &m.channels {
        let mut d = lock(channel);
        if !d.waiting.is_empty() {
            d.execute();
            any = true;
        }
    }
    let event = m.event as Ptr;
    drop(m);
    if any {
        unsafe { hle_signal_system_event_binding(hle_system_event_binding(event)) };
    }
    0
}

unsafe extern "C" fn dequeue(hw: Ptr, samples: *mut i32, out: *mut i16, bytes: usize) -> i32 {
    let d = unsafe { required(hw) };
    unsafe { store(samples, 0) };
    let Some(owner) = d.owner.upgrade() else {
        return UNAVAILABLE;
    };
    let mut m = lock(&owner);
    let mut channel = lock(&d.channel);
    let Some(frame) = channel.done.front() else {
        return UNAVAILABLE;
    };
    let need = frame.len() * 2;
    if need > bytes || out.is_null() {
        unsafe {
            dm_log(
                c"[dm] [RED] codec: a %zu-byte Opus frame for a %zu-byte buffer".as_ptr(),
                need,
                bytes,
            )
        };
        return UNAVAILABLE;
    }
    let n = frame.len() as i32 / channel.decoder.format.channels;
    let pcm = channel.done.pop_front().unwrap();
    m.io_used -= 1;
    drop(channel);
    drop(m);
    unsafe {
        ptr::copy_nonoverlapping(pcm.as_ptr().cast::<u8>(), out.cast(), need);
        store(samples, n);
    }
    0
}

unsafe fn count(hw: Ptr, select: impl FnOnce(&Channel) -> usize) -> i32 {
    let d = unsafe { required(hw) };
    let Some(owner) = d.owner.upgrade() else {
        return 0;
    };
    let _manager = lock(&owner);
    select(&lock(&d.channel)) as i32
}
unsafe extern "C" fn waiting(hw: Ptr) -> i32 {
    unsafe { count(hw, |d| d.waiting.len()) }
}
unsafe extern "C" fn executing(hw: Ptr) -> i32 {
    unsafe { count(hw, |_| 0) }
}
unsafe extern "C" fn completed(hw: Ptr) -> i32 {
    unsafe { count(hw, |d| d.done.len()) }
}

// These two initializers have a ninth scalar parameter. The stack switch
// must copy one 16-byte aligned argument area before calling the handler.
macro_rules! service9 {
    ($name:expr, $reason:expr, $implementation:ident($($ty:ty),* $(,)?) -> i32) => {{
        const _: unsafe extern "C" fn($($ty),*) -> i32 = $implementation;
        const _: () = {
            let sizes = [$(size_of::<$ty>()),*];
            assert!(sizes.len() == 9 && sizes[8] <= 8);
        };
        #[unsafe(naked)]
        unsafe extern "C" fn entry($(_: $ty),*) -> i32 {
            core::arch::naked_asm!(
                "adrp x16, {function}@PAGE",
                "add x16, x16, {function}@PAGEOFF",
                "mov x17, #16",
                "b {enter}",
                function = sym $implementation,
                enter = sym dm_bigstack_enter_n,
            )
        }
        Entry::new($name, entry as *const c_void, $reason)
    }};
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_codec_services: [Entry; 58] = [
    service!(
        c"_ZN2nn5codec36GetHardwareOpusDecoderWorkBufferSizeEiii",
        c"hwopus service; host libopus decoder work buffer size",
        work_size(i32, i32, i32) -> usize
    ),
    service!(
        c"_ZN2nn5codec36GetHardwareOpusDecoderWorkBufferSizeEii",
        c"hwopus service; host libopus decoder work buffer size (SDK 11 two-argument version)",
        work_size2(i32, i32) -> usize
    ),
    service!(
        c"_ZN2nn5codec29InitializeHardwareOpusDecoderEPNS0_23HardwareOpusDecoderTypeEiiPvmi",
        c"hwopus service; host libopus single-stream decoder",
        init(Ptr, i32, i32, Ptr, usize, i32) -> i32
    ),
    service!(
        c"_ZN2nn5codec27FinalizeHardwareOpusDecoderEPNS0_23HardwareOpusDecoderTypeE",
        c"hwopus service; host libopus single-stream decoder",
        fini(Ptr)
    ),
    service!(
        c"_ZN2nn5codec32GetHardwareOpusDecoderSampleRateEPKNS0_23HardwareOpusDecoderTypeE",
        c"hwopus service; host libopus single-stream decoder",
        rate(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec34GetHardwareOpusDecoderChannelCountEPKNS0_23HardwareOpusDecoderTypeE",
        c"hwopus service; host libopus single-stream decoder",
        ch(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec24ResetHardwareOpusDecoderEPNS0_23HardwareOpusDecoderTypeE",
        c"hwopus service; host libopus single-stream decoder",
        reset(Ptr)
    ),
    service!(
        c"_ZN2nn5codec33DecodeOpusInterleavedWithHardwareEPNS0_23HardwareOpusDecoderTypeEPmPiPsmPKvm",
        c"hwopus service; host libopus single-stream decoder",
        decode(Ptr, *mut usize, *mut i32, *mut i16, usize, Input, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec36GetHardwareOpusDecoderProcessingTimeEPKNS0_23HardwareOpusDecoderTypeE",
        c"hwopus service; no hardware decode time",
        time(Ptr) -> i64
    ),
    service!(
        c"_ZN2nn5codec47GetHardwareOpusMultiStreamDecoderWorkBufferSizeEiiii",
        c"hwopus service; host libopus multi-stream work buffer size",
        ms_work_size(i32, i32, i32, i32) -> usize
    ),
    service!(
        c"_ZN2nn5codec47GetHardwareOpusMultiStreamDecoderWorkBufferSizeEiiiii",
        c"hwopus service; host libopus multi-stream work buffer size (SDK 12+ with option)",
        ms_work_size5(i32, i32, i32, i32, i32) -> usize
    ),
    service9!(
        c"_ZN2nn5codec40InitializeHardwareOpusMultiStreamDecoderEPNS0_34HardwareOpusMultiStreamDecoderTypeEiiiiPKhPvmi",
        c"hwopus service; host libopus multi-stream decoder",
        ms_init(Ptr, i32, i32, i32, i32, Input, Ptr, usize, i32) -> i32
    ),
    service!(
        c"_ZN2nn5codec38FinalizeHardwareOpusMultiStreamDecoderEPNS0_34HardwareOpusMultiStreamDecoderTypeE",
        c"hwopus service; host libopus multi-stream decoder",
        ms_fini(Ptr)
    ),
    service!(
        c"_ZN2nn5codec43GetHardwareOpusMultiStreamDecoderSampleRateEPKNS0_34HardwareOpusMultiStreamDecoderTypeE",
        c"hwopus service; host libopus multi-stream decoder",
        ms_rate(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec45GetHardwareOpusMultiStreamDecoderChannelCountEPKNS0_34HardwareOpusMultiStreamDecoderTypeE",
        c"hwopus service; host libopus multi-stream decoder",
        ms_ch(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec49GetHardwareOpusMultiStreamDecoderTotalStreamCountEPKNS0_34HardwareOpusMultiStreamDecoderTypeE",
        c"hwopus service; host libopus multi-stream decoder",
        ms_total(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec50GetHardwareOpusMultiStreamDecoderStereoStreamCountEPKNS0_34HardwareOpusMultiStreamDecoderTypeE",
        c"hwopus service; host libopus multi-stream decoder",
        ms_stereo(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec35ResetHardwareOpusMultiStreamDecoderEPNS0_34HardwareOpusMultiStreamDecoderTypeE",
        c"hwopus service; host libopus multi-stream decoder",
        ms_reset(Ptr)
    ),
    service!(
        c"_ZN2nn5codec44DecodeOpusMultiStreamInterleavedWithHardwareEPNS0_34HardwareOpusMultiStreamDecoderTypeEPmPiPsmPKvm",
        c"hwopus service; host libopus multi-stream decoder",
        ms_decode(Ptr, *mut usize, *mut i32, *mut i16, usize, Input, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec47GetHardwareOpusMultiStreamDecoderProcessingTimeEPKNS0_34HardwareOpusMultiStreamDecoderTypeE",
        c"hwopus service; no hardware decode time",
        time(Ptr) -> i64
    ),
    service!(
        c"_ZNK2nn5codec19HardwareOpusDecoder17GetWorkBufferSizeEii",
        c"hwopus service; host libopus C++ member",
        cpp_work_size(Ptr, i32, i32) -> usize
    ),
    service!(
        c"_ZNK2nn5codec19HardwareOpusDecoder13IsInitializedEv",
        c"hwopus service; host libopus C++ member",
        cpp_is_init(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec19HardwareOpusDecoder10InitializeEiiPvm",
        c"hwopus service; host libopus C++ member",
        cpp_init(Ptr, i32, i32, Ptr, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec19HardwareOpusDecoder8FinalizeEv",
        c"hwopus service; host libopus C++ member",
        cpp_fini(Ptr)
    ),
    service!(
        c"_ZNK2nn5codec19HardwareOpusDecoder13GetSampleRateEv",
        c"hwopus service; host libopus C++ member",
        cpp_rate(Ptr) -> i32
    ),
    service!(
        c"_ZNK2nn5codec19HardwareOpusDecoder15GetChannelCountEv",
        c"hwopus service; host libopus C++ member",
        cpp_ch(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec19HardwareOpusDecoder5ResetEv",
        c"hwopus service; host libopus C++ member",
        cpp_reset(Ptr)
    ),
    service!(
        c"_ZN2nn5codec19HardwareOpusDecoder17DecodeInterleavedEPmPiPsmPKvm",
        c"hwopus service; host libopus C++ member",
        cpp_decode_interleaved(Ptr, *mut usize, *mut i32, *mut i16, usize, Input, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec19HardwareOpusDecoder6DecodeEPmPiPPsimPKvm",
        c"hwopus service; host libopus C++ planar decode",
        cpp_decode_planar(Ptr, *mut usize, *mut i32, *mut *mut i16, i32, usize, Input, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec19HardwareOpusDecoder10SetContextEPKvm",
        c"hwopus service; host libopus C++ member",
        cpp_set_context(Ptr, Input, usize) -> i32
    ),
    service!(
        c"_ZNK2nn5codec30HardwareOpusMultiStreamDecoder17GetWorkBufferSizeEiiii",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_work_size(Ptr, i32, i32, i32, i32) -> usize
    ),
    service!(
        c"_ZNK2nn5codec30HardwareOpusMultiStreamDecoder13IsInitializedEv",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_is_init(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec30HardwareOpusMultiStreamDecoder10InitializeEiiiiPKhPvm",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_init(Ptr, i32, i32, i32, i32, Input, Ptr, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec30HardwareOpusMultiStreamDecoder8FinalizeEv",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_fini(Ptr)
    ),
    service!(
        c"_ZNK2nn5codec30HardwareOpusMultiStreamDecoder13GetSampleRateEv",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_rate(Ptr) -> i32
    ),
    service!(
        c"_ZNK2nn5codec30HardwareOpusMultiStreamDecoder15GetChannelCountEv",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_ch(Ptr) -> i32
    ),
    service!(
        c"_ZNK2nn5codec30HardwareOpusMultiStreamDecoder19GetTotalStreamCountEv",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_total(Ptr) -> i32
    ),
    service!(
        c"_ZNK2nn5codec30HardwareOpusMultiStreamDecoder20GetStereoStreamCountEv",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_stereo(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec30HardwareOpusMultiStreamDecoder5ResetEv",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_reset(Ptr)
    ),
    service!(
        c"_ZN2nn5codec30HardwareOpusMultiStreamDecoder17DecodeInterleavedEPmPiPsmPKvm",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_decode_interleaved(Ptr, *mut usize, *mut i32, *mut i16, usize, Input, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec30HardwareOpusMultiStreamDecoder6DecodeEPmPiPPsimPKvm",
        c"hwopus service; host libopus multi-stream C++ planar decode",
        ms_cpp_decode_planar(Ptr, *mut usize, *mut i32, *mut *mut i16, i32, usize, Input, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec30HardwareOpusMultiStreamDecoder10SetContextEPKvm",
        c"hwopus service; host libopus multi-stream C++ member",
        ms_cpp_set_context(Ptr, Input, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec43GetHardwareOpusDecoderManagerWorkBufferSizeEiiNS_8TimeSpanEii",
        c"hwopus service; the host keeps the manager's state, the work buffer is not used",
        mgr_work_size(i32, i32, i64, i32, i32) -> usize
    ),
    service9!(
        c"_ZN2nn5codec36InitializeHardwareOpusDecoderManagerEPNS0_30HardwareOpusDecoderManagerTypeEPNS_2os15SystemEventTypeEiiNS_8TimeSpanEiiPvm",
        c"hwopus service; decoded by host libopus in ExecuteHardwareOpusDecoderDecoding",
        mgr_init(Ptr, Ptr, i32, i32, i64, i32, i32, Ptr, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec34FinalizeHardwareOpusDecoderManagerEPNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host manager state",
        mgr_fini(Ptr)
    ),
    service!(
        c"_ZN2nn5codec47GetHardwareOpusDecoderManagerTotalIoBufferCountEPKNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host manager state",
        mgr_total_io(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec46GetHardwareOpusDecoderManagerFreeIoBufferCountEPKNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host manager state",
        mgr_free_io(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec47GetHardwareOpusDecoderManagerUsingIoBufferCountEPKNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host manager state",
        mgr_using_io(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec54GetHardwareOpusDecoderManagerTotalDecoderResourceCountEPKNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host manager state",
        mgr_total_dec(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec53GetHardwareOpusDecoderManagerFreeDecoderResourceCountEPKNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host manager state",
        mgr_free_dec(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec54GetHardwareOpusDecoderManagerUsingDecoderResourceCountEPKNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host manager state",
        mgr_using_dec(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec29InitializeHardwareOpusDecoderEPNS0_23HardwareOpusDecoderTypeEiiNS_8TimeSpanEPNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host libopus decoder (manager form)",
        mgr_dec_init(Ptr, i32, i32, i64, Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec36EnqueueOpusDataToHardwareOpusDecoderEPNS0_23HardwareOpusDecoderTypeEPmPKvm",
        c"hwopus service; queued for ExecuteHardwareOpusDecoderDecoding",
        enqueue(Ptr, *mut usize, Input, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec34ExecuteHardwareOpusDecoderDecodingEPNS0_30HardwareOpusDecoderManagerTypeE",
        c"hwopus service; host libopus decodes the waiting packets here",
        execute(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec48DequeuePcmInterleavedDataFromHardwareOpusDecoderEPNS0_23HardwareOpusDecoderTypeEPiPsm",
        c"hwopus service; frames host libopus decoded",
        dequeue(Ptr, *mut i32, *mut i16, usize) -> i32
    ),
    service!(
        c"_ZN2nn5codec47GetHardwareOpusDecoderWaitingDecodeRequestCountEPKNS0_23HardwareOpusDecoderTypeE",
        c"hwopus service; packets not yet decoded",
        waiting(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec49GetHardwareOpusDecoderExecutingDecodeRequestCountEPKNS0_23HardwareOpusDecoderTypeE",
        c"hwopus service; Execute decodes synchronously, none run in the background",
        executing(Ptr) -> i32
    ),
    service!(
        c"_ZN2nn5codec49GetHardwareOpusDecoderCompletedDecodeRequestCountEPKNS0_23HardwareOpusDecoderTypeE",
        c"hwopus service; decoded frames not yet dequeued",
        completed(Ptr) -> i32
    ),
];
