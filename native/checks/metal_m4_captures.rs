// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Fixed synthetic archives and a deterministic compiler double. Exercise the
//! same selectors, ARC, epochs, gate locks and package ledger on both sides.
#[cfg(adapted)]
#[path = "../metal_m4_captures.rs"]
mod captures;
#[path = "../metal_archive.rs"]
mod metal_archive;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[path = "../metal_library.rs"]
mod metal_library;

use metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string};
use std::{
    ffi::c_char,
    fs,
    path::PathBuf,
    ptr::null_mut,
    sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering::SeqCst},
};

unsafe extern "C" {
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, name: Id, implementation: Id, encoding: *const c_char) -> bool;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_retain(object: Id) -> Id;
    static dm_present_ns: AtomicU64;
    fn enable_device(device: Id);
    fn startup(out: *mut u64);
    fn reset_period(compiler: Id, tool: i32, enabled: i32, initial: i32, limit: i32);
    fn finish_period(ok: i32);
    fn period_summary(out: *mut u64);
    fn sweep(round: u32, out: *mut u64);
    fn warm(round: u32, out: *mut u64);
    fn enter_compile();
    fn exit_compile();
    fn set_timeout(ms: i32);
    fn writers() -> i32;
    fn wait_count() -> i32;
    fn identity(lib: Id, round: u32) -> u64;
    fn arch_recent_present() -> i32;
    fn ser_begin() -> i32;
    fn ser_try_begin() -> i32;
    fn ser_end();
    fn fn_busy(keys: *const u64, n: i32) -> i32;
    fn fn_claim(keys: *const u64, n: i32, wait: i32) -> i32;
    fn fn_release(keys: *const u64, n: i32);
    fn fn_wait_ms() -> i32;
    fn plain_spec(desc: Id, base: Id, error: *mut Id) -> Id;
    fn arch_capture_try(d: Id, e: *mut Id, vd: i32, cap: *mut i32, wait: i32, busy: *mut i32)
    -> Id;
    fn arch_capture_cs_try(d: Id, e: *mut Id, cap: *mut i32, wait: i32, busy: *mut i32) -> Id;
    fn arch_capture_sparse_try(
        d: Id,
        e: *mut Id,
        vd: i32,
        cap: *mut i32,
        wait: i32,
        busy: *mut i32,
        fb: *mut Id,
    ) -> Id;
    fn arch_capture_cs_sparse_try(
        d: Id,
        e: *mut Id,
        cap: *mut i32,
        wait: i32,
        busy: *mut i32,
        fb: *mut Id,
    ) -> Id;
}

static ROUND: AtomicU64 = AtomicU64::new(0);
static CAPTURING: AtomicUsize = AtomicUsize::new(0);
static TRACE: AtomicU64 = AtomicU64::new(0);
static MARKED: AtomicI32 = AtomicI32::new(0);

fn trace(value: u64) {
    TRACE.store(
        TRACE.load(SeqCst).wrapping_mul(257).wrapping_add(value),
        SeqCst,
    );
}
unsafe fn number(n: u64) -> Id {
    unsafe {
        send!(objc_getClass(c"NSNumber".as_ptr()), c"numberWithUnsignedLongLong:", u64 => n; Id)
    }
}
unsafe fn value(obj: Id) -> u64 {
    unsafe { send!(obj, c"unsignedLongLongValue"; u64) }
}

#[unsafe(no_mangle)]
extern "C" fn bp_now() -> u64 {
    1_000_000
}
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    20_000_000_000
}
#[unsafe(no_mangle)]
extern "C" fn pso_user_path() -> Id {
    null_mut()
}
#[unsafe(no_mangle)]
extern "C" fn flushed(full: i32) {
    trace(10 + full as u64);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_key(d: Id) -> u64 {
    unsafe {
        if ROUND.load(SeqCst).is_multiple_of(17) {
            0
        } else {
            value(d)
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_retire(path: Id) -> i32 {
    unsafe {
        let name = send!(path, c"lastPathComponent"; Id);
        trace(send!(name, c"length"; u64));
    }
    i32::from(!ROUND.load(SeqCst).is_multiple_of(19))
}
#[unsafe(no_mangle)]
extern "C" fn fd_sparse_off_true(_: Id) -> i32 {
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl4_desc_sparse_off_false(desc: Id) -> Id {
    if ROUND.load(SeqCst).is_multiple_of(11) {
        null_mut()
    } else {
        unsafe { number(value(desc) + 100) }
    }
}
#[unsafe(no_mangle)]
extern "C" fn feo_manifest_sparse_desc(_: Id, mark: i32, _: Id, _: Id) -> i32 {
    if mark != 0 {
        MARKED.store(1, SeqCst);
    }
    MARKED.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn feo_manifest_sparse(_: Id, _: Id, _: Id, _: Id, _: Id, _: i32) -> i32 {
    unreachable!()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_manifest_ids(d: Id, keys: *mut u64, _: Id) -> i32 {
    unsafe {
        for i in 0..3 {
            keys.add(i).write(value(d) + i as u64);
        }
    }
    (ROUND.load(SeqCst) % 4) as i32
}

unsafe extern "C" fn serializer(this: Id, _: Id, _: Id) -> Id {
    unsafe { objc_retain(this) }
}
unsafe extern "C" fn compiler(this: Id, _: Id, _: Id, _: *mut Id) -> Id {
    unsafe { objc_retain(this) }
}
unsafe extern "C" fn library(this: Id, _: Id, _: Id, _: Id, _: *mut Id) -> Id {
    unsafe { objc_retain(this) }
}

// Outcomes vary independently for captures, plain builds and fallback keys.
// Simulate the two distinct compiler-service interruption messages, ordinary
// rejection, and a nil error. Success follows the +1 new* convention.
unsafe extern "C" fn build(this: Id, _: Id, d: Id, _: Id, error: *mut Id) -> Id {
    unsafe {
        let round = ROUND.load(SeqCst);
        if error.is_null() {
            trace(13);
            return if round.is_multiple_of(13) {
                null_mut()
            } else {
                objc_retain(this)
            };
        }
        let capture = this.addr() == CAPTURING.load(SeqCst);
        let divisor = if value(d) > 100 { 25 } else { 1 } * if capture { 1 } else { 5 };
        let code = (round / divisor) % 5;
        trace(20 + code + 10 * u64::from(capture));
        if code == 0 {
            return objc_retain(number(if capture { 7 } else { 9 }));
        }
        if code != 4 {
            let domain = string(match code {
                1 => c"XPC_ERROR_CONNECTION_INTERRUPTED",
                2 => c"interrupted connection",
                _ => c"rejected",
            });
            *error = send!(objc_getClass(c"NSError".as_ptr()), c"errorWithDomain:code:userInfo:", Id => domain, isize => code as isize, Id => null_mut(); Id);
        }
        null_mut()
    }
}

unsafe fn register() -> Id {
    unsafe {
        let class = objc_allocateClassPair(
            objc_getClass(c"NSObject".as_ptr()),
            c"FixtureM4Compiler".as_ptr(),
            0,
        );
        assert!(!class.is_null());
        for (name, imp, ty) in [
            (
                c"newCompilerWithDescriptor:error:",
                compiler as *const (),
                c"@@:@^@",
            ),
            (
                c"newPipelineDataSetSerializerWithDescriptor:",
                serializer as *const (),
                c"@@:@",
            ),
            (
                c"newLibraryWithSource:options:error:",
                library as *const (),
                c"@@:@@^@",
            ),
            (
                c"newComputePipelineStateWithDescriptor:compilerTaskOptions:error:",
                build as *const (),
                c"@@:@@^@",
            ),
            (
                c"newRenderPipelineStateWithDescriptor:compilerTaskOptions:error:",
                build as *const (),
                c"@@:@@^@",
            ),
            (
                c"newRenderPipelineStateBySpecializationWithDescriptor:pipeline:error:",
                build as *const (),
                c"@@:@@^@",
            ),
        ] {
            assert!(class_addMethod(
                class,
                sel_registerName(name.as_ptr()),
                imp.cast_mut().cast(),
                ty.as_ptr()
            ));
        }
        objc_registerClassPair(class);
        class
    }
}

unsafe fn exercise(round: u64, capture: Id) {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let r = round as i32;
        TRACE.store(0, SeqCst);
        MARKED.store(i32::from(r % 23 == 0), SeqCst);
        ROUND.store(round, SeqCst);
        reset_period(
            capture,
            i32::from(r % 7 != 0),
            i32::from(r % 13 != 0),
            r % 3,
            1 + r % 5,
        );
        let mut summary = [0_u64; 26];
        let mut error = null_mut();
        let mut used = null_mut();
        let mut captured = -1;
        let mut busy = -1;
        let mut key = 3 + round % 23;
        let desc = number(key);
        let held = r % 19 == 0;
        if held {
            assert_eq!(fn_claim(&key, 1, 0), 1);
        }
        let busy_ptr = if r % 17 == 0 { null_mut() } else { &mut busy };
        let output = if r % 31 == 0 { null_mut() } else { &mut error };
        let result = match (r / 7) % 5 {
            0 => arch_capture_try(desc, output, r % 2, &mut captured, 0, busy_ptr),
            1 => arch_capture_cs_try(desc, output, &mut captured, 0, busy_ptr),
            2 => {
                arch_capture_sparse_try(desc, output, r % 2, &mut captured, 0, busy_ptr, &mut used)
            }
            3 => arch_capture_cs_sparse_try(desc, output, &mut captured, 0, busy_ptr, &mut used),
            _ => plain_spec(desc, desc, output),
        };
        if held {
            fn_release(&key, 1);
        }
        if r % 3 != 2 {
            finish_period(r % 2);
        }
        period_summary(summary.as_mut_ptr());
        assert_eq!(summary[0], 0);
        assert_eq!(summary[16], 0);
        assert_eq!(&summary[19..22], &[0, 0, 0]);
        let wait = fn_wait_ms();
        if r < 512 {
            sweep(r as u32, &mut summary[24]);
        }
        warm(r as u32, &mut summary[25]);
        let err = send!(error, c"code"; isize);
        println!(
            "{r} {} {err} {captured} {busy} {} {} {wait} {} {summary:?}",
            value(result),
            value(used),
            MARKED.load(SeqCst),
            TRACE.load(SeqCst)
        );
        key += 1;
        let first = [key, key + 1, key];
        let n = 1 + r % 3;
        assert_eq!(fn_claim(first.as_ptr(), n, 0), 1);
        assert_eq!(fn_busy(first.as_ptr(), n), 1);
        assert_eq!(fn_claim(first.as_ptr(), n, 0), 0);
        fn_release(first.as_ptr(), n);
        assert_eq!(fn_busy(first.as_ptr(), n), 0);
        dm_present_ns.store(
            [0, 1, 10_000_000_000, 10_000_000_001, 20_000_000_001][round as usize % 5],
            SeqCst,
        );
        let recent = arch_recent_present();
        assert_eq!(recent, i32::from(r % 5 == 3));
        let ready = ser_try_begin();
        assert_eq!(ready, 1 - recent);
        if ready != 0 {
            assert_eq!(ser_try_begin(), 0);
            ser_end();
        }
        enter_compile();
        assert_eq!(ser_try_begin(), 0);
        exit_compile();
        assert_eq!(ser_begin(), 0);
        ser_end();
        objc_autoreleasePoolPop(pool);
    }
}

// Synchronize on observable gate and claim state, never on an assumed worker
// scheduling interval. A waiting writer must beat a newly arriving reader.
unsafe fn contention() {
    use std::{
        sync::Barrier,
        thread,
        time::{Duration, Instant},
    };
    fn wait_for(visible: impl Fn() -> bool) {
        let start = Instant::now();
        while !visible() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::yield_now();
        }
    }
    unsafe {
        let keys: [u64; 256] = std::array::from_fn(|i| i as u64 + 1);
        let spare = 257;
        assert_eq!(fn_claim(keys.as_ptr(), 256, 0), 1);
        assert_eq!(fn_claim(&spare, 1, 0), 0);
        assert_eq!(fn_claim(keys.as_ptr(), 1, 1), 0);
        fn_release(keys.as_ptr(), 256);
        set_timeout(1);
        enter_compile();
        assert_eq!(ser_begin(), 1);
        exit_compile();
        ser_end();
        set_timeout(10_000);
        let barrier = Barrier::new(2);
        let progress = AtomicU64::new(0);
        thread::scope(|scope| {
            scope.spawn(|| {
                for key in 1..=256_u64 {
                    barrier.wait();
                    assert_eq!(fn_claim(&key, 1, 10_000), 1);
                    fn_release(&key, 1);
                    assert_eq!(ser_begin(), 0);
                    progress.store(key, SeqCst);
                    ser_end();
                }
            });
            for key in 1..=256_u64 {
                let waits = wait_count();
                enter_compile();
                assert_eq!(fn_claim(&key, 1, 0), 1);
                barrier.wait();
                wait_for(|| wait_count() != waits);
                fn_release(&key, 1);
                wait_for(|| writers() != 0);
                exit_compile();
                enter_compile();
                assert_eq!(progress.load(SeqCst), key);
                exit_compile();
            }
        });
    }
}

fn main() {
    let dir = PathBuf::from(std::env::var_os("DM_PSO_ARCHIVE").unwrap());
    fs::create_dir(&dir).unwrap();
    for name in ["42", "31", "p9", "8", "3"] {
        fs::write(dir.join(format!("{name}.mtl4a")), name).unwrap();
    }
    for name in ["42", "31", "p9"] {
        let mut keys = b"DMPSOIX2".to_vec();
        keys.extend(u32::from(name != "31").to_le_bytes());
        keys.extend(1_u32.to_le_bytes());
        keys.extend(17_u64.to_le_bytes());
        fs::write(dir.join(format!("{name}.keys")), keys).unwrap();
    }
    fs::write(dir.join("compact_low.tsv"), "42.mtl4a\n").unwrap();
    for orphan in ["prebuilt.tsv", "31.mtl4a.tmp", "orphan.keys"] {
        fs::write(dir.join(orphan), "synthetic").unwrap();
    }
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let class = register();
        let device = Owned(send!(class, c"new"; Id));
        let capture = Owned(send!(class, c"new"; Id));
        CAPTURING.store(capture.0.addr(), SeqCst);
        enable_device(device.0);
        let mut start = [0_u64; 10];
        startup(start.as_mut_ptr());
        println!("opened {start:?}");
        assert_eq!(start[0], 100);
        assert_eq!(&start[1..7], &[3, 0, 2, 4, 5, 5]);
        assert_eq!(start[7], 1);
        for orphan in ["prebuilt.tsv", "31.mtl4a.tmp", "orphan.keys"] {
            assert!(!dir.join(orphan).exists());
        }
        for round in 0..4096 {
            exercise(round, capture.0);
            println!("function {}", identity(device.0, round as u32));
        }
        contention();
        objc_autoreleasePoolPop(pool);
    }
}
