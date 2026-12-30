//! Simulated Mach replies shared by the pinned implementation and the Rust
//! sampler. No live task addresses, logs, module images or guest files.
#[path = "../memstat.rs"]
mod native;
use native::*;
use std::{
    collections::HashMap,
    env,
    ffi::{CString, c_char, c_void},
    fs,
    path::Path,
    ptr::{self, null_mut},
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

type Ptr = *mut c_void;
type Text = *const c_char;
unsafe extern "C" {
    fn fopen(path: Text, mode: Text) -> Ptr;
    fn fclose(f: Ptr) -> i32;
    fn ref_dm_memstat_walk_interval(s: Text) -> i32;
    fn ref_dm_memstat_dump_at(s: Text) -> i32;
    fn ref_dm_memstat_should_dump(dump_at: i32, elapsed: f64) -> i32;
    fn ref_dm_memstat_dump_regions(path: Text) -> i32;
    fn ref_dm_memstat_sample(file: Ptr, t: f64, device: Ptr, walk: i32);
    fn ref_dm_vm_census(f: Ptr);
    fn ref_thrcpu_thread(path: Ptr) -> Ptr;
}

const BASE: u64 = 1 << 28;
const STRIDE: u64 = 8 << 30;
static CASE: AtomicU32 = AtomicU32::new(0);
static TICK: AtomicU32 = AtomicU32::new(0);
static RELEASED: AtomicU32 = AtomicU32::new(0);
static PORTS: [u32; 6] = [101, 102, 103, 104, 105, 106];

#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    TICK.fetch_add(1, Relaxed) as u64 * 1_000_000_000
}

#[unsafe(no_mangle)]
static g_nmod: i32 = 2;
#[unsafe(no_mangle)]
static mut g_mod: *const u64 = ptr::null();

#[unsafe(no_mangle)]
unsafe extern "C" fn svc_guest_range(base: *mut *mut u8, size: *mut usize) {
    unsafe {
        *base = BASE as *mut u8;
        *size = STRIDE as usize;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_task_info(_: u32, flavor: i32, out: *mut u32, n: *mut u32) -> i32 {
    let case = CASE.load(Relaxed) as u64;
    assert_eq!(flavor, 22);
    unsafe {
        assert!(*n >= 86);
        ptr::write_bytes(out, 0, *n as usize);
        let values = [
            (48, case << 22),
            (120, (case + 1) << 21),
            (144, case << 24),
            (152, BASE - 2048),
            (160, STRIDE * 65),
            (272, 23 << 20),
            (280, (-3i64 << 20) as u64),
            (336, (512 - case.min(512)) << 21),
        ];
        for (off, value) in values {
            out.add(off / 4).cast::<u64>().write_unaligned(value);
        }
        if case.is_multiple_of(17) {
            *n = 40;
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_vm_region_recurse_64(
    _: u32,
    a: *mut u64,
    sz: *mut u64,
    depth: *mut u32,
    out: *mut u32,
    n: *mut u32,
) -> i32 {
    const TAGS: [u32; 26] = [
        30, 2, 5, 1, 2, 3, 4, 7, 8, 9, 11, 12, 21, 88, 100, 30, 31, 0, 19, 200, 77, 103, 253, 72,
        41, 501,
    ];
    let case = CASE.load(Relaxed);
    let large = case == 999;
    let idx = unsafe { (*a).saturating_sub(BASE).div_ceil(STRIDE) as u32 };
    if idx >= if large { 66000 } else { 64 } {
        return 1;
    }
    unsafe {
        assert!(*n >= 15);
        let words = std::slice::from_raw_parts_mut(out, *n as usize);
        words.fill(0);
        *a = BASE + STRIDE * idx as u64;
        let submap = !large && matches!(idx, 28 | 30 | 31 | 39) && *depth == 0;
        let x = idx.wrapping_mul(0xa9314235).wrapping_add(case * 1337);
        *sz = match idx % 14 {
            1 => 512,
            4 => 32768,
            9 | 10 => 1 << 30,
            _ => (x as u64 % 192 + 1) << 20,
        };
        words[0] = x & 7;
        words[3] = (idx / 9) << 14;
        words[5] = if submap {
            match idx {
                28 => 32,
                39 => 9,
                _ => 35,
            }
        } else {
            TAGS[(idx as usize + case as usize) % TAGS.len()]
        };
        words[6] = x % 512;
        words[8] = x % 221;
        words[9] = x % 202;
        words[10] = x % 65;
        words[11] = (u32::from(!large && idx.is_multiple_of(3)) << 16) | ((x % 16) << 24);
        words[12] = submap as u32;
        words[14] = if large { idx } else { idx / 3 };
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_task_threads(_: u32, out: *mut *const u32, n: *mut u32) -> i32 {
    if CASE.load(Relaxed).is_multiple_of(31) {
        return 1;
    }
    unsafe {
        *out = PORTS.as_ptr();
        *n = PORTS.len() as u32;
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn fixture_mach_port_deallocate(_: u32, port: u32) -> i32 {
    assert!(PORTS.contains(&port));
    RELEASED.fetch_add(1, Relaxed);
    0
}

#[unsafe(no_mangle)]
extern "C" fn fixture_vm_deallocate(_: u32, base: usize, size: usize) -> i32 {
    assert_eq!(base, PORTS.as_ptr() as usize);
    assert_eq!(size, size_of_val(&PORTS));
    assert_eq!(RELEASED.swap(0, Relaxed), PORTS.len() as u32);
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_thread_info(
    port: u32,
    flavor: i32,
    out: *mut u64,
    n: *mut u32,
) -> i32 {
    let case = CASE.load(Relaxed) as u64;
    let tick = TICK.load(Relaxed) as u64;
    unsafe {
        ptr::write_bytes(out.cast::<u32>(), 0, *n as usize);
        if flavor == 5 {
            assert_eq!(*n, 28);
            if port == 105 {
                return 1;
            }
            *out = tick
                * if port == 104 {
                    32
                } else {
                    9000000 + case * (port as u64 + 10000)
                };
            *out.add(1) = 2000000 * tick;
            if port != 103 {
                out.add(6).write(u64::from_le_bytes(*b"Host\0\0\0\0"));
            }
        } else {
            assert_eq!((flavor, *n), (4, 6));
            if port == 106 {
                return 1;
            }
            *out = (case << 36) | port as u64;
        }
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn fixture_pthread_from_mach_thread_np(port: u32) -> Ptr {
    if port == 103 {
        null_mut()
    } else {
        port as usize as Ptr
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn thr_name_of(thread: Ptr, name: *mut c_char, capacity: usize) -> i32 {
    if thread as usize != 101 {
        return 0;
    }
    assert!(capacity > 5);
    unsafe {
        ptr::copy_nonoverlapping(c"Guest".as_ptr(), name, 6);
    }
    1
}

fn path(path: &Path) -> CString {
    CString::new(path.as_os_str().as_encoded_bytes()).unwrap()
}

fn output(file: &Path, write: impl FnOnce(Ptr)) -> String {
    unsafe {
        let f = fopen(path(file).as_ptr(), c"w".as_ptr());
        assert!(!f.is_null());
        write(f);
        assert_eq!(fclose(f), 0);
    }
    fs::read_to_string(file).unwrap()
}

fn main() {
    let root = env::args_os().nth(1).unwrap();
    let file = Path::new(&root).join("sample.tsv");
    let name = path(&file);
    let mut modules = [0u64; 2 * 327];
    for i in 0..2 {
        modules[i * 327 + 3] = BASE + STRIDE * (i as u64 + 1);
        modules[i * 327 + 4] = STRIDE;
    }
    unsafe {
        g_mod = modules.as_ptr();
    }
    for case in 1..=200 {
        CASE.store(case, Relaxed);
        let t = case as f64 + 0.5;
        unsafe {
            for text in [
                case.to_string(),
                format!("0{case}"),
                format!("-{case}"),
                format!("{case} "),
                format!("{case}0000000000"),
            ] {
                let s = CString::new(text).unwrap();
                assert_eq!(
                    dm_memstat_dump_at(s.as_ptr()),
                    ref_dm_memstat_dump_at(s.as_ptr())
                );
                assert_eq!(
                    dm_memstat_walk_interval(s.as_ptr()),
                    ref_dm_memstat_walk_interval(s.as_ptr())
                );
            }
            for elapsed in [t - 1.00001, t - 1., t] {
                assert_eq!(
                    dm_memstat_should_dump(case as i32, elapsed),
                    ref_dm_memstat_should_dump(case as i32, elapsed)
                );
            }
            let reference = output(&file, |f| {
                ref_dm_memstat_sample(f, t, null_mut(), 1);
                ref_dm_memstat_sample(f, t + 1., null_mut(), 0);
                ref_dm_vm_census(f);
            });
            let ours = output(&file, |f| {
                dm_memstat_sample(f, t, null_mut(), 1);
                dm_memstat_sample(f, t + 1., null_mut(), 0);
                dm_vm_census(f);
            });
            assert_eq!(ours, reference, "census and samples case {case}");
            assert_eq!(ref_dm_memstat_dump_regions(name.as_ptr()), 1);
            let reference = fs::read_to_string(&file).unwrap();
            assert_eq!(dm_memstat_dump_regions(name.as_ptr()), 1);
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                reference,
                "dump case {case}"
            );
            TICK.store(0, Relaxed);
            ref_thrcpu_thread(name.as_ptr().cast_mut().cast());
            let reference = fs::read_to_string(&file).unwrap();
            let ours = output(&file, |f| {
                let mut history = HashMap::new();
                for t in 1..=3 {
                    TICK.store(t + 1, Relaxed);
                    cpu_sample(f, &mut history, t as f64, 1.);
                }
            });
            assert_eq!(
                ours,
                reference.split_once('\n').unwrap().1,
                "thread CPU case {case}"
            );
        }
    }
    // A walk with more than 65,536 distinct objects must terminate.
    CASE.store(999, Relaxed);
    let row = output(&file, |f| unsafe {
        dm_memstat_sample(f, 0., null_mut(), 1)
    });
    assert_eq!(row.split('\t').count(), 17);
    println!(
        "memstat: 200 paired VM walks, cached rows, dumps, crash censuses and CPU histories + 66,000-object walk passed"
    );
}
