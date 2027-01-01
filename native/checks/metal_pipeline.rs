// SPDX-License-Identifier: MIT
//! Pipeline state comparisons against pinned CPU kernels.
#[cfg(pipeline_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(pipeline_port)]
#[path = "../metal_pipeline.rs"]
mod metal_pipeline;
#[cfg(pipeline_port)]
#[path = "../metal_vertex.rs"]
mod metal_vertex;
#[cfg(pipeline_port)]
#[path = "../pipeline.rs"]
mod pipeline;

use std::{
    env,
    hint::black_box,
    io::{self, Write},
    path::Path,
    process::Command,
    time::Instant,
};

unsafe extern "C" {
    fn test_pipeline(words: *const u64, out: *mut u64);
    fn test_pending(words: *const u64, out: *mut u64);
    fn test_cache(word: u64, seq: u32, out: *mut u64);
    fn test_stages(id: u32, stages: i32, out: *mut u64);
    fn test_blend(word: u64) -> u64;
}

#[cfg(pipeline_port)]
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_now() -> u64 {
    0
}
#[cfg(pipeline_port)]
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_since_span(_: *const core::ffi::c_void, _: usize, _: usize, _: u64) -> i32 {
    0
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn input(&mut self) -> [u64; 72] {
        const TARGETS: &[u32] = &[
            0, 0, 0, 10, 11, 12, 13, 14, 20, 22, 23, 24, 25, 30, 31, 32, 33, 34, 40, 41, 42, 43,
            53, 54, 55, 60, 62, 63, 64, 65, 70, 71, 72, 73, 74, 80, 81, 90, 91, 92, 93, 94, 103,
            104, 105, 110, 112, 113, 114, 115, 123, 124, 125,
        ];
        let mut words = std::array::from_fn(|_| self.next());
        for i in 0..8 {
            let format = TARGETS[self.next() as usize % TARGETS.len()];
            let logical = if self.next() & 7 == 0 {
                255
            } else {
                self.next() % 8
            };
            words[8 + i] = u64::from(format) | (logical << 32);
            // Bias toward ordinary blends, float replacement and dual sources.
            let b = &mut words[16 + i];
            match *b & 7 {
                0..=2 => *b &= !(63 << 37),
                3 => *b = 2 << 3 | 1 << 10 | 2 << 17 | 1 << 24 | 1 << 31 | 1 << 34,
                4 => *b = 0x10 << 3 | 0x11 << 10 | 0x12 << 17 | 0x13 << 24 | 1 << 31 | 1 << 34,
                5 => *b = 5 << 3 | 1 << 10 | 2 << 17 | 1 << 24 | 1 << 31 | 1 << 34,
                6 => *b = 6 << 3 | 1 << 10 | 2 << 17 | 1 << 24 | 1 << 31 | 1 << 34,
                _ => (),
            }
        }
        for w in &mut words[40..] {
            let f = match *w >> 56 {
                0..=100 => 1 + self.next() % 48,
                101..=180 => 0x51 + self.next() % 24,
                181..=200 => 0,
                _ => *w & 255,
            };
            *w = (*w & !255) | f;
        }
        words
    }
}

fn write(out: &mut impl Write, data: &[u64]) {
    for word in data {
        out.write_all(&word.to_le_bytes()).unwrap();
    }
}

fn exercise(out: &mut impl Write) {
    let mut rng = Rng(0x1234_abcd_0579_dbee);
    for mode in 0..512 {
        let word = (rng.next() & !(511 << 37)) | (mode << 37);
        write(out, &[unsafe { test_blend(word) }]);
    }
    for _ in 0..2048 {
        let words = rng.input();
        let mut result = [0u64; 341];
        unsafe { test_pipeline(words.as_ptr(), result.as_mut_ptr()) };
        write(out, &result);
    }
    for _ in 0..512 {
        let words: [u64; 386] = std::array::from_fn(|_| rng.next());
        let mut result = [0u64; 4];
        unsafe { test_pending(words.as_ptr(), result.as_mut_ptr()) };
        write(out, &result);
    }
    let mut bind = |id: u32, stages: i32| {
        let mut result = [0u64; 9];
        unsafe { test_stages(id, stages, result.as_mut_ptr()) };
        write(out, &result);
        result
    };
    // Fill the ring, hit its oldest tuple then immediately miss. The
    // replacement must skip the bound slot even though it is the victim.
    bind(1, 1);
    for id in (3..1024).step_by(2) {
        bind(id, 2);
    }
    assert_eq!(bind(0, 2)[0], 10001);
    let replacement = bind(3, 4);
    assert_eq!(replacement[1], 0);
    assert_eq!(replacement[2], 10002);
    for _ in 0..8192 {
        let w = rng.next();
        let id = if w & 127 == 0 {
            0
        } else {
            (w >> 8) as u32 % 1024
        };
        bind(id, ((w >> 20) & 31) as i32);
    }
    for seq in (1..=8192).chain([0]) {
        let mut result = [0u64; 8];
        unsafe { test_cache(rng.next(), seq, result.as_mut_ptr()) };
        write(out, &result);
        if seq == 0 {
            assert_eq!(result[3], 0);
        }
    }
}

fn sample(pair: u64) {
    let mut rng = Rng(0xd7c8_bc1f_aa53_1029 + pair);
    let cases: Vec<_> = (0..512).map(|_| rng.input()).collect();
    let mut result = [0u64; 341];
    let start = Instant::now();
    let mut sum = 0u64;
    for words in &cases {
        unsafe { test_pipeline(words.as_ptr(), result.as_mut_ptr()) };
        for &word in black_box(&result) {
            sum = sum.wrapping_add(word);
        }
    }
    println!("{} {sum}", start.elapsed().as_nanos());
}
fn bench(path: &Path) {
    let mut times = [Vec::new(), Vec::new()];
    for pair in 0..200 {
        let mut sums = [0u64; 2];
        for side in [pair % 2, 1 - pair % 2] {
            let cmd = Command::new(path.join(["reference", "port"][side]))
                .arg(pair.to_string())
                .output()
                .unwrap();
            assert!(cmd.status.success());
            let text = std::str::from_utf8(&cmd.stdout).unwrap();
            let (t, s) = text.trim().split_once(' ').unwrap();
            times[side].push(t.parse::<u64>().unwrap());
            sums[side] = s.parse().unwrap();
        }
        assert_eq!(sums[0], sums[1]);
    }
    let [pin, rust] = times.map(|mut t| {
        t.sort_unstable();
        (t[99] + t[100]) as f64 / 2e6
    });
    println!(
        "Pipeline fixture median over 200 paired runs, pinned {pin:.3} ms and Rust {rust:.3} ms"
    );
}

fn main() {
    if let Some(arg) = env::args().nth(1) {
        if arg == "--bench" {
            bench(Path::new(&env::args().nth(2).unwrap()));
        } else {
            sample(arg.parse().unwrap());
        }
    } else {
        exercise(&mut io::BufWriter::new(io::stdout().lock()));
    }
}
