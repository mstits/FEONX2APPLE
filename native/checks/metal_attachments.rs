// SPDX-License-Identifier: MIT
//! Generate NVN descriptors and storage events without a Metal device.
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_attachments.rs"]
mod metal_attachments;
#[path = "../texture.rs"]
mod texture;

use layout::TexDesc;
use std::{io::Write, ptr};

unsafe extern "C" {
    fn start();
    fn finish();
    fn clear_test(i: u32, seed: u32, x: u32, y: u32, value: f64) -> u64;
    fn hold_test(generation: u64, addr: u64, size: u64, base: u64, len: u64) -> u64;
    fn map_test(addr: u64, size: u64, generation: u64, completed: u64, drop: i32) -> u64;
    fn geometry_test(
        desc: *const TexDesc,
        region: *const [i32; 6],
        level: u32,
        first: u32,
        n: u32,
        mode: u32,
    ) -> u64;
    fn queue_test(
        desc: *const TexDesc,
        serial: u64,
        addr: u64,
        level: u32,
        first: u32,
        n: u32,
        mode: u32,
    ) -> u64;
    fn clock_gettime_nsec_np(clock: i32) -> u64;
}

fn descriptor(i: u32) -> TexDesc {
    let formats = [1, 5, 0x25, 0x2e, 0x41, 0x4e, 0x79, 0x81, 0x19, 0];
    let target = [1, 2, 4, 1, 1, 4, 0, 3][i as usize % 8];
    let flags = match i % 8 {
        3 => 0x10,
        4 => 0x20,
        5 => 8,
        _ => 0,
    };
    let w = 64 + (i * 37) % 2048;
    TexDesc {
        format: formats[i as usize / 8 % formats.len()],
        target,
        flags,
        width: w,
        height: 1 + (i * 13) % 1024,
        depth: if target == 2 || target == 4 {
            1 + i % 16
        } else {
            1
        },
        levels: if flags == 16 { 1 } else { 1 + i % 8 },
        stride: if flags == 16 {
            (w * 16).next_multiple_of(256)
        } else {
            0
        },
        ..TexDesc::default()
    }
}

fn random(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

fn compare() {
    let mut output = std::io::BufWriter::new(std::io::stdout().lock());
    let mut write = |v: u64| writeln!(output, "{v:016x}").unwrap();
    let mut state = 0x17283;
    let wide = TexDesc {
        target: 1,
        format: 0x25,
        width: 13328,
        height: 8192,
        depth: 1,
        levels: 1,
        ..TexDesc::default()
    };
    let array = TexDesc {
        target: 4,
        format: 0x25,
        width: 192,
        height: 96,
        depth: 32,
        levels: 6,
        ..TexDesc::default()
    };
    // All calls consume borrowed descriptors and regions synchronously.
    unsafe {
        for i in 0..4096u32 {
            let seed = random(&mut state);
            let j = u64::from(i % 512);
            let addr = match j {
                0..=255 => j * 8192,
                256..=260 => u64::MAX - j,
                _ => u64::from(seed % 512) * 4096,
            };
            let size = if j < 256 {
                4096
            } else {
                u64::from(seed % 262144)
            };
            write(hold_test(
                u64::from(i / 512),
                addr,
                size,
                u64::from(seed % 2048) * 1024,
                u64::from(seed % 4096),
            ));
            let x = seed % 4096;
            let y = (seed >> 12) % 2048;
            let value = [-0.0, 0., 1., 0.125, f64::NAN][i as usize % 5];
            write(clear_test(i, seed, x, y, value));
            let generation = 1 + u64::from(i / 256);
            let base = if i % 256 < 160 { i % 256 } else { seed % 160 };
            write(map_test(
                0x1000000 + u64::from(base) * 65536,
                1 + u64::from(seed % 32768),
                generation,
                generation - 1,
                (seed & 1) as i32,
            ));

            let t = descriptor(i);
            let level = (seed >> 8) % (t.levels + u32::from(i % 9 == 0));
            let first = if i % 3 == 0 { seed % 4 } else { 0 };
            let count = if i % 7 == 0 { seed % 4 } else { 1 };
            let region = [(x as i32 % 128) - 32, (y as i32 % 128) - 32, 0, 127, 193, 1];
            let box_ptr = if i % 2 == 0 { ptr::null() } else { &region };
            write(geometry_test(&t, box_ptr, level, first, count, seed & 7));
            // Narrow bands crossing one or more GOB rows in large textures,
            // including the no-gap, failed mapping and fallback cases.
            let region = [
                x as i32,
                y as i32,
                0,
                if i % 19 == 0 { 13328 } else { 128 },
                1 + (seed % 1536) as i32,
                1,
            ];
            write(geometry_test(&wide, &region, 0, 0, 1, (seed & 6) | 1));
            let serial = 1 + u64::from(seed % 23);
            let mut mode = (seed >> 6) & 0xff;
            if i % 57 == 0 {
                mode |= 256;
            }
            if i % 64 == 63 {
                mode |= 512;
            }
            write(queue_test(
                &array,
                serial,
                0x2000000 + (serial % 19) * 0x1000000,
                seed % 4,
                (seed >> 21) % 32,
                1 + seed % 5,
                mode,
            ));
        }
        // Queue capacity, fragmented runs, transitive coalescing, exact and
        // oversized staging batches, and an explicit final drain.
        for i in 1..=300u64 {
            write(queue_test(
                &array,
                i,
                0x40000000 + i * 0x1000000,
                0,
                0,
                2,
                if i == 300 { 512 } else { 0 },
            ));
        }
        for i in 0..256u32 {
            for first in [0, 4, 2, 1, 5, 3, 0] {
                write(queue_test(
                    &array,
                    2,
                    0x1000000,
                    0,
                    first,
                    1,
                    if first == 3 { i & 48 | 512 } else { 0 },
                ));
            }
        }
        write(queue_test(&wide, 7, 0x80000000, 0, 0, 1, 512));
    }
}

fn bench(name: &str) {
    // Darwin CLOCK_THREAD_CPUTIME_ID excludes preemption by concurrent tests.
    const THREAD: i32 = 16;
    let cases: Vec<_> = (0..512)
        .map(|i| {
            let mut t = descriptor(i);
            t.format = if i % 2 == 0 { 0x25 } else { 0x41 };
            t
        })
        .collect();
    let region = [0, 0, 0, 96, 63, 1];
    let mut sum = 0u64;
    let start = unsafe { clock_gettime_nsec_np(THREAD) };
    for _ in 0..256 {
        for t in &cases {
            sum = sum.wrapping_add(unsafe { geometry_test(t, &region, 0, 0, 1, 0) });
        }
    }
    let ns = unsafe { clock_gettime_nsec_np(THREAD) } - start;
    println!(
        "Metal attachment {name} {:.2} ns/geometry sum={sum}",
        ns as f64 / (256 * cases.len()) as f64
    );
}

fn main() {
    unsafe { start() };
    if let Some(name) = std::env::args().nth(1) {
        bench(&name);
    } else {
        compare();
    }
    unsafe { finish() };
}
