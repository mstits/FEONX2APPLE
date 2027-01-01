// SPDX-License-Identifier: MIT
//! Compare cold and replay-thread lookups, sparse replacement, chunk
//! extension and promotion, plus generation history and request files.
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(port)]
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(port)]
#[path = "../metal_m1_pool.rs"]
mod metal_m1_pool;
#[path = "../metal_ops.rs"]
mod metal_ops;
#[path = "../metal_pool.rs"]
mod metal_pool;
#[path = "../metal_spans.rs"]
mod metal_spans;

use std::ffi::{CString, c_char, c_void};
use std::hint::black_box;
use std::ptr::{null, null_mut};

type Object = *const c_void;
const MIB: u64 = 1 << 20;
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(token: *mut c_void);
    fn begin_round(i: u32);
    fn record_key(key: *const c_char);
    fn registration(id: i32, kind: i32, age: u32, out: *mut i32) -> i32;
    fn lookup(a: u64, n: u64, upload: i32, out: *mut u64);
    fn snapshot();
    fn mtl_pool_add_flags(mem: Object, size: u64, flags: u32);
    fn mtl_pool_del(mem: Object);
    fn mtl_pool_replace(
        del: *const Object,
        ndel: i32,
        add: *const Object,
        sizes: *const u64,
        nadd: i32,
    );
    fn mtl_pool_addressed(mem: Object, len: u64);
    fn mtl_pool_unaddress(mem: Object, len: u64);
    fn mtl_vbuf_add(key: Object, pool: Object, mem: Object, len: u64);
    fn mtl_vbuf_del(key: Object);
    fn mtl_pc_claim();
    fn texture(serial: u64, lo: u64, hi: u64);
    fn mtl_gpu_addr(
        addr: u64,
        len: u64,
        buffer: *mut *mut c_void,
        off: *mut u64,
        gpu: *mut u64,
    ) -> i32;
    fn invalidate();
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn fwrite(data: Object, size: usize, count: usize, file: *mut c_void) -> usize;
    static mut __stdoutp: *mut c_void;
}
fn emit<T: Copy, const N: usize>(v: [T; N]) {
    unsafe {
        assert_eq!(fwrite(v.as_ptr().cast(), size_of::<T>(), N, __stdoutp), N);
    }
}
fn probe(addr: u64, len: u64, upload: bool) -> bool {
    let mut out = [u64::MAX; 8];
    unsafe {
        lookup(addr, len, upload.into(), out.as_mut_ptr());
    }
    emit(out);
    out[0] != 0
}
fn requests(i: u32) {
    for route in ["", "_b", "_bg4", "x", "_other"] {
        let k = i * 17 + route.len() as u32;
        let key = CString::new(format!("{k:016X}{route}")).unwrap();
        unsafe {
            record_key(key.as_ptr());
        }
        let duplicate = CString::new(format!("{k:016x}{route}")).unwrap();
        unsafe {
            record_key(duplicate.as_ptr());
        }
    }
    for key in [
        c"123",
        c"zzzzzzzzzzzzzzzz",
        c"00000000000000fa",
        c"FFFFFFFFFFFFFFFF_b",
    ] {
        unsafe {
            record_key(key.as_ptr());
        }
    }
    // Wrap the 32768-entry sequence lock twice over the full run.
    for n in 0..219 {
        let mut pair = [-9, -10];
        let age = [0, 1, 7, 128, 32767, 32768, 32769][n % 7];
        let id = (i * 1009 + n as u32) as i32;
        let read = unsafe { registration(id, (n % 3) as i32, age, pair.as_mut_ptr()) };
        emit([read, pair[0], pair[1]]);
    }
}

fn ordinary(base: u64, i: u32) {
    let size = 2 * MIB + u64::from(i + 1) * 61;
    let count = if i.is_multiple_of(41) { 73 } else { 11 };
    let pool = |j: u64| base + j * 4 * MIB + u64::from(i) * 37;
    unsafe {
        for j in 0..count {
            mtl_pool_add_flags(pool(j) as Object, size, i % 0x200);
            if j % 2 == 0 {
                mtl_pool_addressed(pool(j) as Object, size);
            }
        }
        for k in 0..count {
            let p = pool((k * 7) % count);
            let addr = p + u64::from(i) * 11;
            assert!(probe(addr, 8, i & 1 != 0));
            assert!(probe(addr, 8, false));
            assert!(probe(addr + 8192, 4, false));
            assert!(probe(addr + MIB, u64::MAX, false));
            probe(p + size - 1, 2, false);
        }
        snapshot();
        for k in 0..count {
            let p = pool((k * 5) % count);
            mtl_pool_del(p as Object);
            mtl_pool_unaddress(p as Object, size);
            assert!(!probe(p, 1, false));
        }
    }
}

fn chunked(base: u64, i: u32) {
    let p = base + 8 + u64::from(i) * 11;
    let n = (256 + u64::from(i % 71)) * MIB;
    unsafe {
        mtl_pool_add_flags(p as Object, n, 0x40);
    }
    for k in 0..6 {
        let addr = p + 16 * k * MIB + u64::from(i) * 7;
        assert!(probe(addr, 4096, false));
        probe(addr, ((i % 53 + 16) as u64) * MIB, false);
    }
    unsafe {
        snapshot();
    }
    assert!(probe(p + 7 * MIB, u64::MAX, false));
    assert!(probe(p + n - 1, 1, false));
    unsafe {
        snapshot();
        mtl_pool_del(p as Object);
    }
}

fn sparse(base: u64, i: u32) {
    let n = 4 * MIB;
    let pools = [
        base as Object,
        (base + n) as Object,
        (base + 2 * n) as Object,
    ];
    let sizes = [n; 3];
    let key = (u64::from(i) + 1) as Object;
    unsafe {
        mtl_pool_replace(null(), 0, pools.as_ptr(), sizes.as_ptr(), 3);
        texture(u64::from(i) + 1, base, base + n);
        snapshot();
        let addr = base + n - 4096 - u64::from(i);
        mtl_vbuf_add(key, pools[0], addr as Object, 2048);
        probe(addr, u64::MAX, false);
        mtl_vbuf_del(key);
        probe(addr, u64::MAX, false);
        assert!(probe(addr, 8192, false));
        probe(addr, 2 * n, i & 1 != 0);
        snapshot();
        let merged = [base as Object];
        mtl_pool_replace(pools.as_ptr(), 3, merged.as_ptr(), &(3 * n), 1);
        assert!(probe(addr, 8192, false));
        snapshot();
        mtl_pool_replace(merged.as_ptr(), 1, null(), null(), 0);
    }
    assert!(!probe(base, 1, false));
}

fn concurrent() {
    let base = 0x1234_0000u64;
    unsafe {
        mtl_pool_add_flags(base as Object, MIB, 0);
    }
    std::thread::scope(|threads| {
        for worker in 0..8 {
            threads.spawn(move || {
                let pool = unsafe { objc_autoreleasePoolPush() };
                let (mut b, mut offset, mut gpu) = (null_mut(), 0, 0);
                for i in 0..512u64 {
                    let delta = (i * 1021 + worker * 29) % (MIB - 16);
                    let addr = base + delta;
                    unsafe {
                        assert_eq!(mtl_gpu_addr(addr, 16, &mut b, &mut offset, &mut gpu), 1);
                        assert_eq!(offset, delta);
                        assert_eq!(gpu, addr + 0x111_0000_0000);
                        record_key(c"ffff1234abcde123_b".as_ptr());
                    }
                }
                unsafe {
                    objc_autoreleasePoolPop(pool);
                }
            });
        }
    });
    unsafe {
        mtl_pool_del(base as Object);
    }
}

// Use per-thread CPU time so scheduling noise from parallel builds does
// not become cache work. Changing the generation models sparse remaps.
fn benchmark(side: &str) {
    const CPU_TIME: u32 = 16;
    const BASE: u64 = 0x1_0000_0000;
    const STRIDE: u64 = 1 << 16;
    unsafe {
        for i in 0..512 {
            mtl_pool_add_flags((BASE + i * STRIDE) as Object, STRIDE, 0);
        }
        mtl_pc_claim();
        let (mut b, mut offset, mut gpu) = (null_mut(), 0, 0);
        for (sets, period) in [
            (1, 0),
            (8, 0),
            (64, 0),
            (512, 0),
            (1, 32),
            (8, 128),
            (64, 512),
        ] {
            let loops = if period != 0 { 100_000u64 } else { 500_000u64 };
            let mut timings = [0.0; 7];
            for sample in &mut timings {
                let start = clock_gettime_nsec_np(CPU_TIME);
                let mut sum = 0;
                for j in 0..loops {
                    if period != 0 && j.is_multiple_of(period) {
                        invalidate();
                    }
                    let addr = BASE + ((j * 7) & (sets - 1)) * STRIDE + ((j * 399) & 0xfff);
                    let ok = mtl_gpu_addr(addr, black_box(16), &mut b, &mut offset, &mut gpu);
                    sum += gpu + ok as u64 + offset;
                }
                *sample = (clock_gettime_nsec_np(CPU_TIME) - start) as f64 / loops as f64;
                black_box(sum);
            }
            timings.sort_by(f64::total_cmp);
            println!(
                "{side} {sets} pools, invalidate every {period} lookups, {:.2} ns/lookup",
                timings[3]
            );
        }
        for i in 0..512 {
            mtl_pool_del((BASE + i * STRIDE) as Object);
        }
    }
}

fn main() {
    if let Some(side) = std::env::args().nth(1) {
        let pool = unsafe { objc_autoreleasePoolPush() };
        benchmark(&side);
        unsafe {
            objc_autoreleasePoolPop(pool);
        }
        return;
    }
    for i in 0..320u32 {
        let pool = unsafe { objc_autoreleasePoolPush() };
        unsafe {
            begin_round(i);
        }
        if i == 160 {
            unsafe {
                mtl_pc_claim();
            }
        }
        requests(i);
        let base = 0x100_0000_0000 + u64::from(i) * 0x1_0000_0000;
        ordinary(base, i);
        chunked(base, i);
        sparse(base, i);
        unsafe {
            snapshot();
            objc_autoreleasePoolPop(pool);
        }
    }
    concurrent();
}
