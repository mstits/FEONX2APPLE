// SPDX-License-Identifier: MIT
// Run the same gate, wait and receipt transitions against both implementations.
// Callbacks drive a virtual clock and deterministic worker interleavings.
include!("../nvn_scheduler.rs");

use std::{cell::RefCell, ffi::CStr, mem::take};

unsafe extern "C" {
    fn fixture_reset();
    fn fixture_previous();
    fn fixture_transfer();
    fn fixture_slots(out: Ptr);
    fn fixture_comp() -> f64;
    fn ref_join(name: Text) -> Ptr;
    fn ref_tick(handle: Ptr);
    fn ref_rt(period: u64);
    fn ref_stall(now: u64);
    fn ref_line(out: *mut c_char, size: usize);
    #[link_name = "pthread_mutex_lock"]
    fn real_mutex_lock(mu: Ptr) -> i32;
    fn fixture_work() -> i32;
    fn fixture_cap(cap: i32);
    fn pthread_mutex_trylock(mu: Ptr) -> i32;
    fn calloc(n: usize, size: usize) -> Ptr;
    fn ref_enter();
    fn ref_leave();
    fn ref_suspend(on: i32);
    fn ref_quit(ms: i32);
    fn ref_quit_begin();
    fn ref_retain(handle: u64);
    fn ref_snapshot(handle: u64, ticket: *mut u64, next: *mut u64);
    fn ref_take(handle: u64, next: *mut u64) -> u64;
    fn ref_unref(wait: Ptr);
    fn ref_pace(window: Ptr, at: u64);
    fn ref_acquire(wait: Ptr, timeout: u64, waited: *mut i32) -> i32;
}

#[derive(Default, Debug, PartialEq)]
struct Record {
    events: Vec<(&'static str, u64, u64)>,
    messages: Vec<String>,
}

#[derive(Default)]
struct Driver {
    record: Record,
    seed: u64,
    mode: u32,
    parking: bool,
    native: bool,
    wait: *mut Wait,
    clock: u64,
    cpu: u64,
    worker_id: u64,
    locks: usize,
    workers: Vec<(isize, Callback)>,
}

thread_local!(static DRIVER: RefCell<Driver> = RefCell::default());

fn event(label: &'static str, a: u64, b: u64) {
    DRIVER.with_borrow_mut(|driver| {
        assert!(driver.record.events.len() < 5000);
        driver.record.events.push((label, a, b));
    });
}

fn seed() -> u64 {
    DRIVER.with_borrow(|d| d.seed)
}

fn mode() -> u32 {
    DRIVER.with_borrow(|d| d.mode)
}

fn flag(bit: u32) -> i32 {
    ((seed() >> bit) & 1) as i32
}

fn unlocked(mu: Ptr) {
    unsafe {
        assert_eq!(pthread_mutex_trylock(mu), 0);
        assert_eq!(pthread_mutex_unlock(mu), 0);
    }
}

fn run_workers() {
    let mut workers = DRIVER.with_borrow_mut(|d| take(&mut d.workers));
    if flag(44) != 0 {
        workers.reverse();
    }
    for (qos, callback) in workers {
        unlocked(unsafe { feo_nvn_scheduler.susp_mu });
        event("worker", qos as u64, 0);
        unsafe { callback(null_mut()) };
    }
}

fn step() {
    let text = unsafe { (*feo_nvn_scheduler.step).load(SeqCst) };
    if !text.is_null() {
        let line = unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
        DRIVER.with_borrow_mut(|d| d.record.messages.push(line));
    }
}

#[unsafe(no_mangle)]
extern "C" fn fixture_scheduler_mutex_lock(mu: Ptr) -> i32 {
    DRIVER.with_borrow_mut(|d| d.locks += 1);
    unsafe { real_mutex_lock(mu) }
}

mod callbacks {
    use super::*;

    #[unsafe(no_mangle)]
    extern "C" fn capture_log(text: Text) {
        unlocked(unsafe { feo_nvn_scheduler.susp_mu });
        let line = unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
        DRIVER.with_borrow_mut(|d| d.record.messages.push(line));
    }

    #[unsafe(no_mangle)]
    extern "C" fn fixture_clock_gettime_nsec_np(clock: u32) -> u64 {
        if clock == 16 {
            return DRIVER.with_borrow_mut(|d| {
                d.cpu += (d.seed % 6_000_000) + (d.cpu % 123_457) + 10_000;
                d.cpu
            });
        }
        assert_eq!(clock, CLOCK_UPTIME_RAW);
        DRIVER.with_borrow_mut(|d| {
            d.clock += if d.mode == 0 {
                3 * SECOND
            } else {
                1_100_000_000
            };
            d.clock
        })
    }

    #[unsafe(no_mangle)]
    extern "C" fn fixture_dispatch_get_global_queue(qos: isize, flags: usize) -> Ptr {
        assert_eq!(flags, 0);
        qos as Ptr
    }

    #[unsafe(no_mangle)]
    extern "C" fn fixture_dispatch_group_async_f(
        group: Ptr,
        queue: Ptr,
        context: Ptr,
        worker: Callback,
    ) {
        assert_eq!(group, unsafe { feo_nvn_scheduler.susp_mu });
        assert!(context.is_null());
        event("enqueue", queue as u64, 0);
        DRIVER.with_borrow_mut(|d| d.workers.push((queue as isize, worker)));
    }

    #[unsafe(no_mangle)]
    extern "C" fn fixture_dispatch_async_f(queue: Ptr, context: Ptr, worker: Callback) {
        event("timeout", queue as u64, 0);
        unsafe { worker(context) };
    }

    #[unsafe(no_mangle)]
    extern "C" fn fixture_pthread_cond_broadcast(cv: Ptr) -> i32 {
        unsafe {
            let s = &feo_nvn_scheduler;
            let mu = if cv == s.susp_cv { s.susp_mu } else { s.acq_mu };
            assert_ne!(pthread_mutex_trylock(mu), 0);
            event("broadcast", u64::from(cv == s.susp_cv), 0);
        }
        0
    }

    fn wake(cv: Ptr, mu: Ptr, delay: u64) -> i32 {
        unsafe {
            let s = &feo_nvn_scheduler;
            assert_ne!(pthread_mutex_trylock(mu), 0);
            event("condition", u64::from(cv == s.susp_cv), delay);
            if cv == s.acq_cv {
                assert_eq!(mu, s.acq_mu);
                let wait = DRIVER.with_borrow(|d| d.wait);
                (*wait).done = flag(34) * 2;
            } else if delay == u64::MAX {
                assert_eq!(mu, s.susp_mu);
                if *s.inflight != 0 {
                    *s.inflight = 0;
                } else {
                    *s.suspended = 0;
                }
            } else {
                assert_eq!(mu, s.susp_mu);
                match mode() {
                    1 => *s.background = 0,
                    2 => *s.generation = (*s.generation).wrapping_add(1),
                    3 => {} // spurious wake until the deadline
                    _ => {
                        assert_eq!(pthread_mutex_unlock(mu), 0);
                        run_workers();
                        assert_eq!(pthread_mutex_lock(mu), 0);
                    }
                }
            }
        }
        0
    }

    #[unsafe(no_mangle)]
    extern "C" fn fixture_pthread_cond_wait(cv: Ptr, mu: Ptr) -> i32 {
        wake(cv, mu, u64::MAX)
    }

    #[unsafe(no_mangle)]
    extern "C" fn fixture_pthread_cond_timedwait_relative_np(
        cv: Ptr,
        mu: Ptr,
        delay: *const [i64; 2],
    ) -> i32 {
        let [seconds, nanos] = unsafe { *delay };
        assert!(seconds >= 0 && (0..1_000_000_000).contains(&nanos));
        wake(cv, mu, (seconds as u64) * SECOND + nanos as u64)
    }

    #[unsafe(no_mangle)]
    extern "C" fn dm_teardown_is_parking() -> i32 {
        DRIVER.with_borrow(|d| i32::from(d.parking))
    }

    #[unsafe(no_mangle)]
    extern "C" fn dm_teardown_check_current_thread() {
        unsafe {
            unlocked(feo_nvn_scheduler.susp_mu);
            unlocked(feo_nvn_scheduler.acq_mu);
        }
        event("park", 0, 0);
    }

    #[unsafe(no_mangle)]
    extern "C" fn dm_thread_native_wait(on: i32) {
        DRIVER.with_borrow_mut(|d| {
            assert_ne!(d.native, on != 0);
            d.native = on != 0;
        });
        event("native wait", on as u64, 0);
    }

    #[unsafe(no_mangle)]
    extern "C" fn mtl_set_present_suspended(on: i32) {
        event("suspend", on as u64, 0);
    }

    #[unsafe(no_mangle)]
    extern "C" fn mtl_arch_save(ms: i32, ending: i32) {
        event("archive", ms as u64, ending as u64);
    }

    macro_rules! drain {
        ($($name:ident),*) => {$(
            #[unsafe(no_mangle)]
            extern "C" fn $name() {
                unlocked(unsafe { feo_nvn_scheduler.susp_mu });
                event(stringify!($name), 0, 0);
                step();
            }
        )*};
    }
    drain!(
        dm_vk_drain,
        dm_gl_drain,
        mtl_suspend_drain,
        mtl_drop_queued_presents,
        mtl_warm_stop
    );

    #[unsafe(no_mangle)]
    extern "C" fn now_ns() -> u64 {
        let t = DRIVER.with_borrow_mut(|d| {
            d.clock += (d.seed & 255) + 1;
            d.clock
        });
        event("clock", t, 0);
        t
    }

    #[unsafe(no_mangle)]
    extern "C" fn guest_ns() -> u64 {
        seed() % 1_000_000
    }

    #[unsafe(no_mangle)]
    extern "C" fn sleep_until_ns(deadline: u64) {
        event("sleep", deadline, 0);
        DRIVER.with_borrow_mut(|d| d.clock = d.clock.max(deadline));
    }

    #[unsafe(no_mangle)]
    extern "C" fn dm_focus_in_since() -> u64 {
        seed() % 100_000
    }

    #[unsafe(no_mangle)]
    extern "C" fn trow(frame: u64, name: Text, value: f64) {
        assert_eq!(unsafe { CStr::from_ptr(name) }, c"@late_ms");
        event("late", frame, value.to_bits());
    }

    #[unsafe(no_mangle)]
    extern "C" fn present_period(_: Ptr) -> u64 {
        [0, 8_333_333, 16_666_666, 33_333_333][seed() as usize % 4]
    }

    #[unsafe(no_mangle)]
    extern "C" fn present_unpaced(_: Ptr) -> i32 {
        flag(3) & flag(4)
    }
    #[unsafe(no_mangle)]
    extern "C" fn link_ready(_: Ptr) -> i32 {
        flag(5)
    }
    #[unsafe(no_mangle)]
    extern "C" fn link_wait(_: Ptr, timeout: u64) -> i32 {
        event("link", timeout, 0);
        flag(6)
    }

    macro_rules! bit {
        ($($name:ident: $bit:literal),*) => {$(
            #[unsafe(no_mangle)]
            extern "C" fn $name() -> i32 { flag($bit) }
        )*};
    }
    bit!(dm_detclock_enabled: 7, mtl_snap_on: 8, mtl_link_active: 9, mtl_link_silent: 10,
        mtl_link_stalled: 11, mtl_snap_acquire_ready: 12, mtl_present_screen_ready: 13);

    #[unsafe(no_mangle)]
    extern "C" fn mtl_link_screen_slow(rate: i32) -> i32 {
        event("screen rate", rate as u64, 0);
        flag(14) & flag(15)
    }

    #[unsafe(no_mangle)]
    extern "C" fn mtl_link_drain_take_ns() -> u64 {
        seed() % 61
    }

    #[unsafe(no_mangle)]
    extern "C" fn mtl_present_screen_wait_timeout(
        period: f64,
        timeout: u64,
        waited: *mut u64,
    ) -> i32 {
        event("screen wait", period.to_bits(), timeout);
        unsafe { *waited = (seed() % 800) * flag(16) as u64 };
        flag(17) | flag(18)
    }

    #[unsafe(no_mangle)]
    extern "C" fn mtl_snap_acquire_wait_timeout(timeout: u64, waited: *mut u64) -> i32 {
        event("ring wait", timeout, 0);
        unsafe { *waited = (seed() % 400) * flag(19) as u64 };
        flag(20) | flag(21)
    }

    // Queue callbacks take the inverse lock order on other paths.
    #[unsafe(no_mangle)]
    extern "C" fn nvn_queue_present_gpu_ready(ticket: u64, texture: i32) -> i32 {
        unlocked(unsafe { feo_nvn_scheduler.acq_mu });
        event("ready", ticket, texture as u64);
        flag(22 + texture as u32)
    }

    #[unsafe(no_mangle)]
    extern "C" fn nvn_queue_present_gpu_wait_timeout(
        ticket: u64,
        timeout: u64,
        texture: i32,
    ) -> i32 {
        unlocked(unsafe { feo_nvn_scheduler.acq_mu });
        event(
            if texture != 0 { "previous" } else { "next" },
            ticket,
            timeout,
        );
        flag(24 + texture as u32) | flag(26)
    }

    #[unsafe(no_mangle)]
    extern "C" fn nvn_queue_present_release(ticket: u64) {
        unlocked(unsafe { feo_nvn_scheduler.acq_mu });
        event("release", ticket, 0);
    }
}

unsafe fn gate_state() {
    unsafe {
        let s = &feo_nvn_scheduler;
        unlocked(s.susp_mu);
        event("gate", *s.suspended as u64, *s.inflight as u64);
        event("worker flags", *s.draining as u64, *s.background as u64);
        event("dispatch", *s.generation, (*s.archive).load(SeqCst) as u64);
        event("work", fixture_work() as u64, (*s.settle_seq).load(SeqCst));
        step();
    }
}

unsafe fn gate(reference: bool) {
    unsafe {
        let s = &feo_nvn_scheduler;
        let enter = if reference { ref_enter } else { dm_gfx_enter };
        let leave = if reference { ref_leave } else { dm_gfx_leave };
        let suspend = if reference {
            ref_suspend
        } else {
            dm_gfx_suspend
        };
        *s.suspended = flag(39);
        *s.inflight = 0;
        *s.background = 0;
        *s.draining = 0;
        *s.generation = if mode() == 2 { u64::MAX } else { seed() };
        (*s.archive).store(flag(40), SeqCst);
        (*s.step).store(null_mut(), SeqCst);
        (*s.settle_seq).store(seed() & 31, SeqCst);
        DRIVER.with_borrow_mut(|d| d.parking = d.mode == 6);
        enter();
        gate_state();
        if *s.inflight != 0 {
            enter();
            leave();
            leave();
        } else {
            // A real parked thread does not return from its teardown check.
            feo_nvn_host_work(-1);
        }
        assert_eq!(fixture_work(), 0);
        DRIVER.with_borrow_mut(|d| d.parking = false);
        *s.suspended = 0;
        *s.inflight = flag(41);
        suspend(1);
        gate_state();
        if flag(42) != 0 {
            suspend(0);
        }
        run_workers();
        gate_state();
        suspend(1);
        run_workers();
        suspend(0);
        gate_state();
        assert_eq!(*s.suspended, 0);
        assert_eq!(*s.draining, 0);
        let ms = (seed() % 15_001) as i32;
        if reference {
            ref_quit_begin();
            ref_quit(ms);
        } else {
            dm_gfx_quit_begin();
            dm_gfx_quit(ms);
        }
    }
}

unsafe fn pace_state(window: Ptr) {
    unsafe {
        let s = &feo_nvn_scheduler;
        unlocked(s.acq_mu);
        assert!(!DRIVER.with_borrow(|d| d.native));
        let follow = window.byte_add(FOLLOW).cast::<i32>().read_unaligned();
        event("pacer", follow as u64, (*s.det_pace).load(SeqCst) as u64);
        event(
            "det",
            (*s.det_step).load(SeqCst),
            (*s.det_last).load(SeqCst),
        );
        event("frame", *s.start, *s.wait);
        event("drain", *s.drain, *s.drain_late);
        event("snapshot", *s.focus_at, *s.settle_at);
        event(
            "screen",
            (*s.screen_at).load(SeqCst),
            (*s.acq_wait_ns).load(SeqCst),
        );
        event("queue", (*s.pq_wait_ns).load(SeqCst), 0);
    }
}

unsafe fn acquire(reference: bool, trial: u32) {
    unsafe {
        let s = &feo_nvn_scheduler;
        let retain = if reference { ref_retain } else { nvn_acq_ref };
        let snapshot = if reference {
            ref_snapshot
        } else {
            nvn_acq_snapshot
        };
        let take_ticket = if reference {
            ref_take
        } else {
            nvn_acq_unref_take_ticket
        };
        let unref = if reference {
            ref_unref
        } else {
            feo_nvn_acquire_unref
        };
        let pace = if reference {
            ref_pace
        } else {
            feo_nvn_acquire_pace
        };
        let sync = if reference {
            ref_acquire
        } else {
            feo_nvn_sync_acquire
        };
        (*s.det_pace).store(-1, SeqCst);
        (*s.det_step).store(0, SeqCst);
        (*s.det_last).store(0, SeqCst);
        (*s.screen_at).store(0, SeqCst);
        (*s.acq_wait_ns).store(seed(), SeqCst);
        (*s.pq_wait_ns).store(!seed(), SeqCst);
        *s.start = 0;
        *s.wait = 0;
        *s.drain = seed() & 63;
        *s.drain_late = 0;
        *s.focus_at = 0;
        *s.settle_at = 0;
        fixture_cap([0, 1, 29, 30, 45, 59, 60, 120][(trial / 8) as usize % 8]);
        DRIVER.with_borrow_mut(|d| d.clock = 1_000_000);
        // The C reference requires an aligned win_t. Exercise the raw guest
        // address on the Rust side with the same contents at an odd offset.
        let mut bytes = [0xabab_abab_abab_ababu64; 27];
        let window = bytes.as_mut_ptr().byte_add(usize::from(!reference)).cast();
        let at = seed() % 40_000_000;
        pace(window, at);
        pace_state(window);
        let (mut ticket, mut next) = (u64::MAX, u64::MAX);
        retain(0);
        snapshot(0, &mut ticket, &mut next);
        assert_eq!((ticket, next), (0, 0));
        assert_eq!(take_ticket(0, &mut next), 0);
        unref(null_mut());

        let handle = calloc(1, size_of::<Wait>());
        let wait = handle.cast::<Wait>();
        assert!(!wait.is_null());
        (*wait).window = if trial.is_multiple_of(13) {
            null_mut()
        } else {
            window
        };
        (*wait).available = if flag(29) != 0 {
            at + 20_000_000
        } else {
            at / 2
        };
        (*wait).ticket = if flag(30) != 0 { seed() } else { 0 };
        (*wait).next = if flag(31) != 0 { !seed() } else { 0 };
        (*wait).refs = 1;
        (*wait).paced = flag(32) & flag(33);
        (*wait).done = match trial % 11 {
            0 => 2,
            1 | 2 => 1,
            _ => 0,
        };
        DRIVER.with_borrow_mut(|d| {
            d.wait = wait;
            d.parking = trial.is_multiple_of(37);
        });
        retain(handle as u64);
        assert_eq!(take_ticket(handle as u64, &mut next), 0);
        assert_eq!(next, 0);
        let timeout =
            [0, 1, 251, 1_000_000, 40_000_000, u64::MAX - 2, u64::MAX, 0][mode() as usize];
        for limit in [timeout, u64::MAX] {
            retain(handle as u64);
            let mut waited = flag(38);
            let ok = sync(handle, limit, &mut waited);
            event("result", ok as u64, waited as u64);
            event(
                "owner",
                (*wait).refs as u64,
                u64::from((*wait).window == window),
            );
            event("wait", (*wait).done as u64, (*wait).paced as u64);
            snapshot(handle as u64, &mut ticket, &mut next);
            event("receipts", ticket, next);
            pace_state(window);
        }
        assert_eq!((*wait).refs, 1);
        if flag(35) == 0 {
            unref(handle);
        } else {
            let last = take_ticket(handle as u64, &mut next);
            event("take", last, next);
        }
        DRIVER.with_borrow_mut(|d| d.wait = null_mut());
    }
}

fn run_case(trial: u32, reference: bool) -> Record {
    DRIVER.set(Driver {
        seed: (u64::from(trial) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        mode: trial % 8,
        ..Driver::default()
    });
    unsafe {
        gate(reference);
        acquire(reference, trial);
    }
    DRIVER.take().record
}

#[unsafe(no_mangle)]
extern "C" fn fixture_run(only_rt: i32) {
    policy_checks();
    if only_rt != 0 {
        return;
    }
    for trial in 0..2048 {
        // The fixture is single-threaded, including the simulated workers.
        unsafe {
            if trial % 17 == 0 {
                std::env::remove_var("DM_DETCLOCK");
            } else {
                std::env::set_var(
                    "DM_DETCLOCK",
                    ["0xFE502A", "16666666", "0", "0123456"][(trial / 11) as usize % 4],
                );
            }
            std::env::set_var("DM_DETCLOCK_PACE", if trial % 7 == 0 { "0" } else { "1" });
        }
        let expected = run_case(trial, true);
        let actual = run_case(trial, false);
        assert_eq!(expected, actual, "scheduler trial {trial}");
        unsafe {
            let s = &feo_nvn_scheduler;
            for slot in [s.start, s.wait, s.drain, s.drain_late] {
                *slot = u64::from(trial) + 1;
            }
            (*s.screen_at).store(SECOND, SeqCst);
            let seq = (*s.settle_seq).load(SeqCst);
            restart_frame_step();
            unlocked(s.acq_mu);
            assert_eq!(DRIVER.take().locks, 1);
            assert_eq!((*s.settle_seq).load(SeqCst), seq.wrapping_add(1));
            assert_eq!((*s.screen_at).load(SeqCst), 0);
            for slot in [s.start, s.wait, s.drain, s.drain_late] {
                assert_eq!(*slot, 0);
            }
        }
    }
    println!(
        "NVN scheduler matched 2,048 suspension cycles, 2,048 display pacing cases and 4,096 deferred waits"
    );
}

// No policy is applied to a live thread. The SDK converts the timebase
// and the policy mock records the exact words that would reach Mach.
#[unsafe(no_mangle)]
extern "C" fn fixture_tid(_: Ptr, id: *mut u64) -> i32 {
    unsafe { *id = DRIVER.with_borrow(|d| d.worker_id) }
    0
}

#[unsafe(no_mangle)]
extern "C" fn fixture_port(_: Ptr) -> u32 {
    DRIVER.with_borrow(|d| d.worker_id as u32)
}

#[unsafe(no_mangle)]
extern "C" fn thr_counts(instructions: *mut u64, cycles: *mut u64) {
    let cpu = DRIVER.with_borrow(|d| d.cpu);
    unsafe {
        *instructions = cpu * 2;
        *cycles = cpu * 3;
    }
}

#[unsafe(no_mangle)]
extern "C" fn fixture_policy(port: u32, flavor: i32, data: *mut u32, count: u32) -> i32 {
    unsafe {
        match flavor {
            1 => assert_eq!(count, 0),
            2 => {
                assert_eq!(count, 4);
                assert_eq!(*data, *data.add(2));
                assert_eq!(*data.add(3), 1);
                event("constraint", *data as u64, *data.add(1) as u64);
            }
            3 => {
                assert_eq!(count, 1);
                assert_eq!(*data, 15);
            }
            _ => unreachable!(),
        }
    }
    event("policy", port as u64, flavor as u64);
    i32::from(mode() == 6 && flavor == 2 && port == 1234)
}

#[unsafe(no_mangle)]
extern "C" fn fixture_info(port: u32, flavor: i32, data: Ptr, count: *mut u32) -> i32 {
    unsafe {
        match flavor {
            4 => {
                assert_eq!(*count, 6);
                data.cast::<u64>()
                    .write_unaligned(u64::from(port) + flag(11) as u64);
            }
            5 => {
                assert_eq!(*count, 28);
                let info = data.cast::<i32>();
                info.add(9).write(92 + (seed() % 10) as i32);
                info.add(10).write(45);
                info.add(5).write(2);
            }
            _ => unreachable!(),
        }
    }
    i32::from(mode() == 7)
}

fn test_policy(trial: u32, reference: bool) -> (Record, Vec<u64>) {
    use realtime::{feo_nvn_rt_acquire, feo_nvn_rt_line, nvn_rt_join, nvn_rt_tick};
    DRIVER.set(Driver {
        seed: (u64::from(trial) + 1).wrapping_mul(0xd134_2543_de82_ef95),
        mode: trial % 8,
        clock: 100_000_000,
        worker_id: 1234,
        ..Driver::default()
    });
    let mut state = vec![0u64; 1112];
    unsafe {
        fixture_reset();
        if !reference {
            // Even a late timer on an empty table must synchronize with
            // teardown before inspecting the number of available slots.
            realtime::check_stalls(0);
            assert_eq!(DRIVER.with_borrow(|d| d.locks), 1);
        }
        let join = if reference { ref_join } else { nvn_rt_join };
        let tick = if reference { ref_tick } else { nvn_rt_tick };
        let acquire = if reference {
            ref_rt
        } else {
            feo_nvn_rt_acquire
        };
        let line = if reference { ref_line } else { feo_nvn_rt_line };
        let report = |size: usize| {
            let mut bytes = [-1i8; 2048];
            line(bytes.as_mut_ptr(), size);
            let result = CStr::from_ptr(bytes.as_ptr()).to_str().unwrap().to_owned();
            DRIVER.with_borrow_mut(|d| d.record.messages.push(result));
        };
        report(64);
        tick(null_mut());
        let period = [8_333_333, 16_666_666, 33_333_333, 50_000_000, 1_000_000][trial as usize % 5];
        fixture_cap(1);
        acquire(period);
        DRIVER.with_borrow_mut(|d| d.worker_id = 9876);
        let multiple = !trial.is_multiple_of(3);
        if multiple {
            fixture_previous();
        }
        let replay = join(c"replay".as_ptr());
        let encoder = join(c"encode".as_ptr());
        DRIVER.with_borrow_mut(|d| d.worker_id = 1234);
        let mut frame = 1;
        for i in 0..251 {
            frame += if i % 17 == 0 { 3 } else { 1 };
            if i == 127 && flag(29) != 0 {
                frame = 1
            }
            if i == 174 && multiple {
                fixture_transfer();
            }
            fixture_cap(frame);
            let change = if i > 124 && flag(19) != 0 {
                1_000_000
            } else {
                0
            };
            acquire(period + change);
            tick(replay);
            tick(encoder);
            if i % 13 == 0 {
                tick(encoder)
            }
            if i == 130 {
                let extra = if flag(5) == 0 {
                    200_000_000
                } else {
                    500_000_000
                };
                let now = DRIVER.with_borrow(|d| d.clock) + extra;
                if reference {
                    ref_stall(now)
                } else {
                    realtime::check_stalls(now)
                }
            }
            if i == 150 {
                report((seed() % 500 + 1) as usize)
            }
        }
        for _ in 0..8 {
            event(
                "register",
                u64::from(join(c"additional".as_ptr()).is_null()),
                0,
            );
        }
        report(2048);
        event("computation", fixture_comp().to_bits(), 0);
        fixture_slots(state.as_mut_ptr().cast());
    }
    (DRIVER.take().record, state)
}

fn policy_checks() {
    for trial in 0..256 {
        let (expected, left) = test_policy(trial, true);
        let (actual, right) = test_policy(trial, false);
        assert_eq!(expected.messages, actual.messages, "policy log {trial}");
        assert_eq!(expected.events, actual.events, "policy events {trial}");
        for (word, (a, b)) in left.into_iter().zip(right).enumerate() {
            assert_eq!(a, b, "policy state {trial} word {word}");
        }
    }
    println!("NVN thread policy matched 256 synthetic workloads with 251 frames each");
}
