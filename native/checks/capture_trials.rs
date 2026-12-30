// SPDX-License-Identifier: MIT
//! Exercise the Mac capture path against the pinned t_audio_input fixture.
//! Its platform functions are synthetic and no recording framework is linked.
use std::{
    ffi::c_void,
    io::{self, Write},
    ptr::{self, NonNull},
    sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst},
    thread,
};

const LEN: usize = 256;
const RUNS: usize = 200;

// Prefix of audio_input.c's private stream, through its diagnostic counters.
// The staged implementation adds a reader guard immediately after tail.
#[repr(C)]
struct Counters {
    samples: *mut i16,
    muted: i32,
    capacity: u32,
    sample_mask: u32,
    head: AtomicU32,
    tail: AtomicU32,
    #[cfg(feo_host)]
    reader_active: AtomicU32,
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
}
const _: () = assert!(size_of::<Counters>() == 128);
#[cfg(feo_host)]
#[repr(C)]
struct Clock {
    rate: f64,
    next_output: f64,
    frame: u64,
    previous: f32,
    initialized: u32,
}
type Notify = unsafe extern "C" fn(*mut c_void);
unsafe extern "C" {
    fn dm_audio_input_open(format: i32, ch: i32, rate: i32, n: i32) -> *mut Counters;
    fn dm_audio_input_start(s: *mut Counters) -> i32;
    fn dm_audio_input_stop(s: *mut Counters);
    fn dm_audio_input_close(s: *mut Counters);
    fn dm_audio_input_purge(s: *mut Counters);
    fn dm_audio_input_read(s: *mut Counters, out: *mut i16, n: i32) -> i32;
    fn dm_audio_input_process(channels: *const *const f32, ch: i32, n: u32, rate: f64);
    fn dm_audio_input_set_gain(s: *mut Counters, gain: f32);
    fn dm_audio_input_set_notify(s: *mut Counters, callback: Option<Notify>, ctx: *mut c_void);
    fn monotonic_ns() -> u64;
    #[cfg(feo_host)]
    static mut capture_clock: Clock;
}

struct Stream(NonNull<Counters>);
// SAFETY: shared access is restricted to immutable metadata, atomic observations
// and the single-consumer read. Destruction follows the scoped producer's join.
unsafe impl Sync for Stream {}
impl Stream {
    fn new(n: i32, position: u32) -> Self {
        let s = Self(
            NonNull::new(unsafe { dm_audio_input_open(2, 1, 48000, n) }).expect("mock stream"),
        );
        assert_eq!(unsafe { dm_audio_input_start(s.ptr()) }, 0);
        assert_eq!(s.state().capacity, n as u32);
        s.state().head.store(position, SeqCst);
        s.state().tail.store(position, SeqCst);
        s
    }
    fn ptr(&self) -> *mut Counters {
        self.0.as_ptr()
    }
    fn state(&self) -> &Counters {
        unsafe { self.0.as_ref() }
    }
    fn read(&self, dst: &mut [i16]) -> usize {
        // Suppress periodic reports that would otherwise reset the counters.
        self.state()
            .last_report_ns
            .store(unsafe { monotonic_ns() }, SeqCst);
        let n = unsafe { dm_audio_input_read(self.ptr(), dst.as_mut_ptr(), dst.len() as i32) };
        assert!((0..=dst.len() as i32).contains(&n));
        n as usize
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { dm_audio_input_close(self.ptr()) }
    }
}
fn feed(x: f32) {
    let plane = ptr::from_ref(&x);
    unsafe {
        dm_audio_input_process(&plane, 1, 1, 48000.);
    }
}

unsafe extern "C" fn count(ctx: *mut c_void) {
    // Registered only with live atomic counters, detached before drop.
    unsafe { &*ctx.cast::<AtomicU32>() }.fetch_add(1, SeqCst);
}

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0
    }
}
fn trials(out: &mut impl Write, rng: &mut Rng, channels: usize) -> io::Result<()> {
    let wakes = [const { AtomicU32::new(0) }; 3];
    let streams = [7, 257, 2011].map(|cap| Stream::new(cap, u32::MAX - 8));
    for (s, counter) in streams.iter().zip(&wakes) {
        unsafe {
            dm_audio_input_set_notify(
                s.ptr(),
                Some(count),
                ptr::from_ref(counter).cast_mut().cast(),
            )
        };
    }
    let mut source = [[0f32; LEN]; 8];
    for rate in [8000., 16000., 44100., 48000., 96000., 192000.] {
        for r in 0..RUNS {
            let n = if r == 0 {
                LEN
            } else {
                1 + rng.next() as usize % LEN
            };
            for plane in &mut source[..channels] {
                for v in &mut plane[..n] {
                    *v = (rng.next() as i32) as f32 / 1073741824.;
                }
            }
            if r % 17 == 0 {
                source[0][0] = f32::NAN;
            }
            if r % 23 == 0 {
                source[0][n - 1] = f32::INFINITY;
            }
            let planes = source.each_ref().map(|v| v.as_ptr());
            // SAFETY: each plane has n initialized samples. The synchronous
            // platform fixture never retains the supplied plane pointers.
            unsafe {
                if r % 11 == 0 {
                    dm_audio_input_stop(streams[1].ptr());
                } else {
                    assert_eq!(dm_audio_input_start(streams[1].ptr()), 0);
                }
                dm_audio_input_set_gain(streams[2].ptr(), (rng.next() % 801) as f32 / 100.);
                dm_audio_input_process(planes.as_ptr(), channels as i32, n as u32, rate);
            }
            for (s, wake) in streams.iter().zip(&wakes) {
                let mut samples = [0x5a5ai16; LEN];
                let got = s.read(&mut samples[..1 + rng.next() as usize % LEN]);
                let c = s.state();
                for v in [
                    got as u64,
                    u64::from(wake.load(SeqCst)),
                    c.head.load(SeqCst) as u64,
                    c.tail.load(SeqCst) as u64,
                    c.dropped.load(SeqCst),
                    c.captured.load(SeqCst),
                    c.pre_peak.load(SeqCst) as u64,
                    c.post_peak.load(SeqCst) as u64,
                    c.pre_squares.load(SeqCst),
                    c.post_squares.load(SeqCst),
                    c.level_samples.load(SeqCst),
                    c.read.load(SeqCst),
                    c.requests.load(SeqCst),
                    c.underruns.load(SeqCst),
                    c.zero_fill.load(SeqCst),
                ] {
                    out.write_all(&v.to_le_bytes())?;
                }
                out.write_all(samples.map(i16::to_le_bytes).as_flattened())?;
                if r % 29 == 0 {
                    unsafe { dm_audio_input_purge(s.ptr()) }
                }
            }
        }
    }
    Ok(())
}

fn stress() {
    const SAMPLES: usize = 100000;
    fn sample(i: usize) -> i16 {
        (i % 4096) as i16 - 2048
    }
    let stream = Stream::new(233, u32::MAX - 10000);
    thread::scope(|scope| {
        scope.spawn(|| {
            let s = stream.state();
            for i in 0..SAMPLES {
                let mut spins = 0;
                while s.tail.load(SeqCst).wrapping_sub(s.head.load(SeqCst)) >= s.capacity {
                    spins += 1;
                    assert!(spins < 1_000_000);
                    thread::yield_now();
                }
                feed(f32::from(sample(i)) / 32768.);
            }
        });
        let mut index = 0;
        let mut spins = 0;
        while index < SAMPLES {
            let mut output = [0x5555; 31];
            let n = stream.read(&mut output);
            if n == 0 {
                spins += 1;
                assert!(spins < 1_000_000);
                thread::yield_now();
            }
            for &value in &output[..n] {
                assert_eq!(value, sample(index));
                index += 1;
            }
            assert!(output[n..].iter().all(|&v| v == 0));
        }
        assert_eq!(index, SAMPLES);
    });
    assert_eq!(stream.state().dropped.load(SeqCst), 0);
}

#[cfg(feo_host)]
fn malformed() {
    unsafe extern "C" fn recurse(ctx: *mut c_void) {
        let calls = unsafe { &*ctx.cast::<AtomicU32>() };
        if calls.fetch_add(1, SeqCst) == 0 {
            feed(0.5);
        }
    }
    let calls = AtomicU32::new(0);
    let s = Stream::new(123, 0);
    // The probe is single-threaded at this point. Inject a recursive producer,
    // contested reader, impossible tail and non-finite resampling clock.
    unsafe {
        dm_audio_input_set_notify(
            s.ptr(),
            Some(recurse),
            ptr::from_ref(&calls).cast_mut().cast(),
        )
    };
    feed(0.25);
    assert_eq!(calls.load(SeqCst), 1);
    assert_eq!(s.state().tail.load(SeqCst), 1);
    unsafe { dm_audio_input_set_notify(s.ptr(), None, ptr::null_mut()) };
    let mut out = [9; 2];
    s.state().reader_active.store(1, SeqCst);
    assert_eq!((s.read(&mut out), out), (0, [0, 0]));
    s.state().reader_active.store(0, SeqCst);
    assert_eq!((s.read(&mut out), out), (1, [8192, 0]));
    s.state().tail.store(300, SeqCst);
    assert_eq!((s.read(&mut out), out), (0, [0, 0]));
    unsafe {
        dm_audio_input_purge(s.ptr());
        capture_clock.next_output = f64::NEG_INFINITY;
    }
    feed(0.25);
    assert_eq!((s.read(&mut out), out), (1, [8192, 0]));
}

fn main() -> io::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("stress") {
        stress();
        #[cfg(feo_host)]
        malformed();
        return Ok(());
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut rng = Rng(1729);
    for channels in [1, 2, 4, 8] {
        trials(&mut out, &mut rng, channels)?;
    }
    out.flush()
}
