// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Device side of the Vulkan bridge. Initialization runs on the host stack.
//! All Metal handles published here own one reference until the host drains
//! the queue and parks guest threads for teardown. The Vulkan loader owns the
//! first word of each singleton dispatch handle.
use crate::vk_metal::*;
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::{
        Mutex, Once,
        atomic::{
            AtomicBool, AtomicI32, AtomicPtr, AtomicU64, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
    },
};

type Text = *const c_char;
type Data = *const c_void;
type Object = AtomicPtr<c_void>;

unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn mtl_device_classic() -> Id;
    fn free(p: Id);
    fn calloc(n: usize, len: usize) -> *mut u8;
    fn dm_msl_trailer_teardown();
    static MTLCommonCounterSetTimestamp: Id;
}

macro_rules! log {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [vk] ", $fmt, "\0").as_ptr().cast() $(,$arg)*)
    };
}
macro_rules! olog {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {
        if log_enabled() {log!($fmt $(,$arg)*);}
    };
}
macro_rules! warn_once {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {{
        static WARNED:AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true,Relaxed){dm_log(concat!("[dm] [vk] [RED] ",$fmt, "\0").as_ptr().cast() $(,$arg)*);}
    }};
}
mod lifetime;
mod pipeline;
mod resources;
mod sampler;
mod shaders;

pub(crate) use lifetime::{drop_swap, track_swap, untrack};
pub(crate) use pipeline::dss_get;
pub(crate) use resources::conv_sync;

pub(crate) static MEM_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static N_PSO: AtomicU64 = AtomicU64::new(0);
static LOG_ENABLED: AtomicBool = AtomicBool::new(false);
static DEVICE: Object = Object::new(null_mut());
static QUEUE: Object = Object::new(null_mut());
static EVENT: Object = Object::new(null_mut());
static DEFAULT_DSS: Object = Object::new(null_mut());
static TEXTURE_TIER: AtomicUsize = AtomicUsize::new(0);
static ARGUMENT_TIER: AtomicUsize = AtomicUsize::new(0);
static SAMPLER_LIMIT: AtomicUsize = AtomicUsize::new(0);
static TS_SET: Object = Object::new(null_mut());
static TS_SCRATCH: Object = Object::new(null_mut());
static TS_EVENT: Object = Object::new(null_mut());
static TS_OK: AtomicBool = AtomicBool::new(false);

pub(crate) fn log_enabled() -> bool {
    LOG_ENABLED.load(Relaxed)
}
pub(crate) fn device() -> Id {
    DEVICE.load(Acquire)
}
pub(crate) fn queue() -> Id {
    QUEUE.load(Acquire)
}
pub(crate) fn event() -> Id {
    EVENT.load(Acquire)
}
pub(crate) fn dss_off() -> Id {
    DEFAULT_DSS.load(Acquire)
}
pub(crate) fn ts_set() -> Id {
    TS_SET.load(Acquire)
}
pub(crate) fn ts_scratch() -> Id {
    TS_SCRATCH.load(Acquire)
}
pub(crate) fn ts_ev() -> Id {
    TS_EVENT.load(Acquire)
}
pub(crate) fn ts_ok() -> bool {
    TS_OK.load(Acquire)
}

unsafe fn text(value: Id) -> Text {
    unsafe { msg!(value, "UTF8String" => Text) }
}
unsafe fn description(error: Id) -> Text {
    unsafe { text(msg!(error, "localizedDescription" => Id)) }
}

unsafe fn temporary(name: &CStr) -> Id {
    unsafe { autorelease(new(name)) }
}
unsafe fn index(array: Id, i: usize) -> Id {
    unsafe { msg!(array, "objectAtIndexedSubscript:" => Id, i => usize) }
}
#[cold]
unsafe fn oom(size: usize) -> ! {
    unsafe {
        dm_log(c"[dm] FATAL [vk] out of memory %zu".as_ptr(), size);
    }
    std::process::abort()
}
unsafe fn allocate(n: usize) -> Id {
    unsafe {
        let p = calloc(1, n);
        if p.is_null() {
            oom(n);
        }
        p.cast()
    }
}

pub(crate) unsafe fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        pool(|| unsafe {
            let dev = retain(mtl_device_classic());
            DEVICE.store(dev, Release);
            TEXTURE_TIER.store(msg!(dev, "readWriteTextureSupport" => usize), Release);
            ARGUMENT_TIER.store(msg!(dev, "argumentBuffersSupport" => usize), Release);
            SAMPLER_LIMIT.store(msg!(dev, "maxArgumentBufferSamplerCount" => usize), Release);
            let queue = msg!(dev, "newCommandQueueWithMaxCommandBufferCount:" => Id, 64 => usize);
            msg!(queue, "setLabel:" => (), string(c"vk") => Id);
            QUEUE.store(queue, Release);
            EVENT.store(msg!(dev, "newSharedEvent" => Id), Release);
            let descriptor = temporary(c"MTLDepthStencilDescriptor");
            DEFAULT_DSS.store(
                msg!(dev, "newDepthStencilStateWithDescriptor:" => Id, descriptor => Id),
                Release,
            );
            // The timestamp path requires classic Metal stage-boundary sampling.
            if msg!(dev, "supportsCounterSampling:" => bool, 0 => usize) {
                let sets = msg!(dev, "counterSets" => Id);
                for i in 0..msg!(sets, "count" => usize) {
                    let set = index(sets, i);
                    let name = msg!(set, "name" => Id);
                    if msg!(name, "isEqualToString:" => bool, MTLCommonCounterSetTimestamp => Id) {
                        TS_SET.store(retain(set), Release);
                        TS_SCRATCH.store(
                            msg!(dev, "newBufferWithLength:options:" => Id, 4 => usize, 32 => usize),
                            Release,
                        );
                        TS_EVENT.store(msg!(dev, "newEvent" => Id), Release);
                        TS_OK.store(!ts_scratch().is_null() && !ts_ev().is_null(), Release);
                        break;
                    }
                }
            }
            shaders::load();
            log!(
                "Metal device %s; %d shader table entries",
                text(msg!(dev, "name" => Id)),
                shaders::count()
            );
        })
    });
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_instance(log: i32) -> Id {
    static mut INSTANCE: usize = 0;
    LOG_ENABLED.store(log != 0, Relaxed);
    (&raw mut INSTANCE).cast()
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_physical_device() -> Id {
    static mut PHYSICAL: usize = 0;
    (&raw mut PHYSICAL).cast()
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_device() -> Id {
    static mut HANDLE: usize = 0;
    unsafe {
        init();
    }
    (&raw mut HANDLE).cast()
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_queue() -> Id {
    static mut HANDLE: usize = 0;
    (&raw mut HANDLE).cast()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_viewports() -> u32 {
    unsafe {
        init();
        if msg!(device(), "supportsFamily:" => bool, 1005 => usize) {
            16
        } else {
            1
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_timestamps(initialize: i32) -> i32 {
    if initialize != 0 {
        unsafe { init() };
    }
    i32::from(ts_ok())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_texture_tier() -> usize {
    unsafe { init() };
    TEXTURE_TIER.load(Acquire)
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn dm_vk_teardown() {
    pool(|| unsafe {
        if device().is_null() {
            dm_msl_trailer_teardown();
            return;
        }
        unsafe extern "C" {
            fn dm_vk_drain();
        }
        dm_vk_drain();
        lifetime::teardown();
        resources::teardown();
        crate::vk_host::teardown();
        shaders::teardown();
        dm_msl_trailer_teardown();
        TEXTURE_TIER.store(0, Release);
        ARGUMENT_TIER.store(0, Release);
        SAMPLER_LIMIT.store(0, Release);
        sampler::reset_count();
        TS_OK.store(false, Release);
        pipeline::teardown();
        for slot in [
            &TS_SET,
            &TS_SCRATCH,
            &TS_EVENT,
            &DEFAULT_DSS,
            &EVENT,
            &QUEUE,
            &DEVICE,
        ] {
            release(slot.swap(null_mut(), SeqCst));
        }
    });
}
