// SPDX-License-Identifier: MIT
//! CPU differential test for the Metal texture and placement adapters.
#[path = "../formats.rs"]
mod formats;
#[path = "../layout.rs"]
mod layout;
#[cfg(tiles_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(tiles_port)]
#[path = "../metal_tiles.rs"]
mod metal_tiles;
#[path = "../texture.rs"]
mod texture;

use layout::TexDesc;
use std::{
    hint::black_box,
    io::{self, Write},
    time::Instant,
};

unsafe extern "C" {
    fn test_init();
    fn test_format(a: u32, b: u32) -> u64;
    fn test_desc(spec: TexDesc, seed: u32, out: *mut u64);
    fn test_images(serial: u64, pool: u64, offset: i64, op: i32, out: *mut u64);
    fn test_storage(
        spec: TexDesc,
        seed: u32,
        p: *const u8,
        size: usize,
        out: *mut u64,
        row: *mut u8,
    );
    fn test_pages(pages: *const u64, count: u32, flags: u32, pt: *mut u64, out: *mut u64);
    fn test_slots(op: u32, slot: u32, addr: u64, fmt: i32, fence: u64, done: u64, out: *mut u64);
    fn test_grid(spec: TexDesc, seed: u32, out: *mut u64);
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 12) as u32
    }
}

fn words(out: &mut impl Write, v: &[u64]) {
    for x in v {
        out.write_all(&x.to_le_bytes()).unwrap();
    }
}

fn descriptors(out: &mut impl Write, r: &mut Rng) {
    for a in 0..320 {
        for b in 0..320 {
            words(out, &[unsafe { test_format(a, b) }]);
        }
    }
    for i in 0..6144 {
        let seed = r.next();
        let f = if i < 256 { i } else { 1 + r.next() % 164 };
        let d = TexDesc {
            target: (i % 13) as i32 - 1,
            format: f as i32,
            width: r.next() % 2049,
            height: if i % 19 == 0 { 3000 } else { r.next() % 1024 },
            samples: 1 << (seed % 5),
            depth: if i % 3 == 0 { 1 } else { r.next() % 128 },
            levels: r.next() % 16,
            flags: if i % 2 == 0 {
                (seed & 12) as i32
            } else {
                (seed & 127) as i32
            },
            ..Default::default()
        };
        let mut fields = [0; 30];
        unsafe {
            test_desc(d, seed, fields.as_mut_ptr());
        }
        words(out, &fields);
    }
    for i in 0..8192 {
        let mut fields = [0; 5];
        let op = if i % 37 == 0 {
            2
        } else {
            i32::from(i % 5 == 0)
        };
        unsafe {
            test_images(
                u64::from(r.next() % 597),
                u64::from(r.next() % 7),
                i64::from(r.next() % 4),
                op,
                fields.as_mut_ptr(),
            );
        }
        words(out, &fields);
    }
    for pool in 0..7 {
        let mut fields = [0; 5];
        unsafe {
            test_images(0, pool, 0, 2, fields.as_mut_ptr());
        }
        words(out, &fields);
        if pool == 6 {
            assert_eq!(fields, [0; 5]);
        }
    }
}

fn storage(out: &mut impl Write, r: &mut Rng) {
    let mut buf = vec![0; 1024 * 1024 + 16];
    for i in 0..768 {
        let seed = r.next();
        let mut fields = [0; 5];
        let mut row = [0x55; 66];
        let format = [9, 10, 21, 22, 45, 46, 0x37, 0x41][i % 8];
        let linear = i % 3 == 0;
        let d = TexDesc {
            target: if linear { 1 } else { 4 },
            format,
            width: 1 + r.next() % 96,
            height: 1 + r.next() % 82,
            depth: if linear { 1 } else { 1 + r.next() % 4 },
            levels: if linear { 1 } else { 1 + r.next() % 7 },
            flags: if linear { 16 } else { 0 },
            ..Default::default()
        };
        let off = i % 13;
        let p = &mut buf[off..];
        if i % 4 != 0 {
            p[seed as usize % 8192..][..4].fill(255);
        }
        if i % 9 == 0 {
            p[..64].fill(0xff);
        }
        unsafe {
            test_storage(
                d,
                seed,
                p.as_ptr(),
                p.len(),
                fields.as_mut_ptr(),
                row.as_mut_ptr().add(1),
            );
        }
        words(out, &fields);
        out.write_all(&row).unwrap();
        p[..8200].fill(0);
    }
}

fn pages(out: &mut impl Write, r: &mut Rng) {
    for i in 0..768 {
        let n = 1 + r.next() as usize % 512;
        let mut addresses = vec![0; n];
        let mut a = 0x1000000u64;
        for slot in &mut addresses {
            a = match r.next() % 13 {
                0 => a,
                1 => 0x1000000 + u64::from(r.next() % 2048) * 4096,
                2 => a + 0x101000,
                3 => a + 0x102000,
                _ => a + 4096,
            };
            if !r.next().is_multiple_of(7) {
                *slot = a;
            }
        }
        let mut table = vec![u64::MAX; n + 2];
        let mut fields = [0; 7];
        let flags = i % 16 + if i % 23 == 0 { 0 } else { 16 };
        unsafe {
            test_pages(
                addresses.as_ptr(),
                n as u32,
                flags,
                table.as_mut_ptr().add(1),
                fields.as_mut_ptr(),
            );
        }
        words(out, &fields);
        words(out, &table);
    }
}

fn slots(out: &mut impl Write, r: &mut Rng) {
    let mut active = Vec::new();
    let mut slabs = Vec::new();
    for i in 0..19300u64 {
        let (op, slot) = match i {
            0 => (0, u32::MAX),
            1..=3100 => (1, 0),
            3101..=4000 => (5, 0),
            _ => match r.next() % 10 {
                0..=2 if !active.is_empty() => {
                    (2, active.swap_remove(r.next() as usize % active.len()))
                }
                3 if !active.is_empty() => (3, active[r.next() as usize % active.len()]),
                4 => (4, 0),
                5 => (5, 0),
                6 if !slabs.is_empty() => (6, slabs.swap_remove(r.next() as usize % slabs.len())),
                _ => (1, 0),
            },
        };
        let addr = if i < 3101 {
            i
        } else {
            u64::from(r.next() % 4096)
        };
        let fmt = if op == 4 {
            (r.next() % 80) as i32
        } else {
            (addr % 4) as i32
        };
        let mut fields = [0; 19];
        let fence = i / 17;
        unsafe {
            test_slots(
                op,
                slot,
                addr << 16,
                fmt,
                fence,
                fence.saturating_sub(7),
                fields.as_mut_ptr(),
            );
        }
        words(out, &fields);
        if op == 1 {
            active.push(fields[0] as u32);
        }
        if op == 5 {
            slabs.push(fields[0] as u32);
        }
    }
}

fn grids(out: &mut impl Write, r: &mut Rng) {
    let mut valid = [0; 2];
    for i in 0..768 {
        let vol = i % 2 == 1;
        let d = TexDesc {
            target: if vol { 2 } else { 4 },
            flags: 32,
            format: [1, 5, 0x25, 0x2a, 0x2e, 0x41, 0x43, 0x79][i / 2 % 8],
            width: 512 + r.next() % 1536,
            height: 512 + r.next() % 1536,
            depth: if vol {
                32 + r.next() % 99
            } else {
                1 + r.next() % 6
            },
            levels: 1 + r.next() % 10,
            ..Default::default()
        };
        let mut fields = [0; 17];
        unsafe {
            test_grid(d, r.next(), fields.as_mut_ptr());
        }
        valid[i % 2] += fields[0];
        words(out, &fields);
    }
    assert!(valid.iter().all(|&n| n >= 200), "{valid:?}");
}

fn bench(side: &str) {
    let mut pages = [0; 4096];
    let mut table = [0; 4096];
    let mut fields = [0; 7];
    let mut r = Rng(0x97c2_26cd);
    for p in &mut pages {
        *p = 0x11000000 + u64::from(r.next() % 65536) * 4096;
    }
    let mut times = [0; 9];
    for sample in &mut times {
        let start = Instant::now();
        for _ in 0..128 {
            unsafe {
                test_pages(
                    pages.as_ptr(),
                    4096,
                    16,
                    table.as_mut_ptr(),
                    fields.as_mut_ptr(),
                );
            }
            black_box(&table);
        }
        *sample = start.elapsed().as_nanos() / 128;
    }
    times.sort_unstable();
    println!("{side} median {} ns per 4096-page gather", times[4]);
}

fn main() {
    unsafe {
        test_init();
    }
    if let Some(side) = std::env::args().nth(2) {
        bench(&side);
        return;
    }
    let mut r = Rng(0x9c04_81e2);
    let mut out = io::BufWriter::new(io::stdout().lock());
    descriptors(&mut out, &mut r);
    storage(&mut out, &mut r);
    pages(&mut out, &mut r);
    slots(&mut out, &mut r);
    grids(&mut out, &mut r);
    out.flush().unwrap();
}
