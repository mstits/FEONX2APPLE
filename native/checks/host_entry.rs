//! Synthetic executable entry points for the pinned and Rust hosts. The
//! callback table resolves only to local functions or offsets in MEMORY.
#![no_main]
#[cfg(feo_entry_rust)]
#[path = "../host_entry.rs"]
mod host_entry;
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;

use profile::{Game, Pair};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
};

type Text = *const c_char;
type Ptr = *mut c_void;
const BASE: u64 = 9_000_000_000_000_000_000;
const HANDLE: u32 = 0xabcdef00;
const NOFILE: i32 = 8;
const SIZE: usize = 65536;
#[repr(C, align(16))]
struct Window([u8; SIZE]);

static TRIAL: AtomicU32 = AtomicU32::new(0);
static TICK: AtomicU32 = AtomicU32::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(1024);
static HOOKS: u8 = 0; // Opaque identity, never dereferenced.
static mut MEMORY: Window = Window([0; SIZE]);
// SAFETY: Game consists of integers, pointers and arrays of those types.
// The start thread publishes the completed profile before any preload.
static mut GAME: Game = unsafe { std::mem::zeroed() };
#[unsafe(no_mangle)]
static mut g_guest32_base: *mut u8 = (&raw mut MEMORY).cast();
#[unsafe(no_mangle)]
static mut g_is_arm32: i32 = 0;

unsafe extern "C" {
    static g_t0_ns: u64;
    static g_flag: [i32; 6];
    fn setenv(name: Text, value: Text, overwrite: i32) -> i32;
    fn getrlimit(resource: i32, values: *mut [u64; 2]) -> i32;
    fn setrlimit(resource: i32, values: *const [u64; 2]) -> i32;
    fn vasprintf(out: *mut *mut c_char, fmt: Text, args: Ptr) -> i32;
    fn free(p: Ptr);
    #[cfg(not(feo_entry_rust))]
    fn pinned_main(argc: i32, argv: *mut *mut c_char) -> i32;
}

#[cfg(not(feo_entry_rust))]
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_host_main(argc: i32, argv: *mut *mut c_char) -> i32 {
    feo_fdstat_init();
    // SAFETY: Forward Darwin's unmodified process argument vector.
    unsafe { pinned_main(argc, argv) }
}

// On Darwin arm64 the first unnamed argument starts at the incoming SP.
// Forward that va_list to libc before changing the caller's frame.
core::arch::global_asm!(
    ".text",
    ".p2align 2",
    ".globl _dm_log",
    "_dm_log:",
    "mov x1, sp",
    "b {log}",
    log = sym log,
);
unsafe extern "C" fn log(fmt: Text, args: Ptr) {
    let mut line = null_mut();
    // SAFETY: Both hosts pass valid printf arguments on the current stack.
    unsafe {
        assert!(vasprintf(&mut line, fmt, args) >= 0);
        println!("{}", text(line));
        free(line.cast());
        if CStr::from_ptr(fmt).to_bytes().starts_with(b"[dm] FATAL ") {
            // Observe fatal diagnostics without producing crash reports.
            std::process::exit(91);
        }
    }
}
unsafe fn text<'a>(p: Text) -> &'a str {
    assert!(!p.is_null());
    unsafe { CStr::from_ptr(p).to_str().unwrap() }
}
fn trial() -> u32 {
    TRIAL.load(Relaxed)
}
fn limits() -> [u64; 2] {
    let mut result = [0; 2];
    assert_eq!(unsafe { getrlimit(NOFILE, &mut result) }, 0);
    result
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_dirty_init() {}
#[unsafe(no_mangle)]
extern "C" fn feo_regions_init() {}
#[unsafe(no_mangle)]
extern "C" fn feo_fdstat_init() {
    let round = std::env::var("ROUND").unwrap().parse::<u32>().unwrap();
    TRIAL.store(round, Relaxed);
    println!("fdstat {round}");
    let modules = [c"main", c"sub", c"sub1", c"sub11", c"sdk"];
    let builds = [
        (None, c"skip"),
        (Some(c"alpha"), c"sub11 main sdk sub1"),
        (Some(c"beta"), c"sub1 sub11 sub main sdk"),
        (Some(c"0123456789abcdef0123456789abcdef"), c"sdk main"),
        (Some(c"none"), c"sub12"),
    ];
    // SAFETY: Once per fresh process, before the background thread starts.
    // All profile strings remain valid for the entire process.
    unsafe {
        g_is_arm32 = (round & 1) as i32;
        let mut g = GAME;
        g.id = c"fixture-profile".as_ptr();
        g.args = if round & 2 != 0 {
            c"  test   a\tb  xx   "
        } else {
            c""
        }
        .as_ptr();
        g.nmod = modules.len() as i32;
        g.modules[..modules.len()].copy_from_slice(&modules.map(CStr::as_ptr));
        g.nbuilds = builds.len() as i32;
        for (slot, (key, val)) in g.builds.iter_mut().zip(builds) {
            *slot = Pair {
                key: key.map_or(null(), CStr::as_ptr),
                val: val.as_ptr(),
            };
        }
        GAME = g;
        let keys = [
            c"DM_THR",
            c"DM_SVC",
            c"DM_FS",
            c"DM_DBG",
            c"DM_IMPORTS",
            c"DM_BOOTPROF",
            c"DM_FIXED_TIME",
        ];
        for (i, key) in keys.iter().enumerate() {
            if round & (1 << (i + 1)) != 0 {
                let value = if i % 2 == 1 { c"0" } else { c"" };
                assert_eq!(setenv(key.as_ptr(), value.as_ptr(), 1), 0);
            }
        }
        if (256..512).contains(&round) {
            assert_eq!(setenv(c"DM_PRELOAD".as_ptr(), c"".as_ptr(), 1), 0);
        }
        let mut limit = limits();
        limit[0] = 256;
        if round & 4 != 0 {
            limit[1] = 1024;
        }
        assert_eq!(setrlimit(NOFILE, &limit), 0);
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_check_tables() -> i32 {
    println!("tables");
    (trial() % 3) as i32
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_game_init(dir: Text) -> i32 {
    let name = if dir.is_null() {
        "null"
    } else {
        unsafe { text(dir) }
    };
    println!("profile {name}");
    i32::from(trial() != 600)
}
#[unsafe(no_mangle)]
extern "C" fn dm_game_cur() -> *const Game {
    &raw const GAME
}
#[unsafe(no_mangle)]
extern "C" fn dm_game_app_title_id() -> Text {
    c"app-fixture".as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn mtl_pso_prebuild_tool() -> i32 {
    println!("prebuild");
    std::env::var("PSO").map_or(0, |v| v.parse().unwrap())
}
#[unsafe(no_mangle)]
extern "C" fn dm_lan_hooks() -> *const c_void {
    (&raw const HOOKS).cast()
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_set_lan_hooks(p: *const c_void) {
    assert_eq!(p, dm_lan_hooks());
    println!("lan");
}
macro_rules! trace{
    ($($name:ident),* $(,)?)=>{$(
        #[unsafe(no_mangle)]
        extern "C" fn $name(){println!("{}",stringify!($name));}
    )*};
}
trace!(
    dm_sysprof_start,
    crash_install,
    dm_term_install,
    svc_thread_dump,
    dm_exl_fake_rtld,
    dm_cheats_init,
    probe_install,
    hid_keys_init,
    stubs_report,
    dm_ue_malloc_install,
    crash_thread_init,
    dm_fps_state_apply,
    dm_mods_report,
    dm_session_events_start,
    guest_thread_init,
    run_module_inits,
    dm_oodle_job_maybe,
    dm_glslc_serve_maybe,
);
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    BASE + u64::from(TICK.fetch_add(1, Relaxed)) * u64::from(trial() + 1) * 100000
}
#[unsafe(no_mangle)]
extern "C" fn dm_diag_samplers_start() {
    // SAFETY: The host initializes these globals before invoking this hook.
    let (time, [thr, svc, fs, dbg, imports, bootprof]) = unsafe { (g_t0_ns, g_flag) };
    assert!(time <= BASE && BASE - time < 60_000_000_000);
    println!("flags {thr}{svc}{fs}{dbg}{imports}{bootprof}");
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_session_events_init(dir: Text, id: Text, reg: i32) {
    assert!(dir.is_null() && reg == 1);
    let tz = std::env::var("TZ").unwrap_or_else(|_| "-".into());
    println!("session {} {tz} {}", unsafe { text(id) }, limits()[0]);
}
#[unsafe(no_mangle)]
extern "C" fn dm_sh_chain() -> Text {
    c"fixture-chain".as_ptr()
}
#[unsafe(no_mangle)]
extern "C" fn crash_set_dump_hook(hook: extern "C" fn()) {
    assert!(std::ptr::fn_addr_eq(
        hook,
        svc_thread_dump as extern "C" fn()
    ));
    hook();
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_exl_mod_modules(names: *mut Text, n: i32, room: i32) -> i32 {
    assert_eq!(room, 8);
    let extra = (trial() % 9) as i32;
    for i in n..n + extra {
        unsafe {
            names.add(i as usize).write(c"extra".as_ptr());
        }
    }
    n + extra
}
#[unsafe(no_mangle)]
unsafe extern "C" fn load_modules(dir: Text, names: *mut Text, n: i32) {
    unsafe {
        print!("load {} {n}", text(dir));
        for i in 0..n {
            print!(" [{}]", text(*names.add(i as usize)));
        }
    }
    println!();
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_major() -> i32 {
    println!("sdk");
    3
}
#[unsafe(no_mangle)]
extern "C" fn front_run(guest: extern "C" fn()) {
    println!("front");
    guest();
    println!("done");
}
#[unsafe(no_mangle)]
extern "C" fn guest_gate_stack(own: i32) {
    assert_eq!(own, 0);
    println!("stack");
}
#[unsafe(no_mangle)]
extern "C" fn dm_oodle_serve_maybe(late: i32) {
    println!("oodle {late}");
}
#[unsafe(no_mangle)]
extern "C" fn svc_thread_main_init() -> u32 {
    HANDLE + trial()
}

extern "C" fn boot() {
    println!("call");
}
extern "C" fn init(handle: u64, arg: u64) {
    assert_eq!((handle, arg), (u64::from(HANDLE + trial()), 0));
    println!("initialize");
}
extern "C" fn set_count(n: i32) {
    assert!((1..=63).contains(&n));
    COUNT.store(n as usize, Relaxed);
    println!("argc {n}");
}
unsafe extern "C" fn set_args(args: *mut *mut c_char) {
    let count = COUNT.load(Relaxed);
    // SAFETY: The synthetic guest is passed count arguments plus a sentinel.
    unsafe {
        for i in 0..count {
            print!(" [{}]", text(*args.add(i)));
        }
        println!();
        assert!((*args.add(count)).is_null());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: Text) -> Ptr {
    let name = unsafe { text(name) };
    println!("resolve {name}");
    let round = trial();
    if round == 601 && name == "nninitStartup" {
        return null_mut();
    }
    let argc = name.contains("SetHostArgc");
    let argv = name.contains("SetHostArgv");
    if unsafe { g_is_arm32 } != 0 {
        if (argc && round & 8 != 0) || (argv && round & 16 != 0) {
            return null_mut();
        }
        let offset = if argc {
            4
        } else if argv {
            8
        } else if name == "nnosInitialize" {
            12
        } else {
            16
        };
        return unsafe { g_guest32_base.add(offset).cast() };
    }
    if argc {
        set_count as Ptr
    } else if argv {
        set_args as Ptr
    } else if name == "nnosInitialize" {
        init as Ptr
    } else {
        boot as Ptr
    }
}
#[unsafe(no_mangle)]
extern "C" fn arm32_thread_init(top: u32) {
    assert_eq!(top, 0x10400000);
    println!("arm stack");
}
#[unsafe(no_mangle)]
extern "C" fn arm32_alloc_aux(size: usize, align: usize) -> u32 {
    assert!(align.is_power_of_two());
    let offset = NEXT.load(Relaxed).next_multiple_of(align);
    let end = offset.checked_add(size).unwrap();
    assert!(end <= SIZE);
    NEXT.store(end, Relaxed);
    println!("aux {offset} {size} {align}");
    offset as u32
}
fn args32(start: u32) {
    let next = NEXT.load(Relaxed);
    // SAFETY: The simulated guest runs after the loader and all argument
    // writes complete, and only the initialized prefix is inspected.
    let bytes = unsafe { std::slice::from_raw_parts(g_guest32_base, next) };
    for (count, entry) in bytes[start as usize..]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
    {
        let pos = u32::from_ne_bytes(*entry) as usize;
        if pos == 0 {
            println!();
            let expected = COUNT.load(Relaxed);
            if expected != 0 {
                assert_eq!(expected, count);
            }
            return;
        }
        assert!(count < 63 && pos < next);
        let item = CStr::from_bytes_until_nul(&bytes[pos..]).unwrap();
        print!(" [{}]", item.to_str().unwrap());
    }
    panic!("missing argv sentinel");
}
#[unsafe(no_mangle)]
extern "C" fn arm32_call(pc: u32, r0: u32, r1: u32, r2: u32, r3: u32) -> u32 {
    assert_eq!((r1, r2, r3), (0, 0, 0));
    println!("call32 {pc} {r0}");
    match pc {
        4 => set_count(r0 as i32),
        8 => args32(r0),
        12 => init(u64::from(r0), 0),
        _ => (),
    }
    0
}
