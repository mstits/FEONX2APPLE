// SPDX-License-Identifier: MIT
//! Supply the same synthetic service records to the pinned and native
//! renderers. Compare the intermediate mix matrix, effect rings, resampler
//! state and complete PCM output, including untouched tails and guard bytes.
use std::{
    mem::{self, offset_of},
    time::Instant,
};

#[repr(C)]
struct Voice {
    data: [u8; 0x170],
    active: i32,
    state: i32,
    valid: [i32; 4],
    idx: i32,
    have: i32,
    decode: i32,
    consumed: u32,
    played: u64,
    position: i32,
    fraction: f64,
    h1: i16,
    h2: i16,
    current: [f32; 6],
}
#[repr(C)]
struct Renderer {
    prefix: [u8; 116],
    rate: i32,
    samples: i32,
    channels: i32,
    voice: *mut Voice,
    voices: i32,
    resources: *mut u8,
    effects: *mut u8,
    mixes: *mut u8,
    sinks: *mut u8,
    nresource: i32,
    nfx: i32,
    nmix: i32,
    nsink: i32,
    planes: *mut f32,
    session: [u8; 112],
    red: u32,
    phase: f64,
    last: [f32; 2],
    frame: [i16; 2048],
    tail: [u8; 53408 - 4096],
}
const _: () = {
    assert!(size_of::<Renderer>() == 53744 && offset_of!(Renderer, frame) == 336);
    assert!(size_of::<Voice>() == 464 && offset_of!(Voice, played) == 408);
};
unsafe extern "C" {
    fn original_render(s: *mut Renderer, dst: *mut i16);
    fn native_render(s: *mut Renderer, dst: *mut i16);
    fn original_convert(s: *mut Renderer, dst: *mut i16);
    fn native_convert(s: *mut Renderer, dst: *mut i16);
}

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0
    }
    fn volume(&mut self) -> f32 {
        (self.next() as i32 as f32) / 1073741824.
    }
}
fn store(dst: &mut [u8], at: usize, x: u32) {
    dst[at..at + 4].copy_from_slice(&x.to_le_bytes());
}
fn address<T>(dst: &mut [u8], at: usize, ptr: *mut T) {
    dst[at..at + 8].copy_from_slice(&ptr.expose_provenance().to_le_bytes());
}

struct Scene {
    state: Renderer,
    voice: Voice,
    pcm: Vec<i16>,
    coefficients: [i16; 16],
    context: [i16; 3],
    resources: [[u8; 0x70]; 6],
    mixes: Vec<[u8; 0x930]>,
    sinks: [[u8; 0x140]; 2],
    effects: Vec<[u8; 0xc0]>,
    info: [[u8; 0x48]; 2],
    send: Vec<i32>,
    receive: Vec<i32>,
    planes: Vec<f32>,
    output: [i16; 3074],
}

impl Scene {
    fn new(trial: usize, n: usize, rate: i32) -> Self {
        let mut rng = Rng((trial + 1) as u32);
        let count = 1 + trial % 5;
        let channels = 1 + trial % 6;
        let buffers = if trial % 9 == 0 { 24 } else { 6 };
        let len = 2 * n + 13;
        // Zero validly initializes every scalar and null pointer. No device
        // or synchronization fields are accessed by either frame function.
        let mut state: Renderer = unsafe { mem::zeroed() };
        let mut voice: Voice = unsafe { mem::zeroed() };
        state.samples = n as i32;
        state.rate = rate;
        state.frame.fill(0x5555);
        state.voices = 1;
        state.nmix = count as i32;
        state.nsink = if trial % 37 == 0 { 0 } else { 2 };
        state.nresource = channels as i32;
        state.nfx = if trial % 29 == 0 { 65 } else { 4 };
        voice.active = 1;
        voice.valid[0] = 1;
        let v = &mut voice.data;
        v[11] = 2;
        store(v, 12, rate as u32);
        store(v, 0x18, channels as u32);
        store(v, 0x1c, 1f32.to_bits());
        store(v, 0x20, rng.volume().to_bits());
        store(v, 0x58, (count - 1) as u32);
        store(v, 0x5c, u32::MAX);
        store(v, 0x68, (n * channels * 2) as u32);
        store(v, 0x74, n as u32);
        v[0x78] = 1;
        let mut resources = [[0; 0x70]; 6];
        for (j, cr) in resources.iter_mut().enumerate() {
            store(v, 0x140 + j * 4, j as u32);
            cr[0x64] = 1;
            for b in 0..buffers {
                store(cr, 4 + 4 * b, rng.volume().to_bits());
            }
        }
        let mut mixes = vec![[0; 0x930]; count];
        for (i, m) in mixes.iter_mut().enumerate() {
            store(m, 0, rng.volume().to_bits());
            store(m, 8, buffers as u32);
            m[12] = 1;
            store(m, 16, i as u32);
            store(m, 0x924, (i as u32).wrapping_sub(1));
            store(m, 0x928, u32::MAX);
            for a in 0..buffers {
                for b in 0..buffers {
                    let gain = if rng.next() % 4 == 0 {
                        0.
                    } else {
                        rng.volume() * 0.5
                    };
                    store(m, 0x24 + 4 * (24 * a + b), gain.to_bits());
                }
            }
        }
        if count > 1 {
            if trial % 13 == 0 {
                store(&mut mixes[1], 0x924, 1);
            }
            if trial % 17 == 0 {
                store(&mut mixes[1], 0x924, 0x7fff_ffff);
            }
            if trial % 19 == 0 {
                store(&mut mixes[1], 0x928, 3);
            }
            if trial % 11 == 0 {
                mixes[1][12] = 0;
            }
            if trial % 3 == 0 {
                mixes.reverse();
            }
        }
        let mut sinks = [[0; 0x140]; 2];
        sinks[0][0] = 2;
        sinks[0][1] = u8::from(trial % 23 == 0);
        let sink = &mut sinks[1];
        sink[0] = 1;
        sink[1] = 1;
        store(sink, 0x120, channels as u32);
        sink[0x124..0x12a].copy_from_slice(&[0, 1, 2, 3, 4, 5]);
        if trial % 13 == 0 {
            sink[0x124] = 255;
        }
        sink[0x12b] = u8::from(trial % 5 != 0);
        for i in 0..4 {
            store(sink, 0x12c + 4 * i, rng.volume().to_bits());
        }
        let mut effects = vec![[0; 0xc0]; state.nfx as usize];
        for (i, e) in effects.iter_mut().enumerate() {
            e[0] = match i {
                1 => 2,
                2 => 3 + (trial % 4) as u8,
                _ => 1,
            };
            e[2] = u8::from((i + trial) % 7 != 0);
            store(e, 4, if i == 3 { (count - 1) as u32 } else { 0 });
            store(e, 0x18, rng.next() % 4);
            let d = &mut e[0x20..];
            match i {
                1 => {
                    d[1] = 1;
                    d[0x18] = 2;
                    d[0x19] = 3;
                    store(d, 0x30, 2);
                    store(d, 0x38, if trial % 31 == 0 { 1 } else { len as u32 });
                }
                2 => {
                    d[6] = 2;
                    d[14] = 1;
                }
                _ => {
                    store(d, 0x90, 5);
                    for j in 0..5 {
                        d[j] = j as u8;
                        d[0x18 + j] = (rng.next() % 8) as u8;
                        store(d, 0x30 + 4 * j, rng.volume().to_bits());
                    }
                }
            }
        }
        let mut info = [[0; 0x48]; 2];
        store(&mut info[0], 0x44, (len - 1) as u32);
        store(&mut info[1], 0x40, (len / 2) as u32);
        Self {
            state,
            voice,
            coefficients: [
                25, -7, 2, 44, 19, -9, 0, 0, 145, -53, -7, 91, 131, -10, 4, -2,
            ],
            context: [0, -13, 27],
            pcm: (0..n * channels).map(|_| rng.next() as i16).collect(),
            resources,
            mixes,
            sinks,
            effects,
            info,
            send: vec![57; len],
            receive: (0..len).map(|_| rng.next() as i16 as i32).collect(),
            planes: vec![0.; 24 * count * n],
            output: [0x5555; 3074],
        }
    }

    // Bind after moving the fixture into its final stack location.
    fn run(&mut self, native: bool) {
        let s = &mut self.state;
        address(&mut self.voice.data, 0x60, self.pcm.as_mut_ptr());
        if self.voice.data[11] == 6 {
            address(&mut self.voice.data, 0x48, self.coefficients.as_mut_ptr());
            address(&mut self.voice.data, 0x80, self.context.as_mut_ptr());
            store(&mut self.voice.data, 0x88, 6);
        }
        for k in 1..4 {
            if self.voice.valid[k] != 0 {
                self.voice.data.copy_within(0x60..0x98, 0x60 + k * 0x38);
            }
        }
        s.voice = &raw mut self.voice;
        s.resources = self.resources.as_mut_ptr().cast();
        s.effects = self.effects.as_mut_ptr().cast();
        s.mixes = self.mixes.as_mut_ptr().cast();
        s.sinks = self.sinks.as_mut_ptr().cast();
        s.planes = self.planes.as_mut_ptr();
        let aux = &mut self.effects[1][0x20..];
        address(aux, 0x40, self.info[0].as_mut_ptr());
        address(aux, 0x48, self.send.as_mut_ptr());
        address(aux, 0x50, self.info[1].as_mut_ptr());
        address(aux, 0x58, self.receive.as_mut_ptr());
        // SAFETY: all bound arrays live until both synchronous operations
        // complete and hold the exact counts advertised by the fixture.
        unsafe {
            let p = ptr::from_mut(s);
            let frame = (&raw mut (*p).frame).cast::<i16>();
            if native {
                native_render(p, frame);
                native_convert(p, self.output[1..].as_mut_ptr());
            } else {
                original_render(p, frame);
                original_convert(p, self.output[1..].as_mut_ptr());
            }
        }
    }

    fn compare(&self, other: &Self, trial: usize) {
        let (a, b) = (&self.state, &other.state);
        assert_eq!(
            (a.red, a.phase, a.last),
            (b.red, b.phase, b.last),
            "trial {trial} renderer state"
        );
        let voice_state = |v: &Voice| {
            (
                v.idx, v.valid, v.have, v.decode, v.consumed, v.played, v.position, v.fraction,
                v.h1, v.h2, v.current,
            )
        };
        assert_eq!(
            voice_state(&self.voice),
            voice_state(&other.voice),
            "trial {trial} voice state"
        );
        assert_eq!(self.info, other.info, "trial {trial} cursors");
        assert_eq!(self.send, other.send, "trial {trial} aux send");
        if let Some(i) = self
            .planes
            .iter()
            .zip(&other.planes)
            .position(|(a, b)| a.to_bits() != b.to_bits())
        {
            panic!(
                "trial {trial} mix sample {i} C {} Rust {}",
                self.planes[i], other.planes[i]
            );
        }
        if let Some(i) = a.frame.iter().zip(&b.frame).position(|(x, y)| x != y) {
            panic!(
                "trial {trial} sink sample {i} C {} Rust {}",
                a.frame[i], b.frame[i]
            );
        }
        if let Some(i) = self
            .output
            .iter()
            .zip(&other.output)
            .position(|(x, y)| x != y)
        {
            panic!(
                "trial {trial} output sample {i} C {} Rust {}",
                self.output[i], other.output[i]
            );
        }
    }
}

use std::ptr;
fn main() {
    for rate in [32000, 48000] {
        for trial in 0..200 {
            let n = match trial {
                0 => 1024,
                1 => {
                    if rate == 32000 {
                        2
                    } else {
                        1
                    }
                }
                _ => {
                    if rate == 32000 {
                        2 * (1 + (trial * 631) % 512)
                    } else {
                        1 + (trial * 631) % 1024
                    }
                }
            };
            let mut a = Scene::new(trial, n, rate);
            let mut b = Scene::new(trial, n, rate);
            for _ in 0..3 {
                a.run(false);
                b.run(true);
                a.compare(&b, trial);
            }
        }
        println!("200 service mixer graphs at {rate} Hz matched across three consecutive frames");
    }
    for format in [1, 2, 6] {
        for trial in 0..200 {
            let build = || {
                let mut scene = Scene::new(trial, 240, 48000);
                scene.voice.valid = [1; 4];
                let v = &mut scene.voice.data;
                v[11] = format;
                if format == 6 {
                    store(v, 0x18, 1);
                }
                let pitch = [0f32, 0.25, 0.5, 0.75, 1., 1.25, 2., 19.][trial % 8];
                store(v, 0x1c, pitch.to_bits());
                store(v, 0x70, (trial % 14) as u32);
                store(v, 0x74, 120 + (trial % 10) as u32);
                if trial % 13 == 0 {
                    store(v, 0x68, 63);
                }
                if trial % 17 == 0 {
                    store(v, 0x140, u32::MAX);
                }
                if trial % 19 == 0 {
                    store(v, 0x5c, 3);
                }
                if trial % 23 == 0 {
                    scene.resources[0][0x64] = 0;
                }
                v[0x24] = u8::from(trial % 11 == 0);
                v[0x78] = u8::from(trial % 3 == 0);
                v[0x79] = u8::from(trial % 5 == 0);
                scene
            };
            let (mut a, mut b) = (build(), build());
            for _ in 0..3 {
                a.run(false);
                b.run(true);
                a.compare(&b, trial);
            }
        }
        println!("200 voice decoder and queue transitions matched for format {format}");
    }
    let mut invalid = Scene::new(2, 240, 48000);
    store(&mut invalid.voice.data, 0x58, u32::MAX);
    store(&mut invalid.mixes[1], 0x924, u32::MAX);
    store(&mut invalid.mixes[0], 8, 255);
    invalid.sinks[1][0x124] = 200;
    invalid.run(true);
    assert_eq!(invalid.voice.played, 0);
    let mut scenes = [Scene::new(23, 240, 48000), Scene::new(23, 240, 48000)];
    let mut times = [[0u128; 200]; 2];
    for trial in 0..200 {
        for j in 0..2 {
            let side = j ^ (trial & 1);
            let start = Instant::now();
            for _ in 0..16 {
                scenes[side].run(side == 1);
            }
            times[side][trial] = start.elapsed().as_nanos();
        }
    }
    scenes[0].compare(&scenes[1], 23);
    let [c, rust] = times.map(|mut t| {
        t.sort_unstable();
        t[100] as f64 / 16000.
    });
    println!("Service mixer 48 kHz, median µs/frame over 200 pairs, C {c:.2}, Rust {rust:.2}");
}
