// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Mac executable startup and SDK bootstrap, derived from dm/host/main.c.
//! The host starts once per process. The front end owns the main thread
//! while the guest runs on the thread it supplies to guest_main.
use crate::profile::Game;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    mem::transmute,
    ptr::{null, null_mut},
    sync::{Mutex, OnceLock},
    thread::{Builder, JoinHandle},
};

type Text = *const c_char;
type Ptr = *mut c_void;
type CFRef = *const c_void;

unsafe extern "C" {
    fn feo_fdstat_init();
    fn feo_nvn_dirty_init();
    fn feo_regions_init();
    fn dm_check_tables() -> i32;
    fn dm_game_init(dir: Text) -> i32;
    fn dm_game_cur() -> *const Game;
    fn dm_game_app_title_id() -> Text;
    fn mtl_pso_prebuild_tool() -> i32;
    fn dm_log(format: Text, ...);
    fn dm_lan_hooks() -> CFRef;
    fn dm_net_set_lan_hooks(hooks: CFRef);
    fn now_ns() -> u64;
    fn dm_diag_samplers_start();
    fn dm_sysprof_start();
    fn dm_session_events_init(base: Text, fallback: Text, register: i32);
    fn crash_install();
    fn dm_sh_chain() -> Text;
    fn dm_term_install();
    fn crash_set_dump_hook(hook: unsafe extern "C" fn());
    fn svc_thread_dump();
    fn dm_exl_mod_modules(names: *mut Text, n: i32, room: i32) -> i32;
    fn load_modules(dir: Text, names: *mut Text, n: i32);
    fn dm_exl_fake_rtld();
    fn dm_cheats_init();
    fn dm_sdk_major() -> i32;
    fn probe_install();
    fn hid_keys_init();
    fn stubs_report();
    fn dm_ue_malloc_install();
    fn crash_thread_init();
    fn dm_fps_state_apply();
    fn dm_mods_report();
    fn dm_session_events_start();
    fn front_run(guest: extern "C" fn());
    fn guest_thread_init();
    fn guest_gate_stack(own_stack: i32);
    fn dm_oodle_serve_maybe(late: i32);
    fn svc_thread_main_init() -> u32;
    fn guest_sym(name: Text) -> Ptr;
    fn run_module_inits();
    fn dm_oodle_job_maybe();
    fn dm_glslc_serve_maybe();
    static mut g_is_arm32: i32;
    static mut g_guest32_base: *mut u8;
    fn arm32_thread_init(top: u32);
    fn arm32_alloc_aux(size: usize, align: usize) -> u32;
    fn arm32_call(addr: u32, r0: u32, r1: u32, r2: u32, r3: u32) -> u32;

    fn getenv(key: Text) -> *mut c_char;
    fn setenv(key: Text, value: Text, overwrite: i32) -> i32;
    fn getrlimit(resource: i32, limits: *mut [u64; 2]) -> i32;
    fn setrlimit(resource: i32, limits: *const [u64; 2]) -> i32;
    fn gettimeofday(tv: *mut Timeval, tz: Ptr) -> i32;
    fn sysctl(mib: *mut i32, count: u32, out: Ptr, len: *mut usize, new: Ptr, size: usize) -> i32;
    fn snprintf(out: *mut c_char, cap: usize, format: Text, ...) -> i32;
    fn fopen(path: Text, mode: Text) -> Ptr;
    fn fgets(line: *mut c_char, size: i32, file: Ptr) -> *mut c_char;
    fn fclose(file: Ptr) -> i32;
    fn sscanf(line: Text, format: Text, ...) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFBundleGetMainBundle() -> CFRef;
    fn CFBundleGetValueForInfoDictionaryKey(bundle: CFRef, key: CFRef) -> CFRef;
    fn CFStringCreateWithCString(allocator: CFRef, bytes: Text, encoding: u32) -> CFRef;
    fn CFGetTypeID(value: CFRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetCString(value: CFRef, buf: *mut c_char, len: isize, encoding: u32) -> u8;
    fn CFRelease(value: CFRef);
}

// Shared dm.h globals. Only the loading thread writes, before the samplers,
// service threads and front end start.
#[unsafe(no_mangle)]
static mut g_flag: [i32; 6] = [0; 6];
#[unsafe(no_mangle)]
static mut g_t0_ns: u64 = 0;

fn present(key: &CStr) -> bool {
    !unsafe { getenv(key.as_ptr()) }.is_null()
}

#[cold]
fn fatal(message: &CStr) -> ! {
    unsafe { dm_log(c"[dm] FATAL %s".as_ptr(), message.as_ptr()) };
    std::process::abort()
}

const USAGE: &CStr = c"usage: dmhost <dir> [mod...] [-- game arguments...]";
fn init(args: &[CString]) {
    if unsafe { dm_game_init(args.get(1).map_or(null(), |s| s.as_ptr())) } == 0 {
        fatal(c"missing or invalid game_profile.tsv (set DM_GAME_PROFILE or place game_profile.tsv beside dmhost or the rewritten modules)");
    }
}

#[repr(C)]
#[derive(Default)]
struct Timeval {
    sec: i64,
    usec: i32,
}

// Darwin arm64 kinfo_proc begins with kp_proc.p_starttime. Translate the
// wall-clock process age to the host's monotonic boot timeline.
fn process_start() -> u64 {
    let mut mib = [1, 14, 1, std::process::id() as i32]; // CTL_KERN, KERN_PROC, KERN_PROC_PID
    let mut info = [0u64; 81];
    let mut len = size_of_val(&info);
    let mut wall = Timeval::default();
    let mono = unsafe { now_ns() };
    // SAFETY: the aligned buffer holds the entire 648-byte record, and the
    // start time is read only after the kernel returned that field.
    unsafe {
        if gettimeofday(&mut wall, null_mut()) != 0
            || sysctl(
                mib.as_mut_ptr(),
                4,
                info.as_mut_ptr().cast(),
                &mut len,
                null_mut(),
                0,
            ) != 0
            || len < size_of::<Timeval>()
        {
            return mono;
        }
        let start = &*info.as_ptr().cast::<Timeval>();
        let age = (wall.sec - start.sec) * 1_000_000_000 + i64::from(wall.usec - start.usec) * 1000;
        mono.wrapping_sub(age.max(0) as u64)
    }
}

fn configure_process() {
    const NOFILE: i32 = 8;
    let mut limits = [0; 2];
    unsafe {
        if present(c"DM_FIXED_TIME") {
            setenv(c"TZ".as_ptr(), c"UTC".as_ptr(), 1);
        }
        if getrlimit(NOFILE, &mut limits) == 0 && limits[0] < 4096 {
            let previous = limits[0];
            limits[0] = limits[1].min(4096);
            if setrlimit(NOFILE, &limits) != 0 {
                dm_log(
                    c"[dm] open file limit %llu could not be raised".as_ptr(),
                    previous,
                );
            }
        }
    }
}

fn log_build(game: &Game) {
    const UTF8: u32 = 0x0800_0100;
    let mut buf = [0; 64];
    let mut commit = c"not recorded".as_ptr();
    // SAFETY: the main bundle owns its values. We only own the lookup key.
    unsafe {
        let bundle = CFBundleGetMainBundle();
        if !bundle.is_null() {
            let key = CFStringCreateWithCString(null(), c"DMCommit".as_ptr(), UTF8);
            if !key.is_null() {
                let value = CFBundleGetValueForInfoDictionaryKey(bundle, key);
                CFRelease(key);
                if !value.is_null()
                    && CFGetTypeID(value) == CFStringGetTypeID()
                    && CFStringGetCString(value, buf.as_mut_ptr(), buf.len() as isize, UTF8) != 0
                {
                    commit = buf.as_ptr();
                }
            }
        }
        dm_log(
            c"[dm] build: commit %s, shader chain %s, profile %s".as_ptr(),
            commit,
            dm_sh_chain(),
            game.id,
        );
    }
}

// Keep the pinned reader's line and path limits and its whitespace handling.
fn build_id(dir: &CStr) -> [c_char; 33] {
    let mut path = [0; 1024];
    let mut line = [0; 256];
    let mut id = [0; 33];
    unsafe {
        snprintf(
            path.as_mut_ptr(),
            path.len(),
            c"%s/main.fixups.tsv".as_ptr(),
            dir.as_ptr(),
        );
        let file = fopen(path.as_ptr(), c"r".as_ptr());
        if !file.is_null() {
            while !fgets(line.as_mut_ptr(), line.len() as i32, file).is_null() {
                if sscanf(line.as_ptr(), c"# BUILD_ID %32s".as_ptr(), id.as_mut_ptr()) == 1 {
                    break;
                }
            }
            fclose(file);
        }
    }
    id
}

fn profile_modules(game: &Game, dir: &CStr) -> Vec<Text> {
    let id = build_id(dir);
    let modules = &game.modules[..game.nmod as usize];
    // SAFETY: the loaded profile owns all names through host teardown.
    unsafe {
        let build = CStr::from_ptr(id.as_ptr());
        if !build.is_empty() {
            for pair in &game.builds[..game.nbuilds as usize] {
                if pair.key.is_null() || CStr::from_ptr(pair.key) != build {
                    continue;
                }
                let row = CStr::from_ptr(pair.val).to_bytes();
                let names: Vec<_> = modules
                    .iter()
                    .copied()
                    .filter(|&m| {
                        let name = CStr::from_ptr(m).to_bytes();
                        row.split(|&b| b == b' ').any(|field| field == name)
                    })
                    .collect();
                if names.len() < modules.len() {
                    dm_log(
                        c"[dm] modules of main's build %.16s: %s (the profile lists %d)".as_ptr(),
                        id.as_ptr(),
                        pair.val,
                        game.nmod,
                    );
                }
                return names;
            }
        }
    }
    modules.to_vec()
}

// The SDK retains and can mutate this vector. Give every entry process
// lifetime, including strings from the transient preload argument snapshot.
static mut ARGV: [*mut c_char; 64] = [null_mut(); 64];
static mut ARGC: u32 = 0;

fn load(game: &Game, dir: &CStr, args: &[CString]) {
    let end = args
        .iter()
        .position(|s| s.as_c_str() == c"--")
        .unwrap_or(args.len());
    let mut guest = vec![c"game".to_owned()];
    if end < args.len() {
        guest.extend(args[end + 1..].iter().take(62).cloned());
    } else {
        let defaults = unsafe { CStr::from_ptr(game.args) };
        if !defaults.is_empty() {
            guest.extend(
                defaults
                    .to_bytes()
                    .split(|&b| b == b' ')
                    .filter(|s| !s.is_empty())
                    .take(62)
                    .map(|s| CString::new(s).unwrap()),
            );
            unsafe {
                dm_log(
                    c"[dm] game arguments from the game profile: %s".as_ptr(),
                    game.args,
                )
            };
        }
    }
    // SAFETY: only preload writes before front_run. ARGV[63] stays null.
    unsafe {
        ARGC = guest.len() as u32;
        for (i, s) in guest.into_iter().enumerate() {
            ARGV[i] = s.into_raw();
        }
    }
    let mut names = if end == 0 {
        profile_modules(game, dir)
    } else {
        args[..end].iter().map(|s| s.as_ptr()).collect()
    };
    let count = names.len() as i32;
    names.resize(names.len() + 8, null());
    // SAFETY: the loader copies the names synchronously. The mod hook may
    // insert up to eight extra names before the SDK.
    unsafe {
        let n = dm_exl_mod_modules(names.as_mut_ptr(), count, 8);
        load_modules(dir.as_ptr(), names.as_mut_ptr(), n);
    }
}

fn preload(args: &[CString]) {
    init(args);
    // SAFETY: one thread performs all of host loading. The bridge callbacks
    // and current profile live until the application exits.
    unsafe {
        dm_net_set_lan_hooks(dm_lan_hooks());
        g_t0_ns = process_start();
        g_flag = [
            c"DM_THR",
            c"DM_SVC",
            c"DM_FS",
            c"DM_DBG",
            c"DM_IMPORTS",
            c"DM_BOOTPROF",
        ]
        .map(|key| i32::from(present(key)));
        dm_diag_samplers_start();
        dm_sysprof_start();
        let Some(dir) = args.get(1) else { fatal(USAGE) };
        configure_process();
        dm_session_events_init(null(), dm_game_app_title_id(), 1);
        crash_install();
        let game = &*dm_game_cur();
        log_build(game);
        dm_term_install();
        crash_set_dump_hook(svc_thread_dump);
        feo_regions_init();
        load(game, dir, &args[2..]);
        dm_exl_fake_rtld();
        dm_cheats_init();
        dm_sdk_major();
        let start = now_ns();
        probe_install();
        hid_keys_init();
        let keys = now_ns();
        stubs_report();
        if g_flag[5] != 0 {
            dm_log(
                c"[dm] ① breakdown (after loading): probes / keys %.1f ms, stub report %.1f ms"
                    .as_ptr(),
                keys.wrapping_sub(start) as f64 / 1e6,
                now_ns().wrapping_sub(keys) as f64 / 1e6,
            );
        }
        dm_ue_malloc_install();
    }
}

fn required(name: &CStr) -> Ptr {
    let entry = unsafe { guest_sym(name.as_ptr()) };
    if entry.is_null() {
        unsafe { dm_log(c"[dm] FATAL missing symbol %s".as_ptr(), name.as_ptr()) };
        std::process::abort();
    }
    entry
}

fn arm32_args(count: u32) -> u32 {
    // SAFETY: the loader mapped the ARM32 address window. arm32_alloc_aux
    // reserves disjoint aligned offsets in it or terminates on exhaustion.
    unsafe {
        arm32_thread_init(0x1040_0000); // ARM32_STACK_START + 4 MiB
        let base = g_guest32_base;
        let argv = arm32_alloc_aux((count as usize + 1) * 4, 16);
        let out = base.add(argv as usize).cast::<u32>();
        let args =
            std::slice::from_raw_parts((&raw const ARGV).cast::<*mut c_char>(), count as usize);
        for (i, &arg) in args.iter().enumerate() {
            let bytes = CStr::from_ptr(arg).to_bytes_with_nul();
            let off = arm32_alloc_aux(bytes.len(), 8);
            base.add(off as usize)
                .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            out.add(i).write(off);
        }
        out.add(count as usize).write(0);
        argv
    }
}

const SET_ARGC: &CStr = c"_ZN2nn2os11SetHostArgcEi";
const SET_ARGV: &CStr = c"_ZN2nn2os11SetHostArgvEPPc";

fn start_arm32(handle: u32, count: u32) {
    let argv = arm32_args(count);
    // SAFETY: guest_sym returns host addresses in the mapped guest window.
    // The ARM32 entry trampoline receives offsets and four guest registers.
    unsafe {
        let call = |name, r0| {
            let offset = required(name).addr().wrapping_sub(g_guest32_base.addr());
            arm32_call(offset as u32, r0, 0, 0, 0);
        };
        call(c"_init_libc0", 0);
        dm_log(c"[dm] >>> nnosInitialize (arm32)".as_ptr());
        call(c"nnosInitialize", handle);
        call(c"_init_libc1", 0);
        dm_log(c"[dm] >>> nninitInitializeSdkModule (arm32)".as_ptr());
        call(c"nninitInitializeSdkModule", 0);
        for (name, arg) in [(SET_ARGC, count), (SET_ARGV, argv)] {
            if !guest_sym(name.as_ptr()).is_null() {
                call(name, arg);
            }
        }
        dm_log(c"[dm] >>> nninitStartup (arm32)".as_ptr());
        call(c"nninitStartup", 0);
        call(c"_init_libc2", 0);
        run_module_inits();
        dm_log(c"[dm] >>> nnMain (arm32)".as_ptr());
        call(c"nnMain", 0);
        dm_log(c"[dm] nnMain (arm32) returned".as_ptr());
    }
}

extern "C" fn guest_main() {
    // SAFETY: the front end launches exactly one initialized guest. Resolve
    // each SDK export at the step that calls it, using its AArch64 ABI.
    unsafe {
        guest_thread_init();
        guest_gate_stack(0);
        dm_oodle_serve_maybe(0);
        let handle = svc_thread_main_init();
        if g_is_arm32 != 0 {
            return start_arm32(handle, ARGC);
        }
        let call = |name| transmute::<Ptr, unsafe extern "C" fn()>(required(name))();
        call(c"_init_libc0");
        dm_log(c"[dm] >>> nnosInitialize".as_ptr());
        transmute::<Ptr, unsafe extern "C" fn(u64, u64)>(required(c"nnosInitialize"))(
            handle.into(),
            0,
        );
        call(c"_init_libc1");
        dm_log(c"[dm] >>> nninitInitializeSdkModule".as_ptr());
        call(c"nninitInitializeSdkModule");
        // Some SDK startup routines read memory options from argv.
        transmute::<Ptr, unsafe extern "C" fn(i32)>(required(SET_ARGC))(ARGC as i32);
        transmute::<Ptr, unsafe extern "C" fn(*mut *mut c_char)>(required(SET_ARGV))(
            (&raw mut ARGV).cast(),
        );
        dm_log(c"[dm] >>> nninitStartup".as_ptr());
        call(c"nninitStartup");
        call(c"_init_libc2");
        run_module_inits();
        dm_oodle_serve_maybe(1);
        dm_oodle_job_maybe();
        dm_glslc_serve_maybe();
        dm_log(c"[dm] >>> nnMain".as_ptr());
        call(c"nnMain");
        dm_log(c"[dm] nnMain returned".as_ptr());
    }
}

// Keep the once-only contract even after main takes the join handle.
static PRELOAD: OnceLock<Mutex<Option<JoinHandle<Vec<CString>>>>> = OnceLock::new();

unsafe fn snapshot(argc: i32, argv: *mut *mut c_char) -> Vec<CString> {
    (0..argc as usize)
        .map(|i| unsafe { CStr::from_ptr(*argv.add(i)).to_owned() })
        .collect()
}

/// The caller supplies argc valid NUL-terminated strings. Calls after the
/// first are ignored. The later executable entry must have matching arguments.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_host_preload_start(argc: i32, argv: *mut *mut c_char) {
    unsafe { feo_nvn_dirty_init() };
    PRELOAD.get_or_init(|| {
        let args = unsafe { snapshot(argc, argv) };
        let thread = Builder::new()
            .stack_size(8 << 20)
            .spawn(move || {
                preload(&args);
                args
            })
            .unwrap_or_else(|_| fatal(c"dm_host_preload_start: cannot start the thread"));
        Mutex::new(Some(thread))
    });
}

// The executable selects this entry with -e. Keeping main out of the
// static library lets test programs and GPU tools define their own entry.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_host_main(argc: i32, argv: *mut *mut c_char) -> i32 {
    // SAFETY: Darwin passes a valid process argument vector. All setup
    // completes here before the front end may start the guest thread.
    unsafe {
        feo_nvn_dirty_init();
        feo_fdstat_init();
        let args = snapshot(argc, argv);
        if argc == 2 && args[1].as_c_str() == c"--check-tables" {
            return dm_check_tables();
        }
        if argc < 2 && !present(c"DM_PSO_PREBUILD") {
            fatal(USAGE);
        }
        init(&args);
        let result = mtl_pso_prebuild_tool();
        if result != 0 {
            return i32::from(result == 2);
        }
        if present(c"DM_PRELOAD") {
            dm_host_preload_start(argc, argv);
        }
        if let Some(worker) = PRELOAD.get() {
            let thread = worker.lock().unwrap().take().unwrap();
            if thread.join().unwrap() != args {
                fatal(c"[RED] dm_host_preload_start arguments differ from main's");
            }
            crash_thread_init();
            dm_log(c"[dm] host loading already finished early in the background (dm_host_preload_start)".as_ptr());
        } else {
            preload(&args);
        }
        dm_fps_state_apply();
        dm_mods_report();
        dm_session_events_start();
        front_run(guest_main);
    }
    0
}
