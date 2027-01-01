// SPDX-License-Identifier: MIT
// The CPU-only renderer fragments see identical addresses, source bytes,
// completion watermarks and submission order.
#[path = "../metal_pending.rs"]
mod metal_pending;
include!("../metal_hazards.rs");

macro_rules! bridge {
    ($begin:ident,$put:ident,$report:ident,$publish:ident,$query:ident,$pending:ident,$since:ident,$shadow:ident,$release:ident) => {
        unsafe extern "C" {
            fn $begin(f: u64, done: u64, flags: i32);
            fn $put(a: u64, b: u64, src: *const u8, f: u64, d: u64);
            fn $report(a: u64);
            fn $publish();
            fn $query(a: u64, b: u64, d: u64, out: *mut u64);
            fn $pending(a: u64, n: u64, kind: i32, src: *const u8);
            fn $since(a: u64, b: u64, since: i32, out: *mut i32) -> i32;
            fn $shadow(a: u64, b: u64, flags: i32, out: *mut u64) -> *const u8;
            fn $release();
        }
    };
}
bridge!(
    pin_begin,
    pin_put,
    pin_report,
    pin_publish,
    pin_query,
    pin_pending,
    pin_since,
    pin_shadow,
    pin_release
);
bridge!(
    port_begin,
    port_put,
    port_report,
    port_publish,
    port_query,
    port_pending,
    port_since,
    port_shadow,
    port_release
);
unsafe extern "C" {
    fn pin_deferred(
        spans: *const u64,
        n: i32,
        src: *const u8,
        dst: *mut u8,
        read: *mut u8,
        out: *mut u64,
    );
    fn port_deferred(
        spans: *const u64,
        n: i32,
        src: *const u8,
        dst: *mut u8,
        read: *mut u8,
        out: *mut u64,
    );
    fn pin_copies(values: *const u64, n: usize, out: *mut u64);
    fn port_copies(values: *const u64, n: usize, out: *mut u64);
    fn cpu_time() -> u64;
    fn pin_overlay(a: u64, b: u64, dst: *mut u8, done: u64);
    fn port_table() -> *const Page;
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}
fn begin(f: u64, done: u64, mode: i32) {
    unsafe {
        pin_begin(f, done, mode);
        port_begin(f, done, mode);
    }
}
fn put(lo: u64, data: &[u8], f: u64, d: u64) {
    let hi = lo + data.len() as u64;
    unsafe {
        pin_put(lo, hi, data.as_ptr(), f, d);
        port_put(lo, hi, data.as_ptr(), f, d);
    }
}
fn query(a: u64, b: u64, d: u64) {
    let mut x = [0; 17];
    let mut y = [0; 17];
    unsafe {
        pin_query(a, b, d, x.as_mut_ptr());
        port_query(a, b, d, y.as_mut_ptr());
    }
    assert_eq!(x, y, "query {a:x}..{b:x}, fence {d}");
}
fn compare_overlay(a: u64, b: u64, done: u64) {
    let mut x = vec![0xa5; (b - a) as usize + 32];
    let mut y = x.clone();
    unsafe {
        pin_overlay(a, b, x.as_mut_ptr().add(16), done);
        if !port_table().is_null() {
            overlay(port_table(), a, b, y.as_mut_ptr().add(16), done);
        }
    }
    if let Some(i) = x.iter().zip(&y).position(|(a, b)| a != b) {
        panic!("overlay {a:x}..{b:x} byte {i}, fence {done}");
    }
}
fn pending(a: u64, n: u64, kind: i32, src: &[u8]) {
    assert!(n as usize <= src.len() || kind != 1 || src.is_empty());
    let p = if src.is_empty() {
        ptr::null()
    } else {
        src.as_ptr()
    };
    unsafe {
        pin_pending(a, n, kind, p);
        port_pending(a, n, kind, p);
    }
}
fn since(lo: u64, hi: u64, from: i32) {
    let mut x = [0; 4096];
    let mut y = [0; 4096];
    unsafe {
        let a = pin_since(lo, hi, from, x.as_mut_ptr());
        let b = port_since(lo, hi, from, y.as_mut_ptr());
        assert_eq!(a, b);
        let n = a.max(0) as usize;
        assert_eq!(&x[..n], &y[..n]);
    }
}

fn shadow(a: u64, b: u64, mode: i32) -> bool {
    let mut x = [0; 18];
    let mut y = [0; 18];
    unsafe {
        let p = pin_shadow(a, b, mode, x.as_mut_ptr());
        let q = port_shadow(a, b, mode, y.as_mut_ptr());
        assert_eq!(x, y, "shadow {a:x}..{b:x} mode {mode}");
        assert_eq!(p.is_null(), q.is_null());
        if !p.is_null() {
            let n = (b - a) as usize;
            let s = slice::from_raw_parts(p, n);
            let r = slice::from_raw_parts(q, n);
            if let Some(i) = s.iter().zip(r).position(|(a, b)| a != b) {
                panic!("shadow mismatch {a:x}..{b:x} byte {i}, mode {mode}");
            }
            return true;
        }
    }
    false
}

fn deferred(seed: u64, r: &mut Random, data: &[u8]) {
    let mut inputs = vec![0, 2048, 0];
    for i in 0..(seed % 64) {
        let a = r.next() % 2048;
        inputs.extend([a, a + r.next() % 512, i * 256]);
    }
    if seed.is_multiple_of(3) {
        inputs.extend([128, 1152, seed % 16]);
    }
    if seed.is_multiple_of(4) {
        inputs.extend([128, 1152, 256, 2048, 2056, 0]);
    }
    let run = |f: unsafe extern "C" fn(*const u64, i32, *const u8, *mut u8, *mut u8, *mut u64)| {
        let mut dest = [0u8; 1024];
        let mut read = [0u8; 1024];
        let mut result = [0u64; 2];
        unsafe {
            f(
                inputs.as_ptr(),
                (inputs.len() / 3) as i32,
                data.as_ptr(),
                dest.as_mut_ptr(),
                read.as_mut_ptr(),
                result.as_mut_ptr(),
            );
        }
        (result, dest, read)
    };
    assert_eq!(run(pin_deferred), run(port_deferred));
}

fn completions(seed: u64, r: &mut Random) {
    let n = if seed.is_multiple_of(128) {
        4200
    } else {
        64 + seed as usize % 256
    };
    let mut inputs = Vec::with_capacity(n * 3);
    for i in 0..n {
        let (kind, addr, len) = if n > 4096 {
            (1, i as u64 * 16, 4)
        } else {
            let kind = match r.next() % 23 {
                0 => 3,
                1 => 2,
                2..=7 => 1,
                _ => 0,
            };
            (kind, r.next() % 65536, r.next() % 4096)
        };
        inputs.extend([kind, addr, len]);
    }
    let mut x = vec![0; 520 + n * 6];
    let mut y = x.clone();
    unsafe {
        pin_copies(inputs.as_ptr(), n, x.as_mut_ptr());
        port_copies(inputs.as_ptr(), n, y.as_mut_ptr());
    }
    if let Some(i) = x.iter().zip(&y).position(|(x, y)| x != y) {
        panic!(
            "copy/writeback round {seed} at {i} pin {} rust {}",
            x[i], y[i]
        );
    }
}

fn round(seed: u64, base: u64, bytes: &[u8]) {
    let mut r = Random(seed * 0x100000001b3);
    completions(seed, &mut r);
    deferred(seed, &mut r, bytes);
    let f = seed * 131072 + 65536;
    let done = f - 23;
    let lo = base + (seed % 16) * 4096;
    let flags = (seed as i32) & 0x98;
    begin(f, done, flags);
    // Live slot collisions, page boundaries, out-of-window fences and
    // replacements of completed records. All page contents are synthetic.
    let pg = lo >> 12;
    let other = (pg + 1..pg + 2048).find(|&v| slot(v) == slot(pg)).unwrap() << 12;
    put(lo + 3, &bytes[..115], done + 1, done);
    put(other, &bytes[..238], done + 2, done);
    put(lo + 49, &bytes[155..258], done + 4, done);
    put(lo + 4090, &bytes[1..166], done + 3, done);
    put(lo + 12000, &bytes[..30], done, done);
    put(lo + 16000, &bytes[..37], done + 65536, done);
    for _ in 0..16 {
        let addr = lo + r.next() % 14336;
        let len = (r.next() % 2048) as usize;
        let start = (r.next() % 8192) as usize;
        put(
            addr,
            &bytes[start..start + len],
            done + 1 + r.next() % 22,
            done,
        );
    }
    let report = base + 1024 * 1024;
    let n = match seed % 64 {
        0 => 4097,
        1 => 4096,
        2 => 0,
        _ => 1 + seed % 51,
    };
    for i in 0..n {
        let a = report + i * 32 + seed % 4;
        unsafe {
            pin_report(a);
            port_report(a);
        }
    }
    unsafe {
        pin_publish();
        port_publish();
    }
    for i in 0..32 {
        let a = match i {
            0 => lo,
            1 => other,
            2 => lo + 4094,
            3..=12 => report + r.next() % (32 * (n + 1)),
            _ => lo + r.next() % 16000,
        };
        let b = a + 1 + r.next() % if i < 13 { 32 } else { 12000 };
        let d = done + r.next() % 26;
        query(a, b, d);
        compare_overlay(a, b, d);
    }
    for d in [done - 1, done, done + 3, f, f + 1] {
        query(lo, lo + 16384, d);
        compare_overlay(lo, lo + 16384, d);
    }
    // A completion between memory copy and overlay must not discard live
    // source bytes. The next lookup can then use this cached base.
    assert!(shadow(lo, lo + 4096, flags));
    assert!(shadow(lo, lo + 4096, flags));
    assert!(!shadow(lo, lo + 4096, flags | 512));
    assert!(!shadow(lo, lo + 4096, flags | 1024));
    pending(lo + 16384, 128, 2, &[]);
    assert!(shadow(lo, lo + 4096, flags));
    pending(lo + 4, 128, 1, &bytes[512..]);
    assert!(shadow(lo, lo + 4096, flags));
    assert!(!shadow(lo, lo + 4096, flags | 257));
    assert!(!shadow(report + seed % 4, report + seed % 4 + 4, flags | 4));
    let a = base + 256 * 1024;
    let b = a + 8192;
    assert!(shadow(a, b, 8));
    pending(a + 31, 161, 2, &[]);
    assert!(!shadow(a, b, 8));
    pending(a, 128, 1, bytes);
    pending(a + 128, 512, 1, &bytes[321..]);
    assert!(shadow(a, b, 8));
    pending(a + 800, 444, 1, bytes);
    assert!(shadow(a, b, 0));
    for i in 0..144 {
        let addr = a + r.next() % 131072;
        let n = if i % 9 == 0 {
            32768 + r.next() % 524288
        } else {
            r.next() % 4096
        };
        let k = if n > 4096 || r.next() & 7 == 0 { 3 } else { 1 };
        pending(addr, n, k, bytes);
        if i % 8 == 0 {
            let p = a + r.next() % 16384;
            since(p, p + 1 + r.next() % 65536, (r.next() % (i + 1)) as i32);
            since(a, a + 1024 * 1024, 0);
            shadow(p, p + 1 + r.next() % 8192, flags);
        }
    }
    begin(f + 1, f, flags);
    for i in 0..67 {
        pending(a + i * 16, 4, 1, bytes);
    }
    assert!(shadow(a, a + 4096, 8));
    for i in 0..21 {
        let p = a + i * 13;
        assert!(shadow(p, p + 1 + seed % 1024, flags));
    }
    for mode in [32, 64, 1, 2, 4] {
        begin(f + 2, f, mode);
        assert!(!shadow(a, b, mode));
        assert!(!shadow(a, a, mode));
        assert!(!shadow(a, a + 65537, mode));
    }
}
fn shadow_benchmark(base: u64, data: &[u8]) {
    let mut pairs = [Vec::with_capacity(200), Vec::with_capacity(200)];
    let lo = base + 3 * 1024 * 1024;
    for i in 0..200usize {
        let mut results = [[0; 18]; 2];
        for side in [i % 2, 1 - i % 2] {
            let start = if side == 0 { pin_begin } else { port_begin };
            let update = if side == 0 { pin_pending } else { port_pending };
            let resolve = if side == 0 { pin_shadow } else { port_shadow };
            let f = 200_000_000 + i as u64;
            unsafe {
                start(f, f - 1, 0);
            }
            let t = unsafe { cpu_time() };
            for j in 0..64 {
                let len = 8 + ((i + j) % 32) * 8;
                let a = lo + ((i * 71 + j * 367) % 1784) as u64;
                unsafe {
                    update(a, len as u64, 1, data.as_ptr().add(j * 32));
                    let p = resolve(lo, lo + 2048, 0, results[side].as_mut_ptr());
                    assert!(!p.is_null());
                }
            }
            pairs[side].push(unsafe { cpu_time() } - t);
        }
        assert_eq!(results[0], results[1]);
    }
    let [c, r] = pairs.map(|mut values| {
        values.sort_unstable();
        (values[99] + values[100]) as f64 / 2000.
    });
    println!(
        "200 pairs of 64 incremental 2 KiB shadows, median CPU {c:.2} us pinned, {r:.2} us Rust"
    );
}

fn benchmark(base: u64, data: &[u8]) {
    let mut pairs = [Vec::with_capacity(200), Vec::with_capacity(200)];
    let mut dst = [0u8; 16384];
    for i in 0..200 {
        let f = 100_000_000 + i * 100;
        let lo = base + 2_097_152;
        begin(f, f - 32, 0);
        for j in 0..64 {
            let a = lo + j * 256;
            put(
                a,
                &data[..(64 + (i + j) % 192) as usize],
                f - j % 32,
                f - 32,
            );
        }
        let first = i as usize % 2;
        for side in [first, 1 - first] {
            let since = unsafe { cpu_time() };
            for j in 0..32 {
                unsafe {
                    let dst = core::hint::black_box(dst.as_mut_ptr());
                    if side == 0 {
                        pin_overlay(lo, lo + 16384, dst, f - 32 + j);
                    } else {
                        overlay(port_table(), lo, lo + 16384, dst, f - 32 + j);
                    }
                }
            }
            pairs[side].push(unsafe { cpu_time() } - since);
            core::hint::black_box(&dst);
        }
    }
    let [c, r] = pairs.map(|mut values| {
        values.sort_unstable();
        (values[99] + values[100]) as f64 / 2000.
    });
    println!("200 pairs of 32 mixed 16 KiB overlays, median CPU {c:.2} us pinned, {r:.2} us Rust");
}

fn main() {
    let mut r = Random(0xc0de_fade);
    let memory: Vec<_> = (0..4 * 1024 * 1024).map(|_| r.next() as u8).collect();
    let data: Vec<_> = (0..65536).map(|_| r.next() as u8).collect();
    let base = (memory.as_ptr().addr() as u64 + 4095) & !4095;
    query(base, base + 4096, 0);
    // Slide the 16-bit offset window with one live and one expired patch.
    begin(65540, 65520, 0);
    put(base, &data[..256], 65521, 65520);
    put(base + 128, &data[96..512], 65534, 65520);
    put(base + 400, &data[512..600], 65540, 65522);
    for done in [65522, 65533, 65534, 65539, 65540] {
        query(base, base + 1024, done);
        compare_overlay(base, base + 1024, done);
    }
    for seed in 1..=512 {
        round(seed, base, &data);
    }
    println!(
        "Metal reports, writebacks, copies, overlays and uniform shadows matched 512 synthetic rounds"
    );
    if std::env::var("FEO_BENCH").as_deref() == Ok("1") {
        benchmark(base, &data);
        shadow_benchmark(base, &data);
    }
    core::hint::black_box(&memory);
    unsafe {
        pin_release();
        port_release();
    }
}
