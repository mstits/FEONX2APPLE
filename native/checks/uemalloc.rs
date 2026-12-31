//! Paired synthetic guest calls into the pinned C and Rust vtables.
#[path = "../uemalloc.rs"]
mod uemalloc;

use std::{
    ffi::{CStr, c_char},
    ptr::null_mut,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

type Ptr = *mut u8;
unsafe extern "C" {
    fn install(reference: i32, seed: u32, fault: u32, mask: *mut u32) -> *const c_char;
    fn finish();
    fn check_regions(seed: u32);
    fn take(n: usize, alignment: u32, attempt: bool) -> Ptr;
    fn change(p: Ptr, n: usize, alignment: u32, attempt: bool) -> Ptr;
    fn give(p: Ptr);
    fn query(p: Ptr) -> usize;
    fn round_size(n: usize) -> usize;
    fn clear_cache();
}

fn setup(reference: bool, seed: u32, fault: u32) -> (u32, Vec<u8>) {
    let mut mask = 0;
    // SAFETY: the fixture holds the module and this terminated log until the
    // next install. The driver serializes installations and teardown.
    let log = unsafe { CStr::from_ptr(install(reference.into(), seed, fault, &mut mask)) };
    (mask, log.to_bytes().to_vec())
}

// Real malloc zones can put otherwise identical blocks at different addresses.
// Check alignment, contents and size, then compare quantization and FIFO order.
fn allocations(seed: u32) -> Vec<usize> {
    let mut trace = vec![];
    // SAFETY: every method pointer is drawn from the currently installed
    // table. Retain ownership until a successful resize, free or trim.
    unsafe {
        assert_eq!(query(null_mut()), 123);
        give(null_mut());
        for n in [0, 1, 16, 32768, 65535, 65536, 65537, u32::MAX as usize] {
            trace.push(round_size(n));
        }
        for i in 0..24 {
            let n = match i {
                0 => 0,
                1 => 32768,
                2 => 32769,
                3 => 65535,
                4 => 65536,
                5 => 65537,
                _ => (seed as usize * 2239 + i * 14057) % 99001,
            };
            let a = [0, 8, 16, 32, 256, 4096, 65536, 131072][(i + seed as usize) % 8];
            let p = if i % 3 == 0 {
                change(null_mut(), n, a, i % 2 == 0)
            } else {
                take(n, a, i % 2 == 0)
            };
            let align = a.max(if n >= 65536 { 65536 } else { 16 });
            assert!(!p.is_null() && p.addr().is_multiple_of(align as usize));
            assert!(query(p) >= n.max(1));
            let value = (i as u8) ^ seed as u8;
            p.write_bytes(value, n);
            let new = match i % 5 {
                0 => n / 4,
                1 => n + 38371,
                2 => n.saturating_sub(1),
                3 => 70000,
                _ => n / 2,
            };
            let q = change(p, new, 16, i % 2 != 0);
            if new == 0 {
                assert!(q.is_null());
                continue;
            }
            assert!(!q.is_null() && query(q) >= new);
            assert!(
                q.addr()
                    .is_multiple_of(if new >= 65536 { 65536 } else { 16 })
            );
            let bytes = std::slice::from_raw_parts(q, n.min(new));
            assert!(bytes.iter().all(|&b| b == value));
            give(q);
        }
        clear_cache();
    }
    trace
}

fn quarantine(seed: u32) -> Vec<usize> {
    let class = (seed / 6) % 12;
    let size = 16 << class;
    let cap = match class {
        0..=5 => 512 >> class,
        6..=8 => 16,
        _ => 8,
    };
    let extra = (seed as usize * 7) % cap;
    // SAFETY: a full FIFO keeps the last cap blocks mapped. The guest
    // relies on the newest half remaining intact, even after a reuse.
    unsafe {
        let pointers: Vec<_> = (0..cap + extra)
            .map(|i| {
                let p = take(size, 16, i % 2 == 0);
                assert!(!p.is_null());
                assert_eq!(query(p), size);
                p.write_bytes(i as u8, size);
                p
            })
            .collect();
        for &p in &pointers {
            give(p);
        }
        let mut reused = Vec::new();
        for i in 0..cap / 2 {
            let p = take(size, 16, false);
            assert_eq!(p, pointers[extra + i]);
            reused.push(p);
        }
        for (i, &p) in pointers.iter().enumerate().skip(extra + cap / 2) {
            assert_eq!(p.read(), i as u8);
            assert_eq!(p.add(size - 1).read(), i as u8);
        }
        let uncached = take(size, 16, true);
        assert!(!pointers[extra..].contains(&uncached));
        give(uncached);
        for p in reused {
            give(p);
        }
        clear_cache();
    }
    vec![size, cap, extra]
}

// The timer covers the hot vtable calls only. Alternate which implementation
// runs first and record one measurement per implementation per seed.
fn time_calls(seed: u32) -> Duration {
    let n = 16 << ((seed / 6) % 9);
    let mut blocks = [null_mut(); 288];
    let start = Instant::now();
    unsafe {
        for _ in 0..8 {
            for b in &mut blocks {
                *b = take(n, 16, true);
            }
            for &b in &blocks {
                give(b);
            }
        }
    }
    let elapsed = start.elapsed();
    unsafe { clear_cache() };
    elapsed
}

#[derive(Debug, PartialEq, Eq)]
struct Report {
    install: (u32, Vec<u8>),
    trace: Vec<usize>,
}

fn trial(reference: bool, seed: u32) -> (Report, Duration) {
    let install = setup(reference, seed, 0);
    assert_ne!(install.0, 0);
    unsafe { check_regions(seed) };
    let mut trace = allocations(seed);
    trace.extend(quarantine(seed));
    let mut workers = Vec::new();
    for i in 0..2 {
        workers.push(thread::spawn(move || {
            let n = 16 << ((seed + 3 * i) % 10);
            unsafe {
                for j in 0..(12 + seed % 40) {
                    let p = take(n, 16, j % 2 != 0);
                    assert!(query(p) >= n);
                    give(p);
                }
            }
        }));
    }
    for worker in workers {
        worker.join().unwrap();
    }
    let elapsed = time_calls(seed);

    // A late worker exits only after zone destruction. The destructor must
    // release the cache metadata without freeing any obsolete zone pointers.
    let (ready, wait) = mpsc::sync_channel(0);
    let (stop, ending) = mpsc::sync_channel(0);
    let late = thread::spawn(move || {
        unsafe { give(take(16 + seed as usize, 16, false)) };
        ready.send(()).unwrap();
        ending.recv().unwrap();
    });
    wait.recv().unwrap();
    unsafe { finish() };
    stop.send(()).unwrap();
    late.join().unwrap();
    (Report { install, trace }, elapsed)
}

fn main() {
    let mut times = [Vec::new(), Vec::new()];
    for seed in 0..240 {
        let fault = 1 + seed % 12;
        let expected = setup(true, seed, fault);
        unsafe { finish() };
        let actual = setup(false, seed, fault);
        unsafe { finish() };
        assert_eq!(expected, actual, "rejection {seed}");
        let first = seed % 2 == 0;
        let (left, a) = trial(first, seed);
        let (right, b) = trial(!first, seed);
        assert_eq!(left, right, "allocation {seed}");
        times[first as usize].push(a);
        times[!first as usize].push(b);
    }
    let [rust, pinned] = times.map(|mut t| {
        t.sort();
        t[t.len() / 2]
    });
    println!(
        "Unreal heap passed 240 paired allocation and timing trials, 240 rejected or absent fixups and 1,440 worker exits. Median for 2,304 allocation/free pairs was {rust:?} Rust and {pinned:?} C."
    );
}
