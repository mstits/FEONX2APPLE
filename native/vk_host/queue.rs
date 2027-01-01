// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shared event submission and query completion. Every segment except
//! the last is waited on synchronously. Only the final completion handler
//! releases the query storage, after publishing results in submission order.
use super::*;
use std::cell::UnsafeCell;

static SUBMITTED: AtomicU64 = AtomicU64::new(0);

// Darwin arm64 PTHREAD_MUTEX_INITIALIZER / PTHREAD_COND_INITIALIZER.
// vk_sync uses the same mutex while polling a group of fences.
struct Waiters {
    mutex: UnsafeCell<[u64; 8]>,
    cond: UnsafeCell<[u64; 6]>,
}
// SAFETY: The storage has static addresses and is accessed only by pthreads.
unsafe impl Sync for Waiters {}
static WAITERS: Waiters = Waiters {
    mutex: UnsafeCell::new([0x32aaaba7, 0, 0, 0, 0, 0, 0, 0]),
    cond: UnsafeCell::new([0x3cb0b1bb, 0, 0, 0, 0, 0]),
};

#[repr(C)]
struct Completion {
    lock: Id,
    done: *const AtomicU64,
}
// SAFETY: Both pointers are immutable, the pointees are synchronized.
unsafe impl Sync for Completion {}
#[unsafe(no_mangle)]
static feo_vk_completion: Completion = Completion {
    lock: WAITERS.mutex.get().cast(),
    done: &DONE,
};

unsafe extern "C" {
    fn dm_gfx_enter();
    fn dm_gfx_leave();
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn pthread_mutex_lock(lock: Id) -> i32;
    fn pthread_mutex_unlock(lock: Id) -> i32;
    fn pthread_cond_wait(cond: Id, lock: Id) -> i32;
    fn pthread_cond_broadcast(cond: Id) -> i32;
    fn pthread_cond_timedwait_relative_np(cond: Id, lock: Id, delay: *const [i64; 2]) -> i32;
    static _NSConcreteStackBlock: [Id; 32];
    fn feo_vk_submit_plan(
        batch: Id,
        fence: *mut AtomicU64,
        submitted: u64,
        done: u64,
        copies: *const AtomicU64,
        vis: *mut u32,
        ts: *mut u32,
    ) -> i32;
    fn feo_vk_submit_encode(batch: Id, cb: *mut Id, submission: *mut Submission);
    fn feo_vk_submit_complete(
        writes: Id,
        n: u32,
        visibility: *const u64,
        ts: *const u64,
        samples: usize,
        first: u32,
        time: u64,
        error: u64,
    );
}

unsafe extern "C-unwind" {
    fn feo_vk_replay_ops(state: Id, cmd: Id);
}

pub(super) fn ticket() -> u64 {
    let _guard = QUEUE_LOCK.lock().unwrap();
    SUBMITTED.load(Relaxed)
}

pub(crate) unsafe fn wake_done() {
    unsafe {
        let lock = feo_vk_completion.lock;
        pthread_mutex_lock(lock);
        pthread_cond_broadcast(WAITERS.cond.get().cast());
        pthread_mutex_unlock(lock);
    }
}

pub(crate) unsafe fn wait_done(ticket: u64) {
    unsafe {
        let lock = feo_vk_completion.lock;
        pthread_mutex_lock(lock);
        while DONE.load(SeqCst) < ticket && dm_teardown_is_parking() == 0 {
            pthread_cond_wait(WAITERS.cond.get().cast(), lock);
        }
        let park = DONE.load(SeqCst) < ticket && dm_teardown_is_parking() != 0;
        pthread_mutex_unlock(lock);
        if park {
            dm_teardown_check_current_thread();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_vk_drain() {
    unsafe { wait_done(ticket()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_wait_done(ticket: u64) {
    unsafe { wait_done(ticket) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_timedwait(delay: *const [i64; 2]) {
    unsafe {
        pthread_cond_timedwait_relative_np(
            WAITERS.cond.get().cast(),
            feo_vk_completion.lock,
            delay,
        );
    }
}

unsafe fn advance(value: u64, failed: bool) {
    unsafe {
        let lock = feo_vk_completion.lock;
        pthread_mutex_lock(lock);
        // A command buffer can fail without executing its signal instruction.
        if failed {
            let event = device::event();
            if !event.is_null() && msg!(event,"signaledValue"=>u64) < value {
                msg!(event,"setSignaledValue:"=>(),value=>u64);
            }
        }
        if value > DONE.load(SeqCst) {
            DONE.store(value, SeqCst);
        }
        pthread_cond_broadcast(WAITERS.cond.get().cast());
        pthread_mutex_unlock(lock);
    }
}

// The Metal command buffer copies this stack block. Capture only scalar
// values and the submission allocation, never a reference into the caller.
#[repr(C)]
struct Handler {
    isa: Id,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(&Handler, Id),
    descriptor: *const [usize; 2],
    submission: *mut Submission,
    ticket: u64,
    start: u32,
    count: u32,
    last: bool,
}

unsafe fn description(error: Id) -> *const c_char {
    unsafe {
        if error.is_null() {
            c"unknown".as_ptr()
        } else {
            msg!(msg!(error,"localizedDescription"=>Id),"UTF8String"=>*const c_char)
        }
    }
}

unsafe extern "C" fn completed(handler: &Handler, command: Id) {
    unsafe {
        let error = msg!(command,"error"=>Id);
        let failed = msg!(command,"status"=>usize) == 5 || !error.is_null();
        static ERRORS: AtomicU32 = AtomicU32::new(0);
        if !error.is_null() && ERRORS.fetch_add(1, Relaxed) < 20 {
            log!(
                "[RED] command buffer error (submission %llu): %s",
                handler.ticket,
                description(error)
            );
        }
        let end = msg!(command,"GPUEndTime"=>f64);
        let time = if end > 0. {
            (end * 1e9) as u64
        } else {
            now_ns()
        };
        let q = handler.submission;
        let visibility = msg!((*q).visibility,"contents"=>*const u64);
        let data = if !(*q).timestamps.is_null() && handler.count > 0 {
            msg!((*q).timestamps,"resolveCounterRange:"=>Id,Range(handler.start as usize,handler.count as usize)=>Range)
        } else {
            null_mut()
        };
        let samples = msg!(data,"bytes"=>*const u64);
        let count = msg!(data,"length"=>usize) / size_of::<u64>();
        feo_vk_submit_complete(
            (*q).writes,
            (*q).nwrites,
            visibility,
            samples,
            count,
            handler.start,
            time,
            u64::MAX,
        );
        if handler.last {
            release((*q).visibility);
            release((*q).timestamps);
            free((*q).writes);
            free(q.cast());
        }
        advance(handler.ticket, failed);
    }
}

unsafe fn submit_segment(cb: Id, q: *mut Submission, fence: *mut AtomicU64, last: bool) -> u64 {
    static DESCRIPTOR: [usize; 2] = [0, size_of::<Handler>()];
    unsafe {
        let ticket = SUBMITTED.fetch_add(1, Relaxed) + 1;
        let start = (*q).segment_start;
        let count = (*q).nts - start;
        (*q).segment_start = (*q).nts;
        msg!(cb,"encodeSignalEvent:value:"=>(),device::event()=>Id,ticket=>u64);
        if let Some(fence) = fence.as_ref() {
            fence.store(ticket, SeqCst);
        }
        let block = Handler {
            isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
            flags: 0,
            reserved: 0,
            invoke: completed,
            descriptor: &DESCRIPTOR,
            submission: q,
            ticket,
            start,
            count,
            last,
        };
        msg!(cb,"addCompletedHandler:"=>(),&block=>*const Handler);
        msg!(cb,"commit"=>());
        ticket
    }
}

pub(crate) unsafe fn split_submit(state: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        interrupt_pass(state);
        end_blit(state);
        end_comp(state);
        let q = (*s).query.cast::<Submission>();
        wait_done(submit_segment((*s).cb, q, null_mut(), false));
        (*q).nwrites = 0;
        (*q).serial = SUBMITTED.load(Relaxed) + 1;
        strong(&raw mut (*s).cb, msg!(device::queue(),"commandBuffer"=>Id));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_submit_memory(mem: Id, length: *mut u64, base: *mut Id) -> i32 {
    unsafe {
        let buffer = memory(mem);
        if buffer.is_null() {
            return 0;
        }
        *length = msg!(buffer,"length"=>u64);
        *base = msg!(buffer,"contents"=>Id);
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_submit_replay(cb: *mut Id, submission: Id, command: Id) {
    unsafe {
        let mut frame: Replay = mem::zeroed();
        frame.cb = retain(*cb);
        frame.query = submission;
        let state = ptr::from_mut(&mut frame).cast();
        feo_vk_replay_ops(state, command);
        if frame.held != 0 {
            finish_rp(state);
        }
        if !frame.re.is_null() || frame.cut != 0 {
            red!("render pass not ended when the command buffer ended");
            end_rp(state, 1);
        }
        end_blit(state);
        end_comp(state);
        free(frame.fan_jobs);
        release(frame.fan_out);
        release(frame.cur_dss);
        release(frame.rpd);
        for dst in frame.resolves {
            release(dst);
        }
        adopt(cb, frame.cb);
    }
}

unsafe fn begin_submission(capacity: u32, timestamps: u32) -> *mut Submission {
    unsafe {
        let q = allocate(size_of::<Submission>()).cast::<Submission>();
        (*q).serial = SUBMITTED.load(Relaxed) + 1;
        (*q).capacity = capacity;
        if capacity > 0 {
            let n = capacity as usize * 8;
            (*q).visibility = new_buffer(n, 0);
            let base = msg!((*q).visibility,"contents"=>*mut u8);
            if base.is_null() {
                dm_log(c"[dm] FATAL [vk] out of memory for visibility results".as_ptr());
                std::process::abort();
            }
            base.write_bytes(0, n);
        }
        if timestamps > 0 && device::ts_ok() {
            let descriptor = new(c"MTLCounterSampleBufferDescriptor");
            msg!(descriptor,"setCounterSet:"=>(),device::ts_set()=>Id);
            msg!(descriptor,"setStorageMode:"=>(),0=>usize);
            msg!(descriptor,"setSampleCount:"=>(),timestamps as usize=>usize);
            let mut error = null_mut();
            (*q).timestamps = msg!(device(),"newCounterSampleBufferWithDescriptor:error:"=>Id,
                descriptor=>Id,&mut error=>*mut Id);
            release(descriptor);
            if (*q).timestamps.is_null() {
                red!(
                    "cannot create timestamp counter sample buffer (%u samples): %s",
                    timestamps,
                    description(error)
                );
            } else {
                (*q).ts_capacity = timestamps;
            }
        }
        q
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_submit_queue(batch: Id, fence: *mut AtomicU64) {
    unsafe {
        dm_gfx_enter();
        pool(|| {
            device::conv_sync();
            let _guard = QUEUE_LOCK.lock().unwrap();
            let (mut cap, mut timestamps) = (0, 0);
            if feo_vk_submit_plan(
                batch,
                fence,
                SUBMITTED.load(Relaxed),
                DONE.load(SeqCst),
                &N_COPY,
                &mut cap,
                &mut timestamps,
            ) == 0
            {
                let mut cb = retain(msg!(device::queue(),"commandBuffer"=>Id));
                let q = begin_submission(cap, timestamps);
                feo_vk_submit_encode(batch, &mut cb, q);
                submit_segment(cb, q, fence, true);
                release(cb);
            }
            N_SUBMIT.fetch_add(1, Relaxed);
        });
        dm_gfx_leave();
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_submit_sparse() {
    unsafe { red!("sparse binding not implemented") }
}
