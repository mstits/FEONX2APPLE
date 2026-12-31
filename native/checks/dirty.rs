//! NVN dirty-state comparison against the original and installed C entry
//! points. Only the reader links to Rust. No protection changes or faults.
use std::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

type Count = unsafe extern "C" fn(
    *const c_void,
    usize,
    usize,
    u64,
    *const [usize; 2],
    i32,
    *mut usize,
) -> usize;
unsafe extern "C" {
    fn prepare(
        gen_ptr: *const AtomicU64,
        cap: usize,
        base: usize,
        shift: u32,
        born: u64,
    ) -> *const c_void;
    fn any(reference: i32, lo: usize, hi: usize, stamp: u64) -> i32;
    fn ref_count(
        pool: *const c_void,
        addr: usize,
        len: usize,
        stamp: u64,
        ex: *const [usize; 2],
        nex: i32,
        first: *mut usize,
    ) -> usize;
    fn nvn_dirty_since_except(
        pool: *const c_void,
        addr: usize,
        len: usize,
        stamp: u64,
        ex: *const [usize; 2],
        nex: i32,
        first: *mut usize,
    ) -> usize;
    fn reset(value: u64);
    fn publish(page: usize);
    fn change(index: u64, seq: u64);
    fn take(reference: i32, cur: *mut u64, pages: *mut usize, max: usize) -> i32;
}
const N: usize = 4096;
const BASE: usize = 0x4000_0000;
struct Rng(u64);
impl Rng {
    fn pick(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.0 >> 32) as usize % bound
    }
}
fn pages(rand: &mut Rng, words: &[AtomicU64]) {
    for trial in 0..256 {
        let shift = 12 + trial % 3;
        let end = BASE + (N << shift);
        for w in words {
            w.store(rand.pick(256) as u64, Ordering::Relaxed);
        }
        // SAFETY: all quiescent descriptor updates and reference calls use
        // this one stable allocation, only on the current thread.
        let pool = unsafe { prepare(words.as_ptr(), N, BASE, shift, rand.pick(31) as u64) };
        for j in 0..256 {
            let a = if j % 31 == 0 {
                BASE
            } else {
                BASE + rand.pick(end - BASE)
            };
            let mut len = if j % 31 == 0 || j % 17 == 0 {
                end - a
            } else if j % 9 == 0 {
                1
            } else {
                1 + rand.pick(end - a)
            };
            let stamp = if j % 15 == 0 {
                u64::MAX
            } else {
                rand.pick(280) as u64
            };
            assert_eq!(unsafe { any(1, a, a + len, stamp) }, unsafe {
                any(0, a, a + len, stamp)
            });
            let n = rand.pick(10) as i32 - 1;
            let mut ex = [[0; 2]; 8];
            for slot in ex.iter_mut().take(n.max(0) as usize) {
                let p = a + rand.pick(len);
                *slot = [p, p + rand.pick(end - p)];
            }
            if j % 4 == 0 {
                ex[0] = [a, a + if j % 8 == 0 { len } else { 1 }];
            }
            if j % 101 == 0 {
                len = 0;
            }
            let span = if j % 97 == 0 { ptr::null() } else { pool };
            let omit = if n > 0 { ex.as_ptr() } else { ptr::null() };
            let read = |f: Count| {
                let mut first = 17;
                let out = if j % 2 == 0 {
                    ptr::null_mut()
                } else {
                    &mut first
                };
                // SAFETY: the read-only pairs and optional output are alive.
                let count = unsafe { f(span, a, len, stamp, omit, n, out) };
                (count, first)
            };
            assert_eq!(read(ref_count), read(nvn_dirty_since_except));
        }
        // Overflow closes conservatively without calling the pin helper.
        assert_eq!(
            unsafe {
                nvn_dirty_since_except(pool, usize::MAX - 1, 4, 0, ptr::null(), 0, ptr::null_mut())
            },
            usize::MAX
        );
    }
}
fn logs(rand: &mut Rng) {
    for trial in 0..256 {
        let mut start = rand.pick(1 << 24) as u64 * 123;
        let n = 1 + rand.pick(N);
        let end = start + n as u64;
        let mut limit = N;
        // SAFETY: serial access to the test ring and cursor-sized output.
        unsafe {
            reset(start);
            for _ in 0..n {
                publish(rand.pick(1 << 28));
            }
            match trial % 8 {
                1 => limit = n - 1,
                2 => change(start + rand.pick(n) as u64, 0),
                3 => change(start + rand.pick(n) as u64, end + N as u64),
                4 => start = end,
                5 => start = end.wrapping_sub(N as u64 + 1),
                6 => start = end + 1,
                7 => limit = n,
                _ => (),
            }
            let take_pages = |reference| {
                let mut cur = start;
                let mut out = vec![usize::MAX; N + 1];
                let got = take(reference, &mut cur, out.as_mut_ptr(), limit);
                (cur, got, out)
            };
            assert_eq!(take_pages(1), take_pages(0));
        }
    }
    const WRITES: usize = 250_000;
    // SAFETY: the C recorder and Rust reader use atomic words across the
    // whole ring. The reader has its own cursor and destination.
    unsafe {
        reset(0);
    }
    let writer = std::thread::spawn(|| {
        for k in 0..WRITES {
            unsafe { publish(k * 4096) };
        }
    });
    let mut cursor = 0;
    let mut out = vec![0; N];
    while cursor < WRITES as u64 {
        let start = cursor as usize;
        let n = unsafe { take(0, &mut cursor, out.as_mut_ptr(), N) };
        if n >= 0 {
            assert_eq!(cursor as usize, start + n as usize);
            for (i, &item) in out[..n as usize].iter().enumerate() {
                assert_eq!(item, (start + i) * 4096);
            }
        }
    }
    writer.join().unwrap();
}

fn benchmark(rand: &mut Rng, words: &[AtomicU64]) {
    // SAFETY: same single-threaded descriptor lifetime as in pages().
    let pool = unsafe { prepare(words.as_ptr(), N, BASE, 14, 0) };
    let mut samples = [Vec::with_capacity(200), Vec::with_capacity(200)];
    let fns: [Count; 2] = [ref_count, nvn_dirty_since_except];
    for trial in 0..200 {
        for w in words {
            w.store(rand.pick(256) as u64, Ordering::Relaxed);
        }
        let mut outputs = [0; 2];
        for step in 0..2 {
            let m = (step + trial) % 2;
            let t = Instant::now();
            for i in 0..48 {
                let mut first = 0;
                // SAFETY: valid full range, no exclusions, writable first.
                let count = unsafe {
                    fns[m](
                        pool,
                        BASE,
                        N << 14,
                        ((trial + i) % 255) as u64,
                        ptr::null(),
                        0,
                        &mut first,
                    )
                };
                outputs[m] = (outputs[m] + count) ^ first;
            }
            samples[m].push(t.elapsed().as_nanos() as u64);
        }
        assert_eq!(outputs[0], outputs[1]);
    }
    let [c, rs] = samples.map(|mut a| {
        a.sort_unstable();
        (a[99] + a[100]) as f64 / 96.
    });
    println!(
        "Dirty counts, 200 pairs x 48 queries of 4096 pages, median ns/query C {c:.1} Rust {rs:.1}"
    );
}
fn main() {
    let mut rand = Rng(4451);
    let words = [const { AtomicU64::new(0) }; N];
    pages(&mut rand, &words);
    logs(&mut rand);
    println!(
        "NVN dirty readers matched 65536 ranges, 256 log snapshots and 250000 concurrent publications"
    );
    benchmark(&mut rand, &words);
}
