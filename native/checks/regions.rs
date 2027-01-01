// SPDX-License-Identifier: MIT
//! Feed the pinned observers and their Rust replacements identical synthetic
//! register frames and bitmaps. No guest memory or executable is needed.
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;
#[path = "../regions.rs"]
mod regions;

use profile::Game;
use std::{
    ffi::{CStr, c_char, c_void},
    fs,
    io::{self, Write},
    ptr::null_mut,
    sync::{
        Mutex,
        atomic::{AtomicI32, AtomicU64, Ordering::SeqCst},
    },
};

type Observer = unsafe extern "C" fn(*mut u64, i32);
type Registers = [u64; 100];
const ASK: usize = 22;
const GOT: usize = 23;
const FREE: usize = 24;
const STDALLOC: usize = 25;
const UE: usize = 26;
const POOLS: usize = 27;
const PAGES: usize = 28;
const MONOLITH: usize = 29;
const RE: usize = 30;
const MAX: usize = 31;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const BASE: u64 = 1 << 40;

static OBS: Mutex<[[Option<Observer>; MAX]; 2]> = Mutex::new([[None; MAX]; 2]);
// All profile fields are integers and nullable pointers. Only the main
// thread writes these globals, between trials after joining the worker.
static mut GAME: Game = unsafe { std::mem::zeroed() };

#[repr(C)]
struct Module {
    name: [u8; 16],
    dir: usize,
    base: usize,
    tail: [u8; 2584],
}
const _: () = assert!(std::mem::offset_of!(Module, base) == 24 && size_of::<Module>() == 2616);

unsafe extern "C" {
    static mut g_alias: *mut u8;
    static mut g_alias_cap: usize;
    static mut g_alias_bits: *mut u64;
    static mut g_alias_exposed: *mut u64;
    static g_mem_ready: AtomicI32;
    static g_gf_stop: AtomicI32;
    static g_monolith_calls: AtomicI32;
    static g_monolith_reserved: AtomicU64;
    static g_snowdrop_large_pages: AtomicU64;
    static g_re_va_size: AtomicU64;
    static g_re_gpu_cap: AtomicU64;
    fn region_table_clear();
    fn regions_thread(path: *mut c_void) -> *mut c_void;
    fn getpagesize() -> i32;
    fn vprintf(fmt: *const c_char, args: *mut c_void) -> i32;
    fn putchar(c: i32) -> i32;
    fn fflush(stream: *mut c_void) -> i32;
}

// Darwin arm64 passes variadic arguments on the stack. Pass the incoming
// stack pointer to vprintf as a va_list without changing the caller's frame.
core::arch::global_asm!(
    ".globl _dm_log", "_dm_log:", "mov x1, sp", "b {log}", log = sym log_message
);
unsafe extern "C" fn log_message(fmt: *const c_char, args: *mut c_void) {
    unsafe {
        vprintf(fmt, args);
        putchar(10);
        fflush(null_mut());
        if CStr::from_ptr(fmt).to_bytes().starts_with(b"[dm] FATAL ") {
            std::process::exit(91);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn module_of(address: *const c_void) -> *mut c_void {
    static SDK: Module = Module {
        name: *b"sdk\0\0\0\0\0\0\0\0\0\0\0\0\0",
        dir: 0,
        base: 0x100000,
        tail: [0; 2584],
    };
    static MAIN: Module = Module {
        name: *b"main\0\0\0\0\0\0\0\0\0\0\0\0",
        dir: 0,
        base: 0x200000,
        tail: [0; 2584],
    };
    match address.addr() >> 20 {
        1 => (&raw const SDK).cast_mut().cast(),
        2 => (&raw const MAIN).cast_mut().cast(),
        _ => null_mut(),
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_game_cur() -> *const Game {
    &raw const GAME
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_ounce() -> i32 {
    panic!("unexpected memory initialization")
}
#[unsafe(no_mangle)]
extern "C" fn finish_snapshot(sec: u32) -> u32 {
    assert_eq!(sec, 2);
    unsafe { g_gf_stop.store(1, SeqCst) };
    0
}
#[unsafe(no_mangle)]
extern "C" fn gate_obs_set(id: i32, callback: Option<Observer>) {
    let id = id as usize;
    assert!((ASK..MAX).contains(&id) && callback.is_some());
    // The pin's constructor runs before explicit Rust initialization.
    let mut table = OBS.lock().unwrap();
    let side = usize::from(table[0][id].is_some());
    assert!(table[side][id].is_none());
    table[side][id] = callback;
}

mod svc {
    use super::*;
    unsafe extern "C" {
        pub(super) fn svc_alias_range(base: *mut *mut u8, size: *mut usize);
    }
    pub(super) fn mem_init() {
        assert_eq!(unsafe { g_mem_ready.load(SeqCst) }, 1);
    }
    pub(super) fn bg_sleep(sec: u32) -> bool {
        assert!(matches!(sec, 0 | 2));
        sec == 2
    }
    pub(super) fn with_alias<T>(f: impl FnOnce(usize, usize, &[u64], &[u64]) -> T) -> T {
        let (mut base, mut size) = (null_mut(), 0);
        // The bitmaps stay allocated and unchanged throughout each snapshot.
        unsafe {
            svc_alias_range(&mut base, &mut size);
            let bits = |ptr: *const u64, page: usize| {
                if ptr.is_null() {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(ptr, (size / page).div_ceil(64))
                }
            };
            f(
                base.addr(),
                size,
                bits(g_alias_bits, 4096),
                bits(g_alias_exposed, getpagesize() as usize),
            )
        }
    }
}

struct Driver {
    native: bool,
    callbacks: [Option<Observer>; MAX],
}
impl Driver {
    fn call(&self, id: usize, regs: &mut Registers, arg: i32) {
        // Each callback receives a complete register image. Referenced
        // stack frames and object storage remain live until it returns.
        unsafe { self.callbacks[id].unwrap()(regs.as_mut_ptr(), arg) }
    }

    fn reset(&self) {
        if self.native {
            regions::region_table_clear();
        } else {
            unsafe {
                region_table_clear();
                g_monolith_calls.store(0, SeqCst);
                g_monolith_reserved.store(0, SeqCst);
                g_snowdrop_large_pages.store((4 * GIB) >> 16, SeqCst);
                g_re_va_size.store(0, SeqCst);
                g_re_gpu_cap.store(0, SeqCst);
            }
        }
    }
    fn dump(&self, path: &CStr) {
        unsafe {
            g_gf_stop.store(0, SeqCst);
        }
        if self.native {
            regions::regions_thread(path.to_str().unwrap().into());
        } else {
            unsafe {
                regions_thread(path.as_ptr().cast_mut().cast());
            }
        }
    }
    fn snapshot(&self) {
        self.dump(c"regions.tsv");
        let bytes = fs::read("regions.tsv").unwrap();
        assert!(
            !std::path::Path::new("regions.tsv.partial")
                .try_exists()
                .unwrap()
        );
        io::stdout().write_all(&bytes).unwrap();
        fs::remove_file("regions.tsv").unwrap();
    }
    fn worker(&self) -> u64 {
        let saved = [0u64, 0x201234];
        let mut r = [0; 100];
        r[2] = 32768;
        r[99] = saved.as_ptr() as u64;
        self.call(RE, &mut r, 10 | 32);
        let answer = r[10];
        self.call(ASK, &mut r, 0);
        r[3] = BASE + 65536;
        self.call(GOT, &mut r, 3);
        answer
    }
}

#[repr(C, align(16))]
struct Frames([[u64; 2]; 34]);

fn trial(driver: &Driver, seed: u64, mapped: &mut [u64], exposed: &mut [u64]) {
    let caps = [
        256 * MIB,
        318 * MIB,
        350 * MIB,
        4480 * MIB,
        4544 * MIB,
        4576 * MIB,
        8 * GIB,
        12 * GIB + 318 * MIB,
        16 * GIB,
        24 * GIB,
        34 * GIB,
        41 * GIB + 318 * MIB,
        48 * GIB,
        64 * GIB,
        120 * GIB + 318 * MIB,
        128 * GIB,
    ];
    let pools = [0, 0xcd500000, 9 * GIB, 12 * GIB, 16 * GIB, 24 * GIB];
    let keep = [
        None,
        Some(""),
        Some("0"),
        Some("1"),
        Some("test"),
        Some("0"),
    ];
    let index = seed as usize;
    let cap = caps[index % caps.len()];
    // The previous scoped worker has joined. No concurrent readers of
    // the environment, profile or bitmap pointers exist while we set up.
    unsafe {
        match keep[index % 6] {
            Some(value) => std::env::set_var("DM_KEEP_ALIAS_CUTS", value),
            None => std::env::remove_var("DM_KEEP_ALIAS_CUTS"),
        }
        g_alias = BASE as *mut u8;
        g_alias_cap = cap as usize;
        g_mem_ready.store(1, SeqCst);
        GAME = Game {
            app_pool: pools[(index / 6) % 6],
            snowdrop_large: (2048 + seed) * MIB,
            snowdrop_64k: (1280 - seed) * MIB,
            snowdrop_512k: (512 + seed / 2) * MIB,
            stdalloc_cap: if seed.is_multiple_of(3) {
                (seed + 1) * 128 * MIB
            } else {
                0
            },
            ..std::mem::zeroed()
        };
    }
    println!("trial {seed}");
    for w in 0..64 {
        let v = (w as u64 + 1)
            .wrapping_mul(0x9372f3cd012abcdf)
            .wrapping_add(seed);
        mapped[w] = if seed.is_multiple_of(5) { u64::MAX } else { v };
        exposed[w] = if seed.is_multiple_of(7) {
            0
        } else {
            v ^ (v << 5)
        };
    }
    if seed == 255 {
        // A sparse 62 GiB reservation includes a high exposed page.
        mapped[(61 * GIB / 4096 / 64) as usize] = u64::MAX;
        exposed[(61 * GIB / unsafe { getpagesize() } as u64 / 64) as usize] = 1 << 63;
    }
    unsafe {
        g_alias_exposed = if seed == 7 {
            null_mut()
        } else {
            exposed.as_mut_ptr()
        };
        g_alias_bits = if seed == 8 {
            null_mut()
        } else {
            mapped.as_mut_ptr()
        };
    }
    // Unaligned offsets, word boundaries, a clipped end, and a caller
    // that can be outside the SDK or at an unreadable stack frame.
    let mut frames = Frames([[0; 2]; 34]);
    for i in 0..33 {
        frames.0[i] = [
            frames.0[i + 1].as_ptr() as u64,
            0x100000 + 8 * i as u64 + seed,
        ];
    }
    frames.0[index % 34][1] = if seed.is_multiple_of(3) {
        seed
    } else {
        0x200000 + 4 * seed
    };
    let fp = frames.0[1].as_ptr() as u64;
    let caller = match seed % 9 {
        1 => 3,
        2 => 16,
        _ => fp,
    };
    let mut r = [0; 100];
    r[99] = frames.0.as_ptr() as u64;
    r[29] = caller;
    driver.call(PAGES, &mut r, 0);
    println!("initial pages {}", r[5]);
    for _ in 0..2 {
        driver.call(MONOLITH, &mut r, (seed % 5) as i32 - 1);
    }
    println!("no reports {}", r[0]);
    let re = match index % 29 {
        18 => 17,
        n => n,
    };
    r[2] = 1234 + seed;
    driver.call(ASK, &mut r, 0);
    // Interleave two pending requests and race to read the RE budgets.
    let answer = std::thread::scope(|scope| {
        let worker = scope.spawn(|| driver.worker());
        driver.call(RE, &mut r, (re | ((index & 1) << 5)) as i32);
        worker.join().unwrap()
    });
    println!("early budget {} {answer}", r[re]);
    r[3] = BASE + 0x1010;
    driver.call(GOT, &mut r, 3);

    let mut offset = [
        0,
        seed * 123,
        63 * 4096 + seed,
        63 * 16384,
        12 * MIB + seed,
        if seed.is_multiple_of(5) {
            cap - (seed + 1) * 4096
        } else {
            (seed % 91 + 40) * MIB
        },
        cap,
        u64::MAX,
    ];
    let mut sizes = [
        0,
        4096 * (seed + 1),
        4096,
        65536,
        if seed.is_multiple_of(8) {
            320 * MIB
        } else {
            3 * MIB
        },
        2 * MIB,
        4 * MIB,
        5 * MIB,
    ];
    if seed == 255 {
        offset[4] = 0;
        sizes[4] = 62 * GIB;
    }
    let count = if seed == 12 { 300 } else { 8 };
    let reg = index % 31;
    for i in 0..count {
        r[2] = if i < 8 { sizes[i] } else { i as u64 * 777 };
        r[29] = caller;
        driver.call(ASK, &mut r, 0);
        r[reg] = BASE.wrapping_add(if i < 8 { offset[i] } else { i as u64 * 2222 });
        driver.call(GOT, &mut r, reg as i32);
    }
    driver.call(GOT, &mut r, 31);
    driver.call(GOT, &mut r, -1);
    driver.call(RE, &mut r, (re | (((index & 1) ^ 1) << 5)) as i32);
    println!("late budget {}", r[re]);
    r[1] = BASE + offset[index % 5];
    driver.call(FREE, &mut r, 0);
    r[1] = BASE - 1;
    driver.call(FREE, &mut r, 0);
    driver.snapshot();
    r[29] = fp;
    r[1] = u64::from(seed.is_multiple_of(11));
    r[2] = (seed + 1) * GIB;
    driver.call(STDALLOC, &mut r, 0);
    println!("standard {}", r[2]);
    r[1] = 0;
    let ue = index % 32;
    r[ue] = 62 * GIB;
    driver.call(UE, &mut r, ue as i32);
    println!("ue {} {}", r[ue], r[1]);
    driver.call(MONOLITH, &mut r, (seed % 4 + 1) as i32);
    println!("reports {}", r[0]);

    let mut object = [0u64; 64];
    let (field, xs, xb) = (index % 60, 19 + index % 10, 19 + (index + 3) % 10);
    object[field..field + 3].fill(4 * GIB);
    if seed % 7 == 2 {
        object[field + index % 3] += seed;
    }
    r[xs] = object.as_mut_ptr() as u64;
    driver.call(POOLS, &mut r, (xs | (xb << 5) | (field << 10)) as i32);
    driver.call(PAGES, &mut r, 0);
    println!(
        "snow {} {} {} {} {} {}",
        r[0],
        r[xb],
        r[5],
        object[field],
        object[field + 1],
        object[field + 2]
    );
    driver.reset();
    if seed % 32 == 1 {
        driver.snapshot();
    }
    if seed == 255 {
        driver.dump(c"missing/snapshot");
        assert!(
            !std::path::Path::new("missing/snapshot")
                .try_exists()
                .unwrap()
        );
    }
    driver.reset();
}

// Verify the pinned header's actual offsets and gate IDs before any
// observer can receive a synthetic module or a register image.
fn check_abi() {
    let headers = fs::read_to_string("headers").unwrap();
    for (name, id) in [
        ("REGION_ASK", ASK),
        ("REGION_GOT", GOT),
        ("REGION_FREE", FREE),
        ("STDALLOC_INIT", STDALLOC),
        ("UE_REGION", UE),
        ("SNOWDROP_POOLS", POOLS),
        ("SNOWDROP_PAGES", PAGES),
        ("MONOLITH_REGION", MONOLITH),
        ("RE_ENGINE_REGION", RE),
        ("MAX", MAX),
    ] {
        let (_, value) = headers.split_once(&format!("OBS_{name} = ")).unwrap();
        let value = value.split([',', '}']).next().unwrap().trim();
        assert_eq!(value.parse::<usize>().unwrap(), id, "{name}");
    }
    let layouts = fs::read_to_string("layout").unwrap();
    let module = layouts
        .split("\n\n")
        .find(|layout| layout.contains("struct arm32_mod_desc arm32_desc"))
        .unwrap();
    assert!(module.contains("[sizeof=2616, align=8]"));
    for (field, offset) in [("name", 0), ("base", 24)] {
        let line = module
            .lines()
            .find(|line| line.split_whitespace().last() == Some(field))
            .unwrap();
        assert_eq!(line.split_once('|').unwrap().0.trim(), offset.to_string());
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let side = args.next().unwrap();
    if side == "abi" {
        return check_abi();
    }
    let native = match side.as_str() {
        "0" => false,
        "1" => true,
        _ => panic!("bad side"),
    };
    let fault = args.next().unwrap().parse::<u32>().unwrap();
    regions::feo_regions_init();
    let obs = *OBS.lock().unwrap();
    for (pin, port) in obs[0][ASK..].iter().zip(&obs[1][ASK..]) {
        assert!(!std::ptr::fn_addr_eq(pin.unwrap(), port.unwrap()));
    }
    let driver = Driver {
        native,
        callbacks: obs[native as usize],
    };
    let mut regs = [0; 100];
    match fault {
        1 => driver.call(POOLS, &mut regs, 18 | (19 << 5)),
        2 => driver.call(POOLS, &mut regs, 20 | (29 << 5)),
        3 => driver.call(RE, &mut regs, 18),
        4 => driver.call(RE, &mut regs, 63),
        0 => {
            let words = (128 * GIB / 4096 / 64) as usize;
            let mut mapped = vec![0; words];
            let mut exposed = vec![0; words];
            for seed in 0..256 {
                trial(&driver, seed, &mut mapped, &mut exposed);
            }
            return;
        }
        _ => panic!("bad fault number"),
    }
    panic!("invalid gate did not report fatal error");
}
