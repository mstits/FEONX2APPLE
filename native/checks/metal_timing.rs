// SPDX-License-Identifier: MIT
#[cfg(port)]
#[path = "../metal_timing.rs"]
mod metal_timing;

use std::{hint::black_box, io::Write};

unsafe extern "C" {
    fn start(frame: u64, commit: u64);
    fn finish(frame: u64, begin: f64, end: f64);
    fn stamp(time: f64, now: u64) -> u64;
    fn mtl_gpu_ms(frame: u64) -> f64;
    fn mtl_gpu_span(frame: u64, begin: *mut u64, end: *mut u64) -> i32;
    fn mtl_gpu_done(frame: u64, end: *mut u64) -> i32;
    fn mtl_gpu_queue_ms(frame: u64) -> f64;
    fn configure(mode: i32, begin: u64, ns: i32, n: u32);
    fn measure(
        out: *mut u64,
        clock: i32,
        seg: u32,
        top: i32,
        ticks: u64,
        fence: u64,
        ready: u64,
        c0: u64,
        c1: u64,
    );
    fn thread_ns() -> u64;
}

fn read(out: &mut Vec<u64>, frame: u64) {
    let (mut lo, mut hi, mut done) = (3, 7, 9);
    unsafe {
        out.push(mtl_gpu_ms(frame).to_bits());
        out.push(mtl_gpu_span(frame, &mut lo, &mut hi) as u64);
        out.push(mtl_gpu_done(frame, &mut done) as u64);
        out.push(mtl_gpu_queue_ms(frame).to_bits());
    }
    out.extend([lo, hi, done]);
}

fn sample(frame: u64, j: u64) -> (f64, f64) {
    let s = 200.0 + (((j * 29 + frame) % 89) as f64) / 10000.0;
    (s, s + ((frame % 14 + 1) as f64) / 10000.0)
}

fn frames(out: &mut Vec<u64>) {
    for i in 0..512 {
        let f = i + 1;
        read(out, f);
        let n = i % 47 + 1;
        for j in 0..n {
            unsafe { start(f, 199_999_000_000 + (n - j) * 1000) };
        }
        for j in 0..n {
            read(out, f);
            let (s, e) = match (j + i) % 53 {
                0 => (0.0, 1.0),
                1 => (f64::NAN, 2.0),
                2 => (100.0, f64::INFINITY),
                3 => (200.0, 150.0),
                4 => (1999.0, 2000.1),
                5 => (170.0, 170.0_f64.next_up()),
                _ => sample(f, j),
            };
            unsafe { finish(f, s, e) };
        }
        read(out, f);
        unsafe {
            start(f + 1024, u64::MAX);
            finish(f, 3.0, 5.0);
            finish(f + 1024, 200.0, 201.0);
        }
        read(out, f);
        read(out, f + 1024);
    }
    for i in 0..16 {
        let f = 4096 + i;
        for _ in 0..32 {
            unsafe { start(f, 1_000_000_000) };
        }
        std::thread::scope(|scope| {
            for lane in 0..4 {
                scope.spawn(move || {
                    for j in (lane..32).step_by(4) {
                        let (a, b) = sample(f, j);
                        unsafe { finish(f, a, b) };
                    }
                });
            }
        });
        read(out, f);
    }
}

fn timelines(out: &mut Vec<u64>) {
    for i in 0..512u64 {
        let now = 1_000_000_000 + 23111 * i;
        let s = now as f64 / 1e9;
        for t in [
            s,
            s.next_up(),
            s + 2e-9,
            0.0,
            -1.0,
            f64::NAN,
            s - 0.05,
            9e9,
            (i as f64) * 2000.1,
        ] {
            out.push(unsafe { stamp(t, now) });
        }
        let n = if i % 17 == 0 { 1024 } else { (i % 40) as u32 };
        unsafe {
            configure(
                (i % 4) as i32,
                799_000_000 + i * 10_000,
                (i >> 2 & 1) as i32,
                n,
            )
        };
        for j in 0..40u64 {
            let seg = if j == 39 { 1024 } else { j as u32 };
            let ticks =
                [0, 0, 1, 17_000_000, 21_599_999, 21_600_100, 500_000_000][(j % 7) as usize];
            let mut row = [0u64; 4];
            unsafe {
                measure(
                    row.as_mut_ptr(),
                    i32::from(j % 11 != 0),
                    seg,
                    (j & 1) as i32,
                    ticks,
                    j / 2,
                    if j % 9 == 0 {
                        0
                    } else {
                        793_000_000 + 5000 * i
                    },
                    if j % 13 == 0 {
                        0
                    } else {
                        815_000_000 + 5000 * i
                    },
                    if j % 17 == 0 {
                        0
                    } else {
                        930_000_000 + 5000 * i
                    },
                );
            }
            out.extend(row);
        }
    }
}

fn bench() {
    let mut times = Vec::new();
    let mut sum = 0.0;
    for i in 0..201 {
        for _ in 0..32 {
            unsafe { start(i, 1) };
        }
        for j in 0..32 {
            let (s, e) = sample(i, j);
            unsafe { finish(i, s, e) };
        }
        let before = unsafe { thread_ns() };
        for _ in 0..2048 {
            sum += black_box(unsafe { mtl_gpu_ms(black_box(i)) });
        }
        times.push(unsafe { thread_ns() } - before);
    }
    times.sort_unstable();
    println!(
        "{} frame union over 201 batches, median {:.2} ns/query (sum {sum:.5})",
        if cfg!(port) { "Rust" } else { "Pinned" },
        times[100] as f64 / 2048.0
    );
}

fn main() {
    if std::env::args().nth(1).is_some() {
        return bench();
    }
    let mut out = Vec::new();
    frames(&mut out);
    timelines(&mut out);
    let mut buffer = std::io::BufWriter::new(std::io::stdout().lock());
    for x in out {
        buffer.write_all(&x.to_le_bytes()).unwrap();
    }
}
