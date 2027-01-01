// SPDX-License-Identifier: MIT
//! Differential replay with synthetic pending updates, sparse reports,
//! GPU stores, whole intervals, alias pressure and moving completion fences.
#[cfg(port)]
#[path = "../metal_hazards.rs"]
mod metal_hazards;
#[cfg(port)]
#[path = "../metal_m1_snap.rs"]
mod metal_m1_snap;
#[cfg(port)]
#[path = "../metal_pending.rs"]
mod metal_pending;
#[cfg(port)]
#[path = "../metal_write.rs"]
mod metal_write;

use std::{io::Write, ptr};

#[repr(C)]
struct Update {
    lo: u64,
    offset: usize,
    buffer: *const u8,
    cpu: *const u8,
}

#[repr(C)]
struct Page {
    page: u64,
    generation: u32,
    src: u8,
    lo: u8,
    hi: u8,
}

#[repr(C)]
struct Batch {
    lo: [u64; 64],
    hi: [u64; 64],
    kind: [u8; 64],
    indices: [u32; 64],
    updates: [Update; 64],
    pages: [Page; 32],
    list: [u32; 32],
    wide: [[u64; 3]; 4],
    reports: [u64; 4100],
}

unsafe extern "C" {
    fn submit(batch: *mut Batch, n: i32, reports: i32, mode: u32, fence: u64, done: u64);
    fn query(lo: u64, hi: u64, since: u64, values: *mut u64);
    fn finish();
}

fn main() {
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut state = 0x35ab_0123_aff3_7819u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state >> 11
    };
    let mut data = [0u8; 512];
    let mut batch = Box::new(unsafe { std::mem::zeroed::<Batch>() });
    let mut done = 0;
    for fence in 1..=512u64 {
        for b in &mut data {
            *b = random() as u8;
        }
        let n = (random() % 65) as usize;
        for i in 0..64 {
            let lo = 16 + random() % 0x10_0000;
            batch.lo[i] = lo;
            let update = random() % 5 == 1;
            batch.kind[i] = if update { 1 } else { 2 + (i & 1) as u8 };
            batch.indices[i] = if update { i as u32 + 1 } else { 0 };
            batch.updates[i] = Update {
                lo: lo - 16,
                offset: 0,
                buffer: ptr::null(),
                cpu: data.as_ptr(),
            };
            let len = if update {
                1 + random() % 384
            } else if i % 17 == 0 {
                0x40000 + random() % 0x8000
            } else {
                1 + random() % 16384
            };
            batch.hi[i] = lo + len;
        }
        for i in 0..32 {
            batch.pages[i] = Page {
                page: random() % 512,
                generation: 1,
                src: 1 + (random() % 3) as u8,
                lo: random() as u8,
                hi: random() as u8,
            };
            batch.list[i] = (31 - i) as u32;
        }
        for i in 0..4 {
            let base = 0x80000 * i as u64;
            batch.wide[i] = [base, base + random() % 0x80000 + 1, 1];
        }
        let reports = match fence % 29 {
            0 => 4100,
            1 => 0,
            2 => 4096,
            _ => (random() % 100) as usize,
        };
        for addr in &mut batch.reports[..reports] {
            *addr = random() % 0x20_0000;
        }
        done = done.max(fence.saturating_sub(1 + random() % 12));
        let mode = (random() % 8) as u32
            | if fence % 47 == 0 { 8 } else { 0 }
            | if fence % 61 == 0 { 16 } else { 0 };
        unsafe { submit(&mut *batch, n as i32, reports as i32, mode, fence, done) };
        for i in 0..256 {
            let lo = match i {
                0..64 => batch.lo[i],
                64..128 => batch.hi[i - 64],
                128..192 if reports != 0 => batch.reports[(i - 128) % reports],
                _ => random() % 0x20_0000,
            };
            let mut values = [0u64; 6];
            let since = fence.saturating_sub(random() % 16);
            unsafe { query(lo, lo + random() % 4097, since, values.as_mut_ptr()) }
            for value in values {
                out.write_all(&value.to_le_bytes()).unwrap();
            }
        }
    }
    copies(&mut out, &mut random);
    transfers(&mut out, &mut random);
    unsafe {
        finish();
    }
}

unsafe extern "C" {
    fn copy_step(kind: u32, lo: u64, hi: u64, dst: u64, end: u64, out: *mut u64);
}

fn copies(out: &mut impl Write, random: &mut impl FnMut() -> u64) {
    for pass in 0..256 {
        for i in 0..640 {
            let (kind, lo, hi, dst, end) = match i {
                0 => (1, 0, 0, 0, 0),
                1 => (0, 0, 0, 0, 0),
                2..=518 if pass % 16 == 0 => (3, i * 64, i * 64 + 16, 0, 0),
                2..=258 if pass % 8 == 0 => (5, i * 32, i * 32 + 16, i * 64, i * 64 + 16),
                2..=66 if pass % 4 == 0 => {
                    (6, i * 32, i * 32 + 16, 0x10000 + i * 64, 0x10010 + i * 64)
                }
                _ => {
                    let kind = (random() % 24) as u32;
                    let len = if i % 41 == 0 { 0 } else { 1 + random() % 512 };
                    let lo = if i % 29 == 0 {
                        u64::MAX - 17
                    } else {
                        random() % 0x40000
                    };
                    let dst = if i % 11 == 0 { lo } else { random() % 0x40000 };
                    (kind, lo, lo.wrapping_add(len), dst, dst.wrapping_add(len))
                }
            };
            let mut values = [0u64; 8];
            unsafe {
                copy_step(kind, lo, hi, dst, end, values.as_mut_ptr());
            }
            for value in values {
                out.write_all(&value.to_le_bytes()).unwrap();
            }
        }
    }
}

unsafe extern "C" {
    fn transfer(mode: u32, src: u64, dst: u64, n: u64, values: *mut u64);
}

fn transfers(out: &mut impl Write, random: &mut impl FnMut() -> u64) {
    for session in 0..256 {
        for i in 0..160 {
            let mode = if i == 159 {
                64 | 256
            } else if i < 40 && session % 4 == 0 {
                131
            } else {
                random() as u32 & 255
            };
            let src = random() % 0x1_0000;
            let dst = if i % 17 == 0 {
                src
            } else if i % 11 == 0 {
                src + 1
            } else {
                random() % 0x2_0000
            };
            let n = if i % 47 == 0 { 0 } else { 1 + random() % 1024 };
            let mut values = [0u64; 8];
            unsafe { transfer(mode, src, dst, n, values.as_mut_ptr()) }
            for value in values {
                out.write_all(&value.to_le_bytes()).unwrap();
            }
        }
    }
}
