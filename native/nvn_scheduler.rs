// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// The graphics gate also covers Vulkan and GL submits. Suspension closes the
// gate before dropping presents. Only the last drain or a foreground resume
// after that drain may admit new work. Keep the locks shared with teardown.
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr::null_mut,
    sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, Ordering::SeqCst},
};

type Ptr = *mut c_void;
type Text = *const c_char;
type Callback = unsafe extern "C" fn(Ptr);

const SECOND: u64 = 1_000_000_000;
const CLOCK_UPTIME_RAW: u32 = 8;
const UTILITY: isize = 0x11;
const USER_INITIATED: isize = 0x19;

// The pointer table is constant. Plain fields belong to the mutex above
// them. No Rust borrow of a wait or a window spans a callback or a sleep.
#[repr(C)]
struct State {
    susp_mu: Ptr,
    susp_cv: Ptr,
    suspended: *mut i32,
    inflight: *mut i32,
    background: *mut i32,
    draining: *mut i32,
    generation: *mut u64,
    archive: *const AtomicI32,
    step: *const AtomicPtr<c_char>,
    acq_mu: Ptr,
    acq_cv: Ptr,
    det_pace: *const AtomicI32,
    det_step: *const AtomicU64,
    det_last: *const AtomicU64,
    screen_at: *const AtomicU64,
    acq_wait_ns: *const AtomicU64,
    pq_wait_ns: *const AtomicU64,
    settle_seq: *const AtomicU64,
    start: *mut u64,
    wait: *mut u64,
    drain: *mut u64,
    drain_late: *mut u64,
    focus_at: *mut u64,
    settle_at: *mut u64,
}

// acq_wait_t is a host allocation. The window is guest memory and may be
// unaligned. Its only write here is the display-link follow flag.
#[repr(C)]
struct Wait {
    window: Ptr,
    available: u64,
    ticket: u64,
    next: u64,
    refs: u32,
    paced: i32,
    done: i32,
}
const FOLLOW: usize = 188;
const _: () = {
    assert!(
        size_of::<Wait>() == 48 && offset_of!(Wait, refs) == 32 && offset_of!(Wait, done) == 40
    );
    assert!(size_of::<State>() == 24 * size_of::<Ptr>());
};

unsafe extern "C" {
    static feo_nvn_scheduler: State;
    fn feo_nvn_scheduler_group() -> Ptr;
    fn feo_nvn_scheduler_unpaced(window: Ptr) -> i32;
    fn feo_nvn_scheduler_ready(window: Ptr) -> i32;
    fn feo_nvn_scheduler_wait(window: Ptr, timeout: u64) -> i32;
    fn feo_nvn_scheduler_sleep(deadline: u64);
    fn feo_nvn_host_work(delta: i32);
    fn feo_nvn_pc_fps_step_cap() -> i32;
    fn feo_nvn_present_period(window: *const c_void) -> u64;
    fn feo_nvn_present_row(frame: u64, name: Text, value: f64);
    #[cfg_attr(test, link_name = "fixture_scheduler_mutex_lock")]
    fn pthread_mutex_lock(mu: Ptr) -> i32;
    fn pthread_mutex_unlock(mu: Ptr) -> i32;
    #[cfg_attr(test, link_name = "fixture_pthread_cond_broadcast")]
    fn pthread_cond_broadcast(cv: Ptr) -> i32;
    #[cfg_attr(test, link_name = "fixture_pthread_cond_wait")]
    fn pthread_cond_wait(cv: Ptr, mu: Ptr) -> i32;
    #[cfg_attr(test, link_name = "fixture_pthread_cond_timedwait_relative_np")]
    fn pthread_cond_timedwait_relative_np(cv: Ptr, mu: Ptr, delay: *const [i64; 2]) -> i32;
    #[cfg_attr(test, link_name = "fixture_clock_gettime_nsec_np")]
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    #[cfg_attr(test, link_name = "fixture_dispatch_get_global_queue")]
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Ptr;
    #[cfg_attr(test, link_name = "fixture_dispatch_group_async_f")]
    fn dispatch_group_async_f(group: Ptr, queue: Ptr, context: Ptr, handler: Callback);
    #[cfg_attr(test, link_name = "fixture_dispatch_async_f")]
    fn dispatch_async_f(queue: Ptr, context: Ptr, handler: Callback);
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(text: Text) -> i32;
    fn strtoull(text: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn free(ptr: Ptr);
    fn dm_log(format: Text, ...);
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn dm_thread_native_wait(entering: i32);
    fn dm_vk_drain();
    fn dm_gl_drain();
    fn dm_fstep_settle();
    fn dm_detclock_enabled() -> i32;
    fn dm_nvn_frame_count() -> u64;
    fn dm_focus_in_since() -> u64;
    fn now_ns() -> u64;
    fn guest_ns() -> u64;
    fn mtl_arch_save(wait_ms: i32, ending: i32);
    fn mtl_warm_stop();
    fn mtl_set_present_suspended(on: i32);
    fn mtl_drop_queued_presents();
    fn mtl_suspend_drain();
    fn mtl_snap_on() -> i32;
    fn mtl_link_active() -> i32;
    fn mtl_link_screen_slow(rate: i32) -> i32;
    fn mtl_link_stalled() -> i32;
    fn mtl_link_silent() -> i32;
    fn mtl_link_drain_take_ns() -> u64;
    fn mtl_present_screen_ready() -> i32;
    fn mtl_present_screen_wait_timeout(period: f64, timeout: u64, waited: *mut u64) -> i32;
    fn mtl_snap_acquire_ready() -> i32;
    fn mtl_snap_acquire_wait_timeout(timeout: u64, waited: *mut u64) -> i32;
    fn nvn_queue_present_gpu_ready(ticket: u64, texture: i32) -> i32;
    fn nvn_queue_present_gpu_wait_timeout(ticket: u64, timeout: u64, texture: i32) -> i32;
    fn nvn_queue_present_release(ticket: u64);
}

struct Lock(Ptr);

impl Lock {
    unsafe fn take(mu: Ptr) -> Self {
        unsafe { pthread_mutex_lock(mu) };
        Self(mu)
    }

    unsafe fn wait_for(&self, cv: Ptr, ns: u64) {
        let delay = [(ns / SECOND) as i64, (ns % SECOND) as i64];
        unsafe { pthread_cond_timedwait_relative_np(cv, self.0, &delay) };
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

// With the cap off there is no frame-step tick to consume the first
// acquire sample. Drop it under the same lock as pace() before stepping
// again. No queue receipts or in-flight image availability change hands.
pub(crate) unsafe fn restart_frame_step() {
    unsafe {
        let s = &feo_nvn_scheduler;
        let _guard = Lock::take(s.acq_mu);
        *s.start = 0;
        *s.wait = 0;
        *s.drain = 0;
        *s.drain_late = 0;
        (*s.screen_at).store(0, SeqCst);
        dm_fstep_settle();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_enter() {
    unsafe {
        let s = &feo_nvn_scheduler;
        let guard = Lock::take(s.susp_mu);
        while *s.suspended != 0 && dm_teardown_is_parking() == 0 {
            pthread_cond_wait(s.susp_cv, guard.0);
        }
        let parking = *s.suspended != 0 && dm_teardown_is_parking() != 0;
        if !parking {
            *s.inflight += 1;
        }
        drop(guard);
        if parking {
            dm_teardown_check_current_thread();
        }
        feo_nvn_host_work(1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_leave() {
    unsafe {
        feo_nvn_host_work(-1);
        let s = &feo_nvn_scheduler;
        let _guard = Lock::take(s.susp_mu);
        *s.inflight -= 1;
        pthread_cond_broadcast(s.susp_cv);
    }
}

unsafe fn resume_locked(s: &State) {
    unsafe {
        mtl_set_present_suspended(0);
        *s.suspended = 0;
        dm_fstep_settle();
        pthread_cond_broadcast(s.susp_cv);
    }
}

unsafe extern "C" fn drain_worker(_: Ptr) {
    unsafe {
        let s = &feo_nvn_scheduler;
        mtl_drop_queued_presents();
        {
            let guard = Lock::take(s.susp_mu);
            loop {
                if *s.inflight == 0 {
                    break;
                }
                pthread_cond_wait(s.susp_cv, guard.0);
            }
        }
        // Queue drains may themselves block on other workers. Leave the
        // gate unlocked so foreground and timeout callbacks can progress.
        let step = &*s.step;
        step.store(c"the Vulkan queue".as_ptr().cast_mut(), SeqCst);
        dm_vk_drain();
        step.store(c"the OpenGL queue".as_ptr().cast_mut(), SeqCst);
        dm_gl_drain();
        step.store(
            c"Metal presents, copies or submissions".as_ptr().cast_mut(),
            SeqCst,
        );
        mtl_suspend_drain();

        let guard = Lock::take(s.susp_mu);
        *s.draining = 0;
        let background = *s.background != 0;
        if background {
            pthread_cond_broadcast(s.susp_cv);
        } else {
            resume_locked(s);
        }
        drop(guard);
        if background {
            dm_log(c"[dm] [nvn] graphics suspended: in-flight GPU work drained".as_ptr());
        } else {
            dm_log(c"[dm] [nvn] graphics resumed: in-flight GPU work drained".as_ptr());
        }
    }
}

unsafe extern "C" fn archive_worker(_: Ptr) {
    unsafe {
        mtl_arch_save(0, 0);
        (*feo_nvn_scheduler.archive).store(0, SeqCst);
    }
}

unsafe extern "C" fn suspend_timeout(step: Ptr) {
    unsafe {
        dm_log(c"[dm] [RED] suspend: graphics did not drain in 3 s while waiting for %s; new work stays paused until the drain finishes and the app is in the foreground".as_ptr(), step);
    }
}

unsafe fn enqueue(qos: isize, worker: Callback) {
    unsafe {
        dispatch_group_async_f(
            feo_nvn_scheduler_group(),
            dispatch_get_global_queue(qos, 0),
            null_mut(),
            worker,
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_suspend(on: i32) {
    unsafe {
        let deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW).wrapping_add(3 * SECOND);
        let s = &feo_nvn_scheduler;
        let guard = Lock::take(s.susp_mu);
        if on == 0 {
            *s.background = 0;
            let resumed = *s.suspended != 0 && *s.draining == 0;
            if resumed {
                resume_locked(s);
            } else {
                pthread_cond_broadcast(s.susp_cv);
            }
            drop(guard);
            if resumed {
                dm_log(c"[dm] [nvn] graphics resumed".as_ptr());
            }
            return;
        }
        if *s.background == 0 && (*s.archive).swap(1, SeqCst) == 0 {
            enqueue(UTILITY, archive_worker);
        }
        *s.background = 1;
        if *s.suspended == 0 {
            *s.suspended = 1;
            *s.draining = 1;
            *s.generation = (*s.generation).wrapping_add(1);
            mtl_set_present_suspended(1);
            (*s.step).store(
                c"queued presents or graphics calls already in progress"
                    .as_ptr()
                    .cast_mut(),
                SeqCst,
            );
            enqueue(USER_INITIATED, drain_worker);
        }
        let generation = *s.generation;
        loop {
            if *s.draining == 0 || *s.background == 0 || generation != *s.generation {
                break;
            }
            let now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
            if now >= deadline {
                let step = (*s.step).load(SeqCst);
                drop(guard);
                if !step.is_null() {
                    dispatch_async_f(
                        dispatch_get_global_queue(UTILITY, 0),
                        step.cast(),
                        suspend_timeout,
                    );
                }
                return;
            }
            guard.wait_for(s.susp_cv, deadline - now);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_quit(wait_ms: i32) {
    unsafe { mtl_arch_save(wait_ms, 1) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_quit_begin() {
    unsafe {
        mtl_warm_stop();
        mtl_arch_save(0, 0);
    }
}

// The queue owns its own lock when retaining or dropping a sync handle.
// Its final drop must return receipts to the caller for disposal there.
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_acq_ref(handle: u64) {
    if handle != 0 {
        unsafe {
            let _guard = Lock::take(feo_nvn_scheduler.acq_mu);
            let wait = handle as *mut Wait;
            (*wait).refs = (*wait).refs.wrapping_add(1);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_acq_unref_take_ticket(handle: u64, next: *mut u64) -> u64 {
    unsafe {
        *next = 0;
        if handle == 0 {
            return 0;
        }
        let _guard = Lock::take(feo_nvn_scheduler.acq_mu);
        let wait = handle as *mut Wait;
        (*wait).refs = (*wait).refs.wrapping_sub(1);
        if (*wait).refs != 0 {
            return 0;
        }
        let ticket = (*wait).ticket;
        *next = (*wait).next;
        free(wait.cast());
        ticket
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_acq_snapshot(handle: u64, ticket: *mut u64, next: *mut u64) {
    unsafe {
        if handle == 0 {
            *ticket = 0;
            *next = 0;
        } else {
            let _guard = Lock::take(feo_nvn_scheduler.acq_mu);
            let wait = handle as *const Wait;
            *ticket = (*wait).ticket;
            *next = (*wait).next;
        }
    }
}

unsafe fn release(ticket: u64, next: u64) {
    for receipt in [ticket, next] {
        if receipt != 0 {
            unsafe { nvn_queue_present_release(receipt) };
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_acquire_unref(wait: Ptr) {
    unsafe {
        let mut next = 0;
        let ticket = nvn_acq_unref_take_ticket(wait as u64, &mut next);
        release(ticket, next);
    }
}

impl State {
    unsafe fn deterministic_pace(&self) -> bool {
        unsafe {
            let pace = &*self.det_pace;
            let cached = pace.load(SeqCst);
            if cached >= 0 {
                return cached != 0;
            }
            let enabled = getenv(c"DM_DETCLOCK_PACE".as_ptr());
            let duration = getenv(c"DM_DETCLOCK".as_ptr());
            let step = if duration.is_null() {
                0
            } else {
                strtoull(duration, null_mut(), 0)
            };
            (*self.det_step).store(step, SeqCst);
            let active = !enabled.is_null() && atoi(enabled) != 0 && step != 0;
            pace.store(i32::from(active), SeqCst);
            active
        }
    }

    // A cap below 60 Hz holds multiple vsyncs per present.
    unsafe fn deterministic_step(&self) -> u64 {
        unsafe {
            let cap = feo_nvn_pc_fps_step_cap();
            let step = (*self.det_step).load(SeqCst);
            if (1..60).contains(&cap) {
                step.wrapping_mul(60) / cap as u64
            } else {
                step
            }
        }
    }
}

unsafe fn link_paces(window: Ptr) -> bool {
    unsafe {
        if mtl_link_active() == 0 {
            return false;
        }
        let period = feo_nvn_present_period(window);
        let rate = if period == 0 {
            0
        } else {
            (1e9 / period as f64 + 0.5) as i32
        };
        mtl_link_screen_slow(rate) == 0
    }
}

unsafe fn stalled(snap: bool) -> bool {
    unsafe { snap && mtl_link_active() != 0 && mtl_link_stalled() != 0 }
}

// A zero timeout probes all three stages before consuming any of them.
unsafe fn pace_ready(window: Ptr, at: u64) -> bool {
    unsafe {
        if dm_detclock_enabled() == 0 {
            let snap = mtl_snap_on() != 0;
            if feo_nvn_scheduler_unpaced(window) == 0 {
                let ready = if !stalled(snap) && link_paces(window) {
                    feo_nvn_scheduler_ready(window) != 0
                } else {
                    at <= now_ns()
                };
                if !ready {
                    return false;
                }
            }
            if feo_nvn_scheduler_unpaced(window) == 0 && mtl_present_screen_ready() == 0 {
                return false;
            }
        } else {
            let s = &feo_nvn_scheduler;
            if s.deterministic_pace() {
                let last = (*s.det_last).load(SeqCst);
                if last != 0 && now_ns() < last.wrapping_add(s.deterministic_step()) {
                    return false;
                }
            }
        }
        mtl_snap_acquire_ready() != 0
    }
}

#[derive(Clone, Copy)]
struct Budget {
    timeout: u64,
    deadline: u64,
    waited: *mut i32,
}

impl Budget {
    unsafe fn remaining(self) -> u64 {
        match self.timeout {
            0 | u64::MAX => self.timeout,
            _ => self.deadline.saturating_sub(unsafe { now_ns() }),
        }
    }

    unsafe fn sleep(self, target: u64) -> bool {
        unsafe {
            *self.waited = 1;
            feo_nvn_scheduler_sleep(target.min(self.deadline));
        }
        self.deadline >= target
    }

    // A silent link falls back to the host clock after two refreshes.
    // Distinguish a failed short wait from a switch to clock pacing.
    unsafe fn follow(self, window: Ptr, period: u64, at: u64, future: bool) -> Option<bool> {
        unsafe {
            let snap = mtl_snap_on() != 0;
            if feo_nvn_scheduler_unpaced(window) != 0 {
                return Some(true);
            }
            let sleep = if !stalled(snap) && link_paces(window) {
                let limit = period.max(SECOND / 60).wrapping_mul(2);
                if feo_nvn_scheduler_ready(window) == 0 {
                    *self.waited = 1;
                }
                if self.timeout < limit {
                    if mtl_link_silent() == 0 || feo_nvn_scheduler_ready(window) != 0 {
                        return (feo_nvn_scheduler_wait(window, self.timeout) != 0).then_some(true);
                    }
                } else if feo_nvn_scheduler_wait(window, limit) != 0 {
                    return Some(true);
                }
                at > now_ns()
            } else {
                future
            };
            (!sleep || self.sleep(at)).then_some(false)
        }
    }

    unsafe fn pace(self, window: Ptr, at: u64) -> bool {
        unsafe {
            let s = &feo_nvn_scheduler;
            let now = if dm_detclock_enabled() != 0 {
                guest_ns()
            } else {
                now_ns()
            };
            let future = at > now;
            let mut follow = true;
            let mut elapsed = 0;
            let mut drain = 0;
            if dm_detclock_enabled() == 0 {
                let period = feo_nvn_present_period(window);
                let start = now_ns();
                let Some(link) = self.follow(window, period, at, future) else {
                    return false;
                };
                follow = link;
                if feo_nvn_scheduler_unpaced(window) == 0 {
                    let mut screen = 0;
                    if mtl_present_screen_wait_timeout(
                        period as f64 / 1e9,
                        self.remaining(),
                        &mut screen,
                    ) == 0
                    {
                        return false;
                    }
                    if screen != 0 {
                        *self.waited = 1;
                        (*s.screen_at).store(now_ns(), SeqCst);
                    }
                }
                drain = mtl_link_drain_take_ns();
                elapsed = now_ns().wrapping_sub(start);
            } else if s.deterministic_pace() {
                let time = now_ns();
                let step = s.deterministic_step();
                let last = (*s.det_last).load(SeqCst);
                let target = last.wrapping_add(step);
                if last != 0 && time < target && !self.sleep(target) {
                    return false;
                }
                (*s.det_last).store(now_ns(), SeqCst);
            }
            let mut snap = 0;
            if mtl_snap_acquire_wait_timeout(self.remaining(), &mut snap) == 0 {
                return false;
            }
            if snap != 0 {
                *self.waited = 1;
            }
            elapsed = elapsed.wrapping_add(snap);
            (*s.acq_wait_ns).fetch_add(elapsed, SeqCst);
            let late = if future {
                now_ns().saturating_sub(at)
            } else {
                0
            };
            feo_nvn_present_row(
                dm_nvn_frame_count(),
                c"@late_ms".as_ptr(),
                late as f64 / 1e6,
            );

            let _guard = Lock::take(s.acq_mu);
            window
                .byte_add(FOLLOW)
                .cast::<i32>()
                .write_unaligned(i32::from(follow));
            if *s.start == 0 {
                *s.start = now_ns();
                *s.wait = elapsed;
                *s.drain = (*s.drain).wrapping_add(drain);
                *s.focus_at = dm_focus_in_since();
                *s.settle_at = (*s.settle_seq).load(SeqCst);
            } else {
                *s.drain_late = (*s.drain_late).wrapping_add(drain);
            }
            true
        }
    }

    unsafe fn gpu(self, ticket: u64, texture: i32) -> bool {
        unsafe {
            if ticket == 0 {
                return true;
            }
            if nvn_queue_present_gpu_ready(ticket, texture) == 0 {
                *self.waited = 1;
            }
            let left = self.remaining();
            let start = now_ns();
            if nvn_queue_present_gpu_wait_timeout(ticket, left, texture) == 0 {
                return false;
            }
            (*feo_nvn_scheduler.pq_wait_ns).fetch_add(now_ns().wrapping_sub(start), SeqCst);
            true
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_acquire_pace(window: Ptr, at: u64) {
    let mut waited = 0;
    let budget = Budget {
        timeout: u64::MAX,
        deadline: u64::MAX,
        waited: &mut waited,
    };
    unsafe { budget.pace(window, at) };
}

// done = 0 (pending), 1 (one active waiter), 2 (finished or abandoned).
// A timed-out GPU wait leaves pacing completed for the next waiter.
unsafe fn run(wait: *mut Wait, budget: Budget) -> bool {
    unsafe {
        let s = &feo_nvn_scheduler;
        let guard = Lock::take(s.acq_mu);
        loop {
            if dm_teardown_is_parking() != 0 {
                drop(guard);
                dm_teardown_check_current_thread();
                return true;
            }
            match (*wait).done {
                0 => break,
                2 => return true,
                _ if budget.timeout == 0 => return false,
                _ => {}
            }
            *budget.waited = 1;
            let left = budget.remaining();
            if left == 0 {
                return false;
            }
            dm_thread_native_wait(1);
            if budget.timeout == u64::MAX {
                pthread_cond_wait(s.acq_cv, guard.0);
            } else {
                guard.wait_for(s.acq_cv, left);
            }
            dm_thread_native_wait(0);
        }
        (*wait).done = 1;
        let window = (*wait).window;
        let at = (*wait).available;
        let (ticket, next) = ((*wait).ticket, (*wait).next);
        let paced = (*wait).paced != 0;
        drop(guard);

        let ok = if window.is_null() {
            true
        } else if budget.timeout == 0
            && ((!paced && !pace_ready(window, at))
                || (ticket != 0 && nvn_queue_present_gpu_ready(ticket, 1) == 0)
                || (next != 0 && nvn_queue_present_gpu_ready(next, 0) == 0))
        {
            false
        } else {
            // Let another thread on the guest core run while we block.
            if budget.timeout != 0 {
                dm_thread_native_wait(1);
            }
            let mut ready = true;
            if !paced {
                let remaining = Budget {
                    timeout: budget.remaining(),
                    ..budget
                };
                ready = remaining.pace(window, at);
                if ready {
                    let _guard = Lock::take(s.acq_mu);
                    (*wait).paced = 1;
                }
            }
            let ready = ready && budget.gpu(ticket, 1) && budget.gpu(next, 0);
            if budget.timeout != 0 {
                dm_thread_native_wait(0);
            }
            ready
        };
        let guard = Lock::take(s.acq_mu);
        let receipts = if ok {
            let pair = ((*wait).ticket, (*wait).next);
            (*wait).ticket = 0;
            (*wait).next = 0;
            (*wait).window = null_mut();
            (*wait).done = 2;
            pair
        } else {
            (*wait).done = 0;
            (0, 0)
        };
        pthread_cond_broadcast(s.acq_cv);
        drop(guard);
        release(receipts.0, receipts.1);
        ok
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_sync_acquire(wait: Ptr, timeout: u64, waited: *mut i32) -> i32 {
    unsafe {
        let budget = Budget {
            timeout,
            deadline: now_ns().saturating_add(timeout),
            waited,
        };
        let ok = run(wait.cast(), budget);
        feo_nvn_acquire_unref(wait);
        i32::from(ok)
    }
}

// The acquire, queue and encode workers each declare their own CPU budget.
// Check the deadline and native thread ID under the policy table lock.
mod realtime {
    use super::*;
    use core::{
        cell::Cell,
        ffi::CStr,
        sync::atomic::{AtomicBool, Ordering::Relaxed},
    };
    use std::sync::OnceLock;

    const SLOTS: usize = 8;
    const WINDOW: usize = 120;
    const THREAD_CPU: u32 = 16;
    const IDENTIFIER: i32 = 4;
    const EXTENDED: i32 = 5;
    const STANDARD: i32 = 1;
    const CONSTRAINT: i32 = 2;
    const PRECEDENCE: i32 = 3;

    #[repr(C)]
    struct Samples {
        frame: u64,
        cpu: u64,
        window: [f64; WINDOW],
        count: i32,
        computation: f64,
    }

    #[repr(C)]
    struct Thread {
        name: AtomicPtr<c_char>,
        port: u32,
        tid: u64,
        acquire: i32,
        samples: Samples,
        last_cycles: u64,
        period: AtomicU64,
        micros: AtomicU64,
        declarations: u32,
        retired: i32,
        seen: AtomicU64,
        ready: AtomicI32,
        priority: AtomicI32,
        base: AtomicI32,
        policy: AtomicI32,
        frames: AtomicU64,
        demoted: AtomicU64,
        cpu: AtomicU64,
        cycles: AtomicU64,
    }

    #[repr(C)]
    struct Table {
        slots: *mut Thread,
        count: *const AtomicI32,
        period: *const AtomicU64,
        frame: *const AtomicU64,
        mutex: Ptr,
        warnings: *mut i32,
        timer: *mut Ptr,
        initialized: *mut i32,
    }

    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    const _: () = {
        assert!(
            size_of::<Thread>() == 1112
                && offset_of!(Thread, samples) == 32
                && offset_of!(Thread, frames) == 1080
        );
        assert!(size_of::<Samples>() == 992 && offset_of!(Samples, computation) == 984);
    };

    unsafe extern "C" {
        static feo_nvn_rt_state: Table;
        fn feo_nvn_rt_cycles() -> u64;
        fn feo_nvn_rt_comp(ms: f64);
        fn snprintf(out: *mut c_char, len: usize, format: Text, ...) -> i32;
        fn pthread_self() -> Ptr;
        #[cfg_attr(test, link_name = "fixture_port")]
        fn pthread_mach_thread_np(thread: Ptr) -> u32;
        #[cfg_attr(test, link_name = "fixture_tid")]
        fn pthread_threadid_np(thread: Ptr, id: *mut u64) -> i32;
        #[cfg_attr(test, link_name = "fixture_info")]
        fn thread_info(thread: u32, flavor: i32, data: Ptr, count: *mut u32) -> i32;
        #[cfg_attr(test, link_name = "fixture_policy")]
        fn thread_policy_set(thread: u32, flavor: i32, data: *mut u32, count: u32) -> i32;
        fn mach_timebase_info(info: *mut Timebase) -> i32;
        static _dispatch_source_type_timer: u8;
        fn dispatch_source_create(kind: *const u8, handle: usize, mask: usize, queue: Ptr) -> Ptr;
        fn dispatch_time(when: u64, delta: i64) -> u64;
        fn dispatch_source_set_timer(timer: Ptr, start: u64, interval: u64, leeway: u64);
        fn dispatch_source_set_event_handler_f(timer: Ptr, handler: Callback);
        fn dispatch_resume(timer: Ptr);
    }

    fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| unsafe {
            let e = getenv(c"DM_RT".as_ptr());
            let enabled = e.is_null() || CStr::from_ptr(e) != c"0";
            if !enabled {
                dm_log(
                    c"[dm] [nvn] DM_RT=0: no thread gets a time-constraint policy (QoS only)"
                        .as_ptr(),
                );
            }
            enabled
        })
    }

    fn allowed(acquire: bool) -> bool {
        static FRAME: OnceLock<bool> = OnceLock::new();
        enabled() && (acquire || *FRAME.get_or_init(||unsafe{
            let e = getenv(c"DM_RT_FRAME".as_ptr());
            let enabled = e.is_null() || CStr::from_ptr(e) != c"0";
            if !enabled {
                dm_log(c"[dm] [nvn] DM_RT_FRAME=0: only the acquire thread declares a time-constraint policy".as_ptr());
            }
            enabled
        }))
    }

    fn fixed_ms() -> i32 {
        static FIXED: OnceLock<i32> = OnceLock::new();
        *FIXED.get_or_init(|| unsafe {
            let e = getenv(c"DM_RT_COMP".as_ptr());
            if e.is_null() || *e == 0 || CStr::from_ptr(e) == c"auto" {
                -1
            } else {
                atoi(e)
            }
        })
    }

    impl Samples {
        fn sample(&mut self, frame: u64, cpu: u64, period: u64) -> f64 {
            if self.frame == 0 || frame < self.frame {
                self.frame = frame;
                self.cpu = cpu;
                return 0.0;
            }
            if frame == self.frame {
                return 0.0;
            }
            self.window[self.count as usize] =
                cpu.wrapping_sub(self.cpu) as f64 / 1e6 / (frame - self.frame) as f64;
            self.frame = frame;
            self.cpu = cpu;
            self.count += 1;
            if self.count < WINDOW as i32 {
                return 0.0;
            }
            self.count = 0;
            // Selection is linear and leaves the original sampling window intact.
            let mut sorted = self.window;
            let (_, p90, tail) = sorted.select_nth_unstable_by(WINDOW * 9 / 10, f64::total_cmp);
            let peak = tail.iter().copied().fold(*p90, f64::max);
            let need = (*p90 * 1.25)
                .max(peak * 1.1)
                .min(period as f64 / 1e6 * 0.9)
                .max(1.0);
            if self.computation == 0.0
                || need > self.computation * 1.15
                || need < self.computation * 0.85
            {
                need
            } else {
                0.0
            }
        }
    }

    unsafe fn tid() -> u64 {
        let mut id = 0;
        unsafe { pthread_threadid_np(null_mut(), &mut id) };
        id
    }

    unsafe fn initialize(t: *mut Thread, name: Text, acquire: bool, id: u64) {
        unsafe {
            (*t).name.store(name.cast_mut(), SeqCst);
            (*t).acquire = i32::from(acquire);
            (*t).tid = id;
            (*t).port = pthread_mach_thread_np(pthread_self());
            (&raw mut (*t).samples).write_bytes(0, 1);
            (*t).last_cycles = 0;
            (*t).declarations = 0;
            (*t).retired = 0;
            for counter in [
                &(*t).period,
                &(*t).micros,
                &(*t).seen,
                &(*t).frames,
                &(*t).demoted,
                &(*t).cpu,
                &(*t).cycles,
            ] {
                counter.store(0, SeqCst);
            }
            (*t).ready.store(1, SeqCst);
        }
    }

    unsafe fn register(name: Text, acquire: bool) -> *mut Thread {
        unsafe {
            let table = &feo_nvn_rt_state;
            let i = (*table.count).fetch_add(1, SeqCst) as usize;
            if i >= SLOTS {
                (*table.count).fetch_sub(1, SeqCst);
                return null_mut();
            }
            let t = table.slots.add(i);
            initialize(t, name, acquire, tid());
            t
        }
    }

    unsafe fn slots() -> impl Iterator<Item = *mut Thread> {
        unsafe {
            let table = &feo_nvn_rt_state;
            let n = ((*table.count).load(SeqCst) as usize).min(SLOTS);
            (0..n)
                .map(|i| table.slots.add(i))
                .filter(|&t| (*t).ready.load(SeqCst) != 0)
        }
    }

    unsafe fn declare(t: *mut Thread, period: u64, requested: f64) {
        static TIMEBASE: OnceLock<Timebase> = OnceLock::new();
        unsafe {
            let tb = TIMEBASE.get_or_init(|| {
                let mut tb = Timebase { numer: 0, denom: 0 };
                mach_timebase_info(&mut tb);
                tb
            });
            let ms = requested.min(period as f64 * 0.9 / 1e6).max(1.0);
            let ns = (ms * 1e6) as u64;
            let ticks = |v: u64| (v.wrapping_mul(tb.denom as u64) / tb.numer as u64) as u32;
            let mut policy = [ticks(period), ticks(ns), ticks(period), 1];
            let ok = thread_policy_set((*t).port, CONSTRAINT, policy.as_mut_ptr(), 4) == 0;
            if ok {
                (*t).samples.computation = ms;
                (*t).period.store(period, SeqCst);
                (*t).micros.store(ns / 1000, SeqCst);
                if (*t).acquire != 0 {
                    feo_nvn_rt_comp(ms)
                }
            }
            (*t).declarations = (*t).declarations.wrapping_add(1);
            let n = (*t).declarations;
            if n <= 20 || !ok {
                dm_log(c"[dm] [nvn] %s time-constraint policy (period %.3f ms, computation %.3f ms) %s%s".as_ptr(),
                    (*t).name.load(SeqCst),period as f64 / 1e6,ms,
                    if ok { c"set" } else { c"failed to set" }.as_ptr(),
                    if n==20 {c"; further declarations of this thread only in the thread policy line"} else {c""}.as_ptr());
            }
        }
    }

    unsafe fn tick(t: *mut Thread, period: u64) {
        unsafe {
            let f = (*feo_nvn_rt_state.frame).load(Relaxed);
            let declared = (*t).period.load(Relaxed);
            let acquire = (*t).acquire != 0;
            let moved =
                period != 0 && period != declared && (acquire || (*t).samples.computation > 0.0);
            let previous = (*t).samples.frame;
            if f != previous {
                let cpu = clock_gettime_nsec_np(THREAD_CPU);
                let cycles = feo_nvn_rt_cycles();
                if previous != 0 && f > previous {
                    // thread_extended_info has 28 natural_t words. Darwin
                    // returns policy at word 5, current and base at 9 and 10.
                    let mut info = [0i32; 28];
                    let mut count = 28;
                    if thread_info((*t).port, EXTENDED, info.as_mut_ptr().cast(), &mut count) == 0 {
                        (*t).priority.store(info[9], SeqCst);
                        (*t).base.store(info[10], SeqCst);
                        (*t).policy.store(info[5], SeqCst);
                        if declared != 0 && info[9] < 97 {
                            (*t).demoted.fetch_add(1, SeqCst);
                        }
                    }
                    (*t).frames.fetch_add(1, SeqCst);
                    (*t).cpu
                        .fetch_add(cpu.wrapping_sub((*t).samples.cpu), SeqCst);
                    (*t).cycles
                        .fetch_add(cycles.wrapping_sub((*t).last_cycles), SeqCst);
                }
                (*t).last_cycles = cycles;
                let need = (*t)
                    .samples
                    .sample(f, cpu, if period == 0 { declared } else { period });
                if need > 0.0
                    && period != 0
                    && allowed(acquire)
                    && !(acquire && fixed_ms() > 0)
                    && (declared != 0 || !acquire)
                {
                    declare(t, period, need);
                    return;
                }
            }
            if moved && allowed(acquire) {
                let fixed = if acquire { fixed_ms() } else { -1 };
                let ms = if fixed > 0 {
                    fixed as f64
                } else if (*t).samples.computation > 0.0 {
                    (*t).samples.computation
                } else {
                    2.0
                };
                declare(t, period, ms);
            }
        }
    }

    unsafe fn retire(t: *mut Thread, stalled: bool, elapsed: u64) {
        unsafe {
            let port = (*t).port;
            let mut identity = [0u64; 3];
            let mut count = 6;
            let same = thread_info(port, IDENTIFIER, identity.as_mut_ptr().cast(), &mut count) == 0
                && identity[0] == (*t).tid;
            let declared = (*t).period.load(SeqCst) != 0;
            if same && declared {
                thread_policy_set(port, STANDARD, &mut 0, 0);
                thread_policy_set(port, PRECEDENCE, &mut 15, 1);
            }
            if stalled {
                let warn = feo_nvn_rt_state.warnings;
                *warn += 1;
                if *warn <= 8 {
                    dm_log(
                        c"[dm] [nvn] acquire thread %llu has not acquired for %.0f ms%s".as_ptr(),
                        (*t).tid,
                        elapsed as f64 / 1e6,
                        if same {
                            c": back to the standard policy until it acquires again"
                        } else {
                            c" and has ended"
                        }
                        .as_ptr(),
                    );
                }
            } else {
                dm_log(
                    c"[dm] [nvn] acquire thread %llu stopped acquiring %llu frames ago%s".as_ptr(),
                    (*t).tid,
                    elapsed,
                    if !same {
                        c" and has ended"
                    } else if declared {
                        c": back to the standard policy"
                    } else {
                        c""
                    }
                    .as_ptr(),
                );
            }
            (*t).retired = 1;
            (*t).period.store(0, SeqCst);
            (*t).micros.store(0, SeqCst);
        }
    }

    unsafe fn stalled(t: *mut Thread, now: u64) -> bool {
        unsafe {
            let pn = (*t).period.load(SeqCst);
            let seen = (*t).seen.load(SeqCst);
            pn != 0 && seen != 0 && now >= seen.wrapping_add(pn.wrapping_mul(8).max(250_000_000))
        }
    }

    pub(super) unsafe fn check_stalls(now: u64) {
        unsafe {
            // Dispatch source cancellation is asynchronous. Teardown clears
            // all slots under this lock, so even the first probe must hold it.
            let _guard = Lock::take(feo_nvn_rt_state.mutex);
            for t in slots() {
                if (*t).acquire != 0 && (*t).retired == 0 && stalled(t, now) {
                    retire(t, true, now.wrapping_sub((*t).seen.load(SeqCst)));
                }
            }
        }
    }

    unsafe extern "C" fn timer_tick(_: Ptr) {
        unsafe { check_stalls(now_ns()) }
    }

    #[unsafe(no_mangle)]
    pub(super) unsafe extern "C" fn feo_nvn_rt_acquire(period: u64) {
        thread_local!(static LOCAL:Cell<(*mut Thread,u64)>=const {Cell::new((null_mut(),0))});
        static FULL: AtomicBool = AtomicBool::new(false);
        unsafe {
            let table = &feo_nvn_rt_state;
            let (mut t, mut id) = LOCAL.get();
            if id == 0 {
                id = tid()
            }
            (*table.period).store(period, Relaxed);
            let _guard = Lock::take(table.mutex);
            if t.is_null() || (*t).tid != id {
                let name = c"acquire thread".as_ptr();
                if let Some(slot) = slots().find(|&o| (*o).acquire != 0 && (*o).retired != 0) {
                    t = slot;
                    initialize(t, name, true, id);
                } else {
                    t = register(name, true);
                    if t.is_null() && !FULL.swap(true, Relaxed) {
                        dm_log(c"[dm] [nvn] [RED] no time-constraint slot is left for another acquire thread (%d slots)".as_ptr(),SLOTS as i32);
                    }
                }
                LOCAL.set((t, id));
            } else if (*t).retired != 0 {
                (*t).samples.frame = 0;
                (*t).retired = 0;
            }
            if !t.is_null() {
                (*t).seen.store(now_ns(), SeqCst);
                tick(t, period);
                let f = (*table.frame).load(Relaxed);
                for o in slots() {
                    if o != t
                        && (*o).acquire != 0
                        && (*o).retired == 0
                        && f >= (*o).samples.frame.wrapping_add(WINDOW as u64)
                    {
                        retire(o, false, f.wrapping_sub((*o).samples.frame));
                    }
                }
            }
            if !table.initialized.is_null() && enabled() && *table.initialized == 0 {
                *table.initialized = 1;
                let timer = dispatch_source_create(
                    &raw const _dispatch_source_type_timer,
                    0,
                    0,
                    dispatch_get_global_queue(UTILITY, 0),
                );
                *table.timer = timer;
                dispatch_source_set_timer(
                    timer,
                    dispatch_time(0, 100_000_000),
                    100_000_000,
                    20_000_000,
                );
                dispatch_source_set_event_handler_f(timer, timer_tick);
                dispatch_resume(timer);
            }
        }
    }

    #[unsafe(no_mangle)]
    pub(super) unsafe extern "C" fn nvn_rt_join(name: Text) -> Ptr {
        unsafe { register(name, false).cast() }
    }

    #[unsafe(no_mangle)]
    pub(super) unsafe extern "C" fn nvn_rt_tick(handle: Ptr) {
        if !handle.is_null() {
            unsafe { tick(handle.cast(), (*feo_nvn_rt_state.period).load(Relaxed)) }
        }
    }

    #[unsafe(no_mangle)]
    pub(super) unsafe extern "C" fn feo_nvn_rt_line(out: *mut c_char, n: usize) {
        unsafe {
            if n == 0 {
                return;
            }
            *out = 0;
            let mut off = 0;
            for t in slots() {
                if off >= n {
                    break;
                }
                let frames = (*t).frames.swap(0, SeqCst);
                let demoted = (*t).demoted.swap(0, SeqCst);
                let cpu = (*t).cpu.swap(0, SeqCst);
                let cycles = (*t).cycles.swap(0, SeqCst);
                let period = (*t).period.load(SeqCst);
                let micros = (*t).micros.load(SeqCst);
                let sep = if off == 0 { c"" } else { c"; " };
                let name = (*t).name.load(SeqCst);
                let written = if period != 0 {
                    snprintf(
                        out.add(off),
                        n - off,
                        c"%s%s time-constraint computation %.2f ms / period %.2f ms".as_ptr(),
                        sep.as_ptr(),
                        name,
                        micros as f64 / 1e3,
                        period as f64 / 1e6,
                    )
                } else {
                    snprintf(
                        out.add(off),
                        n - off,
                        c"%s%s no time-constraint policy".as_ptr(),
                        sep.as_ptr(),
                        name,
                    )
                };
                off += written.max(0) as usize;
                if off >= n {
                    break;
                }
                let written=snprintf(out.add(off),n-off,c", priority %d (base %d, policy %d), demoted in %llu of %llu frames, CPU %.2f ms a frame at %.2f GHz".as_ptr(),
                    (*t).priority.load(SeqCst),(*t).base.load(SeqCst),(*t).policy.load(SeqCst),demoted,frames,
                    if frames==0 {0.0} else {cpu as f64 / 1e6 / frames as f64},
                    if cpu==0 {0.0} else {cycles as f64 / cpu as f64});
                off += written.max(0) as usize;
            }
            if off == 0 {
                snprintf(out, n, c"no thread registered".as_ptr());
            }
        }
    }
}
