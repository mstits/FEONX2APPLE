// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! CPU reads of pending GPU writes require a completion signal. Ordinary
//! uploads stay asynchronous. The submit thread alone advances the event.
use crate::metal_library::{Id, objc_msgSend, sel_registerName, send};
use std::{
    ffi::c_char,
    ptr::null_mut,
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};

const DIAGNOSTIC: i32 = 10;
const READ_TIMEOUT_MS: u64 = 10_000;
type Step = unsafe extern "C" fn();

#[repr(C)]
struct Commands {
    end_transform: Step,
    end_pass: Step,
    clears: *const i32,
    land_updates: Step,
    commit: unsafe extern "C" fn(Id, i32),
    event: unsafe extern "C" fn() -> Id,
    counter: *const AtomicU64,
    signal: unsafe extern "C" fn(Id, u64),
    drain: Step,
    measure: unsafe extern "C" fn() -> i32,
    restart: Step,
    queue_buffer: unsafe extern "C" fn() -> Id,
    readbacks: *const Id,
}
const _: () = assert!(size_of::<Commands>() == 13 * size_of::<Id>());

unsafe extern "C-unwind" {
    fn feo_lc_land();
    fn feo_lc_storage_all();
    fn drw_drained();
}

unsafe extern "C" {
    static feo_submit_commands: Commands;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn ws_put(site: i32, start: u64, blocked: i32);
    #[cfg(test)]
    #[link_name = "printf"]
    fn dm_log(fmt: *const c_char, ...) -> i32;
    #[cfg(not(test))]
    fn dm_log(fmt: *const c_char, ...);
    fn feo_m8_drop_for_suspend();
    fn feo_m8_display_drain();
    fn feo_m8_suspend_wait();
    fn feo_m8_snap_drain(strict: i32);
    fn feo_m8_keep_drain();
    fn mtl_init();
    fn mtl_present_flush();
    fn mtl_finish_gpu_at(site: i32);
    fn feo_m1_suspend_finish();
    fn dispatch_group_wait(group: Id, timeout: u64) -> isize;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gpu_read_wait(site: i32) -> i32 {
    // SAFETY: Only a live command stream can reach this entry. The event
    // slot retains the shared event until renderer teardown. The barrier
    // belongs after the command buffer and before any new recording.
    unsafe {
        let c = &feo_submit_commands;
        (c.end_transform)();
        (c.end_pass)();
        if *c.clears != 0 {
            if site == DIAGNOSTIC {
                feo_lc_land()
            } else {
                feo_lc_storage_all()
            }
        }
        (c.land_updates)();
        (c.commit)(null_mut(), 0);
        let event = (c.event)();
        let value = (*c.counter).fetch_add(1, SeqCst).wrapping_add(1);
        (c.signal)(event, value);
        (c.drain)();
        // Skip the uptime clock in the normal, uninstrumented read path.
        let start = ((c.measure)() != 0).then(|| clock_gettime_nsec_np(8));
        let ok =
            send!(event,c"waitUntilSignaledValue:timeoutMS:",u64=>value,u64=>READ_TIMEOUT_MS;bool);
        if let Some(t) = start {
            ws_put(site, t, 1);
        }
        if ok {
            drw_drained();
        } else {
            let observed = send!(event,c"signaledValue";u64);
            dm_log(
                c"[dm] [nvn-mtl] [RED] gpu_read_wait(site=%d) timed out: read_ev=%llu/%llu"
                    .as_ptr(),
                site,
                observed,
                value,
            );
        }
        // A failed read must leave a live encoder for the next operation.
        (c.restart)();
        i32::from(ok)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_drain() {
    // Flush queued presents before using the legacy queue as a barrier.
    unsafe {
        feo_m8_drop_for_suspend();
        mtl_present_flush();
        feo_m8_display_drain();
        feo_m8_snap_drain(1);
        mtl_init();
        let buffer = (feo_submit_commands.queue_buffer)();
        send!(buffer,c"commit";());
        send!(buffer,c"waitUntilCompleted";());
        mtl_finish_gpu_at(DIAGNOSTIC);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_suspend_drain() {
    // The suspend worker cannot start a new command buffer. It waits for
    // existing work and must keep the readback group alive until completion.
    unsafe {
        let pool = objc_autoreleasePoolPush();
        mtl_init();
        feo_m8_suspend_wait();
        feo_m8_keep_drain();
        feo_m8_snap_drain(0);
        dispatch_group_wait(*feo_submit_commands.readbacks, u64::MAX);
        feo_m1_suspend_finish();
        objc_autoreleasePoolPop(pool);
    }
}

#[cfg(test)]
#[path = "checks/metal_next_read_events.rs"]
mod tests;
