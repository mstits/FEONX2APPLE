// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Startup policy and prebuild orchestration for the Metal pipeline cache.
//! The renderer serializes startup. Dispatch workers share the same atomics,
//! ARC slots and archive locks as the submit and shutdown paths.
use crate::metal_helpers::{Map, nvn_hm_clear, nvn_hm_del, nvn_hm_put};
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    ffi::{CStr, c_char},
    ptr::{self, null_mut},
    sync::{
        OnceLock,
        atomic::{
            AtomicI32, AtomicI64, AtomicU32, AtomicU64,
            Ordering::{Relaxed, SeqCst},
        },
    },
};

type Text = *const c_char;
type Flag = *const AtomicI32;
type Slot = *mut Id;
type Clock = unsafe extern "C" fn() -> u64;
type Ready = unsafe extern "C" fn() -> i32;
type Notify = unsafe extern "C" fn(Text, i64, i64);
type Sleep = unsafe extern "C" fn(u32) -> i32;
const USER_INITIATED: u32 = 25;

#[repr(C)]
struct Memory {
    device: Slot,
    hook: *const Option<Clock>,
    info: unsafe extern "C" fn(u32, i32, *mut i32, *mut u32) -> i32,
    sysctl: unsafe extern "C" fn(Text, Id, *mut usize, Id, usize) -> i32,
    count: u32,
}
#[repr(C)]
struct Trim {
    base: *mut Map,
    archived: *mut Map,
    warm: *mut Map,
    trimmed: *mut Map,
    lock: *mut u32,
    count: *const AtomicU32,
}

// The existing feo_warm_prog_* callbacks own the contents and layout.
#[repr(C)]
#[derive(Default)]
struct Progress {
    counts: [u64; 12],
    workers: i32,
    shown: i32,
}

#[repr(C)]
struct Host {
    started: *mut i32,
    tool: *const i32,
    compacting: *const i32,
    start: *mut u64,
    bundled: *const usize,
    compiler: Slot,
    directory: Slot,
    dict: Slot,
    loads: Slot,
    index: *const Map,
    seen: *mut Map,
    seen_lock: *mut u32,
    capture: Flag,
    compile: Flag,
    running: Flag,
    background: Flag,
    stop: Flag,
    teardown: Flag,
    capped: Flag,
    sweep: Flag,
    render: *const AtomicU64,
    compute: *const AtomicU64,
    mesh: *const AtomicU64,
    done: *const AtomicI64,
    guard: Id,
    state: Id,
    paths: unsafe extern "C" fn(Text) -> Id,
    parse: unsafe extern "C" fn(Id, i64, *mut i64, *mut i64) -> Id,
    environment: unsafe extern "C" fn(*mut u8) -> i32,
    task: unsafe extern "C" fn(Id),
    submit: unsafe extern "C" fn(Id, Id, i64, i32),
    cache: unsafe extern "C" fn(Id, Id, i64, i32, *const u8, u64),
    now: Clock,
    tail_ms: *const i32,
    pre_running: Flag,
    next: Flag,
    completed: Flag,
    flushing: Flag,
    build: unsafe extern "C" fn(i32, i32, u32) -> i32,
    pending: Ready,
    skip: unsafe extern "C" fn(),
    adopt: unsafe extern "C" fn(),
}
const _: () = {
    assert!(size_of::<Progress>() == 104);
    assert!(size_of::<Host>() == 42 * 8);
};

unsafe extern "C" {
    #[link_name = "feo_start_memory"]
    static MEMORY: Memory;
    #[link_name = "feo_start_trim"]
    static TRIM: Trim;
    #[link_name = "feo_start_host"]
    static HOST: Host;
    static mach_task_self_: u32;
    fn objc_storeStrong(slot: Slot, value: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn dispatch_queue_create(label: Text, attr: Id) -> Id;
    fn dispatch_queue_attr_make_with_qos_class(attr: Id, qos: u32, priority: i32) -> Id;
    fn getenv(name: Text) -> *mut c_char;
    fn usleep(micros: u32) -> i32;
    fn dm_log(format: Text, ...);
    fn front_metal_layer() -> Id;
    fn pso4_init();
    fn pso_user_path() -> Id;
    fn pso_gen_drain_warm(
        warm: *mut Map,
        trimmed: *mut Map,
        retire: Option<unsafe extern "C" fn(Id)>,
        drop: Id,
    ) -> u32;
    fn warm_mac_avail_bytes(limit: u64, footprint: u64, gpu: u64) -> u64;
    fn feo_warm_max(value: Text) -> i64;
    fn feo_warm_begin(guard: Id, active: i32, ios: i32, setting: Text, available: Clock);
    fn feo_warm_exceeded(
        guard: Id,
        hook: i32,
        clock: Clock,
        available: Clock,
        log: unsafe extern "C" fn(i32, u64, u64),
    ) -> i32;
    fn feo_warm_wait(timeout: i32, running: Flag, clock: Clock, sleep: Sleep) -> i32;
    fn warm_load_begin();
    fn warm_finish();
    fn warm_order(tasks: Id) -> Id;
    fn warm_skip_community(
        working: u64,
        metal: i32,
        index: u32,
        user: i32,
        bundled: usize,
        tool: i32,
        compacting: i32,
        limited: i32,
        explicit: i32,
    ) -> i32;
    fn warm_filter_paths(paths: Id, user: Id, skip: i32, skipped: *mut i32) -> Id;
    fn front_progress(title: Text, done: i64, total: i64);
    fn feo_warm_prog_begin(state: Id, p: *mut Progress, total: i64, threads: i32);
    fn feo_warm_prog_end(state: Id, p: *const Progress, cached: i64, show: Notify, offline: i32);
    fn feo_warm_launch(
        state: Id,
        tasks: Id,
        p: *mut Progress,
        offline: i32,
        exceeded: Ready,
        deferred: unsafe extern "C" fn(i32) -> i32,
        run: unsafe extern "C" fn(Id, usize),
        show: Notify,
        qos: isize,
    );
    fn feo_warm_defer_run(state: Id, wait: i32) -> i32;
    fn prepare_workers() -> i32;
    fn feo_warm_poll(
        start: u64,
        total: i32,
        tail: i32,
        running: Flag,
        stop: Flag,
        next: Flag,
        done: Flag,
        flushing: Flag,
        pending: Ready,
        clock: Clock,
        sleep: Sleep,
        progress: Notify,
    ) -> i32;
    fn hybrid_on() -> i32;
    fn feo_m4_batch(begin: i32);
    fn arch_flush_wait();
    fn arch_sweep();
}

macro_rules! log {
    ($format:literal $(,$arg:expr)* $(,)?)=>{
        dm_log(concat!("[dm] [nvn-mtl] ",$format,"\0").as_ptr().cast() $(,$arg)*)
    };
}

unsafe extern "C" fn available() -> u64 {
    unsafe {
        if let Some(read) = *MEMORY.hook {
            return read();
        }
        let device = *MEMORY.device;
        let mut limit = send!(device, c"recommendedMaxWorkingSetSize"; u64);
        if limit == 0 {
            let mut size = size_of::<u64>();
            let mut ram = 0u64;
            if (MEMORY.sysctl)(
                c"hw.memsize".as_ptr(),
                (&raw mut ram).cast(),
                &mut size,
                null_mut(),
                0,
            ) != 0
                || ram == 0
            {
                return 0;
            }
            limit = (ram / 3) * 2;
        }
        if limit == 0 {
            return 0;
        }
        // TASK_VM_INFO is a 4-byte packed struct. The adapter checks this
        // offset and the SDK's message length at compile time.
        let mut info = [0u64; 64];
        let mut count = MEMORY.count;
        let footprint =
            if (MEMORY.info)(mach_task_self_, 22, info.as_mut_ptr().cast(), &mut count) == 0 {
                info[144 / 8]
            } else {
                0
            };
        warm_mac_avail_bytes(
            limit,
            footprint,
            send!(device, c"currentAllocatedSize"; u64),
        )
    }
}

unsafe extern "C" fn pressure(reason: i32, avail: u64, floor: u64) {
    unsafe {
        let lines = (*HOST.done).load(SeqCst);
        if reason == 1 {
            log!(
                "pipeline prewarm: stopping early on OS memory pressure (%ld lines done)",
                lines
            );
        } else {
            log!(
                "pipeline prewarm: stopping early at %llu MB memory headroom (floor %llu MB, %ld lines done)",
                avail >> 20,
                floor >> 20,
                lines
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_budget_exceeded() -> i32 {
    unsafe {
        feo_warm_exceeded(
            HOST.guard,
            (*MEMORY.hook).is_some() as i32,
            HOST.now,
            available,
            pressure,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pbase_trim_archived() -> u64 {
    unsafe {
        let release = send!(objc_getClass(c"NSMutableArray".as_ptr()), c"array"; Id);
        let mut count = 0u64;
        os_unfair_lock_lock(TRIM.lock);
        // The archive marker table stays fixed while removing from the
        // separate base map. Borrow each key in place (896 bytes on arm64).
        let markers = TRIM.archived;
        for i in 0..(*markers).cap as usize {
            if (*(*markers).vals.add(i)).is_null() {
                continue;
            }
            let key = (*markers).keys.add(i * (*markers).klen as usize);
            let value = nvn_hm_del(TRIM.base, key);
            if !value.is_null() {
                let owner = Owned(value);
                send!(release, c"addObject:", Id => owner.0; ());
                nvn_hm_put(TRIM.trimmed, key, ptr::without_provenance_mut(1));
                count += 1;
            }
        }
        nvn_hm_clear(markers, None);
        count += u64::from(pso_gen_drain_warm(TRIM.warm, TRIM.trimmed, None, release));
        (*TRIM.count).store(0, Relaxed);
        os_unfair_lock_unlock(TRIM.lock);
        // Metal releases may call back into the renderer.
        let pool = objc_autoreleasePoolPush();
        send!(release, c"removeAllObjects"; ());
        objc_autoreleasePoolPop(pool);
        count
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_warm_wait(timeout: i32) -> i32 {
    unsafe { feo_warm_wait(timeout, HOST.running, HOST.now, usleep) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_start_prepare() -> i32 {
    static PREPARE: OnceLock<i32> = OnceLock::new();
    *PREPARE.get_or_init(||unsafe{
        let setting=getenv(c"DM_PSO_PREPARE".as_ptr());
        match (!setting.is_null()).then(||CStr::from_ptr(setting).to_bytes()){
            Some(b"0")=>{
                log!("DM_PSO_PREPARE=0: the pipeline prewarm runs in the background, the game does not wait for it");
                0
            }
            Some(b"1")=>1,
            _=>(!front_metal_layer().is_null()) as i32,
        }
    })
}

unsafe fn stopping() -> bool {
    unsafe { (*HOST.teardown).load(SeqCst) != 0 || (*HOST.stop).load(SeqCst) != 0 }
}

unsafe extern "C" fn task(tasks: Id, i: usize) {
    unsafe {
        (HOST.task)(send!(tasks, c"objectAtIndexedSubscript:", usize => i; Id));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_start_background(paths: Id, cap: i64, community: i32) {
    unsafe {
        let (mut lines, mut skipped) = (0, 0);
        let tasks = (HOST.parse)(paths, cap, &mut lines, &mut skipped);
        if community != 0 {
            (*HOST.capped).store(1, SeqCst);
        }
        if skipped != 0 || ((*HOST.capped).load(SeqCst) != 0 && community == 0) {
            log!(
                "pipeline prewarm: capped at %ld rows (%ld more skipped; user list prioritized; DM_PSO_WARM_MAX=0 disables row cap)",
                lines,
                skipped
            );
        }
        for i in 0..send!(tasks, c"count"; usize) {
            if stopping() || warm_budget_exceeded() != 0 {
                break;
            }
            task(tasks, i);
        }
        if stopping() {
            objc_storeStrong(HOST.dict, null_mut());
            objc_storeStrong(HOST.loads, null_mut());
            (*HOST.running).store(0, SeqCst);
        } else {
            warm_finish();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_start_warm() {
    unsafe {
        let previous = *HOST.started;
        *HOST.started = previous.wrapping_add(1);
        if previous != 0 {
            return;
        }
        let manifest = getenv(c"DM_PSO_MANIFEST".as_ptr());
        let mut paths = (HOST.paths)(manifest);
        if paths.is_null() {
            return;
        }
        warm_load_begin();
        pso4_init();
        *HOST.start = (HOST.now)();

        // A writable Metal 4 archive needs only missing pipelines compiled.
        // Hydration into RAM uses both the row cap and the memory guard.
        let metal = !(*HOST.compiler).is_null();
        let tool = *HOST.tool;
        let compile = metal && (*HOST.capture).load(SeqCst) != 0 && tool == 0;
        (*HOST.compile).store(compile as i32, SeqCst);
        let cap = if compile || tool != 0 {
            0
        } else {
            feo_warm_max(getenv(c"DM_PSO_WARM_MAX".as_ptr()))
        };
        let user = pso_user_path();
        let index = (*HOST.index).n;
        let skip = if compile {
            0
        } else {
            let has_user = !user.is_null() && send!(paths, c"containsObject:", Id => user; bool);
            warm_skip_community(
                send!(*MEMORY.device, c"recommendedMaxWorkingSetSize"; u64),
                metal as i32,
                index,
                has_user as i32,
                *HOST.bundled,
                tool,
                *HOST.compacting,
                (cap > 0) as i32,
                (!manifest.is_null() && *manifest != 0) as i32,
            )
        };
        let mut skipped = 0;
        paths = warm_filter_paths(paths, user, skip, &mut skipped);
        if skipped != 0 {
            let mode = if send!(paths, c"count"; usize) > 0 {
                c"pso_user.tsv only"
            } else {
                c"on demand from archive"
            };
            log!(
                "pipeline prewarm: skipping whole-game community manifest (%u archived bases on disk; Metal's working set under 6 GB); warming %s (DM_PSO_WARM_MAX>0 overrides)",
                index,
                mode.as_ptr()
            );
        }
        let active = tool == 0 && !compile;
        let setting = if active {
            getenv(c"DM_NVN_MEM_PRESSURE".as_ptr())
        } else {
            null_mut()
        };
        feo_warm_begin(HOST.guard, active as i32, 0, setting, available);
        (*HOST.running).store(1, SeqCst);
        if feo_start_prepare() != 0 {
            let start = (HOST.now)();
            let mut env = [0u8; 32];
            let signature = if compile
                && !(*HOST.directory).is_null()
                && (HOST.environment)(env.as_mut_ptr()) != 0
            {
                env.as_ptr()
            } else {
                ptr::null()
            };
            (HOST.cache)(paths, user, cap, skipped, signature, start);
        } else {
            let attr = dispatch_queue_attr_make_with_qos_class(null_mut(), USER_INITIATED, 0);
            let queue = Owned(dispatch_queue_create(c"dm.nvn.pso-warm".as_ptr(), attr));
            (*HOST.background).store(1, SeqCst);
            // The host's bg_async wrapper tracks teardown and its ARC block
            // retains the filtered list through the asynchronous callback.
            (HOST.submit)(queue.0, paths, cap, skipped);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_prog_begin(progress: *mut Progress, total: i64) {
    unsafe {
        feo_warm_prog_begin(HOST.state, progress, total, -1);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn warm_prog_end(progress: *const Progress, cached: i64) {
    unsafe {
        feo_warm_prog_end(HOST.state, progress, cached, front_progress, 0);
    }
}
unsafe extern "C" fn deferred(wait: i32) -> i32 {
    unsafe { feo_warm_defer_run(HOST.state, wait) }
}

unsafe fn run(tasks: Id, progress: *mut Progress, offline: bool) {
    unsafe {
        feo_warm_launch(
            HOST.state,
            tasks,
            progress,
            offline as i32,
            warm_budget_exceeded,
            deferred,
            task,
            front_progress,
            USER_INITIATED as isize,
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_prepare_run(tasks: Id, progress: *mut Progress) {
    unsafe {
        let ordered = if (*HOST.compile).load(Relaxed) != 0 {
            warm_order(tasks)
        } else {
            tasks
        };
        run(ordered, progress, false);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_prepare(tasks: Id, lines: i64) {
    unsafe {
        let mut progress = Progress::default();
        warm_prog_begin(&mut progress, lines);
        feo_m4_batch(1);
        warm_prepare_run(tasks, &mut progress);
        feo_m4_batch(0);
        warm_prog_end(&progress, 0);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn prepare_prebuild() {
    unsafe {
        let setting = getenv(c"DM_PSO_PREBUILD".as_ptr());
        if (!setting.is_null() && CStr::from_ptr(setting) == c"0") || hybrid_on() == 0 {
            (HOST.skip)();
            return;
        }
        feo_m4_batch(1);
        let count = (HOST.build)(prepare_workers(), 0, USER_INITIATED);
        if count <= 0 {
            feo_m4_batch(0);
            return;
        }
        let start = (HOST.now)();
        let shown = feo_warm_poll(
            start,
            count,
            *HOST.tail_ms,
            HOST.pre_running,
            HOST.stop,
            HOST.next,
            HOST.completed,
            HOST.flushing,
            HOST.pending,
            HOST.now,
            usleep,
            front_progress,
        );
        feo_m4_batch(0);
        // An in-flight compile can outlive the bounded tail. Recheck the
        // running flag after reporting it before installing new indexes.
        if (*HOST.pre_running).load(SeqCst) != 0 {
            let left = count - (*HOST.completed).load(SeqCst);
            if left > 0 {
                log!(
                    "pipeline prepare: every shader pair handed out after %.1f s; %d compiles still under way finish in the background",
                    (HOST.now)().wrapping_sub(start) as f64 / 1e9,
                    left
                );
            }
        }
        if (*HOST.pre_running).load(SeqCst) == 0 && (*HOST.stop).load(SeqCst) == 0 {
            (HOST.adopt)();
        }
        if shown != 0 {
            front_progress(ptr::null(), count.into(), count.into());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pre_warm_lists(paths: Id, threads: i32) -> i64 {
    unsafe {
        warm_load_begin();
        let mut lines = 0;
        let tasks = warm_order((HOST.parse)(paths, 0, &mut lines, null_mut()));
        let names = send!(paths, c"componentsJoinedByString:", Id => string(c" and "); Id);
        log!(
            "pipeline prebuild: %ld prewarm lines of %s in %lu tasks, %d workers",
            lines,
            send!(names, c"UTF8String"; Text),
            send!(tasks, c"count"; usize),
            threads
        );
        let mut progress = Progress::default();
        feo_warm_prog_begin(HOST.state, &mut progress, lines, threads);
        run(tasks, &mut progress, true);
        arch_flush_wait();
        objc_storeStrong(HOST.dict, null_mut());
        objc_storeStrong(HOST.loads, null_mut());
        os_unfair_lock_lock(HOST.seen_lock);
        nvn_hm_clear(HOST.seen, None);
        os_unfair_lock_unlock(HOST.seen_lock);
        if [HOST.render, HOST.compute, HOST.mesh]
            .into_iter()
            .any(|n| (*n).load(SeqCst) != 0)
        {
            (*HOST.sweep).store(1, SeqCst);
            arch_sweep();
        }
        feo_warm_prog_end(HOST.state, &progress, 0, front_progress, 1);
        lines
    }
}
