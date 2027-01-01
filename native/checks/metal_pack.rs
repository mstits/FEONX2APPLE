// SPDX-License-Identifier: MIT
//! Drive the real queues over synthetic pools on the CPU. The check compares
//! every selected source, byte range, slab offset and submission fence.
#[cfg(port)]
#[path = "../metal_pack.rs"]
mod metal_pack;

use std::{ffi::c_void, io::Write, time::Instant};

type Table = *mut c_void;

unsafe extern "C" {
    fn teach(serial: u64, read: u32, write: u32, implicit: u32);
    fn count_masks() -> u64;
    fn mtl_cs_sb_masks(serial: u64, ro: *mut u32, wr: *mut u32);
    fn mtl_cs_ro_mask(serial: u64) -> u32;
    fn mtl_ubq_begin() -> Table;
    fn mtl_sbq_begin() -> Table;
    fn mtl_b2tq_begin() -> Table;
    fn mtl_ubq_take(t: Table, addr: u64, size: u64);
    fn mtl_sbq_take(t: Table, addr: u64, size: u64);
    fn mtl_ubq_seal(t: Table);
    fn mtl_sbq_seal(t: Table);
    fn mtl_b2tq_seal(t: Table);
    fn mtl_ubq_release(t: Table, fence: u64);
    fn mtl_sbq_release(t: Table, fence: u64);
    fn mtl_b2tq_release(t: Table, fence: u64);
    fn configure(base: u64, done: u64, fence: u64, flags: u32, fail: u32);
    fn bump();
    fn stats(out: *mut u64);
    fn image(
        t: Table,
        addr: u64,
        rec: u32,
        fmt: i32,
        width: i32,
        height: i32,
        depth: i32,
        row: i64,
        stride: i64,
    );
    fn trim(kind: i32, idle: u64, n: *mut u32) -> u64;
    fn info(t: Table, kind: i32, out: *mut u64);
    fn record(t: Table, kind: i32, i: u32, out: *mut u64) -> i32;
    fn flatten(t: Table, base: u64, mask: u64);
    fn force_rollover(u: Table, s: Table);
}

type Queues = [Table; 3];

fn begin() -> Queues {
    let tables = unsafe { [mtl_ubq_begin(), mtl_b2tq_begin(), mtl_sbq_begin()] };
    assert!(tables.iter().all(|t| !t.is_null()));
    tables
}

fn seal([u, b, s]: Queues) {
    unsafe {
        mtl_ubq_seal(u);
        mtl_b2tq_seal(b);
        mtl_sbq_seal(s);
    }
}

fn release([u, b, s]: Queues, fence: u64) {
    unsafe {
        mtl_ubq_release(u, fence);
        mtl_b2tq_release(b, fence);
        mtl_sbq_release(s, fence);
    }
}

fn inspect(out: &mut Vec<u8>, tables: Queues) {
    for (kind, t) in tables.into_iter().enumerate() {
        let mut values = [0; 4];
        unsafe { info(t, kind as i32, values.as_mut_ptr()) };
        for v in values {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let mut records = Vec::new();
        for i in 0..values[1] as u32 {
            let mut row = [0; 5];
            if unsafe { record(t, kind as i32, i, row.as_mut_ptr()) } != 0 {
                records.push(row);
            }
        }
        assert_eq!(records.len(), values[0] as usize);
        if kind != 1 {
            records.sort_unstable();
        }
        for row in records {
            for v in row {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
}

fn snapshot(out: &mut Vec<u8>) -> [u64; 8] {
    let mut state = [0; 8];
    unsafe { stats(state.as_mut_ptr()) };
    for v in state {
        out.extend_from_slice(&v.to_le_bytes());
    }
    state
}

fn reap(out: &mut Vec<u8>, idle: u64) {
    for kind in 0..3 {
        let mut n = u32::MAX;
        let freed = unsafe { trim(kind, idle, &mut n) };
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&freed.to_le_bytes());
    }
}

fn fill(base: u64, [u, b, s]: Queues, round: u32) {
    let mut seed = round + 17;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        u64::from(seed)
    };
    unsafe {
        for n in [0, 1, 256, 257, 4096, 4097, 131072, 131073, u64::MAX] {
            for a in [0, base + 64, base + (1 << 20) - 110, base + (22 << 20)] {
                mtl_ubq_take(u, a, n);
                mtl_sbq_take(s, a, n);
            }
        }
        for j in 0..(if round.is_multiple_of(16) {
            900
        } else {
            110 + round % 31
        }) {
            if j % 31 == 0 {
                bump();
            }
            let addr = base + ((next() % 14) << 20) + ((next() & 0xffff) << 4);
            let n = next() % 4200;
            mtl_ubq_take(u, addr, n);
            mtl_ubq_take(u, addr, n / 2);
            mtl_sbq_take(s, addr, if j % 13 == 0 { next() % 131074 } else { n });
            if j < 200 {
                let row = [-1, 0, 77, i64::MAX, 512][next() as usize % 5];
                let stride = [0, 512, 0, -1, 1234][next() as usize % 5];
                image(
                    b,
                    addr,
                    j,
                    (next() % 4) as i32,
                    (next() % 48) as i32,
                    (next() % 38) as i32,
                    (next() % 5) as i32 - 1,
                    row,
                    stride,
                );
            }
        }
        for j in 0..80 {
            image(b, base + u64::from(j) * 16, 300 + j, 2, 17, 19, 0, 0, 0);
        }
    }
}

fn stress(out: &mut Vec<u8>, base: u64, mode: u32) {
    // Leave storage and oversized texture slabs in flight past their limits.
    let mut pending = Vec::new();
    let fence = 3000 + u64::from(mode) * 100;
    unsafe { configure(base, fence, fence + 30, mode, 0) };
    for i in 0..12 {
        if i == 10 {
            while let Some(q) = pending.pop() {
                release(q, fence + i);
            }
        }
        let q = begin();
        unsafe {
            for j in 0..16 {
                mtl_sbq_take(q[2], base + (12 << 20) + (j << 17), 128 << 10);
            }
            image(
                q[1],
                base + (12 << 20),
                1,
                1,
                1,
                1,
                1,
                0,
                (4 << 20) + (i as i64 + 1) * 4096,
            );
        }
        seal(q);
        inspect(out, q);
        pending.push(q);
        snapshot(out);
    }
    for q in pending {
        release(q, fence + 29);
    }
    unsafe { configure(base, fence + 30, fence + 30, mode, 0) };
    reap(out, 0);
    let state = snapshot(out);
    assert_eq!(state[0], state[1]);
    assert!(state[2] > 0);
}

fn bench(base: u64) {
    for (mask, path) in [(1023, "external"), (1023, "flatten"), (8191, "copy")] {
        let mut samples = Vec::new();
        for r in 0..201 {
            unsafe { configure(base, r, r + 1, 0, 0) };
            let start = Instant::now();
            let t = unsafe { mtl_ubq_begin() };
            if path == "external" {
                for i in 0..16384 {
                    unsafe { mtl_ubq_take(t, base + ((i & mask) << 8), 241) };
                }
            } else {
                unsafe { flatten(t, base, mask) };
            }
            unsafe {
                mtl_ubq_seal(t);
                mtl_ubq_release(t, r + 1);
            }
            samples.push(start.elapsed().as_nanos());
        }
        samples.sort_unstable();
        println!(
            "{} {path} median {:.2} ns/uniform request over 201 batches",
            if cfg!(port) { "Rust" } else { "Pinned" },
            samples[100] as f64 / 16384.0
        );
    }
}

fn check_masks(out: &mut Vec<u8>, i: u32) {
    for j in 0..32 {
        let id = u64::from(i * 13 + j).wrapping_mul(0x8100_0040_2020_0321);
        let mask = i.wrapping_mul(9128481) ^ (j << 11);
        unsafe {
            teach(id, mask, !mask ^ i, j & 1);
            for key in [id, id.wrapping_add(1)] {
                let (mut r, mut w) = (0, 0);
                mtl_cs_sb_masks(key, &mut r, &mut w);
                assert_eq!(r, mtl_cs_ro_mask(key));
                let mut same = 0;
                let output = &raw mut same;
                mtl_cs_sb_masks(key, output, output);
                assert_eq!(w, same);
                mtl_cs_sb_masks(key, std::ptr::null_mut(), std::ptr::null_mut());
                out.extend_from_slice(&r.to_le_bytes());
                out.extend_from_slice(&w.to_le_bytes());
            }
            out.extend_from_slice(&count_masks().to_le_bytes());
        }
    }
}

fn main() {
    let guest: Vec<u8> = (0..20 << 20).map(|i| (i ^ (i >> 11)) as u8).collect();
    let base = guest.as_ptr().expose_provenance() as u64;
    if std::env::args().nth(1).is_some() {
        bench(base);
        return;
    }
    let mut out = Vec::new();
    for i in 0..256u32 {
        check_masks(&mut out, i);
        let fence = u64::from(i) * 6;
        unsafe {
            configure(
                base,
                fence.saturating_sub(9),
                fence,
                i % 4,
                u32::from(i % 19 == 0),
            )
        };
        let first = begin();
        fill(base, first, i);
        seal(first);
        unsafe { configure(base, fence.saturating_sub(4), fence + 1, i % 4, 0) };
        let second = begin();
        fill(base, second, i + 300);
        seal(second);
        inspect(&mut out, first);
        inspect(&mut out, second);
        snapshot(&mut out);
        if i % 17 == 0 {
            unsafe { force_rollover(first[0], first[2]) };
        }
        release(second, fence + 1);
        snapshot(&mut out);
        release(first, fence + 2);
        reap(&mut out, u64::from(i % 7));
        snapshot(&mut out);
    }
    for mode in [1, 3, 0, 2] {
        stress(&mut out, base, mode);
    }
    std::io::stdout().lock().write_all(&out).unwrap();
    std::hint::black_box(guest);
}
