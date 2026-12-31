// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NintendoSDK_movie decoder. The client owns guest buffers and event objects.
//! Video submissions run asynchronously, while audio sends wait for their
//! packet and deliver events on the calling guest thread.
use crate::{
    force::{Entry, service},
    movie_audio::{Audio, aac_asc_sbr, esds_asc},
    movie_parts::{self, VpxImage},
};
use std::{
    cell::UnsafeCell,
    collections::VecDeque,
    ffi::{CStr, c_char, c_void},
    mem::{self, transmute},
    ptr::{self, null_mut},
    slice,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, TryLockError,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

type Ptr = *mut c_void;
type Text = *const c_char;
const AVC: i32 = 1;
const VP8: i32 = 2;
const VP9: i32 = 3;
const AAC: i32 = 4;
const VORBIS: i32 = 5;
const CPU: i32 = 1;
const TEXTURE: i32 = 2;
const ABGR: i32 = 3;
const INCAP: usize = 4 << 20;
const STALE: u64 = 250_000_000;
const INVALID: i32 = 0x100b;
const NONE: i32 = 0x1000;
const NO_INPUT: i32 = 0x1011;
const NO_OUTPUT: i32 = 0x100e;
const EOS: u32 = 4;
const TAG: usize = 0x5d00_0000;

unsafe extern "C" {
    static mut g_is_arm32: i32;
    static mut g_guest32_base: *mut u8;
    static mut g_mod: *mut u8;
    static mut g_nmod: i32;
    static mach_task_self_: u32;
    fn arm32_alloc_aux(size: usize, align: usize) -> u32;
    fn arm32_thread_ctx() -> *mut u32;
    fn arm32_call(f: u32, a: u32, b: u32, c: u32, d: u32) -> u32;
    fn arm32_call6(f: u32, a: u32, b: u32, c: u32, d: u32, e: u32, g: u32) -> u32;
    fn arm32_dup_str(s: Text) -> u32;
    fn guest_sym(name: Text) -> Ptr;
    fn module_of(p: *const c_void) -> Ptr;
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
    fn dm_guest_thread_spawn(
        entry: Option<unsafe extern "C" fn(Ptr)>,
        ctx: Ptr,
        priority: i32,
        stack: usize,
    ) -> Ptr;
    fn dm_host_helper_qos(qos: u32);
    fn dm_thread_native_wait(entering: i32);
    fn dm_log(format: Text, ...);
    fn now_ns() -> u64;
    fn pthread_self() -> Ptr;
    fn free(p: Ptr);
    fn calloc(n: usize, len: usize) -> *mut u8;
    fn memmem(p: *const c_void, n: usize, s: *const c_void, len: usize) -> Ptr;
    fn dm_movie_picture(d: *const c_void, lib: Text, ts: i64, unknown_hz: i32, elapsed: u64);
    fn dm_movie_stopped(d: *const c_void);
    fn movie_vt_cancel(control: Ptr);
    fn movie_vt_continue(control: Ptr);
    fn mavc_new(control: Ptr) -> Ptr;
    fn mavc_set_rgba(a: Ptr);
    fn mavc_free(a: Ptr);
    fn mavc_param_sets(a: Ptr, data: *const u8, len: usize);
    fn mavc_avcc(a: Ptr, data: *const u8, len: usize);
    fn mavc_decode(a: Ptr, data: *const u8, len: i32, pts: i64) -> i32;
    fn mavc_bt709(a: Ptr, h: i32) -> i32;
    fn mavc_take(a: Ptr, flush: i32, dst: *mut u8, w: i32, h: i32, pts: *mut i64) -> i32;
    fn mavc_ready(a: Ptr) -> i32;
    fn mavc_drop(a: Ptr);
    fn md_vpx_open(ctx: Ptr, vp9: i32, w: u32, h: u32) -> i32;
    fn vpx_codec_decode(ctx: Ptr, p: *const u8, n: u32, user: Ptr, deadline: i64) -> i32;
    fn vpx_codec_get_frame(ctx: Ptr, it: *mut Ptr) -> Ptr;
    fn vpx_codec_destroy(ctx: Ptr) -> i32;
    fn vpx_codec_error(ctx: Ptr) -> Text;
    fn vpx_codec_err_to_string(status: i32) -> Text;
    fn vpx_codec_version_str() -> Text;
    fn md_rgba(image: *const c_void, dst: *mut u8, w: i32, h: i32);
    fn md_nv12(image: *const c_void, dst: *mut u8, w: i32, h: i32);
    fn nvn_host_write_texture(
        tex: *const c_void,
        src: *const c_void,
        w: i32,
        h: i32,
        row: usize,
        tw: *mut i32,
        th: *mut i32,
    ) -> i32;
    fn nvn_host_signal_sync(sync: Ptr) -> i32;
}

macro_rules! log {
    ($fmt:expr $(, $arg:expr)* $(,)?) => {
        unsafe { dm_log($fmt.as_ptr() $(, $arg)*) }
    };
}
fn clock() -> u64 {
    unsafe { now_ns() }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A signaller can wake a higher-priority guest waiting for this lock.
    // Yield its core on contention, as in dm_host_lock.
    match m.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            unsafe { dm_thread_native_wait(1) };
            let g = m.lock().unwrap_or_else(|e| e.into_inner());
            unsafe { dm_thread_native_wait(0) };
            g
        }
    }
}

fn arm32() -> bool {
    unsafe { g_is_arm32 != 0 }
}
fn addr(p: Ptr) -> u32 {
    if p.is_null() {
        0
    } else {
        p.addr().wrapping_sub(unsafe { g_guest32_base }.addr()) as u32
    }
}
fn guest(v: u32) -> Ptr {
    let base = unsafe { g_guest32_base };
    if v == 0 || base.is_null() {
        null_mut()
    } else {
        base.wrapping_add(v as usize).cast()
    }
}
fn sym(name: &CStr) -> usize {
    unsafe { guest_sym(name.as_ptr()) as usize }
}
fn required(name: &CStr) -> usize {
    let f = sym(name);
    if f == 0 {
        log!(c"[dm] FATAL movie: missing SDK symbol %s", name.as_ptr());
        std::process::abort()
    }
    f
}
fn getter(name: &CStr, mutable: &CStr) -> usize {
    let f = sym(name);
    if f == 0 { required(mutable) } else { f }
}

// Pinned module_t layout. Only immutable loader fields are read. Halley
// allocates half of the SDK's reported two-frame PCM capacity.
fn sdk_capacity() -> bool {
    unsafe {
        for i in 0..g_nmod.max(0) as usize {
            let m = g_mod.add(i * 2616);
            if slice::from_raw_parts(m, 5) != b"main\0" {
                continue;
            }
            let field = |off| m.add(off).cast::<usize>().read();
            let (ro, data) = (field(72), field(80));
            if ro == 0 || ro >= data || data > field(32) {
                return false;
            }
            let p = (field(24) as *const u8).add(ro);
            return [c"N6Halley13NXMoviePlayerE", c"Movie/NX"]
                .iter()
                .all(|key| {
                    !memmem(
                        p.cast(),
                        data - ro,
                        key.as_ptr().cast(),
                        key.to_bytes_with_nul().len(),
                    )
                    .is_null()
                });
        }
    }
    false
}

// SDK addresses remain valid until session teardown. Resolve once per
// session so a reloaded guest never gets a previous image's callbacks.
struct Sdk {
    table: usize,
    signal: usize,
    set_data: usize,
    set_range: usize,
    data: usize,
    cap: usize,
    size: usize,
    set_i32: usize,
    set_str: usize,
    set_rect: usize,
    find_i32: usize,
    find_buf: usize,
    native_keys: bool,
    sync: OnceLock<usize>,
    capacity: OnceLock<bool>,
}
impl Sdk {
    fn load() -> Self {
        let converter = sym(
            c"_ZN5movie25convertMessageToMediaDataERKN7android2spINS0_8AMessageEEEPNS_9MediaDataE",
        );
        let native_keys = converter != 0
            && unsafe {
                let m = module_of(converter as Ptr);
                !m.is_null() && m.byte_add(2268).cast::<i32>().read() != 0
            };
        Self {
            table: required(c"_ZTVN5movie7DecoderE") + if arm32() { 8 } else { 16 },
            signal: required(c"_ZN2nn2os11SignalEventEPNS0_9EventTypeE"),
            set_data: required(if arm32() {
                c"_ZN5movie6Buffer18SetDataAndCapacityEPvj"
            } else {
                c"_ZN5movie6Buffer18SetDataAndCapacityEPvm"
            }),
            set_range: required(c"_ZN5movie6Buffer8SetRangeEii"),
            data: getter(c"_ZNK5movie6Buffer4DataEv", c"_ZN5movie6Buffer4DataEv"),
            cap: getter(
                c"_ZNK5movie6Buffer8CapacityEv",
                c"_ZN5movie6Buffer8CapacityEv",
            ),
            size: getter(c"_ZNK5movie6Buffer4SizeEv", c"_ZN5movie6Buffer4SizeEv"),
            set_i32: required(c"_ZN5movie9MediaData8SetInt32EPKci"),
            set_str: sym(c"_ZN5movie9MediaData9SetStringEPKcS2_"),
            set_rect: required(c"_ZN5movie9MediaData7SetRectEPKciiii"),
            find_i32: required(c"_ZNK5movie9MediaData9FindInt32EPKcPi"),
            find_buf: required(c"_ZNK5movie9MediaData10FindBufferEPKcPPNS_6BufferE"),
            native_keys,
            sync: OnceLock::new(),
            capacity: OnceLock::new(),
        }
    }

    fn call(f: usize, p: Ptr) {
        unsafe {
            if arm32() {
                arm32_call(addr(f as Ptr), addr(p), 0, 0, 0);
            } else {
                transmute::<usize, unsafe extern "C" fn(Ptr)>(f)(p)
            }
        }
    }
    fn input(&self, buf: Ptr, data: Ptr) {
        unsafe {
            if arm32() {
                arm32_call(
                    addr(self.set_data as Ptr),
                    addr(buf),
                    addr(data),
                    INCAP as u32,
                    0,
                );
            } else {
                transmute::<usize, unsafe extern "C" fn(Ptr, Ptr, usize)>(self.set_data)(
                    buf, data, INCAP,
                )
            }
        }
        self.range(buf, INCAP)
    }
    fn range(&self, buf: Ptr, size: usize) {
        unsafe {
            if arm32() {
                arm32_call(addr(self.set_range as Ptr), addr(buf), 0, size as u32, 0);
            } else {
                transmute::<usize, unsafe extern "C" fn(Ptr, i32, i32)>(self.set_range)(
                    buf,
                    0,
                    size as i32,
                )
            }
        }
    }
    fn pointer(&self, f: usize, buf: Ptr) -> Ptr {
        unsafe {
            if f == 0 {
                null_mut()
            } else if arm32() {
                guest(arm32_call(addr(f as Ptr), addr(buf), 0, 0, 0))
            } else {
                transmute::<usize, unsafe extern "C" fn(Ptr) -> Ptr>(f)(buf)
            }
        }
    }
    fn length(&self, f: usize, buf: Ptr) -> usize {
        unsafe {
            if arm32() {
                arm32_call(addr(f as Ptr), addr(buf), 0, 0, 0) as usize
            } else {
                transmute::<usize, unsafe extern "C" fn(Ptr) -> usize>(f)(buf)
            }
        }
    }
    fn set(&self, md: Ptr, key: &CStr, value: i32) {
        unsafe {
            if arm32() {
                arm32_call(
                    addr(self.set_i32 as Ptr),
                    addr(md),
                    arm32_dup_str(key.as_ptr()),
                    value as u32,
                    0,
                );
            } else {
                transmute::<usize, unsafe extern "C" fn(Ptr, Text, i32)>(self.set_i32)(
                    md,
                    key.as_ptr(),
                    value,
                )
            }
        }
    }
    fn mime(&self, md: Ptr, mime: &CStr) {
        if self.set_str == 0 {
            return;
        }
        unsafe {
            if arm32() {
                arm32_call(
                    addr(self.set_str as Ptr),
                    addr(md),
                    arm32_dup_str(c"mime".as_ptr()),
                    arm32_dup_str(mime.as_ptr()),
                    0,
                );
            } else {
                transmute::<usize, unsafe extern "C" fn(Ptr, Text, Text)>(self.set_str)(
                    md,
                    c"mime".as_ptr(),
                    mime.as_ptr(),
                )
            }
        }
    }
    fn crop(&self, md: Ptr, w: i32, h: i32) {
        unsafe {
            if arm32() {
                arm32_call6(
                    addr(self.set_rect as Ptr),
                    addr(md),
                    arm32_dup_str(c"crop".as_ptr()),
                    0,
                    0,
                    (w - 1) as u32,
                    (h - 1) as u32,
                );
            } else {
                transmute::<usize, unsafe extern "C" fn(Ptr, Text, i32, i32, i32, i32)>(
                    self.set_rect,
                )(md, c"crop".as_ptr(), 0, 0, w - 1, h - 1)
            }
        }
    }
    // Reentrant guest calls need a writable result in the guest stack.
    fn lookup32(&self, f: usize, md: Ptr, key: &CStr) -> (bool, u32) {
        unsafe {
            let sp = arm32_thread_ctx().add(13);
            let saved = sp.read();
            let slot = saved.wrapping_sub(16) & !7;
            let out = guest(slot).cast::<u32>();
            out.write(0);
            sp.write(slot);
            let ok = arm32_call(
                addr(f as Ptr),
                addr(md),
                arm32_dup_str(key.as_ptr()),
                slot,
                0,
            );
            let result = out.read();
            sp.write(saved);
            (ok & 255 != 0, result)
        }
    }
    fn int(&self, md: Ptr, key: &CStr) -> i32 {
        if md.is_null() {
            return 0;
        }
        if arm32() {
            return self.lookup32(self.find_i32, md, key).1 as i32;
        }
        let mut v = 0;
        unsafe {
            transmute::<usize, unsafe extern "C" fn(Ptr, Text, *mut i32) -> i32>(self.find_i32)(
                md,
                key.as_ptr(),
                &mut v,
            )
        };
        v
    }
    fn header(&self, md: Ptr, key: &CStr) -> Vec<u8> {
        let mut buf = null_mut();
        let exists = if arm32() {
            let (ok, v) = self.lookup32(self.find_buf, md, key);
            buf = guest(v);
            ok
        } else {
            unsafe {
                transmute::<usize, unsafe extern "C" fn(Ptr, Text, *mut Ptr) -> i32>(self.find_buf)(
                    md,
                    key.as_ptr(),
                    &mut buf,
                ) != 0
            }
        };
        if exists && !buf.is_null() {
            let data = self.pointer(self.data, buf);
            if !data.is_null() {
                let n = self.length(self.size, buf);
                if n <= i32::MAX as usize {
                    return unsafe { slice::from_raw_parts(data.cast(), n) }.to_vec();
                }
            }
        }
        Vec::new()
    }
}

fn read_event(address: usize, size: usize) -> usize {
    let (mut value, mut got) = (0usize, 0);
    let status = unsafe {
        vm_read_overwrite(
            mach_task_self_,
            address,
            size,
            (&raw mut value).addr(),
            &mut got,
        )
    };
    if status == 0 && got == size { value } else { 0 }
}
fn event_at(table: usize, i: usize) -> usize {
    if table == 0 {
        return 0;
    }
    let p = if arm32() {
        guest(read_event(table.wrapping_add(i * 4), 4) as u32) as usize
    } else {
        read_event(table.wrapping_add(i * 8), 8)
    };
    let aligned = if arm32() {
        let off = p.wrapping_sub(unsafe { g_guest32_base }.addr());
        (0x10000..0x1_0000_0000).contains(&off) && p & 3 == 0
    } else {
        p >= 0x1_0000_0000 && p & 7 == 0
    };
    let (mut tmp, mut got) = (0u64, 0);
    if aligned
        && unsafe { vm_read_overwrite(mach_task_self_, p, 8, (&raw mut tmp).addr(), &mut got) == 0 }
        && got == 8
    {
        p
    } else {
        0
    }
}

#[derive(Clone, Copy, Default)]
struct Format {
    w: i32,
    h: i32,
    fps: i32,
    cs: u32,
    full: i32,
    ch: i32,
    rate: i32,
    aac_rate: i32,
    sbr: bool,
    sbr_rate: i32,
}
impl Format {
    fn dimensions(self) -> (i32, i32) {
        if self.w > 0 && self.h > 0 {
            (self.w, self.h)
        } else {
            (1920, 1080)
        }
    }
    fn bytes(self, rgba: bool) -> Option<usize> {
        let (w, h) = self.dimensions();
        let pixels = (w as usize) * (h as usize);
        let n = if rgba {
            pixels.checked_mul(4)?
        } else {
            pixels.checked_mul(3)? / 2
        };
        (n <= i32::MAX as usize).then_some(n)
    }
}

#[derive(Clone, Copy)]
struct Kind {
    codec: i32,
    mode: i32,
    rgba: bool,
    legacy: bool,
    capacity: bool,
}
impl Kind {
    fn audio(self) -> bool {
        matches!(self.codec, AAC | VORBIS)
    }
    fn cpu_video(self) -> bool {
        !self.audio() && self.mode == CPU
    }
    fn inputs(self) -> usize {
        if self.codec == AVC && self.mode == CPU {
            10
        } else {
            4
        }
    }
    fn slots(self) -> usize {
        match self.codec {
            AAC => 32,
            VORBIS => 64,
            _ => 16,
        }
    }
    fn limit(self) -> usize {
        if self.cpu_video() { 4 } else { self.slots() }
    }
}

#[derive(Default)]
struct Frame {
    data: Vec<u8>,
    picture: bool,
    pts: i64,
    cs: u32,
    full: i32,
    ch: i32,
    rate: i32,
    aac_rate: i32,
    ready: bool,
    elapsed: u64,
}
enum Job {
    Configure {
        headers: [Vec<u8>; 2],
        avcc: Vec<u8>,
        ch: i32,
        rate: i32,
    },
    Decode {
        address: usize,
        len: usize,
        pts: i64,
        flush: bool,
        format: Format,
        data: Vec<u8>,
    },
    Reset(bool),
    Quit,
}

// The SDK stack can be small. Give codec libraries a dedicated 1 MiB stack.
// The worker owns all mutable codec state. A request and its acknowledgement
// transfer frame storage without copying the decoded bytes.
struct Worker {
    sender: SyncSender<Job>,
    receiver: Receiver<Frame>,
    handle: Option<JoinHandle<()>>,
}
impl Worker {
    fn start(kind: Kind, vt: usize) -> Self {
        let (sender, jobs) = mpsc::sync_channel(1);
        let (results, receiver) = mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("dm movie decoder".into())
            .stack_size(1 << 20)
            .spawn(move || {
                unsafe { dm_host_helper_qos(0x19) };
                let mut codec = Codec {
                    kind,
                    vt: vt as Ptr,
                    avc: null_mut(),
                    audio: Audio::default(),
                    vpx: [0; 7],
                    open: false,
                    reported: false,
                };
                while let Ok(job) = jobs.recv() {
                    if matches!(job, Job::Quit) {
                        break;
                    }
                    if results.send(codec.run(job)).is_err() {
                        break;
                    }
                }
                codec.reset(true)
            })
            .expect("movie decoder worker");
        Self {
            sender,
            receiver,
            handle: Some(handle),
        }
    }
    fn run(&self, job: Job) -> Frame {
        self.sender.send(job).expect("movie job");
        self.receiver.recv().expect("movie result")
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.sender.send(Job::Quit);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct Codec {
    kind: Kind,
    vt: Ptr,
    avc: Ptr,
    audio: Audio,
    // sizeof(vpx_codec_ctx_t) == 56, alignment 8, pinned by movie.c.
    vpx: [u64; 7],
    open: bool,
    reported: bool,
}
impl Codec {
    fn reset(&mut self, close: bool) {
        self.audio.reset(close);
        unsafe {
            if close && self.open {
                vpx_codec_destroy(self.vpx.as_mut_ptr().cast());
                self.open = false
            }
            if !self.avc.is_null() {
                if close {
                    mavc_free(self.avc);
                    self.avc = null_mut()
                } else {
                    mavc_drop(self.avc)
                }
            }
        }
    }
    fn avc(&mut self) -> Ptr {
        if self.avc.is_null() {
            self.avc = unsafe { mavc_new(self.vt) };
            if self.kind.rgba {
                unsafe { mavc_set_rgba(self.avc) }
            }
        }
        self.avc
    }
    fn run(&mut self, job: Job) -> Frame {
        let mut frame = Frame::default();
        match job {
            Job::Configure {
                headers,
                avcc,
                ch,
                rate,
            } => {
                if self.kind.audio() {
                    self.audio.headers = headers;
                    self.audio.ch = ch;
                    self.audio.rate = rate;
                    self.audio.aac_out_rate = 0;
                } else if self.kind.codec == AVC {
                    let a = self.avc();
                    for h in headers {
                        if !h.is_empty() {
                            unsafe { mavc_param_sets(a, h.as_ptr(), h.len()) }
                        }
                    }
                    if !avcc.is_empty() {
                        unsafe { mavc_avcc(a, avcc.as_ptr(), avcc.len()) }
                    }
                }
            }
            Job::Decode {
                address,
                len,
                pts,
                flush,
                format,
                data,
            } => {
                let start = clock();
                frame.data = data;
                frame.pts = pts;
                frame.cs = format.cs;
                frame.full = format.full;
                // A submitted input index is withheld until this job completes.
                let packet = if len == 0 {
                    &[][..]
                } else {
                    unsafe { slice::from_raw_parts(address as *const u8, len) }
                };
                if self.kind.audio() {
                    frame.picture =
                        self.audio
                            .decode(self.kind.codec == AAC, packet, &mut frame.data);
                    frame.ch = self.audio.ch;
                    frame.rate = self.audio.rate;
                    frame.aac_rate = self.audio.aac_out_rate;
                } else if let Some(bytes) = format.bytes(self.kind.rgba) {
                    let (w, h) = format.dimensions();
                    if self.kind.codec == AVC {
                        let a = self.avc();
                        if !packet.is_empty() {
                            unsafe { mavc_decode(a, packet.as_ptr(), len as i32, pts) };
                            frame.cs = if unsafe { mavc_bt709(a, h) } != 0 {
                                2
                            } else {
                                1
                            };
                        }
                        frame.data.resize(bytes, 0);
                        frame.picture = unsafe {
                            mavc_take(
                                a,
                                flush.into(),
                                frame.data.as_mut_ptr(),
                                w,
                                h,
                                &mut frame.pts,
                            )
                        } != 0;
                    } else {
                        self.decode_vpx(packet, w, h, bytes, &mut frame)
                    }
                }
                frame.elapsed = clock().wrapping_sub(start);
            }
            Job::Reset(close) => self.reset(close),
            Job::Quit => unreachable!(),
        }
        frame.ready = !self.avc.is_null() && unsafe { mavc_ready(self.avc) } != 0;
        frame
    }
    fn decode_vpx(&mut self, packet: &[u8], w: i32, h: i32, bytes: usize, frame: &mut Frame) {
        let ctx = self.vpx.as_mut_ptr().cast();
        let vp9 = self.kind.codec == VP9;
        if !self.open {
            let err = unsafe { md_vpx_open(ctx, vp9.into(), w as u32, h as u32) };
            if err != 0 {
                log!(
                    c"[dm] [RED] movie: libvpx initialization failed: %s",
                    vpx_codec_err_to_string(err)
                );
                return;
            }
            self.open = true;
            log!(
                c"[dm] [movie] libvpx %s: VP%d decoder, %d threads",
                vpx_codec_version_str(),
                if vp9 { 9 } else { 8 },
                movie_parts::md_threads()
            );
        }
        if unsafe { vpx_codec_decode(ctx, packet.as_ptr(), packet.len() as u32, null_mut(), 0) }
            != 0
        {
            if !mem::replace(&mut self.reported, true) {
                log!(
                    c"[dm] [RED] movie: VPx decode error: %s",
                    vpx_codec_error(ctx)
                )
            }
            return;
        }
        let (mut iter, mut last) = (null_mut(), null_mut());
        loop {
            let image = unsafe { vpx_codec_get_frame(ctx, &mut iter) };
            if image.is_null() {
                break;
            }
            last = image;
        }
        let Some(image) = (unsafe { last.cast::<VpxImage>().as_ref() }) else {
            return;
        };
        if image.fmt != 0x102 {
            if !mem::replace(&mut self.reported, true) {
                log!(
                    c"[dm] [RED] movie: unsupported VPx picture format %#x",
                    image.fmt
                )
            }
            return;
        }
        frame.cs = image.cs;
        frame.full = (image.range == 1).into();
        frame.data.resize(bytes, 0);
        unsafe {
            if self.kind.rgba {
                md_rgba(last, frame.data.as_mut_ptr(), w, h)
            } else {
                md_nv12(last, frame.data.as_mut_ptr(), w, h)
            }
        }
        frame.picture = true;
    }
}

#[derive(Default)]
struct Output {
    used: bool,
    held: bool,
    rendered: bool,
    picture: bool,
    pts: i64,
    flags: u32,
    data: Arc<Vec<u8>>,
}
impl Output {
    fn release(&mut self, clear: bool) {
        self.used = false;
        self.held = false;
        self.rendered = false;
        if clear {
            self.picture = false
        }
    }
}
#[derive(Clone, Copy)]
struct Packet {
    input: usize,
    offset: usize,
    size: usize,
    pts: i64,
    flags: u32,
}
#[derive(Default)]
struct State {
    started: bool,
    announced: bool,
    eos: bool,
    format: Format,
    free: VecDeque<usize>,
    owned: [bool; 10],
    stale: [u64; 10],
    pending: VecDeque<Packet>,
    decoding: Option<usize>,
    slots: Vec<Output>,
    ready: VecDeque<usize>,
    binding: [Option<usize>; 4],
    last: [Option<usize>; 4],
    explicit: bool,
    drain: Option<i64>,
    avc_ready: bool,
    last_pts: Option<i64>,
    elapsed: u64,
    table: usize,
    events: [usize; 4],
}
impl State {
    fn new(kind: Kind) -> Self {
        Self {
            free: (0..kind.inputs()).collect(),
            slots: (0..kind.slots()).map(|_| Output::default()).collect(),
            pending: VecDeque::with_capacity(kind.inputs()),
            ready: VecDeque::with_capacity(kind.slots()),
            ..Self::default()
        }
    }
    fn can_signal(&self, kind: Kind) -> bool {
        !self.ready.is_empty() && (!kind.cpu_video() || self.binding.contains(&None))
    }
    fn slot(&self, kind: Kind, i: usize, previous: bool) -> Option<usize> {
        if kind.cpu_video() {
            self.binding[i].or(if previous { self.last[i] } else { None })
        } else {
            Some(i)
        }
    }
    fn work(&self) -> bool {
        !self.pending.is_empty() || self.drain.is_some() || (self.avc_ready && !self.eos)
    }
    fn reset(&mut self, kind: Kind, close: bool) {
        let now = clock();
        self.free.clear();
        for i in 0..kind.inputs() {
            self.free.push_back(i);
            self.stale[i] = if self.owned[i] { now } else { 0 };
            self.owned[i] = false;
        }
        self.pending.clear();
        self.ready.clear();
        self.eos = false;
        self.avc_ready = false;
        self.drain = None;
        self.last_pts = None;
        self.binding.fill(None);
        if close {
            self.last.fill(None);
            self.announced = false;
            self.format.cs = 0;
            self.format.full = 0;
            self.format.aac_rate = 0;
        }
        // A client can still request a frame held across a seek.
        for out in &mut self.slots {
            out.release(close)
        }
    }
}

#[derive(Default)]
struct Trigger {
    go: bool,
    quit: bool,
    handle: Option<JoinHandle<()>>,
}
struct Decoder {
    sdk: Arc<Sdk>,
    kind: Kind,
    inputs: Vec<usize>,
    small: bool,
    worker: Mutex<Option<Worker>>,
    state: Mutex<State>,
    trigger: Mutex<Trigger>,
    cv: Condvar,
    vt: Box<UnsafeCell<i32>>,
    bgra: Mutex<Vec<u8>>,
    trace: [AtomicU64; 14],
    count: AtomicU64,
    total: AtomicU64,
    peak: AtomicU64,
}
// SAFETY: VideoToolbox control uses the global movie_vt lock internally.
// All other mutable fields are behind locks. Input pointers are lent to
// the guest only until it submits that buffer, then to the worker alone.
unsafe impl Sync for Decoder {}

#[derive(Default)]
struct Registry {
    decoders: Vec<(usize, Arc<Decoder>)>,
    pool: Vec<usize>,
    sdk: Option<Arc<Sdk>>,
}
static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    decoders: Vec::new(),
    pool: Vec::new(),
    sdk: None,
});
impl Drop for Decoder {
    fn drop(&mut self) {
        if self.small {
            let mut r = lock(&REGISTRY);
            for &p in &self.inputs {
                if r.pool.len() < 20 {
                    r.pool.push(p)
                }
            }
        } else {
            for &p in &self.inputs {
                unsafe { free(p as Ptr) }
            }
        }
    }
}

struct Signal {
    decoder: Arc<Decoder>,
    event: usize,
    due: u64,
}
struct Deferred {
    queue: Vec<Signal>,
    thread: Option<usize>,
    stop: bool,
}
static DEFERRED: Mutex<Deferred> = Mutex::new(Deferred {
    queue: Vec::new(),
    thread: None,
    stop: false,
});
static WAKE: Condvar = Condvar::new();
unsafe extern "C" fn deferred(_: Ptr) {
    let mut q = lock(&DEFERRED);
    while !q.stop {
        let now = clock();
        if let Some(i) = q.queue.iter().position(|s| s.due <= now) {
            let s = q.queue.remove(i);
            let d = &s.decoder;
            let ready = {
                let st = lock(&d.state);
                st.started && (s.event != 1 || st.can_signal(d.kind))
            };
            // Stop takes this same lock before invalidating the events.
            if ready {
                d.signal(s.event)
            }
        } else if let Some(next) = q.queue.iter().map(|s| s.due).min() {
            q = WAKE
                .wait_timeout(q, Duration::from_nanos(next - now))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        } else {
            q = WAKE.wait(q).unwrap_or_else(|e| e.into_inner())
        }
    }
}

static TRACE_ALL: OnceLock<bool> = OnceLock::new();

macro_rules! trace {
    ($d:expr, $slot:expr, $fmt:literal $(, $arg:expr)* $(,)?) => {{
        let n = $d.trace[$slot].fetch_add(1, Relaxed) + 1;
        if *TRACE_ALL.get_or_init(|| std::env::var_os("DM_MOVIE_TRACE").is_some()) {
            let format = concat!("[dm] [movie] [%p] [%p] ", $fmt, "\0");
            unsafe { dm_log(format.as_ptr().cast(), pthread_self(), $d.pointer() $(, $arg)*) }
        } else if n <= 12 || n.is_power_of_two() {
            let format = concat!("[dm] [movie] ", $fmt, "\0");
            unsafe { dm_log(format.as_ptr().cast() $(, $arg)*) }
        }
    }}
}

impl Decoder {
    fn pointer(&self) -> *const c_void {
        ptr::from_ref(self).cast()
    }
    fn signal(&self, i: usize) {
        let (table, fallback) = {
            let s = lock(&self.state);
            (s.table, s.events[i])
        };
        let live = event_at(table, i);
        let p = if live != 0 { live } else { fallback };
        if p != 0 {
            Sdk::call(self.sdk.signal, p as Ptr)
        }
    }
    fn defer(self: &Arc<Self>, event: usize, due: u64) {
        let mut q = lock(&DEFERRED);
        if q.stop {
            return;
        }
        if q.thread.is_none() {
            q.thread =
                Some(
                    unsafe { dm_guest_thread_spawn(Some(deferred), null_mut(), 16, 64 << 10) }
                        as usize,
                )
        }
        if q.queue
            .iter()
            .any(|s| Arc::ptr_eq(&s.decoder, self) && s.event == event && s.due <= due)
        {
            return;
        }
        if q.queue.len() < 64 {
            q.queue.push(Signal {
                decoder: self.clone(),
                event,
                due,
            })
        } else {
            log!(c"[dm] [RED] movie: deferred event queue full, dropping one")
        }
        WAKE.notify_one()
    }
    fn notify(self: &Arc<Self>, i: usize) {
        if self.kind.audio() {
            self.signal(i)
        } else {
            self.defer(i, clock())
        }
    }
    fn trigger(self: &Arc<Self>) {
        if self.kind.audio() {
            self.pump();
            return;
        }
        lock(&self.trigger).go = true;
        self.cv.notify_one()
    }
    fn pump_thread(self: Arc<Self>) {
        loop {
            let mut t = lock(&self.trigger);
            while !t.go && !t.quit {
                t = self.cv.wait(t).unwrap_or_else(|e| e.into_inner())
            }
            if t.quit {
                return;
            }
            t.go = false;
            drop(t);
            self.pump()
        }
    }
    fn pump(self: &Arc<Self>) {
        let serial = lock(&self.worker);
        let Some(worker) = serial.as_ref() else {
            return;
        };
        loop {
            let mut s = lock(&self.state);
            if !s.work() {
                break;
            }
            let Some(slot) = s.slots.iter().position(|o| !o.used) else {
                break;
            };
            let drain = s.drain;
            let take = drain.is_some() || (!s.eos && s.avc_ready);
            let packet = if take { None } else { s.pending.pop_front() };
            let (mut address, mut n, mut pts, mut flags) = (
                0,
                0,
                drain.unwrap_or(0),
                if drain.is_some() { EOS } else { 0 },
            );
            if let Some(p) = packet {
                s.decoding = Some(p.input);
                address = self.inputs[p.input] + p.offset;
                n = p.size;
                pts = p.pts;
                flags = p.flags;
                if flags & EOS != 0 && (pts < 0 || n >= INCAP) {
                    n = 0
                }
            }
            let eos = flags & EOS != 0;
            let avc = self.kind.codec == AVC;
            let format = s.format;
            s.slots[slot].used = true;
            let mut got = false;
            if take || n != 0 || (avc && eos) {
                // Flush releases the slot but keeps its picture readable.
                // A priming packet may produce no replacement. Recycle the
                // allocation only once the prior picture has been released.
                let out = &mut s.slots[slot];
                let data = if out.picture {
                    Vec::new()
                } else {
                    Arc::get_mut(&mut out.data)
                        .map(mem::take)
                        .unwrap_or_default()
                };
                drop(s);
                let frame = worker.run(Job::Decode {
                    address,
                    len: n,
                    pts,
                    flush: avc && eos,
                    format,
                    data,
                });
                self.count.fetch_add(1, Relaxed);
                self.total.fetch_add(frame.elapsed, Relaxed);
                self.peak.fetch_max(frame.elapsed, Relaxed);
                s = lock(&self.state);
                s.elapsed = frame.elapsed;
                let out = &mut s.slots[slot];
                if frame.picture || !out.picture {
                    if let Some(bytes) = Arc::get_mut(&mut out.data) {
                        *bytes = frame.data;
                    } else {
                        out.data = Arc::new(frame.data);
                    }
                }
                s.avc_ready = frame.ready && (frame.picture || !take);
                s.format.cs = frame.cs;
                s.format.full = frame.full;
                if self.kind.audio() {
                    s.format.ch = frame.ch;
                    s.format.rate = frame.rate;
                    s.format.aac_rate = frame.aac_rate;
                }
                got = frame.picture;
                if got && avc {
                    // Emit delayed AVC frames in presentation order. Only
                    // the final empty output carries the EOS bit.
                    if eos {
                        s.drain = Some(pts);
                        flags &= !EOS
                    }
                    pts = frame.pts;
                }
            }
            if let Some(p) = packet {
                s.decoding = None;
                s.free.push_back(p.input)
            }
            if !got && drain.is_some() {
                s.drain = None
            }
            if got || eos {
                if !self.kind.audio() {
                    if got {
                        s.last_pts = Some(pts)
                    } else if let Some(last) = s.last_pts {
                        pts = pts.max(last)
                    }
                }
                let o = &mut s.slots[slot];
                o.picture = got;
                o.pts = pts;
                o.flags = flags;
                s.ready.push_back(slot);
            } else {
                s.slots[slot].used = false
            }
            let input = packet.is_some() && !s.eos;
            let output = (got || eos) && s.can_signal(self.kind);
            drop(s);
            if input {
                self.notify(0)
            }
            if output {
                self.notify(1)
            }
        }
    }
    fn reset(&self, close: bool) {
        {
            let mut q = lock(&DEFERRED);
            if close {
                lock(&self.state).started = false
            }
            q.queue.retain(|s| !ptr::eq(s.decoder.as_ref(), self));
        }
        if close && !self.kind.audio() {
            unsafe { dm_movie_stopped(self.pointer()) }
        }
        unsafe { movie_vt_cancel(self.vt.get().cast()) }
        {
            let serial = lock(&self.worker);
            if let Some(worker) = serial.as_ref() {
                worker.run(Job::Reset(close));
            }
            lock(&self.state).reset(self.kind, close);
            unsafe { movie_vt_continue(self.vt.get().cast()) }
        }
        if !close && !self.kind.audio() {
            drop(lock(&DEFERRED))
        }
    }
    fn destroy(&self) {
        unsafe { movie_vt_cancel(self.vt.get().cast()) }
        let handle = {
            let mut t = lock(&self.trigger);
            t.quit = true;
            self.cv.notify_one();
            t.handle.take()
        };
        if let Some(h) = handle {
            let _ = h.join();
        }
        lock(&DEFERRED)
            .queue
            .retain(|s| !ptr::eq(s.decoder.as_ref(), self));
        if !self.kind.audio() {
            unsafe { dm_movie_stopped(self.pointer()) }
        }
        drop(lock(&self.worker).take());
    }
}

// SDK 3 uses a 32-byte alignment result and older format numbering.
// The ARM32 impl field stores a tagged table index instead of a pointer.
fn construct(obj: Ptr, codec: i32, fmt: i32, mode: i32, priority: i32, legacy: bool) {
    if obj.is_null() {
        return;
    }
    let small = arm32();
    let sdk = lock(&REGISTRY)
        .sdk
        .get_or_insert_with(|| Arc::new(Sdk::load()))
        .clone();
    unsafe {
        if small {
            obj.cast::<u32>().write_unaligned(addr(sdk.table as Ptr));
            obj.byte_add(4).cast::<u32>().write_unaligned(0)
        } else {
            obj.cast::<usize>().write_unaligned(sdk.table);
            obj.byte_add(8).cast::<usize>().write_unaligned(0)
        }
    }
    let audio = matches!(codec, AAC | VORBIS) && fmt == 1;
    if !(audio || matches!(codec, AVC | VP8 | VP9) && (fmt == 4 || fmt == ABGR && mode == TEXTURE))
    {
        log!(
            c"[dm] [RED] movie: decoder type %d output %d mode %d not supported by the host, every method returns failure",
            codec, fmt, mode
        );
        return;
    }
    let kind = Kind {
        codec,
        mode,
        rgba: fmt == ABGR,
        legacy,
        capacity: codec == AAC && *sdk.capacity.get_or_init(sdk_capacity),
    };
    let inputs = (0..kind.inputs())
        .map(|_| {
            let p = if small {
                let old = lock(&REGISTRY).pool.pop();
                old.unwrap_or_else(|| guest(unsafe { arm32_alloc_aux(INCAP, 4096) }) as usize)
            } else {
                unsafe { calloc(1, INCAP) as usize }
            };
            if p == 0 {
                std::process::abort()
            }
            p
        })
        .collect();
    let vt = Box::new(UnsafeCell::new(0));
    let worker = Worker::start(kind, vt.get() as usize);
    let d = Arc::new(Decoder {
        sdk,
        kind,
        inputs,
        small,
        worker: Mutex::new(Some(worker)),
        state: Mutex::new(State::new(kind)),
        trigger: Mutex::default(),
        cv: Condvar::new(),
        vt,
        bgra: Mutex::default(),
        trace: Default::default(),
        count: AtomicU64::new(0),
        total: AtomicU64::new(0),
        peak: AtomicU64::new(0),
    });
    if !audio {
        let pump = d.clone();
        let handle = thread::Builder::new()
            .name("dm movie pump".into())
            .spawn(move || pump.pump_thread())
            .expect("movie pump");
        lock(&d.trigger).handle = Some(handle);
    }
    let mut r = lock(&REGISTRY);
    let key = if small {
        (TAG + 1..=TAG + 32)
            .find(|k| !r.decoders.iter().any(|(id, _)| id == k))
            .expect("too many ARM32 movie decoders")
    } else {
        d.pointer() as usize
    };
    r.decoders.push((key, d));
    unsafe {
        if small {
            obj.byte_add(4).cast::<u32>().write_unaligned(key as u32)
        } else {
            obj.byte_add(8).cast::<usize>().write_unaligned(key)
        }
    }
    drop(r);
    log!(
        c"[dm] [movie] decoder %p: type %d output %d mode %d priority %d",
        obj,
        codec,
        fmt,
        mode,
        priority
    )
}
extern "C" fn decoder(obj: Ptr, codec: i32, fmt: i32, mode: i32, priority: i32) {
    construct(obj, codec, fmt, mode, priority, false)
}
extern "C" fn decoder4(obj: Ptr, codec: i32, fmt: i32, mode: i32) {
    construct(obj, codec, fmt, mode, 0, false)
}
extern "C" fn decoder3(obj: Ptr, codec: i32, fmt: i32) {
    construct(
        obj,
        codec,
        match fmt {
            3 => 4,
            2 => 3,
            _ => fmt,
        },
        CPU,
        0,
        true,
    )
}

fn lookup(obj: Ptr, remove: bool) -> Option<Arc<Decoder>> {
    if obj.is_null() {
        return None;
    }
    let mut r = lock(&REGISTRY);
    let key = unsafe {
        if arm32() {
            obj.byte_add(4).cast::<u32>().read_unaligned() as usize
        } else {
            obj.byte_add(8).cast::<usize>().read_unaligned()
        }
    };
    let i = r.decoders.iter().position(|(k, _)| *k == key)?;
    if !remove {
        return Some(r.decoders[i].1.clone());
    }
    unsafe {
        if arm32() {
            obj.byte_add(4).cast::<u32>().write_unaligned(0)
        } else {
            obj.byte_add(8).cast::<usize>().write_unaligned(0)
        }
    }
    Some(r.decoders.swap_remove(i).1)
}
extern "C" fn destroy(obj: Ptr) {
    if let Some(d) = lookup(obj, true) {
        d.destroy();
        let n = d.count.load(Relaxed);
        log!(c"[dm] [movie] decoder %p destroyed: %lu packets in, %lu frames out; decoded %llu packets, average %.2f ms per packet, longest %.2f ms",obj,
           d.trace[7].load(Relaxed),d.trace[8].load(Relaxed),n,d.total.load(Relaxed) as f64/1e6/n.max(1) as f64,d.peak.load(Relaxed) as f64/1e6);
    }
}
extern "C" fn delete(obj: Ptr) {
    destroy(obj);
    let del = sym(c"_ZdlPv");
    if del != 0 {
        Sdk::call(del, obj)
    } else {
        log!(c"[dm] [RED] movie: no operator delete in the game; the decoder object is not freed")
    }
}

macro_rules! get {
    ($obj:expr) => {
        match lookup($obj, false) {
            Some(d) => d,
            None => return NONE,
        }
    };
}

extern "C" fn configure(obj: Ptr, md: Ptr) -> i32 {
    let d = get!(obj);
    let serial = lock(&d.worker);
    let Some(worker) = serial.as_ref() else {
        return NONE;
    };
    let sdk = &d.sdk;
    let mut headers = [Vec::new(), Vec::new()];
    if !md.is_null() && (d.kind.audio() || d.kind.codec == AVC) {
        headers = [sdk.header(md, c"csd-0"), sdk.header(md, c"csd-1")];
    }
    if d.kind.audio() {
        if md.is_null() {
            return 0;
        }
        if d.kind.codec == AAC && headers[0].is_empty() {
            headers[0] = esds_asc(&sdk.header(md, c"esds"))
                .unwrap_or_default()
                .to_vec();
        }
        let (ch, rate) = (sdk.int(md, c"channel-count"), sdk.int(md, c"sample-rate"));
        let mut s = lock(&d.state);
        if ch > 0 || !s.announced {
            s.format.ch = ch
        }
        if rate > 0 || !s.announced {
            s.format.rate = rate
        }
        let f = &mut s.format;
        f.aac_rate = 0;
        (f.sbr, f.sbr_rate) = aac_asc_sbr(&headers[0]);
        let (ch, rate) = (f.ch, f.rate);
        drop(s);
        trace!(
            d,
            0,
            "Configure: %d channels %d Hz, headers %zu + %zu bytes",
            ch,
            rate,
            headers[0].len(),
            headers[1].len()
        );
        worker.run(Job::Configure {
            headers,
            avcc: Vec::new(),
            ch,
            rate,
        });
    } else {
        if d.kind.codec == AVC && !md.is_null() {
            let result = worker.run(Job::Configure {
                headers,
                avcc: sdk.header(md, c"avcc"),
                ch: 0,
                rate: 0,
            });
            lock(&d.state).avc_ready = result.ready;
        }
        let (w, h, fps) = (
            sdk.int(md, c"width"),
            sdk.int(md, c"height"),
            sdk.int(md, c"frame-rate"),
        );
        let mut s = lock(&d.state);
        if !md.is_null() && !s.announced {
            (s.format.w, s.format.h) = if w > 0 && h > 0 { (w, h) } else { (0, 0) };
        }
        s.format.fps = fps.max(0);
        trace!(
            d,
            0, "Configure: MediaData width %d height %d fps %d", w, h, fps
        )
    }
    0
}
extern "C" fn register(obj: Ptr, table: Ptr) -> i32 {
    let d = get!(obj);
    let events = std::array::from_fn(|i| event_at(table as usize, i));
    let mut s = lock(&d.state);
    s.events = events;
    s.table = table as usize;
    trace!(
        d,
        1, "RegisterClientEvents: %p %p %p %p", events[0], events[1], events[2], events[3]
    );
    0
}
extern "C" fn start(obj: Ptr) -> i32 {
    let Some(d) = lookup(obj, false) else {
        return 0x2002;
    };
    lock(&d.state).started = true;
    trace!(d, 2, "Start");
    d.defer(0, clock().saturating_add(2_000_000));
    0
}
extern "C" fn stop(obj: Ptr) -> i32 {
    let Some(d) = lookup(obj, false) else {
        return 0x2003;
    };
    trace!(d, 3, "Stop");
    d.reset(true);
    0
}
extern "C" fn reset(obj: Ptr) -> i32 {
    let d = get!(obj);
    trace!(d, 4, "Reset");
    d.reset(true);
    0
}
extern "C" fn flush(obj: Ptr) -> i32 {
    let d = get!(obj);
    trace!(d, 5, "Flush");
    d.reset(false);
    0
}

extern "C" fn acquire_input(obj: Ptr, index: *mut i32, left: *mut i32) -> i32 {
    let d = get!(obj);
    if index.is_null() || left.is_null() {
        return INVALID;
    }
    let mut s = lock(&d.state);
    let now = clock();
    let (mut result, mut idx, mut remaining, mut wake) = (NO_INPUT, -1, 0, None);
    if s.started && !s.eos {
        if let Some(pos) = s
            .free
            .iter()
            .position(|&i| s.stale[i] == 0 || now.wrapping_sub(s.stale[i]) >= STALE)
        {
            let i = s.free.remove(pos).unwrap();
            s.owned[i] = true;
            s.stale[i] = 0;
            idx = i as i32;
            remaining = s.free.len() as i32;
            result = 0;
        } else {
            wake = s
                .free
                .iter()
                .map(|&i| s.stale[i].saturating_add(STALE))
                .min()
        }
    }
    drop(s);
    unsafe {
        index.write_unaligned(idx);
        left.write_unaligned(remaining)
    }
    if let Some(due) = wake {
        d.defer(0, due)
    }
    trace!(
        d,
        6, "AcquireInputBufferIndex → %#x index %d left %d", result, idx, remaining
    );
    result
}
extern "C" fn get_input(obj: Ptr, index: i32, buf: Ptr) -> i32 {
    let d = get!(obj);
    if buf.is_null() || index as usize >= d.inputs.len() {
        return INVALID;
    }
    d.sdk.input(buf, d.inputs[index as usize] as Ptr);
    0
}
extern "C" fn send(obj: Ptr, index: i32, off: i32, size: i32, pts: i64, flags: u32) -> i32 {
    let d = get!(obj);
    let i = index as usize;
    if i >= d.inputs.len() || off < 0 || size < 0 || off as usize + size as usize > INCAP {
        return INVALID;
    }
    let mut s = lock(&d.state);
    if s.decoding == Some(i) || s.pending.iter().any(|p| p.input == i) {
        return INVALID;
    }
    if s.eos || !s.started {
        if !s.owned[i] && s.stale[i] == 0 {
            return INVALID;
        }
        if s.owned[i] {
            s.free.push_back(i)
        }
        s.owned[i] = false;
        s.stale[i] = 0;
        trace!(
            d,
            7,
            "SendInputBufferForDecode index %d after end of stream, Stop or Reset: returned without decoding",
            index
        );
        return 0;
    }
    if s.pending.len() == d.inputs.len() {
        return INVALID;
    }
    // An input held through Flush can arrive after its return to the free list.
    if let Some(k) = s.free.iter().position(|&j| j == i) {
        s.free.remove(k);
    }
    s.owned[i] = false;
    s.stale[i] = 0;
    if s.format.w == 0 && size > 0 && matches!(d.kind.codec, VP8 | VP9) {
        let packet = unsafe {
            slice::from_raw_parts((d.inputs[i] + off as usize) as *const u8, size as usize)
        };
        let parse = if d.kind.codec == VP8 {
            movie_parts::vp8_size
        } else {
            movie_parts::vp9_size
        };
        if let Some((w, h)) = parse(packet) {
            s.format.w = w;
            s.format.h = h
        }
    }
    let first = !s.announced;
    if first {
        s.announced = true;
        if !d.kind.audio() && s.format.w == 0 {
            s.format.w = 1920;
            s.format.h = 1080
        }
    }
    s.pending.push_back(Packet {
        input: i,
        offset: off as usize,
        size: size as usize,
        pts,
        flags,
    });
    s.eos = flags & EOS != 0;
    let queued = s.pending.len();
    drop(s);
    trace!(
        d,
        7,
        "SendInputBufferForDecode index %d offset %d length %d time %lld µs flags %#x (%zu packets queued)",
        index,
        off,
        size,
        pts,
        flags,
        queued
    );
    if first {
        d.signal(2)
    }
    d.trigger();
    0
}

extern "C" fn acquire_output(
    obj: Ptr,
    index: *mut i32,
    pts: *mut i64,
    flags: *mut u32,
    left: *mut i32,
) -> i32 {
    let d = get!(obj);
    if index.is_null() || pts.is_null() || flags.is_null() || left.is_null() {
        return INVALID;
    }
    let mut s = lock(&d.state);
    if !s.started || !s.can_signal(d.kind) {
        unsafe {
            index.write_unaligned(-1);
            left.write_unaligned(0)
        }
        return NO_OUTPUT;
    }
    let slot = s.ready.pop_front().unwrap();
    let (i, remaining) = if d.kind.cpu_video() {
        let i = s.binding.iter().position(Option::is_none).unwrap();
        s.binding[i] = Some(slot);
        s.last[i] = Some(slot);
        (
            i,
            s.ready
                .len()
                .min(s.binding.iter().filter(|x| x.is_none()).count()),
        )
    } else {
        (slot, s.ready.len())
    };
    s.slots[slot].held = true;
    let o = &s.slots[slot];
    let (time, bits) = (o.pts, o.flags);
    let elapsed = if s.ready.is_empty() { s.elapsed } else { 0 };
    drop(s);
    unsafe {
        index.write_unaligned(i as i32);
        pts.write_unaligned(time);
        flags.write_unaligned(bits);
        left.write_unaligned(remaining as i32)
    }
    if !d.kind.audio() {
        unsafe {
            dm_movie_picture(
                d.pointer(),
                c"nn::movie".as_ptr(),
                time.wrapping_mul(1000),
                30,
                elapsed,
            )
        };
        if remaining != 0 {
            d.notify(1)
        }
    }
    trace!(
        d,
        8,
        "AcquireOutputBufferIndex → index %zu time %lld flags %#x left %zu",
        i,
        time,
        bits,
        remaining
    );
    0
}

impl Decoder {
    fn format(&self, md: Ptr) {
        let f = lock(&self.state).format;
        let sdk = &self.sdk;
        if self.kind.audio() {
            sdk.mime(md, c"audio/raw");
            sdk.set(md, c"channel-count", if f.ch > 0 { f.ch } else { 2 });
            let rate = if self.kind.codec == AAC && f.aac_rate > 0 {
                f.aac_rate
            } else if self.kind.codec == AAC && f.sbr && f.sbr_rate > 0 {
                f.sbr_rate
            } else if f.rate > 0 {
                f.rate
            } else {
                48000
            };
            sdk.set(md, c"sample-rate", rate);
            return;
        }
        let (w, h) = f.dimensions();
        sdk.mime(md, c"video/raw");
        sdk.set(md, c"width", w);
        sdk.set(md, c"height", h);
        sdk.crop(md, w, h);
        let hd = f.cs == 2 || f.cs == 0 && h >= 720;
        let color = if sdk.native_keys {
            if hd {
                2 + f.full
            } else if f.full != 0 {
                1
            } else {
                4
            }
        } else {
            (if hd { 3 } else { 1 }) + f.full
        };
        for (k, v) in [
            (c"stride", w),
            (c"slice-height", h),
            (c"nv12-y-stride", w),
            (c"nv12-y-offset", 0),
            (c"nv12-uv-offset", w.wrapping_mul(h)),
            (c"nv12-uv-stride", w),
            (c"nv12-width", w),
            (c"nv12-height", h),
            (c"nv12-colorspace", color),
            (c"frame-rate", if f.fps > 0 { f.fps } else { 30 }),
        ] {
            sdk.set(md, k, v)
        }
    }

    fn texture(self: &Arc<Self>, index: usize, buf: Ptr) -> i32 {
        let sync = *self
            .sdk
            .sync
            .get_or_init(|| sym(c"_ZNK5movie6Buffer10GetNvnSyncEv"));
        let tex = self.sdk.pointer(self.sdk.data, buf);
        if tex.is_null() {
            return INVALID;
        }
        let (mut tw, mut th) = (0, 0);
        let format = unsafe { nvn_host_write_texture(tex, ptr::null(), 0, 0, 0, &mut tw, &mut th) };
        if format < 0 {
            return INVALID;
        }
        let (width, height, data) = {
            let s = lock(&self.state);
            let o = &s.slots[index];
            (s.format.w, s.format.h, o.picture.then(|| o.data.clone()))
        };
        // No picture on EOS. Keep the last texture and signal its sync.
        if let Some(bytes) = data {
            let (w, h) = (width.min(tw).max(0), height.min(th).max(0));
            let row = width as usize * 4;
            let Some(n) = row.checked_mul(h as usize) else {
                return INVALID;
            };
            if n > bytes.len() {
                return INVALID;
            }
            let write = |src: &[u8]| unsafe {
                nvn_host_write_texture(tex, src.as_ptr().cast(), w, h, row, null_mut(), null_mut())
            };
            if (0x99..=0x9c).contains(&format) {
                let mut copy = lock(&self.bgra);
                copy.resize(n, 0);
                for (out, p) in copy
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(bytes.as_chunks::<4>().0.iter())
                {
                    out.copy_from_slice(&[p[2], p[1], p[0], p[3]]);
                }
                write(&copy);
            } else {
                write(&bytes);
            }
        }
        let sy = self.sdk.pointer(sync, buf);
        if !sy.is_null() && unsafe { nvn_host_signal_sync(sy) } != 0 {
            log!(
                c"[dm] [RED] movie: the buffer's sync object %p is not an NVNsync",
                sy
            )
        }
        trace!(
            self,
            12,
            "GetOutputBuffer index %zu → texture %p (%d×%d format %#x)",
            index,
            tex,
            tw,
            th,
            format
        );
        let mut s = lock(&self.state);
        let mut freed = false;
        // Some clients release rendered slots, others expect an implicit
        // release when they next draw. Never recycle the slot just drawn.
        if !s.explicit {
            for (k, o) in s.slots.iter_mut().enumerate() {
                if k != index && o.rendered && o.held {
                    o.release(true);
                    freed = true
                }
            }
        }
        if s.slots[index].held {
            s.slots[index].rendered = true
        }
        let restart = freed && s.work();
        drop(s);
        if restart {
            self.trigger()
        }
        0
    }

    fn output(self: &Arc<Self>, i: i32, buf: Ptr) -> i32 {
        if buf.is_null() || i as usize >= self.kind.limit() {
            return INVALID;
        }
        if self.kind.mode == TEXTURE {
            return self.texture(i as usize, buf);
        }
        // Data() includes the read offset. Reset before reading its base.
        self.sdk.range(buf, 0);
        let cap = self.sdk.length(self.sdk.cap, buf);
        let p = self.sdk.pointer(self.sdk.data, buf).cast::<u8>();
        let s = lock(&self.state);
        let frame = s.slot(self.kind, i as usize, true).and_then(|index| {
            let out = &s.slots[index];
            out.picture.then(|| out.data.clone())
        });
        let f = s.format;
        drop(s);
        let audio = self.kind.audio();
        let n = if audio {
            frame.as_ref().map_or(0, |x| x.len())
        } else if let Some(n) = f.bytes(false) {
            n
        } else {
            return INVALID;
        };
        // SDK 3 video clients allocate GetOutputBufferSize but may advertise
        // only the luma plane in Buffer::Capacity.
        if p.is_null() || ((audio || !self.kind.legacy) && cap < n) {
            self.sdk.range(buf, 0);
            return INVALID;
        }
        unsafe {
            if let Some(frame) = frame {
                if n > frame.len() {
                    return INVALID;
                }
                ptr::copy_nonoverlapping(frame.as_ptr(), p, n);
            } else if !audio {
                let (w, h) = f.dimensions();
                let y = w as usize * h as usize;
                p.write_bytes(16, y);
                p.add(y).write_bytes(128, n - y);
            }
        }
        self.sdk.range(buf, n);
        trace!(self, 12, "GetOutputBuffer index %d → %zu bytes", i, n);
        0
    }
}

extern "C" fn output_format(obj: Ptr, md: Ptr) -> i32 {
    let d = get!(obj);
    if md.is_null() {
        return INVALID;
    }
    d.format(md);
    trace!(d, 9, "GetOutputFormat");
    0
}
extern "C" fn buffer_format(obj: Ptr, i: i32, md: Ptr) -> i32 {
    let d = get!(obj);
    if md.is_null() {
        return INVALID;
    }
    d.format(md);
    trace!(d, 10, "GetOutputBufferFormat index %d", i);
    0
}
extern "C" fn output_size(obj: Ptr, size: *mut i32, mode: *mut i32) -> i32 {
    let d = get!(obj);
    if size.is_null() || mode.is_null() {
        return INVALID;
    }
    let f = lock(&d.state).format;
    let n = if d.kind.audio() {
        if d.kind.codec == AAC && f.ch > 0 {
            f.ch.wrapping_mul(if d.kind.capacity || f.sbr { 4096 } else { 2048 })
        } else {
            131072
        }
    } else {
        let (w, h) = f.dimensions();
        w.wrapping_mul(h).wrapping_mul(3) / 2
    };
    unsafe {
        size.write_unaligned(n);
        mode.write_unaligned(if d.kind.legacy { 32 } else { d.kind.mode })
    }
    trace!(d, 11, "GetOutputBufferSize → %d", n);
    0
}
extern "C" fn get_output(obj: Ptr, i: i32, buf: Ptr) -> i32 {
    let d = get!(obj);
    d.output(i, buf)
}
extern "C" fn get_output_format(obj: Ptr, i: i32, buf: Ptr, md: Ptr) -> i32 {
    let d = get!(obj);
    if !md.is_null() {
        d.format(md)
    }
    d.output(i, buf)
}
extern "C" fn release(obj: Ptr, i: i32) -> i32 {
    let d = get!(obj);
    let i = i as usize;
    if i >= d.kind.limit() {
        return INVALID;
    }
    let mut s = lock(&d.state);
    let mut signal = false;
    let mut restart = false;
    if let Some(slot) = s.slot(d.kind, i, false)
        && s.slots[slot].held
    {
        if s.slots[slot].rendered {
            s.explicit = true
        }
        s.slots[slot].release(true);
        if d.kind.cpu_video() {
            let full = !s.binding.contains(&None);
            s.binding[i] = None;
            s.last[i] = None;
            signal = full && s.started && s.can_signal(d.kind)
        }
        restart = s.work();
    }
    drop(s);
    trace!(d, 13, "release output index %zu", i);
    if signal {
        d.notify(1)
    }
    if restart {
        d.trigger()
    }
    0
}
extern "C" fn last_error(_: Ptr) -> i32 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn dm_movie_stop_all() {
    let mut q = lock(&DEFERRED);
    q.stop = true;
    q.queue.clear();
    WAKE.notify_all()
}
#[unsafe(no_mangle)]
extern "C" fn dm_movie_teardown_post() {
    // The session owner already stopped and joined the guest signal thread.
    let decoders = mem::take(&mut lock(&REGISTRY).decoders);
    for (_, d) in decoders.into_iter().rev() {
        d.destroy()
    }
    *lock(&REGISTRY) = Registry::default();
    let mut q = lock(&DEFERRED);
    if let Some(thread) = q.thread.take() {
        unsafe { free(thread as Ptr) }
    }
    q.stop = false;
    drop(q);
    movie_parts::reset_pacing()
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_movie_services: [Entry; 26] = [
    service!(
        c"_ZN5movie7DecoderC1ENS_11DecoderTypeENS_19DecoderOutputFormatENS_11DecoderModeEi",
        c"movie decoder: host implementation (no NVIDIA hardware decoder; VP8 / VP9 with libvpx, AVC with VideoToolbox)",
        decoder(Ptr, i32, i32, i32, i32)
    ),
    service!(
        c"_ZN5movie7DecoderC1ENS_11DecoderTypeENS_19DecoderOutputFormatENS_11DecoderModeE",
        c"movie decoder (SDK 4, no priority): host implementation",
        decoder4(Ptr, i32, i32, i32)
    ),
    service!(
        c"_ZN5movie7DecoderC1ENS_11DecoderTypeENS_19DecoderOutputFormatE",
        c"movie decoder (SDK 3, no mode or priority): host implementation",
        decoder3(Ptr, i32, i32)
    ),
    service!(
        c"_ZN5movie7DecoderC2ENS_11DecoderTypeENS_19DecoderOutputFormatENS_11DecoderModeEi",
        c"movie decoder (base-object constructor): host implementation",
        decoder(Ptr, i32, i32, i32, i32)
    ),
    service!(
        c"_ZN5movie7DecoderC2ENS_11DecoderTypeENS_19DecoderOutputFormatENS_11DecoderModeE",
        c"movie decoder (SDK 4, base-object constructor): host implementation",
        decoder4(Ptr, i32, i32, i32)
    ),
    service!(
        c"_ZN5movie7DecoderC2ENS_11DecoderTypeENS_19DecoderOutputFormatE",
        c"movie decoder (SDK 3, base-object constructor): host implementation",
        decoder3(Ptr, i32, i32)
    ),
    service!(
        c"_ZN5movie7DecoderD2Ev",
        c"movie decoder destructor: frees the host object",
        destroy(Ptr)
    ),
    service!(
        c"_ZN5movie7DecoderD1Ev",
        c"movie decoder destructor (complete object): frees the host object",
        destroy(Ptr)
    ),
    service!(
        c"_ZN5movie7DecoderD0Ev",
        c"movie decoder deleting destructor: frees the host object, then the object with operator delete",
        delete(Ptr)
    ),
    service!(
        c"_ZN5movie7Decoder9ConfigureEPNS_9MediaDataE",
        c"movie decoder configure",
        configure(Ptr, Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder20RegisterClientEventsEPNS_13DecoderEventsE",
        c"movie decoder: register client events",
        register(Ptr, Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder5StartEv",
        c"movie decoder start: all inputs empty, notify the client",
        start(Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder4StopEv",
        c"movie decoder stop",
        stop(Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder5ResetEv",
        c"movie decoder reset",
        reset(Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder5FlushEv",
        c"movie decoder flush: all inputs and outputs returned",
        flush(Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder23AcquireInputBufferIndexEPiS1_",
        c"movie decoder: acquire a free input index",
        acquire_input(Ptr, *mut i32, *mut i32) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder14GetInputBufferEiPNS_6BufferE",
        c"movie decoder: hand out an input buffer",
        get_input(Ptr, i32, Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder24SendInputBufferForDecodeEiiilj",
        c"movie decoder: send a packet for decoding (VP8 / VP9 with libvpx, AVC with VideoToolbox)",
        send(Ptr, i32, i32, i32, i64, u32) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder24AcquireOutputBufferIndexEPiPlPjS1_",
        c"movie decoder: acquire a ready output index",
        acquire_output(Ptr, *mut i32, *mut i64, *mut u32, *mut i32) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder15GetOutputFormatEPNS_9MediaDataE",
        c"movie decoder: output format (NV12)",
        output_format(Ptr, Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder21GetOutputBufferFormatEiPNS_9MediaDataE",
        c"movie decoder: output frame format (NV12)",
        buffer_format(Ptr, i32, Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder19GetOutputBufferSizeEPiS1_",
        c"movie decoder: output buffer size (one NV12 frame)",
        output_size(Ptr, *mut i32, *mut i32) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder15GetOutputBufferEiPNS_6BufferE",
        c"movie decoder: get a frame",
        get_output(Ptr, i32, Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder15GetOutputBufferEiPNS_6BufferEPNS_9MediaDataE",
        c"movie decoder: get a frame with its format",
        get_output_format(Ptr, i32, Ptr, Ptr) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder24ReleaseOutputBufferIndexEi",
        c"movie decoder: release an output index (decodes queued packets again)",
        release(Ptr, i32) -> i32
    ),
    service!(
        c"_ZN5movie7Decoder12GetLastErrorEv",
        c"movie decoder: last error (none)",
        last_error(Ptr) -> i32
    ),
];
