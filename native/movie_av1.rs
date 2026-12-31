// SPDX-License-Identifier: MIT
//! AV1 temporal units from nn::codec. The worker serializes decoder calls.
//! Frames stay borrowed from the active decoder until the next call.
use std::{
    ffi::{c_char, c_void},
    ptr::{self, null, null_mut},
    slice,
    sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering},
};

type Obj = *const c_void;
type Handle = *mut c_void;
type Text = *const c_char;

#[repr(C)]
struct Picture {
    y: *const u8,
    uv: *const u8,
    y_stride: usize,
    uv_stride: usize,
    width: i32,
    height: i32,
    matrix: i32,
    full_range: i32,
    ts: i64,
}

// Low-overhead OBUs carry their own length, with an optional extension
// before the LEB128 length. Stop at the first malformed boundary.
struct Obu<'a> {
    kind: u8,
    bytes: &'a [u8],
    payload: &'a [u8],
}
fn units(mut packet: &[u8]) -> impl Iterator<Item = Obu<'_>> {
    std::iter::from_fn(move || {
        let header = *packet.first()?;
        if header & 2 == 0 {
            return None;
        }
        let start = 1 + usize::from(header & 4 != 0);
        let mut len = 0;
        for (i, &byte) in packet.get(start..)?.iter().take(8).enumerate() {
            len |= usize::from(byte & 127) << (7 * i);
            if byte < 128 {
                let offset = start + i + 1;
                let (bytes, rest) = packet.split_at_checked(offset + len)?;
                packet = rest;
                return Some(Obu {
                    kind: (header >> 3) & 15,
                    bytes,
                    payload: &bytes[offset..],
                });
            }
        }
        None
    })
}

struct Bits<'a> {
    bytes: &'a [u8],
    offset: usize,
    bad: bool,
}
impl Bits<'_> {
    fn read(&mut self, n: u32) -> u32 {
        if self.offset + n as usize > self.bytes.len() * 8 {
            self.bad = true;
            return 0;
        }
        let mut value = 0;
        for _ in 0..n {
            let pos = self.offset;
            self.offset += 1;
            value = (value << 1) | u32::from((self.bytes[pos / 8] >> (7 - pos % 8)) & 1);
        }
        value
    }
    fn flag(&mut self) -> bool {
        self.read(1) != 0
    }
    fn skip_uvlc(&mut self) {
        for zeros in 0..32 {
            if self.bad || self.flag() {
                self.read(zeros);
                break;
            }
        }
    }
    fn operating_point(&mut self) -> (u32, u32) {
        let mut delay = 0;
        if self.flag() {
            self.read(32);
            self.read(32);
            if self.flag() {
                self.skip_uvlc();
            }
            if self.flag() {
                delay = self.read(5) + 1;
                self.read(32);
                self.read(5);
                self.read(5);
            }
        }
        let display = self.flag();
        let mut point = (0, 0);
        for i in 0..=self.read(5) {
            if self.bad {
                break;
            }
            self.read(12);
            let level = self.read(5);
            let tier = if level > 7 { self.read(1) } else { 0 };
            if i == 0 {
                point = (level, tier);
            }
            if delay != 0 && self.flag() {
                self.read(delay);
                self.read(delay);
                self.read(1);
            }
            if display && self.flag() {
                self.read(4);
            }
        }
        point
    }
    fn color(&mut self, profile: u32) -> u8 {
        let high = self.flag();
        let twelve = profile == 2 && high && self.flag();
        let mono = profile != 1 && self.flag();
        let rgb = self.flag() && [self.read(8), self.read(8), self.read(8)] == [1, 13, 0];
        let subsampling = if mono {
            12
        } else if rgb {
            0
        } else {
            self.read(1); // color range
            match profile {
                1 => 0,
                2 if !twelve => 8,
                2 if !self.flag() => 0,
                2 if !self.flag() => 8,
                _ => 12 | self.read(2) as u8,
            }
        };
        (high as u8) << 6 | (twelve as u8) << 5 | (mono as u8) << 4 | subsampling
    }
}

// AV1 5.5 through color_config. Keep the reported dimensions even when
// the remaining color information is truncated.
fn configuration(seq: &[u8], width: &mut i32, height: &mut i32) -> Option<[u8; 4]> {
    let unit = units(seq).next().filter(|u| u.kind == 1)?;
    let mut b = Bits {
        bytes: unit.payload,
        offset: 0,
        bad: false,
    };
    let profile = b.read(3);
    b.read(1);
    let reduced = b.flag();
    let (level, tier) = if reduced {
        (b.read(5), 0)
    } else {
        b.operating_point()
    };
    let wb = b.read(4) + 1;
    let hb = b.read(4) + 1;
    *width = b.read(wb) as i32 + 1;
    *height = b.read(hb) as i32 + 1;
    if !reduced && b.flag() {
        b.read(4);
        b.read(3);
    }
    b.read(3);
    if !reduced {
        b.read(4);
        let order = b.flag();
        if order {
            b.read(2);
        }
        let tools = b.flag() || b.flag();
        if tools && !b.flag() {
            b.read(1);
        }
        if order {
            b.read(3);
        }
    }
    b.read(3);
    let color = b.color(profile);
    (!b.bad).then_some([
        0x81,
        ((profile << 5) | level) as u8,
        ((tier << 7) as u8) | color,
        0,
    ])
}

fn shown_key(seq: &[u8], data: &[u8]) -> bool {
    let Some(frame) = units(data).find(|u| matches!(u.kind, 3 | 6) && !u.payload.is_empty()) else {
        return false;
    };
    // Hidden keys need not reset all reference slots.
    units(seq)
        .next()
        .and_then(|u| u.payload.first())
        .is_some_and(|header| header & 8 != 0 || frame.payload[0] & 0xf0 == 0x10)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mav1_av1c(
    data: *const u8,
    n: usize,
    out: *mut u8,
    w: *mut i32,
    h: *mut i32,
) -> i32 {
    if n < 2 || data.is_null() || w.is_null() || h.is_null() || out.is_null() {
        return 0;
    }
    unsafe {
        let Some(config) = configuration(slice::from_raw_parts(data, n), &mut *w, &mut *h) else {
            return 0;
        };
        ptr::copy_nonoverlapping(config.as_ptr(), out, 4);
    }
    1
}

// The pinned arm64 dav1d public ABI. The probe checks sizes and offsets
// against its actual headers. Opaque fields are managed entirely by dav1d.
#[repr(C)]
#[derive(Default)]
struct Settings {
    threads: i32,
    delay: i32,
    options: [i32; 4],
    allocator: [Obj; 3],
    cookie: Handle,
    logger: Option<unsafe extern "C" fn(Handle, Text, Handle)>,
    flags: [i32; 4],
    reserved: [u8; 16],
}
#[repr(C)]
#[derive(Default)]
struct Properties {
    timestamp: i64,
    duration: i64,
    offset: i64,
    size: usize,
    user: [Obj; 2],
}
#[repr(C)]
#[derive(Default)]
struct Packet {
    data: *const u8,
    size: usize,
    owner: Handle,
    properties: Properties,
}
#[repr(C)]
struct SequencePrefix {
    profile: u8,
    dimensions: [i32; 2],
    layout: i32,
    primaries: i32,
    transfer: i32,
    matrix: i32,
    chroma: i32,
    depth: u8,
    range: u8,
}
#[repr(C)]
#[derive(Default)]
struct Frame {
    seq: *const SequencePrefix,
    header: Obj,
    planes: [*const u8; 3],
    stride: [isize; 2],
    width: i32,
    height: i32,
    layout: i32,
    depth: i32,
    properties: Properties,
    metadata: [Obj; 3],
    count: usize,
    reserved: [usize; 4],
    owners: [Obj; 5],
    reserved_ref: [usize; 4],
    owner: Obj,
    allocator: Obj,
}

const _: () = {
    assert!(size_of::<Picture>() == 56 && size_of::<Settings>() == 96);
    assert!(size_of::<Packet>() == 72 && size_of::<Frame>() == 272);
    assert!(std::mem::offset_of!(SequencePrefix, range) == 33);
};
const AGAIN: i32 = -35; // Darwin -EAGAIN
unsafe extern "C" {
    fn dav1d_default_settings(settings: *mut Settings);
    fn dav1d_open(context: *mut Handle, settings: *const Settings) -> i32;
    fn dav1d_version() -> Text;
    fn dav1d_data_create(packet: *mut Packet, len: usize) -> *mut u8;
    fn dav1d_data_unref(packet: *mut Packet);
    fn dav1d_send_data(context: Handle, packet: *mut Packet) -> i32;
    fn dav1d_get_picture(context: Handle, frame: *mut Frame) -> i32;
    fn dav1d_picture_unref(frame: *mut Frame);
    fn dav1d_flush(context: Handle);
    fn dav1d_close(context: *mut Handle);
    fn vsnprintf(out: *mut c_char, n: usize, format: Text, ap: Handle) -> i32;
    fn dm_log(format: Text, ...);
}

unsafe extern "C" fn log_dav1d(_: Handle, format: Text, ap: Handle) {
    // On Darwin arm64 va_list is a pointer to the stack arguments.
    let mut bytes = [0; 256];
    unsafe {
        vsnprintf(bytes.as_mut_ptr(), bytes.len(), format, ap);
        let n = bytes.iter().position(|&c| c == 0).unwrap_or(255);
        if n > 0 && bytes[n - 1] == 10 {
            bytes[n - 1] = 0;
        }
        dm_log(c"[dm] [movie] dav1d: %s".as_ptr(), bytes.as_ptr());
    }
}

#[derive(Default)]
struct Software {
    context: Handle,
    input: Packet,
    frame: Option<Frame>,
    draining: bool,
    luma: Vec<u8>,
    uv: Vec<u8>,
}

fn grow(buffer: &mut Vec<u8>, len: usize) -> Option<()> {
    if buffer.len() < len {
        buffer.try_reserve_exact(len - buffer.len()).ok()?;
        buffer.resize(len, 0);
    }
    Some(())
}

// Borrow 8-bit luma in place. Reduce each higher-depth sample before
// interleaving, decimating the full-resolution chroma axes as needed.
unsafe fn nv12(frame: &Frame, luma: &mut Vec<u8>, uv: &mut Vec<u8>) -> Option<Picture> {
    let w = usize::try_from(frame.width).ok()?;
    let h = usize::try_from(frame.height).ok()?;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let shift = frame.depth - 8;
    grow(uv, cw * 2 * ch)?;
    let mut y = frame.planes[0];
    let mut stride = frame.stride[0] as usize;
    if shift != 0 {
        grow(luma, w * h)?;
        for (r, out) in luma[..w * h].chunks_exact_mut(w).enumerate() {
            let src = unsafe {
                slice::from_raw_parts(y.offset(r as isize * frame.stride[0]).cast::<u16>(), w)
            };
            for (dst, &sample) in out.iter_mut().zip(src) {
                *dst = (sample >> shift) as u8;
            }
        }
        y = luma.as_ptr();
        stride = w;
    }
    if frame.layout == 0 {
        uv[..cw * 2 * ch].fill(128);
    } else {
        let step = if frame.layout == 3 { 2 } else { 1 };
        let rows = if frame.layout == 1 { 1 } else { 2 };
        for (r, out) in uv[..cw * 2 * ch].chunks_exact_mut(cw * 2).enumerate() {
            let offset = (r * rows) as isize * frame.stride[1];
            unsafe {
                let u = frame.planes[1].offset(offset);
                let v = frame.planes[2].offset(offset);
                if shift == 0 {
                    for (x, pair) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        pair[0] = *u.add(x * step);
                        pair[1] = *v.add(x * step);
                    }
                } else {
                    for (x, pair) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        pair[0] = (*u.cast::<u16>().add(x * step) >> shift) as u8;
                        pair[1] = (*v.cast::<u16>().add(x * step) >> shift) as u8;
                    }
                }
            }
        }
    }
    let header = unsafe { &*frame.seq };
    let matrix = match header.matrix {
        1 => 2,
        2 if h >= 720 => 2,
        9 | 10 => 5,
        _ => 1,
    };
    Some(Picture {
        y,
        uv: uv.as_ptr(),
        y_stride: stride,
        uv_stride: cw * 2,
        width: frame.width,
        height: frame.height,
        matrix,
        full_range: header.range.into(),
        ts: frame.properties.timestamp,
    })
}

macro_rules! first_error {
    ($red:expr,$format:literal $(,$arg:expr)*) => {
        if !std::mem::replace($red, true) {
            dm_log(concat!("[dm] [RED] movie: ",$format,"\0").as_ptr().cast() $(,$arg)*);
        }
    };
}

impl Software {
    fn open(&mut self, red: &mut bool) -> bool {
        if !self.context.is_null() {
            return true;
        }
        let mut s = Settings::default();
        unsafe {
            dav1d_default_settings(&mut s);
            s.threads = 4;
            s.delay = 3;
            s.logger = Some(log_dav1d);
            if dav1d_open(&mut self.context, &s) != 0 {
                self.context = null_mut();
                first_error!(red, "dav1d could not be opened");
                return false;
            }
            static ONCE: AtomicBool = AtomicBool::new(false);
            if !ONCE.swap(true, Ordering::Relaxed) {
                let why = if hardware() {
                    c"a stream VideoToolbox refused"
                } else if std::env::var_os("DM_AV1_DAV1D").is_some() {
                    c"DM_AV1_DAV1D"
                } else {
                    c"no hardware AV1 decoder"
                };
                dm_log(
                    c"[dm] [movie] AV1: dav1d %s decoding, %d threads on %d frames at once (%s)"
                        .as_ptr(),
                    dav1d_version(),
                    s.threads,
                    s.delay,
                    why.as_ptr(),
                );
            }
        }
        true
    }
    fn release_picture(&mut self) {
        if let Some(mut frame) = self.frame.take() {
            unsafe { dav1d_picture_unref(&mut frame) }
        }
    }
    fn release_input(&mut self) {
        if !self.input.owner.is_null() {
            unsafe { dav1d_data_unref(&mut self.input) }
        }
    }
    fn reset(&mut self) {
        self.release_picture();
        self.release_input();
        if !self.context.is_null() {
            unsafe { dav1d_flush(self.context) }
        }
        self.draining = false;
    }
    fn decode(&mut self, data: &[u8], ts: i64, red: &mut bool) -> Result<Option<Picture>, ()> {
        if !self.open(red) {
            return Err(());
        }
        self.release_input();
        unsafe {
            // Leaving a drain half finished can strand dav1d's frame thread
            // scheduler. Finish it before accepting any subsequent packet.
            if self.draining {
                let mut lost = 0;
                for _ in 0..64 {
                    let mut frame = Frame::default();
                    match dav1d_get_picture(self.context, &mut frame) {
                        0 => {
                            dav1d_picture_unref(&mut frame);
                            lost += 1;
                        }
                        AGAIN => break,
                        _ => (),
                    }
                }
                self.draining = false;
                dm_log(c"[dm] [RED] movie: an AV1 drain was left before its end: %d picture(s) dropped".as_ptr(),lost);
            }
            let buf = dav1d_data_create(&mut self.input, data.len());
            if buf.is_null() {
                return Err(());
            }
            ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
            self.input.properties.timestamp = ts;
        }
        self.step(false, red)
    }
    fn step(&mut self, drain: bool, red: &mut bool) -> Result<Option<Picture>, ()> {
        // One get per send. Two consecutive gets drain the frame workers,
        // so request the second only when the caller explicitly asks.
        unsafe {
            for _ in 0..64 {
                let draining = self.input.size == 0;
                if !draining {
                    let status = dav1d_send_data(self.context, &mut self.input);
                    if status != 0 && status != AGAIN {
                        self.release_input();
                        first_error!(
                            red,
                            "dav1d refused a temporal unit (%d, first case)",
                            status
                        );
                        return Err(());
                    }
                } else if !drain {
                    return Ok(None);
                }
                let mut frame = Frame::default();
                let status = dav1d_get_picture(self.context, &mut frame);
                if status == 0 {
                    self.draining |= draining;
                    self.release_picture();
                    let held = self.frame.insert(frame);
                    let pic = nv12(held, &mut self.luma, &mut self.uv);
                    if pic.is_none() {
                        first_error!(
                            red,
                            "no memory for a %dx%d AV1 picture",
                            held.width,
                            held.height
                        );
                        return Err(());
                    }
                    return Ok(pic);
                }
                if status == AGAIN {
                    if draining {
                        self.draining = false;
                    }
                } else {
                    first_error!(
                        red,
                        "dav1d could not decode a frame (%d, first case)",
                        status
                    );
                }
                if self.input.size == 0 && (status == AGAIN || !drain) {
                    return Ok(None);
                }
            }
            if self.input.size != 0 {
                self.release_input();
                first_error!(
                    red,
                    "dav1d took no more data, a temporal unit dropped (first case)"
                );
                return Err(());
            }
        }
        Ok(None)
    }
}

// CoreMedia declares CMTime under #pragma pack(push, 4).
#[repr(C, packed(4))]
struct Time {
    value: i64,
    scale: i32,
    flags: u32,
    epoch: i64,
}
const _: () = assert!(size_of::<Time>() == 24 && align_of::<Time>() == 4);
#[repr(C)]
struct Callback {
    function: unsafe extern "C" fn(Handle, Handle, i32, u32, Obj, Time, Time),
    context: Handle,
}
const AV1: u32 = u32::from_be_bytes(*b"av01");
const NV12: u32 = u32::from_be_bytes(*b"420v");
const INVALID: i32 = -12903;
const UNAVAILABLE: i32 = -12913;
const CANCELLED: i32 = 1;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(alloc: Obj, s: Text, encoding: u32) -> Obj;
    fn CFRelease(obj: Obj);
    fn CFRetain(obj: Obj) -> Obj;
    fn CFEqual(a: Obj, b: Obj) -> u8;
    fn CFDataCreate(alloc: Obj, bytes: *const u8, len: isize) -> Obj;
    fn CFNumberCreate(alloc: Obj, kind: isize, value: Obj) -> Obj;
    fn CFDictionaryCreate(
        alloc: Obj,
        keys: *const Obj,
        values: *const Obj,
        count: isize,
        k: Obj,
        v: Obj,
    ) -> Obj;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
}
#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: Obj;
    fn CMVideoFormatDescriptionCreate(
        alloc: Obj,
        codec: u32,
        w: i32,
        h: i32,
        ext: Obj,
        out: *mut Obj,
    ) -> i32;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: Obj,
        block: Obj,
        len: usize,
        block_alloc: Obj,
        custom: Obj,
        offset: usize,
        bytes: usize,
        flags: u32,
        out: *mut Obj,
    ) -> i32;
    fn CMBlockBufferReplaceDataBytes(data: *const u8, block: Obj, offset: usize, len: usize)
    -> i32;
    fn CMSampleBufferCreateReady(
        alloc: Obj,
        block: Obj,
        format: Obj,
        count: isize,
        timings: isize,
        timing: Obj,
        sizes: isize,
        size: *const usize,
        out: *mut Obj,
    ) -> i32;
}
#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTIsHardwareDecodeSupported(codec: u32) -> u8;
    fn VTDecompressionSessionCreate(
        alloc: Obj,
        format: Obj,
        spec: Obj,
        attrs: Obj,
        callback: Obj,
        out: *mut Obj,
    ) -> i32;
    fn VTDecompressionSessionInvalidate(session: Obj);
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: Obj) -> i32;
    fn VTDecompressionSessionDecodeFrame(
        session: Obj,
        sample: Obj,
        flags: u32,
        source: Handle,
        info: *mut u32,
    ) -> i32;
}
#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: Obj;
    static kCVImageBufferYCbCrMatrixKey: Obj;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: Obj;
    static kCVImageBufferYCbCrMatrix_ITU_R_2020: Obj;
    fn CVPixelBufferLockBaseAddress(buffer: Obj, flags: usize) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: Obj, flags: usize) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: Obj, plane: usize) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: Obj, plane: usize) -> usize;
    fn CVPixelBufferGetWidthOfPlane(buffer: Obj, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(buffer: Obj, plane: usize) -> usize;
    fn CVBufferCopyAttachment(buffer: Obj, key: Obj, mode: *mut u32) -> Obj;
}
unsafe extern "C" {
    fn movie_vt_wait(control: Handle) -> i32;
    fn movie_vt_wait_unavailable(control: Handle) -> i32;
}

fn hardware() -> bool {
    let forced = std::env::var_os("DM_AV1_DAV1D")
        .is_some_and(|s| s.as_encoded_bytes().first().is_some_and(|&v| v != b'0'));
    !forced && unsafe { VTIsHardwareDecodeSupported(AV1) != 0 }
}

#[derive(Default)]
struct Owned(Obj);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}
impl Owned {
    fn dict(key: Obj, value: Obj) -> Self {
        unsafe {
            Self(CFDictionaryCreate(
                null(),
                &key,
                &value,
                1,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            ))
        }
    }
}

// Give VideoToolbox a stable callback target independent of Decoder borrows.
// Frame submission is synchronous, including errors reported via callback.
#[derive(Default)]
struct Events {
    status: AtomicI32,
    replaying: AtomicBool,
    image: AtomicPtr<c_void>,
}
impl Events {
    fn take(&self) -> Owned {
        Owned(self.image.swap(null_mut(), Ordering::AcqRel))
    }
}
unsafe extern "C" fn on_frame(
    context: Handle,
    _: Handle,
    status: i32,
    _: u32,
    image: Obj,
    _: Time,
    _: Time,
) {
    let events = unsafe { &*context.cast::<Events>() };
    if status != 0 {
        events.status.store(status, Ordering::Release);
    } else if !image.is_null() && !events.replaying.load(Ordering::Acquire) {
        let retained = unsafe { CFRetain(image) };
        drop(Owned(
            events.image.swap(retained.cast_mut(), Ordering::AcqRel),
        ));
    }
}

#[derive(Default)]
struct Hardware {
    control: Handle,
    events: std::sync::Arc<Events>,
    session: Owned,
    format: Owned,
    locked: Owned,
    sequence: Vec<u8>,
    history: Vec<Owned>,
    key: bool,
}

impl Hardware {
    fn unlock(&mut self) {
        if !self.locked.0.is_null() {
            unsafe {
                CVPixelBufferUnlockBaseAddress(self.locked.0, 1);
            }
            self.locked = Owned::default();
        }
    }
    fn close(&mut self) {
        if !self.session.0.is_null() {
            unsafe {
                VTDecompressionSessionWaitForAsynchronousFrames(self.session.0);
                VTDecompressionSessionInvalidate(self.session.0);
            }
            self.session = Owned::default();
        }
        self.format = Owned::default();
        drop(self.events.take());
    }
    fn clear(&mut self) {
        self.history.clear();
        self.key = false;
    }
    fn open(&mut self, red: &mut bool) -> Result<(), i32> {
        self.close();
        let mut w = 0;
        let mut h = 0;
        let Some(config) =
            configuration(&self.sequence, &mut w, &mut h).filter(|_| self.sequence.len() <= 512)
        else {
            unsafe {
                first_error!(
                    red,
                    "an AV1 sequence header the host cannot read (%zu bytes)",
                    self.sequence.len()
                );
            }
            return Err(-1);
        };
        let mut record = [0u8; 516];
        record[..4].copy_from_slice(&config);
        record[4..4 + self.sequence.len()].copy_from_slice(&self.sequence);
        unsafe {
            let data = Owned(CFDataCreate(
                null(),
                record.as_ptr(),
                (self.sequence.len() + 4) as isize,
            ));
            let key = Owned(CFStringCreateWithCString(
                null(),
                c"av1C".as_ptr(),
                0x08000100,
            ));
            let atoms = Owned::dict(key.0, data.0);
            let ext = Owned::dict(
                kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
                atoms.0,
            );
            let st = CMVideoFormatDescriptionCreate(null(), AV1, w, h, ext.0, &mut self.format.0);
            if st != 0 {
                first_error!(red, "no format description for AV1 (%d)", st);
                return Err(st);
            }
            let number = Owned(CFNumberCreate(null(), 3, (&NV12 as *const u32).cast()));
            let attrs = Owned::dict(kCVPixelBufferPixelFormatTypeKey, number.0);
            let callback = Callback {
                function: on_frame,
                context: std::sync::Arc::as_ptr(&self.events).cast_mut().cast(),
            };
            loop {
                if movie_vt_wait(self.control) == 0 {
                    return Err(CANCELLED);
                }
                let st = VTDecompressionSessionCreate(
                    null(),
                    self.format.0,
                    null(),
                    attrs.0,
                    ptr::from_ref(&callback).cast(),
                    &mut self.session.0,
                );
                if st == 0 {
                    break;
                }
                if st == UNAVAILABLE {
                    match movie_vt_wait_unavailable(self.control) {
                        ..0 => return Err(CANCELLED),
                        0 => (),
                        _ => continue,
                    }
                }
                first_error!(red, "VideoToolbox cannot create an AV1 session (%d)", st);
                return Err(st);
            }
            static ONCE: AtomicBool = AtomicBool::new(false);
            if !ONCE.swap(true, Ordering::Relaxed) {
                dm_log(
                    c"[dm] [movie] AV1: VideoToolbox decoding %dx%d, profile %d level %d".as_ptr(),
                    w,
                    h,
                    i32::from(config[1] >> 5),
                    i32::from(config[1] & 31),
                );
            }
        }
        Ok(())
    }
    fn submit(&self, sample: Obj, replay: bool) -> i32 {
        if replay && unsafe { movie_vt_wait(self.control) } == 0 {
            return CANCELLED;
        }
        self.events.status.store(0, Ordering::Release);
        let st = unsafe {
            VTDecompressionSessionDecodeFrame(
                self.session.0,
                sample,
                if replay { 2 } else { 0 },
                null_mut(),
                null_mut(),
            )
        };
        if st != 0 {
            st
        } else {
            self.events.status.load(Ordering::Acquire)
        }
    }
    fn decode(&mut self, data: &[u8], red: &mut bool) -> i32 {
        let n = data.len();
        let mut block = Owned::default();
        let mut sample = Owned::default();
        unsafe {
            let mut st = CMBlockBufferCreateWithMemoryBlock(
                null(),
                null(),
                n,
                null(),
                null(),
                0,
                n,
                0,
                &mut block.0,
            );
            if st == 0 {
                st = CMBlockBufferReplaceDataBytes(data.as_ptr(), block.0, 0, n);
            }
            if st == 0 {
                st = CMSampleBufferCreateReady(
                    null(),
                    block.0,
                    self.format.0,
                    1,
                    0,
                    null(),
                    1,
                    &n,
                    &mut sample.0,
                );
            }
            if st != 0 {
                return st;
            }
        }
        if shown_key(&self.sequence, data) {
            self.clear();
            self.key = true;
        }
        let mut st = self.submit(sample.0, false);
        while st == INVALID && self.key {
            if let Err(error) = self.open(red) {
                return if error == CANCELLED { error } else { st };
            }
            self.events.replaying.store(true, Ordering::Release);
            st = 0;
            for old in &self.history {
                st = self.submit(old.0, true);
                if st != 0 {
                    break;
                }
            }
            self.events.replaying.store(false, Ordering::Release);
            if st == 0 {
                st = self.submit(sample.0, false);
            }
        }
        if st == 0 && self.key {
            self.history.push(sample);
        }
        st
    }
    fn picture(&mut self, ts: i64) -> Option<Picture> {
        self.locked = self.events.take();
        let pb = self.locked.0;
        if pb.is_null() {
            return None;
        }
        unsafe {
            CVPixelBufferLockBaseAddress(pb, 1);
            let m = Owned(CVBufferCopyAttachment(
                pb,
                kCVImageBufferYCbCrMatrixKey,
                null_mut(),
            ));
            let matrix =
                if m.0.is_null() || CFEqual(m.0, kCVImageBufferYCbCrMatrix_ITU_R_709_2) != 0 {
                    2
                } else if CFEqual(m.0, kCVImageBufferYCbCrMatrix_ITU_R_2020) != 0 {
                    5
                } else {
                    1
                };
            Some(Picture {
                y: CVPixelBufferGetBaseAddressOfPlane(pb, 0),
                uv: CVPixelBufferGetBaseAddressOfPlane(pb, 1),
                y_stride: CVPixelBufferGetBytesPerRowOfPlane(pb, 0),
                uv_stride: CVPixelBufferGetBytesPerRowOfPlane(pb, 1),
                width: CVPixelBufferGetWidthOfPlane(pb, 0) as i32,
                height: CVPixelBufferGetHeightOfPlane(pb, 0) as i32,
                matrix,
                full_range: 0,
                ts,
            })
        }
    }
}

struct Decoder {
    hw: Hardware,
    sw: Software,
    soft: bool,
    red: bool,
}
impl Decoder {
    fn reset(&mut self) {
        self.hw.unlock();
        self.hw.close();
        self.hw.clear();
        self.hw.history = Vec::new();
        self.hw.sequence.clear();
        self.sw.reset();
        self.soft = !hardware();
    }
    fn decode(&mut self, data: &[u8], ts: i64) -> Result<Option<Picture>, ()> {
        if self.soft {
            return self.sw.decode(data, ts, &mut self.red);
        }
        self.hw.unlock();
        if let Some(seq) = units(data).find(|u| u.kind == 1) {
            let changed = seq.bytes != self.hw.sequence;
            if changed {
                self.hw.clear();
            }
            if changed || self.hw.session.0.is_null() {
                let opened = if seq.bytes.len() > 512 {
                    unsafe {
                        first_error!(
                            &mut self.red,
                            "an AV1 sequence header the host cannot read (%zu bytes)",
                            seq.bytes.len()
                        );
                    }
                    Err(-1)
                } else {
                    self.hw.sequence.clear();
                    self.hw.sequence.extend_from_slice(seq.bytes);
                    self.hw.open(&mut self.red)
                };
                match opened {
                    Ok(()) => (),
                    Err(CANCELLED) => return Ok(None),
                    Err(_) => {
                        unsafe {
                            dm_log(c"[dm] [movie] AV1: dav1d decodes the stream instead".as_ptr());
                        }
                        self.hw.close();
                        self.soft = true;
                        return self.sw.decode(data, ts, &mut self.red);
                    }
                }
            }
        }
        if self.hw.session.0.is_null() {
            return Ok(None);
        }
        match self.hw.decode(data, &mut self.red) {
            0 => Ok(self.hw.picture(ts)),
            CANCELLED => Ok(None),
            status => {
                unsafe {
                    first_error!(
                        &mut self.red,
                        "AV1 decode submission failed (%d, first case)",
                        status
                    );
                }
                Err(())
            }
        }
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        self.reset();
        if !self.sw.context.is_null() {
            unsafe { dav1d_close(&mut self.sw.context) }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mav1_new(control: Handle) -> *mut Decoder {
    Box::into_raw(Box::new(Decoder {
        hw: Hardware {
            control,
            ..Default::default()
        },
        sw: Software::default(),
        soft: !hardware(),
        red: false,
    }))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mav1_backend(a: *const Decoder) -> Text {
    if unsafe { (*a).soft } {
        c"dav1d".as_ptr()
    } else {
        c"VideoToolbox".as_ptr()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mav1_reset(a: *mut Decoder) {
    unsafe { (*a).reset() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mav1_free(a: *mut Decoder) {
    if !a.is_null() {
        unsafe { drop(Box::from_raw(a)) }
    }
}

unsafe fn output(result: Result<Option<Picture>, ()>, out: *mut Picture) -> i32 {
    match result {
        Ok(Some(p)) => {
            unsafe { out.write(p) };
            1
        }
        Ok(None) => 0,
        Err(()) => -1,
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mav1_next(a: *mut Decoder, drain: i32, out: *mut Picture) -> i32 {
    let a = unsafe { &mut *a };
    if !a.soft || a.sw.context.is_null() {
        return 0;
    }
    unsafe { output(a.sw.step(drain != 0, &mut a.red), out) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mav1_decode(
    a: *mut Decoder,
    data: *const u8,
    n: usize,
    ts: i64,
    out: *mut Picture,
) -> i32 {
    let packet = if n == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(data, n) }
    };
    unsafe { output((*a).decode(packet, ts), out) }
}
