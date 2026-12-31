// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Movie audio. The decoder worker owns both codec handles. The guest supplies
//! raw packets and codec headers and receives interleaved native-endian PCM16.
use core::{
    ffi::{c_char, c_void},
    ptr::{NonNull, null, null_mut},
    slice,
};

type Ptr = *mut c_void;
const PCM_CAP: usize = 8192 * 8 * 2;
const PAGE_LIMIT: usize = 255 * 255;

#[derive(Default)]
pub(crate) struct Audio {
    pub(crate) headers: [Vec<u8>; 2],
    pub(crate) ch: i32,
    pub(crate) rate: i32,
    pub(crate) aac_out_rate: i32,
    aac: Option<NonNull<c_void>>,
    input: Option<Box<StoredPacket>>,
    vorbis: Option<NonNull<c_void>>,
    ogg: Ogg,
    hold: Vec<i16>,
    previous: usize,
    reported_open: bool,
    reported_decode: bool,
}

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn stb_vorbis_open_pushdata(
        data: *const u8,
        len: i32,
        consumed: *mut i32,
        error: *mut i32,
        alloc: *const c_void,
    ) -> Ptr;
    fn stb_vorbis_get_info(decoder: Ptr) -> VorbisInfo;
    fn stb_vorbis_decode_frame_pushdata(
        decoder: Ptr,
        data: *const u8,
        len: i32,
        channels: *mut i32,
        planes: *mut *mut *mut f32,
        samples: *mut i32,
    ) -> i32;
    fn stb_vorbis_close(decoder: Ptr);
}

#[repr(C)]
struct VorbisInfo {
    sample_rate: u32,
    channels: i32,
    memory: [u32; 3],
    max_frame_size: i32,
}

// stb_vorbis checks the non-reflected Ogg CRC while recovering page sync.
const CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut k = 0;
        while k < 8 {
            r = (r << 1) ^ if r >> 31 != 0 { 0x04c1_1db7 } else { 0 };
            k += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
};

#[derive(Default)]
struct Ogg {
    data: Vec<u8>,
    seq: u32,
    granule: i64,
}

impl Ogg {
    // Each raw WebM packet becomes a complete page, including a zero-length
    // final lacing value for exact multiples of 255.
    fn page(&mut self, packet: &[u8], bos: bool) -> bool {
        if packet.len() >= PAGE_LIMIT {
            return false;
        }
        let segments = packet.len() / 255 + 1;
        let start = self.data.len();
        if self.data.try_reserve(27 + segments + packet.len()).is_err() {
            return false;
        }
        self.data.extend_from_slice(b"OggS");
        self.data.extend_from_slice(&[0, if bos { 2 } else { 0 }]);
        self.data.extend_from_slice(&self.granule.to_le_bytes());
        self.data.extend_from_slice(b"BVMD");
        self.data.extend_from_slice(&self.seq.to_le_bytes());
        self.seq = self.seq.wrapping_add(1);
        self.data.extend_from_slice(&[0, 0, 0, 0, segments as u8]);
        self.data.resize(start + 26 + segments, 255);
        self.data.push((packet.len() % 255) as u8);
        self.data.extend_from_slice(packet);
        let page = &mut self.data[start..];
        let crc = page.iter().fold(0u32, |crc, &byte| {
            (crc << 8) ^ CRC[((crc >> 24) as u8 ^ byte) as usize]
        });
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        true
    }
}

// The push API exposes the maximum block size only. Read the active mode
// from the pinned arm64 STB_VORBIS_NO_STDIO layout. The comparison suite
// checks these offsets and the Mode stride against the actual C definitions.
unsafe fn blocksize(decoder: NonNull<c_void>, packet: &[u8]) -> usize {
    let Some(&first) = packet.first() else {
        return 0;
    };
    let base = decoder.as_ptr().cast::<u8>();
    unsafe {
        let count = base.add(480).cast::<i32>().read() as usize;
        if !(1..=64).contains(&count) {
            return 0;
        }
        let mode = usize::from(first >> 1) & (count.next_power_of_two() - 1);
        if mode >= count {
            return 0;
        }
        let long = base.add(484 + 6 * mode).read() != 0;
        base.add(144).cast::<i32>().add(usize::from(long)).read() as usize
    }
}

impl Audio {
    fn open_vorbis(&mut self) -> Option<NonNull<c_void>> {
        let [id, setup] = &self.headers;
        if id.is_empty() || setup.is_empty() {
            if !self.reported_open {
                self.reported_open = true;
                unsafe {
                    dm_log(c"[dm] [RED] movie: the Vorbis decoder got no headers (csd-0 / csd-1), outputting silence".as_ptr())
                };
            }
            return None;
        }
        let ogg = &mut self.ogg;
        ogg.data.clear();
        ogg.seq = 0;
        ogg.granule = 0;
        if !ogg.page(id, true)
            || !ogg.page(b"\x03vorbis\0\0\0\0\0\0\0\0\x01", false)
            || !ogg.page(setup, false)
        {
            return None;
        }
        let mut used = 0;
        let mut error = 0;
        self.vorbis = NonNull::new(unsafe {
            stb_vorbis_open_pushdata(
                ogg.data.as_ptr(),
                ogg.data.len() as i32,
                &mut used,
                &mut error,
                null(),
            )
        });
        let Some(decoder) = self.vorbis else {
            if !self.reported_open {
                self.reported_open = true;
                unsafe {
                    dm_log(c"[dm] [RED] movie: Vorbis headers cannot be decoded (stb_vorbis error %d), outputting silence".as_ptr(), error)
                };
            }
            return None;
        };
        let info = unsafe { stb_vorbis_get_info(decoder.as_ptr()) };
        self.ch = info.channels;
        self.rate = info.sample_rate as i32;
        unsafe {
            dm_log(
                c"[dm] [movie] Vorbis: %d channels %d Hz".as_ptr(),
                self.ch,
                self.rate,
            )
        };
        Some(decoder)
    }

    fn decode_vorbis(&mut self, packet: &[u8], frame: &mut Vec<u8>) -> bool {
        let Some(decoder) = self.vorbis.or_else(|| self.open_vorbis()) else {
            return false;
        };
        if packet.len() >= PAGE_LIMIT && !self.reported_open {
            self.reported_open = true;
            unsafe {
                dm_log(
                    c"[dm] [RED] movie: Vorbis packet of %zu bytes, larger than a page".as_ptr(),
                    packet.len(),
                )
            };
        }
        self.ogg.data.clear();
        if !self.ogg.page(packet, false) {
            return false;
        }
        let previous = self.previous;
        let current = unsafe { blocksize(decoder, packet) };
        if current != 0 {
            self.previous = current;
        }
        let (mut channels, mut samples, mut pcm) = (0, 0, null_mut());
        unsafe {
            stb_vorbis_decode_frame_pushdata(
                decoder.as_ptr(),
                self.ogg.data.as_ptr(),
                self.ogg.data.len() as i32,
                &mut channels,
                &mut pcm,
                &mut samples,
            );
        }
        if samples <= 0 || channels <= 0 || pcm.is_null() {
            return false;
        }
        self.ogg.granule = self.ogg.granule.wrapping_add(i64::from(samples));
        let (channels, samples) = (channels as usize, samples as usize);
        if self.hold.try_reserve(samples * channels).is_err() {
            return false;
        }
        // stb owns the per-channel planes until its next decode or close.
        let planes = unsafe { slice::from_raw_parts(pcm, channels) };
        for i in 0..samples {
            for &plane in planes {
                let v = unsafe { *plane.add(i) };
                self.hold.push((v * 32767.0) as i16);
            }
        }
        // stb ends at the start of the right overlap. MediaCodec timestamps
        // the window centre, so carry any surplus through a block size change.
        let count = (((previous + current) / 4) * channels).min(self.hold.len());
        if count == 0 || frame.try_reserve(2 * count).is_err() {
            return false;
        }
        let bytes = unsafe { slice::from_raw_parts(self.hold.as_ptr().cast::<u8>(), 2 * count) };
        frame.extend_from_slice(bytes);
        self.hold.drain(..count);
        true
    }
}

const RATES: [i32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

// AudioSpecificConfig may identify HE-AAC explicitly or carry the SBR sync
// extension after the AAC-LC GASpecificConfig. Without SBR return the core rate.
pub(crate) fn aac_asc_sbr(asc: &[u8]) -> (bool, i32) {
    let Some(&first) = asc.first() else {
        return (false, 0);
    };
    let object = first >> 3;
    let explicit = matches!(object, 5 | 29);
    if explicit && asc.len() < 3 {
        return (true, 0);
    }
    if asc.len() < 2 || object == 31 {
        return (false, 0);
    }
    let index = (first & 7) << 1 | (asc[1] >> 7);
    if index == 15 {
        return (false, 0);
    }
    let core = RATES.get(index as usize).copied().unwrap_or(0);
    let extension = if explicit {
        (asc[1] & 7) << 1 | (asc[2] >> 7)
    } else if object == 2
        && asc.len() >= 5
        && asc[1] & 0x78 != 0
        && asc[1] & 2 == 0
        && asc[2..4] == [0x56, 0xe5]
        && asc[4] & 0x80 != 0
    {
        (asc[4] >> 3) & 15
    } else {
        return (false, core);
    };
    (true, RATES.get(extension as usize).copied().unwrap_or(core))
}

fn descriptor(data: &[u8], tag: u8) -> Option<&[u8]> {
    if *data.first()? != tag {
        return None;
    }
    let mut len = 0;
    for i in 1..=4 {
        let byte = *data.get(i)?;
        len = len << 7 | usize::from(byte & 0x7f);
        if byte & 0x80 == 0 || i == 4 {
            return data.get(i + 1..i + 1 + len);
        }
    }
    None
}

// esds may begin with four version/flags bytes. Bound each nested descriptor
// to its parent, including the optional ES dependency, URL and OCR fields.
pub(crate) fn esds_asc(bytes: &[u8]) -> Option<&[u8]> {
    [0, 4]
        .into_iter()
        .find_map(|start| {
            let es = descriptor(bytes.get(start..)?, 3)?;
            let flags = *es.get(2)?;
            let mut offset = if flags & 0x80 != 0 { 5 } else { 3 };
            if flags & 0x40 != 0 {
                offset += 1 + usize::from(*es.get(offset)?);
            }
            if flags & 0x20 != 0 {
                offset += 2;
            }
            let config = descriptor(es.get(offset..)?, 4)?;
            descriptor(config.get(13..)?, 5)
        })
        .filter(|asc| !asc.is_empty())
}

fn cookie(asc: &[u8]) -> Vec<u8> {
    // All payload lengths fit in seven bits (the ASC is at most 64 bytes).
    let len = asc.len() as u8;
    let mut out = Vec::with_capacity(31 + asc.len());
    out.extend_from_slice(&[3, 0x80, 0x80, 0x80, 26 + len, 0, 0, 0]);
    out.extend_from_slice(&[4, 0x80, 0x80, 0x80, 18 + len, 0x40, 0x15]);
    out.resize(26, 0);
    out.extend_from_slice(&[5, 0x80, 0x80, 0x80, len]);
    out.extend_from_slice(asc);
    out
}

#[derive(Default)]
#[repr(C)]
struct Stream {
    rate: f64,
    format: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

#[repr(C)]
struct Buffer {
    channels: u32,
    bytes: u32,
    data: Ptr,
}

#[repr(C)]
struct BufferList {
    count: u32,
    buffer: Buffer,
}

#[derive(Default)]
#[repr(C)]
struct PacketDescription {
    offset: i64,
    frames: u32,
    bytes: u32,
}

type InputProc =
    unsafe extern "C" fn(Ptr, *mut u32, *mut BufferList, *mut *mut PacketDescription, Ptr) -> i32;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioConverterNew(input: *const Stream, output: *const Stream, converter: *mut Ptr) -> i32;
    fn AudioConverterSetProperty(
        converter: Ptr,
        property: u32,
        size: u32,
        data: *const c_void,
    ) -> i32;
    fn AudioConverterFillComplexBuffer(
        converter: Ptr,
        input: InputProc,
        user: Ptr,
        count: *mut u32,
        output: *mut BufferList,
        desc: *mut PacketDescription,
    ) -> i32;
    fn AudioConverterDispose(converter: Ptr) -> i32;
    fn AudioConverterReset(converter: Ptr) -> i32;
}

#[derive(Default)]
struct StoredPacket {
    bytes: Vec<u8>,
    desc: PacketDescription,
}

struct Feed<'a> {
    packet: Option<&'a [u8]>,
    channels: u32,
    stored: &'a mut StoredPacket,
}

// AudioToolbox can retain input until the next callback, even across fills.
// Reuse stable storage, replacing the previous bytes only when requested.
// A second request within this fill ends it with the samples produced so far.
unsafe extern "C" fn feed(
    _: Ptr,
    count: *mut u32,
    input: *mut BufferList,
    desc: *mut *mut PacketDescription,
    user: Ptr,
) -> i32 {
    unsafe {
        let context = &mut *user.cast::<Feed>();
        let Some(packet) = context.packet.take() else {
            *count = 0;
            return 1;
        };
        let stored = &mut *context.stored;
        stored.bytes.clear();
        if stored.bytes.try_reserve(packet.len()).is_err() {
            *count = 0;
            return 1;
        }
        stored.bytes.extend_from_slice(packet);
        stored.desc = PacketDescription {
            offset: 0,
            frames: 0,
            bytes: packet.len() as u32,
        };
        *input = BufferList {
            count: 1,
            buffer: Buffer {
                channels: context.channels,
                bytes: stored.desc.bytes,
                data: stored.bytes.as_mut_ptr().cast(),
            },
        };
        if !desc.is_null() {
            *desc = &raw mut stored.desc;
        }
        *count = 1;
        0
    }
}

impl Audio {
    fn open_aac(&mut self) -> Option<NonNull<c_void>> {
        let mut asc = self.headers[0].as_slice();
        if asc.len() > 64 {
            asc = &[];
        }
        if asc.len() >= 2 {
            let index = (asc[0] & 7) << 1 | (asc[1] >> 7);
            let channels = i32::from((asc[1] >> 3) & 15);
            if self.rate <= 0
                && let Some(rate) = RATES.get(index as usize)
            {
                self.rate = *rate;
            }
            if self.ch <= 0 && (1..=7).contains(&channels) {
                self.ch = if channels == 7 { 8 } else { channels };
            }
        }
        if self.rate <= 0 {
            self.rate = 48000;
        }
        if self.ch <= 0 {
            self.ch = 2;
        }
        let fallback;
        if asc.is_empty() {
            let index = RATES.iter().position(|&r| r == self.rate).unwrap_or(3) as u8;
            fallback = [
                0x10 | index >> 1,
                (index & 1) << 7 | (self.ch as u8 & 15) << 3,
            ];
            asc = &fallback;
        }
        let (sbr, extension) = aac_asc_sbr(asc);
        self.aac_out_rate = if sbr && extension > 0 {
            extension
        } else {
            self.rate
        };
        let rate = f64::from(self.aac_out_rate);
        let channels = self.ch as u32;
        let input = Stream {
            rate,
            format: u32::from_be_bytes(if sbr { *b"aach" } else { *b"aac " }),
            frames_per_packet: if sbr { 2048 } else { 1024 },
            channels,
            ..Stream::default()
        };
        let output = Stream {
            rate,
            format: u32::from_be_bytes(*b"lpcm"),
            flags: 4 | 8, // signed integer, packed
            bytes_per_packet: 2 * channels,
            frames_per_packet: 1,
            bytes_per_frame: 2 * channels,
            channels,
            bits: 16,
            reserved: 0,
        };
        let mut converter = null_mut();
        let status = unsafe { AudioConverterNew(&input, &output, &mut converter) };
        if status != 0 || converter.is_null() {
            if !self.reported_open {
                self.reported_open = true;
                unsafe {
                    dm_log(c"[dm] [RED] movie: AudioToolbox cannot create an AAC decoder (%d; %d channels %d Hz), outputting silence".as_ptr(), status, self.ch, self.rate)
                };
            }
            return None;
        }
        self.aac = NonNull::new(converter);
        let data = cookie(asc);
        let status = unsafe {
            AudioConverterSetProperty(
                converter,
                u32::from_be_bytes(*b"dmgc"),
                data.len() as u32,
                data.as_ptr().cast(),
            )
        };
        if status != 0 && !self.reported_open {
            self.reported_open = true;
            unsafe {
                dm_log(
                    c"[dm] [RED] movie: AAC configuration not accepted by AudioToolbox (%d)"
                        .as_ptr(),
                    status,
                )
            };
        }
        let label = if sbr && self.aac_out_rate != self.rate {
            std::ffi::CString::new(format!(", SBR to {} Hz", self.aac_out_rate)).unwrap()
        } else {
            (if sbr { c", SBR" } else { c"" }).to_owned()
        };
        unsafe {
            dm_log(c"[dm] [movie] AAC: %d channels %d Hz%s, AudioSpecificConfig %d bytes (object type %d)".as_ptr(),
            self.ch, self.rate, label.as_ptr(), asc.len() as i32, i32::from(asc[0] >> 3))
        };
        self.aac
    }

    fn decode_aac(&mut self, packet: &[u8], frame: &mut Vec<u8>) -> bool {
        let Some(converter) = self.aac.or_else(|| self.open_aac()) else {
            return false;
        };
        if packet.is_empty()
            || packet.len() > u32::MAX as usize
            || !(1..=PCM_CAP as i32 / 2).contains(&self.ch)
            || frame.try_reserve(PCM_CAP).is_err()
        {
            return false;
        }
        let channels = self.ch as u32;
        let mut context = Feed {
            packet: Some(packet),
            channels,
            stored: self.input.get_or_insert_with(Box::default),
        };
        let stride = 2 * channels;
        let capacity = PCM_CAP as u32 / stride;
        let mut frames = capacity;
        // AudioToolbox may return partial output together with an error.
        // Initialize the storage before exposing any returned bytes.
        frame.resize(PCM_CAP, 0);
        let mut output = BufferList {
            count: 1,
            buffer: Buffer {
                channels,
                bytes: capacity * stride,
                data: frame.as_mut_ptr().cast(),
            },
        };
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                converter.as_ptr(),
                feed,
                (&raw mut context).cast(),
                &mut frames,
                &mut output,
                null_mut(),
            )
        };
        if !matches!(status, 0 | 1) && !self.reported_decode {
            self.reported_decode = true;
            unsafe {
                dm_log(
                    c"[dm] [RED] movie: AAC decode error (AudioToolbox %d, first case)".as_ptr(),
                    status,
                )
            };
        }
        if frames > capacity {
            frame.clear();
            return false;
        }
        frame.truncate((frames * stride) as usize);
        frames != 0
    }

    pub(crate) fn decode(&mut self, aac: bool, packet: &[u8], frame: &mut Vec<u8>) -> bool {
        frame.clear();
        if aac {
            self.decode_aac(packet, frame)
        } else {
            self.decode_vorbis(packet, frame)
        }
    }

    pub(crate) fn reset(&mut self, close: bool) {
        // Flush must reopen the Vorbis headers. stb's push flush searches
        // for an Ogg sync point and loses the start of the new stream.
        if let Some(decoder) = self.vorbis.take() {
            unsafe { stb_vorbis_close(decoder.as_ptr()) };
        }
        self.hold.clear();
        self.previous = 0;
        if close {
            self.aac_out_rate = 0;
        }
        if let Some(converter) = self.aac.take() {
            if !close {
                let status = unsafe { AudioConverterReset(converter.as_ptr()) };
                if status == 0 {
                    self.aac = Some(converter);
                    return;
                }
                unsafe {
                    dm_log(c"[dm] [RED] movie: AAC flush failed (AudioToolbox %d), reopening the converter".as_ptr(), status)
                };
            }
            unsafe { AudioConverterDispose(converter.as_ptr()) };
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.reset(true);
    }
}
