// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan's Metal host. One queue lock protects command encoding, the arena,
//! render state and the caches. Completion handlers only take the independent
//! completion lock. A split waits for that handler before reusing query slots.
//!
//! The Vulkan ABI guarantees the lifetime of the inputs throughout each
//! call. The recorder and replay interpreter own the command layouts. Strong
//! object slots hold +1 references and are cleared at release or teardown.

use crate::{
    vk_bind::Argument,
    vk_device::{self as device, device},
    vk_draw::{Buffer, Replay, Size},
    vk_encode as encode,
    vk_memory::feo_vk_mem_buf as memory,
    vk_metal::*,
    vk_replay::{Header, Query},
};
use std::{
    ffi::{c_char, c_void},
    mem::{self, offset_of},
    ptr::{self, null_mut},
    sync::{
        Mutex,
        atomic::{
            AtomicBool, AtomicU32, AtomicU64,
            Ordering::{Acquire, Relaxed, SeqCst},
        },
    },
};

unsafe extern "C" {
    fn dm_log(fmt: *const c_char, ...);
    fn now_ns() -> u64;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(ptr: Id);
}

macro_rules! log {
    ($text:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [vk] ", $text, "\0").as_ptr().cast() $(, $arg)*)
    };
}
macro_rules! red {
    ($text:literal $(, $arg:expr)* $(,)?) => {{
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Relaxed) {
            dm_log(concat!("[dm] [vk] [RED] ", $text, "\0").as_ptr().cast() $(, $arg)*)
        }
    }};
}

mod commands;
mod pass;
mod present;
mod queue;
mod record;

use pass::{begin_pass, finish_rp, occ_start, resume_rp};
pub(crate) use pass::{blit, end_rp, load_rp, reopen_rp};
pub(crate) use queue::{split_submit, wait_done, wake_done};

static QUEUE_LOCK: Mutex<()> = Mutex::new(());
pub(crate) static DONE: AtomicU64 = AtomicU64::new(0);
pub(crate) static FAN_PIPES: AtomicU32 = AtomicU32::new(0);
pub(crate) static N_COPY: AtomicU64 = AtomicU64::new(0);
pub(crate) static N_DRAW: AtomicU64 = AtomicU64::new(0);
static N_PASS: AtomicU64 = AtomicU64::new(0);
static N_JOIN: AtomicU64 = AtomicU64::new(0);
static N_RESUME: AtomicU64 = AtomicU64::new(0);
static N_SUBMIT: AtomicU64 = AtomicU64::new(0);
static N_SKIP: AtomicU64 = AtomicU64::new(0);
static N_DISPATCH: AtomicU64 = AtomicU64::new(0);
static N_SKIP_DISPATCH: AtomicU64 = AtomicU64::new(0);
static N_COMPUTE: AtomicU64 = AtomicU64::new(0);
static NEXT_ACQUIRE: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static ENCODER_ID: AtomicU64 = AtomicU64::new(0);
static TS_EVENT_VALUE: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
struct Submission {
    serial: u64,
    visibility: Id,
    nvis: u32,
    capacity: u32,
    timestamps: Id,
    nts: u32,
    ts_capacity: u32,
    segment_start: u32,
    nwrites: u32,
    write_capacity: u32,
    writes: Id,
}

const _: () = {
    assert!(size_of::<Submission>() == 64 && offset_of!(Submission, nwrites) == 44);
    assert!(offset_of!(Submission, writes) == 56 && offset_of!(Replay, query) == 4256);
    assert!(offset_of!(Replay, command) == 32 && offset_of!(Replay, fan_jobs) == 56);
    assert!(offset_of!(Replay, stores) == 4336 && offset_of!(Replay, resolves) == 4440);
    assert!(offset_of!(Replay, active_query) == 4608 && offset_of!(Replay, enc_id) == 4880);
};

#[repr(C)]
#[derive(Clone, Copy)]
struct Range(usize, usize);

unsafe fn allocate(n: usize) -> Id {
    unsafe {
        let p = calloc(1, n);
        if p.is_null() {
            dm_log(c"[dm] FATAL [vk] out of memory %zu".as_ptr(), n);
            std::process::abort();
        }
        p.cast()
    }
}

/// Transfer a +1 Metal result into a strong slot, consuming the old reference.
unsafe fn adopt(slot: *mut Id, value: Id) {
    unsafe { release(slot.replace(value)) }
}

unsafe fn close(slot: *mut Id) {
    unsafe {
        if !(*slot).is_null() {
            msg!(*slot,"endEncoding" => ());
            adopt(slot, null_mut());
        }
    }
}

pub(crate) unsafe fn end_comp(state: Id) {
    unsafe { close(&raw mut (*state.cast::<Replay>()).ce) }
}
pub(crate) unsafe fn end_blit(state: Id) {
    unsafe { close(&raw mut (*state.cast::<Replay>()).be) }
}

unsafe fn interrupt_pass(state: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        if !(*s).re.is_null() {
            end_rp(state, 0);
            (*s).cut = 1;
        }
    }
}

unsafe fn compute(s: *mut Replay) {
    unsafe {
        strong(
            &raw mut (*s).ce,
            msg!((*s).cb,"computeCommandEncoder" => Id),
        );
        (*s).enc_id = ENCODER_ID.fetch_add(1, Relaxed) + 1;
    }
}

unsafe fn new_buffer(n: usize, options: usize) -> Id {
    unsafe { msg!(device(), "newBufferWithLength:options:" => Id, n => usize, options => usize) }
}

// Slabs whose last submit has completed are reusable. Keep the current
// slab append-only even while its earlier suballocations are on the GPU.
#[derive(Clone, Copy)]
struct Slab {
    buffer: Id,
    used: usize,
    serial: u64,
}
const EMPTY: Slab = Slab {
    buffer: null_mut(),
    used: 0,
    serial: 0,
};
static mut SLABS: [Slab; 64] = [EMPTY; 64];
static mut CURRENT: Option<usize> = None;
static mut SCRATCH: Id = null_mut();

/// Called under QUEUE_LOCK. Returns a borrowed or autoreleased buffer.
unsafe fn arena(serial: u64, n: usize, offset: &mut usize) -> Id {
    unsafe {
        let aligned = (n.saturating_add(255) & !255).max(256);
        let slabs = (&raw mut SLABS).as_mut().unwrap();
        if let Some(i) = CURRENT {
            let a = &mut slabs[i];
            if a.used.saturating_add(aligned) <= msg!(a.buffer,"length" => usize) {
                *offset = a.used;
                a.used += aligned;
                a.serial = serial;
                return a.buffer;
            }
        }
        let done = DONE.load(Acquire);
        let size = aligned.max(256 << 10);
        *offset = 0;
        let Some(i) = slabs
            .iter()
            .position(|a| a.buffer.is_null() || a.serial <= done)
        else {
            return autorelease(new_buffer(size, 0));
        };
        let a = &mut slabs[i];
        if a.buffer.is_null() || msg!(a.buffer,"length" => usize) < size {
            let buffer = new_buffer(size, 0);
            if buffer.is_null() {
                return buffer;
            }
            adopt(&raw mut a.buffer, buffer);
        }
        a.used = aligned;
        a.serial = serial;
        CURRENT = Some(i);
        a.buffer
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_ab_backing(a: *mut Argument, n: usize, shared: i32) {
    unsafe {
        if shared != 0 {
            let buffer = arena((*a).serial, n, &mut (*a).offset);
            strong(&raw mut (*a).buffer, buffer);
        } else {
            adopt(&raw mut (*a).buffer, new_buffer(n, 0));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_draw_resume(state: Id, split: i32) {
    unsafe {
        if split != 0 {
            end_rp(state, 0);
            (*state.cast::<Replay>()).cut = 1;
        }
        resume_rp(state);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_draw_dss(s: *mut Replay, key: Id) {
    unsafe {
        let dss = if !key.is_null() {
            device::dss_get(key)
        } else {
            let base = (*(*s).pipe).dss;
            if base.is_null() {
                device::dss_off()
            } else {
                base
            }
        };
        if (*s).cur_dss != dss {
            msg!((*s).re,"setDepthStencilState:" => (),dss=>Id);
            strong(&raw mut (*s).cur_dss, dss);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_draw_count(skipped: i32) {
    (if skipped != 0 { &N_SKIP } else { &N_DRAW }).fetch_add(1, Relaxed);
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_draw_capture(state: Id) {
    unsafe {
        interrupt_pass(state);
        end_blit(state);
        end_comp(state);
        compute(state.cast());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_draw_end_compute(state: Id) {
    unsafe { end_comp(state) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_draw_limit() -> usize {
    unsafe { msg!(device(),"maxBufferLength" => usize) }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_draw_scratch(total: usize) -> Id {
    unsafe {
        if msg!(SCRATCH,"length" => usize) < total {
            adopt(&raw mut SCRATCH, new_buffer(total, 2 << 4));
        }
        SCRATCH
    }
}

/// Guest threads are parked and the device has drained all in-flight work.
pub(crate) unsafe fn teardown() {
    let _lock = QUEUE_LOCK.lock().unwrap();
    unsafe {
        encode::teardown();
        for slab in (&raw mut SLABS).as_mut().unwrap() {
            release(slab.buffer);
            *slab = EMPTY;
        }
        CURRENT = None;
        adopt(&raw mut SCRATCH, null_mut());
    }
    for counter in [
        &N_DISPATCH,
        &N_SKIP,
        &N_SKIP_DISPATCH,
        &N_COMPUTE,
        &N_RESUME,
        &N_JOIN,
        &ENCODER_ID,
        &TS_EVENT_VALUE,
        &NEXT_ACQUIRE,
        &FRAMES,
    ] {
        counter.store(0, Relaxed);
    }
    FAN_PIPES.store(0, Relaxed);
}
