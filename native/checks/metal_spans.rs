// SPDX-License-Identifier: MIT
//! Drive the same CPU-only fixture against the pinned and staged renderers.
#[cfg(feo_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(feo_port)]
#[path = "../metal_ops.rs"]
mod metal_ops;
#[cfg(feo_port)]
#[path = "../metal_pool.rs"]
mod metal_pool;
#[cfg(feo_port)]
#[path = "../metal_spans.rs"]
mod metal_spans;

use std::{
    ffi::{c_char, c_void},
    hint::black_box,
    io::Write,
    ptr::{null, null_mut},
    time::Instant,
};

type Obj = *const c_void;
const MIB: u64 = 1 << 20;
const SEG: u64 = 4 * MIB;
const UNKNOWN: u64 = u64::MAX;
const VIRTUAL: u32 = 0x200;

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(p: *mut c_void);
    fn fixture_reset();
    fn fixture_remove(key: u64, record: i32);
    fn fixture_cover(lo: u64, hi: u64);
    fn fixture_base(lo: u64, hi: u64, reach: i32, flags: u32, res: i32);
    fn fixture_large(lo: u64, size: u64);
    fn fixture_mode(drain: i32, fail: i32);
    fn fixture_texture(id: u64, lo: u64, hi: u64);
    fn fixture_note(lo: u64, hi: u64, buffer: i32);
    fn fixture_state(words: *mut u64, id: i32);
    fn pool_find_ex_pc(
        addr: u64,
        len: u64,
        why: *const c_char,
        promote: *mut Obj,
        lo: *mut u64,
        hi: *mut u64,
        reach: *mut i32,
        whole: *mut i32,
    ) -> i32;
    fn pool_held(addr: u64, len: u64) -> i32;
    fn pool_held_base(addr: u64, len: u64) -> i32;
    fn pool_peek(addr: u64) -> i32;
    fn pool_wired_bytes_locked(lo: u64, hi: u64) -> u64;
    fn mtl_addr_known(addr: u64, len: u64) -> i32;
    fn mtl_pool_span(addr: u64, lo: *mut u64, hi: *mut u64) -> i32;
    fn mtl_pool_span_flags(addr: u64, lo: *mut u64, hi: *mut u64, flags: *mut u32) -> i32;
    fn mtl_vbuf_add(key: Obj, pool: Obj, mem: Obj, len: u64);
    fn mtl_bbuf_add(key: Obj, pool: Obj, mem: Obj, len: u64);
    fn mtl_vbuf_del(key: Obj);
    fn mtl_bbuf_del(key: Obj);
    fn mtl_vbuf_drop_pool(pool: Obj);
    fn mtl_bbuf_drop_pool(pool: Obj);
    fn mtl_vtex_drop_pool(pool: Obj);
    fn mtl_vbuf_drop_range(mem: Obj, len: u64);
    fn mtl_vtouch_add(mem: Obj, len: u64);
    fn vtex_del(serial: u64);
    fn bbuf_drop_range(lo: u64, hi: u64);
    fn prun_notes_take(
        seen: *mut u64,
        out: *mut [u64; 2],
        bufs: *mut Obj,
        nb: *mut i32,
        max: i32,
    ) -> i32;
}

struct Trial {
    random: u64,
    log: Vec<u64>,
}

impl Trial {
    fn next(&mut self) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random >> 8
    }

    fn snapshot(&mut self, id: i32) -> [u64; 23] {
        let mut state = [0; 23];
        unsafe { fixture_state(state.as_mut_ptr(), id) };
        self.log.extend(state);
        state
    }

    fn inspect(&mut self, addr: u64, len: u64) {
        let (mut lo, mut hi, mut flags) = (99, 100, 101);
        unsafe {
            let known = mtl_addr_known(addr, len);
            let peek = pool_peek(addr);
            let base = pool_held_base(addr, len);
            let held = pool_held(addr, len);
            let span = mtl_pool_span_flags(addr, &mut lo, &mut hi, &mut flags);
            let wired = pool_wired_bytes_locked(addr, addr.saturating_add(len));
            self.log.extend([
                known as u64,
                peek as u64,
                base as u64,
                held as u64,
                span as u64,
                lo,
                hi,
                flags as u64,
                wired,
            ]);
            let mut pair = [0, 0];
            let [a, b] = &mut pair;
            assert_eq!(span, mtl_pool_span(addr, a, b));
            if span != 0 {
                assert_eq!(pair, [lo, hi]);
            }
        }
    }

    fn lookup(&mut self, addr: u64, len: u64, mask: u32) -> i32 {
        let (mut lo, mut hi, mut reach, mut whole) = (11, 22, -3, -4);
        let mut promote: Obj = null();
        let id = unsafe {
            pool_find_ex_pc(
                addr,
                len,
                null(),
                if mask & 1 != 0 {
                    &mut promote
                } else {
                    null_mut()
                },
                if mask & 2 != 0 { &mut lo } else { null_mut() },
                if mask & 4 != 0 { &mut hi } else { null_mut() },
                if mask & 8 != 0 {
                    &mut reach
                } else {
                    null_mut()
                },
                if mask & 16 != 0 {
                    &mut whole
                } else {
                    null_mut()
                },
            )
        };
        self.log.extend([
            id as u64,
            promote as u64,
            lo,
            hi,
            reach as u64,
            whole as u64,
        ]);
        let state = self.snapshot(id);
        if id >= 0 {
            assert!(state[16] <= addr && addr < state[17]);
        }
        id
    }

    fn notes(&mut self, seen: &mut u64, cap: i32, want_buffers: bool) {
        let mut ranges = [[0; 2]; 1024];
        let mut buffers = [null(); 1024];
        let mut nbuf = -7;
        let n = unsafe {
            prun_notes_take(
                seen,
                ranges.as_mut_ptr(),
                if want_buffers {
                    buffers.as_mut_ptr()
                } else {
                    null_mut()
                },
                &mut nbuf,
                cap,
            )
        };
        self.log.extend([*seen, n as u64, nbuf as u64]);
        if n > 0 {
            assert!(n <= cap && nbuf <= n);
            for &r in &ranges[..n as usize] {
                self.log.extend(r);
            }
            for &buf in &buffers[..nbuf as usize] {
                assert!(!buf.is_null());
            }
        }
    }

    fn run(&mut self, round: u64) {
        let start = (self.next() % 4096 + 1) << 32;
        let large = start + (1 << 30);
        let ord = start + (2 << 30);
        let pool = 1 as Obj;
        unsafe {
            fixture_reset();
            self.inspect(start, 0);
            self.inspect(u64::MAX, UNKNOWN);
            let mut order: Vec<_> = (0..20).collect();
            for i in (1..order.len()).rev() {
                order.swap(i, self.next() as usize % (i + 1));
            }
            for i in order {
                if i == 12 || (round.is_multiple_of(3) && i == 17) {
                    continue;
                }
                let lo = start + i * SEG;
                fixture_base(lo, lo + SEG, 2, VIRTUAL | 8, (self.next() & 1) as i32);
            }
            fixture_base(start + SEG, start + 4 * SEG, 3, VIRTUAL, 1);
            fixture_base(ord, ord + SEG, 1, 0, 0);
            fixture_base(ord, ord + 3 * SEG, 1, 5, 1);
            fixture_base(ord + SEG, ord + 2 * SEG, 1, 3, 0);
            fixture_base(u64::MAX - 65535, u64::MAX, 1, 1, 1);
            fixture_large(large, 512 * MIB);
            for (addr, len) in [
                (ord, 0),
                (ord + SEG, 2 * SEG),
                (ord + SEG, UNKNOWN),
                (u64::MAX - 8, 8),
                (u64::MAX - 8, 9),
                (u64::MAX, 1),
                (start + 12 * SEG, 1),
                (start + 11 * SEG, SEG + 1),
                (start + 11 * SEG, SEG),
                (start + 2 * SEG, 4 * SEG),
            ] {
                self.inspect(addr, len);
                self.lookup(addr, len, 31);
            }
            // The two aliases disagree on the earliest possible start.
            let key = 2 as Obj;
            mtl_vbuf_add(key, pool, (start + SEG) as Obj, 5 * SEG);
            mtl_vbuf_add(3 as Obj, pool, (start - SEG) as Obj, 4 * SEG);
            self.lookup(start + 2 * SEG, UNKNOWN, 31);
            mtl_vbuf_del(3 as Obj);
            self.lookup(start + 2 * SEG, UNKNOWN, 31);
            mtl_vbuf_drop_range((start + 3 * SEG) as Obj, 8);
            self.lookup(start + 3 * SEG, UNKNOWN, 31);
            mtl_vbuf_add(key, pool, null(), 8);
            mtl_vbuf_add(null(), pool, ord as Obj, 8);
            mtl_vbuf_add(key, pool, (u64::MAX - 3) as Obj, 10);
            mtl_vtouch_add((start + 6 * SEG) as Obj, SEG / 2);
            fixture_texture(7, start + 9 * SEG, start + 11 * SEG);
            fixture_texture(8, start + 10 * SEG, start + 11 * SEG);
            vtex_del(7);
            self.snapshot(-1);
            mtl_vtex_drop_pool(pool);
            self.snapshot(-1);
            // Exact stride limits, extension, an allocation refusal, and
            // narrowing unknown reads to a strict buffer subrange.
            let a = large + 16 * MIB - 128;
            self.inspect(a, UNKNOWN);
            fixture_mode(0, 1);
            assert_eq!(self.lookup(a, 1, 31), -1);
            fixture_mode(0, 0);
            for n in [0, 128, 129, 32 * MIB, 96 * MIB, 600 * MIB, UNKNOWN - 1] {
                self.lookup(a, n, 31);
                self.inspect(a, n);
            }
            mtl_bbuf_add(key, pool, (a - 32) as Obj, 8192);
            self.lookup(a, UNKNOWN, 31);
            self.lookup(a + 129, UNKNOWN, 31);
            mtl_bbuf_del(key);
            mtl_bbuf_add(key, pool, (large + 8) as Obj, 512 * MIB - 16);
            fixture_mode(1, 0);
            assert_eq!(self.lookup(a, UNKNOWN, 31), -2);
            bbuf_drop_range(a, a + 1);
            mtl_bbuf_add(key, pool, (large + 64) as Obj, 10 * MIB);
            mtl_bbuf_drop_pool(pool);
            self.lookup(a, UNKNOWN, 30);
            self.lookup(a, UNKNOWN, 31);
            self.inspect(large + 8, 512 * MIB - 16);
            for i in 0..96 {
                let addr = start + (self.next() % (21 * SEG));
                let len = match self.next() % 5 {
                    0 => UNKNOWN,
                    1 => 0,
                    2 => 1,
                    _ => self.next() % (5 * SEG),
                };
                let key = (1 + self.next() % 17) as Obj;
                match self.next() % 7 {
                    0 => mtl_vbuf_add(key, pool, addr as Obj, len),
                    1 => mtl_vbuf_del(key),
                    2 => mtl_vtouch_add(addr as Obj, len),
                    3 => mtl_vbuf_drop_range(addr as Obj, len),
                    4 => mtl_vbuf_drop_pool(pool),
                    _ => (),
                }
                self.inspect(addr, len);
                self.lookup(addr, len, if i % 2 == 0 { 31 } else { i % 32 });
            }
            // A covered base loses only residency. Removing a sparse
            // run also invalidates any cross-segment buffers covering it.
            fixture_cover(start + SEG, start + 6 * SEG);
            self.snapshot(-1);
            for key in [
                start + 3 * SEG,
                start + SEG,
                ord,
                ord + SEG,
                large + 8,
                large + 8,
            ] {
                fixture_remove(key, (round & 1) as i32);
                self.snapshot(-1);
                self.inspect(key, 1);
            }
            // Retire a pool with chunks but no whole buffer, then an empty pool.
            fixture_large(large, 512 * MIB);
            self.lookup(large + 1024, SEG, 31);
            self.lookup(large + 300 * MIB, SEG, 31);
            fixture_remove(large + 8, 1);
            fixture_large(large, 512 * MIB);
            fixture_remove(large + 8, 1);
            self.snapshot(-1);
            let mut seen = 0;
            self.notes(&mut seen, 1024, true);
            for i in 0..32 {
                fixture_note(i, i + round % 7, (i & 1) as i32);
            }
            self.notes(&mut seen, 32, round.is_multiple_of(2));
            self.notes(&mut seen, 0, true);
            for i in 0..1025 {
                fixture_note(i, i + 1, 0);
            }
            self.notes(&mut seen, 1024, true);
            fixture_note(1, 3, 1);
            self.notes(&mut seen, 0, true);
        }
    }
}

fn bench(side: &str) {
    let mut trial = Trial {
        random: 0x135a612de034f6b9,
        log: Vec::new(),
    };
    let mut samples = [0; 256];
    let mut hits = 0i64;
    unsafe {
        fixture_reset();
        for i in 0..4096 {
            let a = i * 8192;
            fixture_base(a, a + 4096, 1, 0, 0);
        }
        pool_peek(0);
        for sample in &mut samples {
            let addresses: [u64; 1024] = std::array::from_fn(|_| trial.next() % (4096 * 8192));
            let start = Instant::now();
            for addr in addresses {
                hits += black_box(pool_peek(addr)) as i64;
            }
            *sample = start.elapsed().as_nanos();
        }
    }
    samples.sort_unstable();
    println!(
        "{side} median ns per pool lookup {:.1} ({hits})",
        (samples[127] + samples[128]) as f64 / 2048.0
    );
}

fn main() {
    if let Some(side) = std::env::args().nth(1) {
        bench(&side);
        return;
    }
    let mut stdout = std::io::stdout().lock();
    for round in 0..256 {
        let frame = unsafe { objc_autoreleasePoolPush() };
        let mut trial = Trial {
            random: 0x762be84727ed0123 + round,
            log: Vec::new(),
        };
        trial.run(round);
        stdout
            .write_all(unsafe {
                std::slice::from_raw_parts(trial.log.as_ptr().cast(), trial.log.len() * 8)
            })
            .unwrap();
        unsafe { objc_autoreleasePoolPop(frame) };
    }
    unsafe { fixture_reset() };
}
