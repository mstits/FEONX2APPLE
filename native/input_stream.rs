// SPDX-License-Identifier: MIT
//! Shared 48 kHz microphone streams. One capture device serves at most eight
//! active queues. Muted handles remain independent of hardware and permission.
//! State transitions run under CONTROL. The render callback never takes it.
use crate::capture::{self, Clock, Levels, Ring, Stream};
use core::{
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    mem::MaybeUninit,
    ptr::{self, null_mut},
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
};
use std::{
    ffi::CString,
    io::Write,
    sync::{Mutex, MutexGuard},
    thread,
};

const LIMIT: usize = 8;
const STOPPED: i32 = 1;
const STARTED: i32 = 2;
type Notify = unsafe extern "C" fn(*mut c_void);

unsafe extern "C" {
    fn dm_audio_input_platform_listen();
    fn dm_audio_input_platform_device_available() -> i32;
    fn dm_audio_input_platform_failed() -> i32;
    fn dm_audio_input_platform_prepare() -> i32;
    fn dm_audio_input_platform_start() -> i32;
    fn dm_audio_input_platform_close();
    fn dm_audio_input_platform_session_release();
    fn dm_audio_input_platform_route_changed() -> i32;
    fn dm_audio_input_platform_info(
        name: *mut c_char,
        uid: *mut c_char,
        rate: *mut f64,
        channels: *mut i32,
    );
    fn dm_audio_input_device_changed();
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn strtof(s: *const c_char, end: *mut *mut c_char) -> f32;
}

// Retain the host's diagnostic prefix to allow independent comparison of
// queue cursors, gain and counters by the upstream hardware-free fixtures.
#[repr(C)]
pub struct Input {
    samples: *mut i16,
    muted: i32,
    capacity: u32,
    mask: u32,
    head: AtomicU32,
    tail: AtomicU32,
    reading: AtomicU32,
    gain: AtomicU32,
    user_gain: AtomicU32,
    dropped: AtomicU64,
    captured: AtomicU64,
    read: AtomicU64,
    requests: AtomicU64,
    underruns: AtomicU64,
    zero_fill: AtomicU64,
    pre_squares: AtomicU64,
    post_squares: AtomicU64,
    level_samples: AtomicU64,
    pre_peak: AtomicU32,
    post_peak: AtomicU32,
    last_report_ns: AtomicU64,
    state: AtomicI32,
    notify: AtomicPtr<c_void>,
    context: AtomicPtr<c_void>,
    // A fixed allocation. The producer and consumer access disjoint slots
    // according to the release/acquire protocol in capture::Ring.
    storage: Vec<UnsafeCell<i16>>,
}
const _: () = {
    assert!(core::mem::offset_of!(Input, head) == 20);
    assert!(core::mem::offset_of!(Input, requests) == 64);
    assert!(core::mem::offset_of!(Input, state) == 128);
};

static SLOTS: [AtomicPtr<Input>; LIMIT] = [const { AtomicPtr::new(null_mut()) }; LIMIT];
static READY: AtomicBool = AtomicBool::new(false);
struct Control {
    started: usize,
    suspended: bool,
}
static CONTROL: Mutex<Control> = Mutex::new(Control {
    started: 0,
    suspended: false,
});
fn control() -> MutexGuard<'static, Control> {
    CONTROL.lock().unwrap_or_else(|e| e.into_inner())
}

const RESET: Clock = Clock {
    rate: 0.,
    next_output: 0.,
    frame: 0,
    previous: 0.,
    initialized: 0,
};
struct Producer {
    busy: AtomicBool,
    clock: UnsafeCell<Clock>,
}
// SAFETY: only a Writer may access the clock. A Writer also pins every
// observed slot and its notification context until its final callback.
unsafe impl Sync for Producer {}
static PRODUCER: Producer = Producer {
    busy: AtomicBool::new(false),
    clock: UnsafeCell::new(RESET),
};
struct Writer;
impl Writer {
    fn enter() -> Option<Self> {
        PRODUCER
            .busy
            .compare_exchange(false, true, SeqCst, SeqCst)
            .ok()
            .map(|_| Self)
    }
    fn wait() {
        while PRODUCER.busy.load(SeqCst) {
            thread::yield_now();
        }
    }
    fn reset() {
        loop {
            if let Some(_guard) = Self::enter() {
                unsafe {
                    PRODUCER.clock.get().write(RESET);
                }
                return;
            }
            thread::yield_now();
        }
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        PRODUCER.busy.store(false, SeqCst);
    }
}

fn opted_in() -> bool {
    std::env::var_os("DM_MIC").is_some_and(|v| v == "1")
}
fn user_gain() -> f32 {
    // Preserve strtof's accepted syntax, including hexadecimal build values.
    let Some(text) =
        std::env::var_os("DM_MIC_GAIN").and_then(|s| CString::new(s.as_encoded_bytes()).ok())
    else {
        return 1.;
    };
    let mut end = null_mut();
    let gain = unsafe { strtof(text.as_ptr(), &mut end) };
    if (1.0..=8.0).contains(&gain)
        && end.cast_const() == text.as_ptr().wrapping_add(text.as_bytes().len())
    {
        gain
    } else {
        1.
    }
}
fn ready() -> bool {
    READY.load(Acquire) && unsafe { dm_audio_input_platform_failed() == 0 }
}

impl Input {
    fn new(capacity: u32, muted: bool) -> Option<Box<Self>> {
        // Keep indexing continuous over a wrapping u32 cursor, while the
        // public capacity remains exactly the caller's requested value.
        let size = capacity.next_power_of_two();
        let mut storage = Vec::new();
        let samples = if muted {
            null_mut()
        } else {
            storage.try_reserve_exact(size as usize).ok()?;
            storage.resize_with(size as usize, || UnsafeCell::new(0i16));
            storage.as_mut_ptr().cast()
        };
        Some(Box::new(Self {
            samples,
            muted: muted.into(),
            capacity,
            mask: size - 1,
            storage,
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            reading: AtomicU32::new(0),
            gain: AtomicU32::new(1f32.to_bits()),
            user_gain: AtomicU32::new(user_gain().to_bits()),
            dropped: AtomicU64::new(0),
            captured: AtomicU64::new(0),
            read: AtomicU64::new(0),
            requests: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            zero_fill: AtomicU64::new(0),
            pre_squares: AtomicU64::new(0),
            post_squares: AtomicU64::new(0),
            level_samples: AtomicU64::new(0),
            pre_peak: AtomicU32::new(0),
            post_peak: AtomicU32::new(0),
            last_report_ns: AtomicU64::new(0),
            state: AtomicI32::new(STOPPED),
            notify: AtomicPtr::new(null_mut()),
            context: AtomicPtr::new(null_mut()),
        }))
    }
    fn ring(&self) -> Ring {
        Ring {
            samples: self.samples,
            capacity: self.capacity,
            mask: self.mask,
            head: &self.head,
            tail: &self.tail,
        }
    }
    fn view(&self) -> Stream {
        Stream {
            ring: self.ring(),
            state: &self.state,
            gain: &self.gain,
            user_gain: &self.user_gain,
            captured: &self.captured,
            dropped: &self.dropped,
        }
    }
    fn status(&self) -> i32 {
        let state = self.state.load(Acquire);
        if state == STARTED && self.muted == 0 && !ready() {
            STOPPED
        } else {
            state
        }
    }
    fn publish(&self, level: &Levels) {
        if level.samples == 0 {
            return;
        }
        self.level_samples.fetch_add(level.samples, Relaxed);
        self.pre_squares.fetch_add(level.pre_squares, Relaxed);
        self.post_squares.fetch_add(level.post_squares, Relaxed);
        self.pre_peak.fetch_max(level.pre_peak, Relaxed);
        self.post_peak.fetch_max(level.post_peak, Relaxed);
        let notify = self.notify.load(SeqCst);
        if !notify.is_null() {
            // SAFETY: only a registered C function pointer is stored here.
            // Replacing it first withdraws it and waits for our Writer.
            let call: Notify = unsafe { core::mem::transmute(notify) };
            unsafe {
                call(self.context.load(Acquire));
            }
        }
    }
    fn report(&self) {
        let now = unsafe { clock_gettime_nsec_np(6) }; // CLOCK_MONOTONIC
        let last = self.last_report_ns.load(Relaxed);
        if now.saturating_sub(last) < 2_000_000_000
            || self
                .last_report_ns
                .compare_exchange(last, now, Relaxed, Relaxed)
                .is_err()
        {
            return;
        }
        let (mut name, mut uid, mut rate, mut channels) = ([0u8; 256], [0u8; 256], 0., 0);
        unsafe {
            dm_audio_input_platform_info(
                name.as_mut_ptr().cast(),
                uid.as_mut_ptr().cast(),
                &mut rate,
                &mut channels,
            );
        }
        let samples = self.level_samples.swap(0, Relaxed);
        let db = |value: f64| {
            if value > 0. {
                (20. * value.log10()) as f32
            } else {
                -120.
            }
        };
        let peak = |p: &AtomicU32| db(f64::from(p.swap(0, Relaxed)) / 1e6);
        let rms = |v: &AtomicU64| {
            let sum = v.swap(0, Relaxed) as f64 / 1e6;
            db(if samples > 0 {
                (sum / samples as f64).sqrt()
            } else {
                0.
            })
        };
        let _ = writeln!(
            std::io::stderr(),
            concat!(
                "[dm] audio input: device={:?} uid={:?} rate={:.0} channels={} captured={} read={} read_requests={} ",
                "underruns={} zero_fill={} dropped={} gain={:.2}x game_gain={:.2}x pre_peak={:.1} dBFS ",
                "pre_rms={:.1} dBFS post_peak={:.1} dBFS post_rms={:.1} dBFS resampler={:.6}"
            ),
            CStr::from_bytes_until_nul(&name).unwrap_or(c"unknown"),
            CStr::from_bytes_until_nul(&uid).unwrap_or(c"unknown"),
            rate,
            channels,
            self.captured.swap(0, Relaxed),
            self.read.swap(0, Relaxed),
            self.requests.swap(0, Relaxed),
            self.underruns.swap(0, Relaxed),
            self.zero_fill.swap(0, Relaxed),
            self.dropped.swap(0, Relaxed),
            f32::from_bits(self.user_gain.load(Relaxed)),
            f32::from_bits(self.gain.load(Relaxed)),
            peak(&self.pre_peak),
            rms(&self.pre_squares),
            peak(&self.post_peak),
            rms(&self.post_squares),
            rate / 48000.
        );
    }
    fn filled(&self) -> i32 {
        if self.muted != 0 || self.status() != STARTED {
            return 0;
        }
        let used = self
            .tail
            .load(Acquire)
            .wrapping_sub(self.head.load(Acquire));
        self.report();
        used.min(self.capacity) as i32
    }
}

impl Control {
    fn close(&mut self) {
        READY.store(false, Release);
        unsafe {
            dm_audio_input_platform_close();
        }
        Writer::reset();
    }
    fn reopen(&mut self) -> bool {
        self.close();
        unsafe {
            if dm_audio_input_platform_prepare() != 0 || dm_audio_input_platform_start() != 0 {
                dm_audio_input_platform_close();
                return false;
            }
        }
        READY.store(true, Release);
        true
    }
    fn stop(&mut self, s: &Input) {
        if s.state.swap(STOPPED, Release) != STARTED || s.muted != 0 {
            return;
        }
        self.started -= 1;
        if self.started == 0 {
            self.close();
            unsafe {
                dm_audio_input_platform_session_release();
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_available() -> i32 {
    (opted_in() && unsafe { dm_audio_input_platform_device_available() != 0 }).into()
}

/// # Safety
/// A non-null output has 256 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_device_name(out: *mut c_char) {
    if !out.is_null() {
        const LABEL: &[u8] = b"AudioVirtualInput";
        unsafe {
            ptr::write_bytes(out, 0, 256);
            ptr::copy_nonoverlapping(LABEL.as_ptr(), out.cast(), LABEL.len());
        }
    }
}

fn open(format: i32, channels: i32, rate: i32, capacity: i32, muted: bool) -> *mut Input {
    if (format, channels, rate) != (2, 1, 48000)
        || !(1..=96000).contains(&capacity)
        || (!muted && dm_audio_input_available() == 0)
    {
        return null_mut();
    }
    let Some(stream) = Input::new(capacity as u32, muted) else {
        return null_mut();
    };
    if muted {
        return Box::into_raw(stream);
    }
    let _guard = control();
    let Some(slot) = SLOTS.iter().find(|s| s.load(Relaxed).is_null()) else {
        return null_mut();
    };
    let handle = Box::into_raw(stream);
    slot.store(handle, SeqCst);
    handle
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_open(
    format: i32,
    channels: i32,
    rate: i32,
    capacity: i32,
) -> *mut Input {
    open(format, channels, rate, capacity, false)
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_open_muted(
    format: i32,
    channels: i32,
    rate: i32,
    capacity: i32,
) -> *mut Input {
    open(format, channels, rate, capacity, true)
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_watch() {
    unsafe {
        dm_audio_input_platform_listen();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_route_changed() {
    {
        let mut ctl = control();
        if !ctl.suspended
            && ctl.started != 0
            && unsafe { dm_audio_input_platform_route_changed() != 0 }
        {
            ctl.reopen();
        }
    }
    if opted_in() {
        unsafe {
            dm_audio_input_device_changed();
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_suspend(on: i32) {
    let mut ctl = control();
    let changed = ctl.suspended != (on != 0);
    ctl.suspended = on != 0;
    if ctl.suspended {
        if changed {
            ctl.close();
        }
    } else if ctl.started != 0 && (changed || !ready()) {
        ctl.reopen();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_reset() {
    let mut ctl = control();
    if !ctl.suspended && ctl.started != 0 {
        ctl.reopen();
    } else {
        ctl.close();
    }
}

/// # Safety
/// A non-null stream must be open and owned by this caller. The host must
/// finish its own reader/control calls before closing this handle once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_close(stream: *mut Input) {
    let Some(s) = (unsafe { stream.as_ref() }) else {
        return;
    };
    {
        let mut ctl = control();
        ctl.stop(s);
        if s.muted == 0 {
            let Some(slot) = SLOTS.iter().find(|p| p.load(Relaxed) == stream) else {
                return;
            };
            slot.store(null_mut(), SeqCst);
        }
    }
    if s.muted == 0 {
        Writer::wait();
    }
    unsafe {
        drop(Box::from_raw(stream));
    }
}

/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_start(stream: *mut Input) -> i32 {
    let Some(s) = (unsafe { stream.as_ref() }) else {
        return -1;
    };
    let mut ctl = control();
    let was_started = s.state.swap(STARTED, Release) == STARTED;
    if s.muted != 0 {
        return 0;
    }
    if !ctl.suspended && !ready() && !ctl.reopen() {
        if !was_started {
            s.state.store(STOPPED, Release);
            if ctl.started == 0 {
                unsafe {
                    dm_audio_input_platform_session_release();
                }
            }
        }
        return -1;
    }
    if !was_started {
        ctl.started += 1;
    }
    0
}

/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_stop(stream: *mut Input) {
    if let Some(s) = unsafe { stream.as_ref() } {
        control().stop(s);
    }
}

/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_purge(stream: *mut Input) {
    if let Some(s) = unsafe { stream.as_ref() } {
        while s.reading.swap(1, Acquire) != 0 {
            thread::yield_now();
        }
        s.head.store(s.tail.load(Acquire), Release);
        s.reading.store(0, Release);
    }
}

/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_state(stream: *const Input) -> i32 {
    unsafe { stream.as_ref() }.map_or(0, Input::status)
}
/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_capacity(stream: *const Input) -> i32 {
    unsafe { stream.as_ref() }.map_or(0, |s| s.capacity as i32)
}
/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_filled(stream: *const Input) -> i32 {
    unsafe { stream.as_ref() }.map_or(0, Input::filled)
}
/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_free(stream: *const Input) -> i32 {
    unsafe { stream.as_ref() }.map_or(0, |s| s.capacity as i32 - s.filled())
}

/// # Safety
/// A non-null stream must remain open. A non-null destination must accept
/// min(frames, capacity) PCM16 samples and be disjoint from the stream.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_read(
    stream: *mut Input,
    dst: *mut c_void,
    frames: i32,
) -> i32 {
    let Some(s) = (unsafe { stream.as_ref() }) else {
        return 0;
    };
    if dst.is_null() || frames <= 0 {
        return 0;
    }
    let n = (frames as u32).min(s.capacity);
    if s.muted != 0
        || s.status() != STARTED
        || s.reading.compare_exchange(0, 1, Acquire, Relaxed).is_err()
    {
        unsafe {
            ptr::write_bytes(dst.cast::<u8>(), 0, 2 * n as usize);
        }
        return 0;
    }
    let read = unsafe { capture::feo_capture_read(&s.ring(), dst.cast(), n) };
    s.reading.store(0, Release);
    s.requests.fetch_add(1, Relaxed);
    s.read.fetch_add(read.into(), Relaxed);
    if read < n {
        s.zero_fill.fetch_add((n - read).into(), Relaxed);
        s.underruns.fetch_add(1, Relaxed);
    }
    s.report();
    read as i32
}

/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_gain(stream: *const Input) -> f32 {
    unsafe { stream.as_ref() }.map_or(1., |s| f32::from_bits(s.gain.load(Relaxed)))
}
/// # Safety
/// A non-null stream must remain open throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_set_gain(stream: *mut Input, gain: f32) {
    if let Some(s) = unsafe { stream.as_ref() } {
        let bounded = if gain.is_nan() {
            0.
        } else {
            gain.clamp(0., 8.)
        };
        s.gain.store(bounded.to_bits(), Relaxed);
    }
}

/// # Safety
/// A non-null stream must remain open. A registered callback must be
/// nonblocking and its context valid until detached or closed. Do not call
/// control operations, including this one, from the callback itself.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_set_notify(
    stream: *mut Input,
    callback: Option<Notify>,
    context: *mut c_void,
) {
    let Some(s) = (unsafe { stream.as_ref() }) else {
        return;
    };
    if s.muted != 0 {
        return;
    }
    let _guard = control();
    if !s.notify.swap(null_mut(), SeqCst).is_null() {
        Writer::wait();
    }
    s.context.store(context, Release);
    if let Some(callback) = callback {
        s.notify.store(callback as *mut c_void, SeqCst);
    }
}

/// # Safety
/// The platform provides channel_count readable pointers, each with frames
/// floats. These planes remain valid until all synchronous notifications end.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_process(
    planes: *const *const f32,
    channels: i32,
    frames: u32,
    rate: f64,
) {
    if planes.is_null()
        || !(1..=8).contains(&channels)
        || frames == 0
        || !(8000.0..=192000.0).contains(&rate)
    {
        return;
    }
    let Some(_writer) = Writer::enter() else {
        return;
    };
    let mut owners = [null_mut(); LIMIT];
    let mut views: [MaybeUninit<Stream>; LIMIT] = [const { MaybeUninit::uninit() }; LIMIT];
    let mut levels = [const {
        Levels {
            samples: 0,
            pre_squares: 0,
            post_squares: 0,
            pre_peak: 0,
            post_peak: 0,
        }
    }; LIMIT];
    let mut n = 0;
    for slot in &SLOTS {
        let p = slot.load(SeqCst);
        if let Some(s) = unsafe { p.as_ref() } {
            owners[n] = p;
            views[n].write(s.view());
            n += 1;
        }
    }
    // SAFETY: the first n views are initialized, the Writer pins all
    // references, and no other thread can access the resampling clock.
    unsafe {
        capture::feo_capture_process(
            PRODUCER.clock.get(),
            planes,
            channels as u32,
            frames,
            rate,
            views.as_ptr().cast(),
            levels.as_mut_ptr(),
            n as u32,
        );
        for i in 0..n {
            (*owners[i]).publish(&levels[i]);
        }
    }
}

/// # Safety
/// The host has joined all owning stream clients before global teardown.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_teardown() {
    let mut ctl = control();
    ctl.close();
    let old = SLOTS.each_ref().map(|s| s.swap(null_mut(), SeqCst));
    Writer::wait();
    for stream in old {
        if !stream.is_null() {
            unsafe {
                drop(Box::from_raw(stream));
            }
        }
    }
    ctl.started = 0;
}
