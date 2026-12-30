// SPDX-License-Identifier: MIT
//! Drive real renderer commands and mock device pulls through the upstream and
//! staged hosts, then compare both against direct Rust kernel calls.
use std::{
    mem::{offset_of, size_of},
    time::Instant,
};

const RUNS: usize = 200;
const INNER: usize = 64;
const MAX: usize = 1024;
const HISTORY: usize = 8 * 15;
type Pcm = [i16; 8 * MAX];
type Mix = [i32; 6 * MAX];

// The pinned arm64 ar_t owns the renderer slots. Retain the opaque prefix
// and suffix in C, accessing only its serial, test-owned diagnostic state.
#[repr(C)]
struct Renderer {
    prefix: [u64; 2072],
    frames: u64,
    nonsilent: u64,
    counters: [u8; 32],
    history: [i32; HISTORY + 8 * MAX],
    phase: u32,
    tail: [u8; 65700],
}

// The device fixture exercises the already staged PCM branch. An empty queue,
// no event, unity gain and state zero denote a started, hardware-free output.
#[repr(C)]
struct Device {
    prefix: [u8; 72],
    channels: i32,
    rate: i32,
    early: i32,
    sink: i32,
    route: i32,
    state: i32,
    volume: u32,
    queue: [u8; 3604],
    staged: [i16; 480 * 8],
    pos: usize,
    len: usize,
    tail: [u8; 304],
}
#[repr(C)]
struct Command {
    reserved: u32,
    count: u32,
    mix: *const i32,
    planes: u32,
    frames: u32,
    rate: u32,
    pad: u32,
    sink: [u8; 0x148],
}

const _: () = {
    assert!(size_of::<Renderer>() == 115576 && offset_of!(Renderer, history) == 16624);
    assert!(size_of::<Device>() == 11704 && offset_of!(Device, staged) == 3704);
    assert!(size_of::<Command>() == 0x168 && offset_of!(Command, sink) == 0x20);
};

type Capture = unsafe extern "C" fn(*mut Renderer, &Command, usize, *mut i16) -> i32;
type Pull = unsafe extern "C" fn(*mut Device, *mut i16, u64);
unsafe extern "C" {
    static mut c_ar: Renderer;
    static mut rust_ar: Renderer;
    fn c_sink(r: *mut Renderer, cmd: &Command, len: usize, out: *mut i16) -> i32;
    fn rust_sink(r: *mut Renderer, cmd: &Command, len: usize, out: *mut i16) -> i32;
    fn c_fir(r: *mut Renderer, src: *const i32, n: u32, dst: *mut i32, width: i32) -> u32;
    fn rust_fir(r: *mut Renderer, src: *const i32, n: u32, dst: *mut i32, width: i32) -> u32;
    fn c_pull(device: *mut Device, out: *mut i16, bytes: u64);
    fn rust_pull(device: *mut Device, out: *mut i16, bytes: u64);
    fn feo_audio_sink(
        ch: *const *const i32,
        k: u32,
        n: u32,
        rate: u32,
        hist: *mut i32,
        phase: *mut u32,
        out: *mut i16,
        loud: *mut u32,
    ) -> u32;
    fn feo_audio_resample(
        hist: *mut i32,
        phase: *mut u32,
        src: *const i32,
        n: u32,
        dst: *mut i32,
        width: u32,
    ) -> u32;
    fn feo_audio_route(src: *const i16, dst: *mut i16, n: usize, ch: u32);
    fn feo_audio_fold(src: *const i16, dst: *mut i16, n: usize);
    fn feo_audio_pcm(src: *const f32, dst: *mut i16, n: usize);
    fn feo_audio_gain(buf: *mut i16, n: usize, gain: f32);
}

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0
    }
}

impl Command {
    // One SDK 16 DeviceSink, using the layout in t_audren_layout.c.
    fn new(data: &Mix, k: u32, frames: u32, rate: u32) -> Self {
        let mut sink = [0u8; 0x148];
        sink[..4].copy_from_slice(&0xcafebabeu32.to_le_bytes());
        sink[4] = 1;
        sink[5] = 0x13;
        sink[6..8].copy_from_slice(&0x148u16.to_le_bytes());
        sink[0x130..0x134].copy_from_slice(&k.to_le_bytes());
        for i in 0..6 {
            sink[0x134 + i * 2] = i as u8;
        }
        Self {
            reserved: 0,
            count: 1,
            mix: data.as_ptr(),
            planes: 6,
            frames,
            rate,
            pad: 0,
            sink,
        }
    }
}

struct Direct {
    history: [i32; HISTORY + 8 * MAX],
    phase: u32,
}
impl Direct {
    fn new() -> Self {
        Self {
            history: [0; HISTORY + 8 * MAX],
            phase: 0,
        }
    }
    fn render(&mut self, data: &Mix, k: u32, n: u32, rate: u32, out: &mut Pcm) -> (u32, u32) {
        let channels: [_; 6] = std::array::from_fn(|j| data[j * n as usize..].as_ptr());
        let mut loud = 0;
        // SAFETY: each plane is at most MAX samples. The 7-channel negative
        // test must fail validation before reading the plane array.
        let frames = unsafe {
            feo_audio_sink(
                channels.as_ptr(),
                k,
                n,
                rate,
                self.history.as_mut_ptr(),
                &mut self.phase,
                out.as_mut_ptr(),
                &mut loud,
            )
        };
        (frames, loud)
    }
}

fn render(rng: &mut Rng) {
    let mut data = [0; MAX * 6];
    let mut kernel = Direct::new();
    for rate in [32000, 48000] {
        let limit = if rate == 32000 { 681 } else { 1024 };
        for k in 1..=6 {
            for r in 0..RUNS {
                let n = match r {
                    0..=2 => r as u32,
                    3 => limit,
                    _ => rng.next() % (limit + 1),
                };
                for sample in &mut data[..(n * k) as usize] {
                    let word = rng.next() as i32;
                    *sample = if r % 10 == 0 {
                        word
                    } else if r % 7 == 0 {
                        0
                    } else {
                        word >> 15
                    };
                }
                let cmd = Command::new(&data, k, n, rate);
                let mut golden = [0x5e5e; MAX * 8];
                let mut staged = golden;
                let mut direct = golden;
                let (frames, loud) = kernel.render(&data, k, n, rate, &mut direct);
                // SAFETY: serial harness, no other access to either host's
                // first renderer. cmd borrows the linear mix through both calls.
                unsafe {
                    let prior = c_ar.nonsilent;
                    let expected = c_sink(
                        &raw mut c_ar,
                        &cmd,
                        size_of::<Command>(),
                        golden.as_mut_ptr(),
                    );
                    let actual = rust_sink(
                        &raw mut rust_ar,
                        &cmd,
                        size_of::<Command>(),
                        staged.as_mut_ptr(),
                    );
                    assert_eq!(expected, frames as i32);
                    assert_eq!(actual, expected);
                    let reference = &*(&raw const c_ar);
                    let adapted = &*(&raw const rust_ar);
                    assert_eq!(reference.nonsilent - prior, u64::from(loud));
                    assert_eq!(adapted.nonsilent, reference.nonsilent);
                    assert_eq!(adapted.frames, reference.frames);
                    assert_eq!(kernel.phase, reference.phase);
                    assert_eq!(adapted.phase, reference.phase);
                    assert_eq!(&reference.history[..HISTORY], &kernel.history[..HISTORY]);
                    assert_eq!(&reference.history[..HISTORY], &adapted.history[..HISTORY]);
                }
                assert!(
                    golden == staged && golden == direct,
                    "{rate} Hz {k} channels trial {r}"
                );
            }
        }
    }
    for (k, n, rate) in [(6, 682, 32000), (7, 100, 48000), (6, 128, 44100)] {
        assert_eq!(kernel.render(&data, k, n, rate, &mut [0; MAX * 8]).0, 0);
    }
    // Negative indices, a plane beyond the declared count and a null mix
    // are rejected only by the new bridge. Keep them out of the reference.
    for i in [-1i16, 6, 7] {
        let mut cmd = Command::new(&data, 6, 160, 32000);
        if i == 7 {
            cmd.mix = std::ptr::null();
        } else {
            cmd.sink[0x134..0x136].copy_from_slice(&i.to_le_bytes());
        }
        let mut dst = [0x5e5e; MAX * 8];
        assert_eq!(
            unsafe {
                rust_sink(
                    &raw mut rust_ar,
                    &cmd,
                    size_of::<Command>(),
                    dst.as_mut_ptr(),
                )
            },
            0
        );
        assert!(dst.iter().all(|&v| v == 0x5e5e));
    }
}

fn in_place(rng: &mut Rng) {
    for width in [2, 4, 6, 8] {
        let mut kernel = Direct::new();
        // SAFETY: both resamplers accept in-place buffers. Their storage
        // accommodates the complete expanded frame, including the odd tail.
        unsafe {
            (&mut *(&raw mut c_ar)).history.fill(0);
            c_ar.phase = 0;
            (&mut *(&raw mut rust_ar)).history.fill(0);
            rust_ar.phase = 0;
            for _ in 0..RUNS {
                let n = rng.next() % 682;
                let mut x: [i32; MAX * 8] = std::array::from_fn(|_| rng.next() as i32);
                let mut y = x;
                let mut z = x;
                let pz = z.as_mut_ptr();
                let px = x.as_mut_ptr();
                let py = y.as_mut_ptr();
                let expected = c_fir(&raw mut c_ar, px, n, px, width);
                let actual = feo_audio_resample(
                    kernel.history.as_mut_ptr(),
                    &mut kernel.phase,
                    py,
                    n,
                    py,
                    width as u32,
                );
                assert_eq!(expected, actual);
                let staged = rust_fir(&raw mut rust_ar, pz, n, pz, width);
                assert_eq!(staged, expected);
                assert!(x == y && x == z);
                let native = &*(&raw const rust_ar);
                assert_eq!(native.phase, kernel.phase);
                assert_eq!(native.history, kernel.history);
                let original = &*(&raw const c_ar);
                assert_eq!(original.phase, kernel.phase);
                assert_eq!(original.history, kernel.history);
            }
        }
    }
}

impl Device {
    fn new() -> Self {
        // Zero is valid for all members of this synthetic C output.
        let mut dev: Self = unsafe { std::mem::zeroed() };
        dev.channels = 6;
        dev.route = 2;
        dev.rate = 48000;
        dev.volume = 1f32.to_bits();
        dev
    }
    fn process(&mut self, pull: Pull, src: &Pcm, out: &mut Pcm, n: usize, ch: usize) {
        self.channels = if ch == 0 { 6 } else { 8 };
        self.route = ch.max(2) as i32;
        self.sink = i32::from(ch != 0);
        for start in (0..n).step_by(480) {
            let count = (n - start).min(480);
            let begin = start * self.channels as usize;
            let len = count * self.channels as usize;
            self.staged[..len].copy_from_slice(&src[begin..begin + len]);
            self.pos = 0;
            self.len = len * 2;
            let dst = out[start * self.route as usize..].as_mut_ptr();
            unsafe {
                pull(self, dst, (count * self.route as usize * 2) as u64);
            }
            assert_eq!(self.pos, self.len);
        }
    }
}
fn clip(v: f32) -> i16 {
    v.clamp(-32768., 32767.) as i16
}
fn device(rng: &mut Rng) {
    let (mut c, mut rust) = (Device::new(), Device::new());
    for r in 0..RUNS {
        let n = match r {
            0..=4 => r,
            5 => MAX,
            _ => rng.next() as usize % (MAX + 1),
        };
        let samples: Pcm = std::array::from_fn(|_| rng.next() as i16);
        let mut golden = [0x4444; MAX * 8];
        let mut staged = golden;
        let mut direct = golden;
        for ch in [0, 2, 6] {
            c.process(c_pull, &samples, &mut golden, n, ch);
            rust.process(rust_pull, &samples, &mut staged, n, ch);
            // SAFETY: all buffers hold MAX frames, at up to eight channels.
            unsafe {
                if ch == 0 {
                    feo_audio_fold(samples.as_ptr(), direct.as_mut_ptr(), n);
                } else {
                    feo_audio_route(samples.as_ptr(), direct.as_mut_ptr(), n, ch as u32);
                }
            }
            assert!(
                golden == staged && golden == direct,
                "device output {ch} at trial {r}"
            );
        }
        let mut floats = [0.; MAX];
        for i in 0..n {
            floats[i] = rng.next() as i32 as f32 / 1073741824.;
            golden[i] = clip(floats[i] * 32767.);
        }
        unsafe {
            feo_audio_pcm(floats.as_ptr(), direct.as_mut_ptr(), n);
        }
        assert!(golden == direct);
        let gain = (rng.next() % 501) as f32 / 100.;
        for value in &mut golden[..n] {
            *value = clip(f32::from(*value) * gain);
        }
        unsafe {
            feo_audio_gain(direct.as_mut_ptr(), n, gain);
        }
        assert!(golden == direct);
    }
}

fn benchmark(rng: &mut Rng, rate: u32) {
    let data: Mix = std::array::from_fn(|_| (rng.next() as i32) >> 15);
    let cmd = Command::new(&data, 6, if rate == 32000 { 160 } else { 240 }, rate);
    let sinks: [Capture; 2] = [c_sink, rust_sink];
    let renderers = [&raw mut c_ar, &raw mut rust_ar];
    let pulls: [Pull; 2] = [c_pull, rust_pull];
    let mut devices = [Device::new(), Device::new()];
    let mut output = [[0i16; MAX * 8]; 2];
    let mut ns = [[0u128; RUNS]; 2];
    for dev in &mut devices {
        dev.len = 128 * 6 * 2;
        for v in &mut dev.staged[..128 * 6] {
            *v = rng.next() as i16;
        }
    }
    devices[1].staged = devices[0].staged;
    for i in 0..RUNS {
        for j in 0..2 {
            let r = j ^ (i & 1);
            let start = Instant::now();
            for _ in 0..INNER {
                unsafe {
                    if rate == 0 {
                        devices[r].pos = 0;
                        pulls[r](&mut devices[r], output[r].as_mut_ptr(), 128 * 2 * 2);
                    } else {
                        sinks[r](
                            renderers[r],
                            &cmd,
                            size_of::<Command>(),
                            output[r].as_mut_ptr(),
                        );
                    }
                }
            }
            ns[r][i] = start.elapsed().as_nanos();
        }
    }
    assert!(output[0] == output[1]);
    let [c, rust] = ns.map(|mut series| {
        series.sort_unstable();
        series[RUNS / 2] as f64 / INNER as f64
    });
    let name = match rate {
        32000 => "32→48 kHz sink",
        48000 => "48 kHz sink",
        _ => "5.1→stereo device",
    };
    println!(
        "{name} median ns/block, C {c:.1}, Rust {rust:.1} ({RUNS} alternating pairs, {INNER} calls/sample)"
    );
}
fn main() {
    let mut rng = Rng(103);
    render(&mut rng);
    device(&mut rng);
    println!(
        "Bit-exact host audio and device checks passed, {RUNS} trials per rate/layout and device path"
    );
    for rate in [32000, 48000, 0] {
        benchmark(&mut rng, rate);
    }
    in_place(&mut rng);
    println!("In-place resampling matched for 200 trials at each of 2, 4, 6 and 8 channels");
}
