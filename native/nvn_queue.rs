// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN event storage, queue setup and swap-chain configuration. The guest
//! owns these opaque objects. Mirror only the live bytes in nvn_obj.h and
//! keep all accesses local to each field. Packed layouts and explicit gaps
//! allow byte-aligned handles, except for the device and event atomics.

use core::{
    ffi::{c_char, c_void},
    mem::{offset_of, size_of},
    ptr,
    sync::atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Acquire, SeqCst},
    },
};

type Ptr = *mut c_void;
type Arg = *const c_void;

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn dm_thread_native_wait(entering: i32);
    fn dm_native_window_offscreen(native: Arg) -> i32;
    fn module_of(address: Arg) -> Ptr;
    fn nvn_new_serial() -> u64;
    fn nvn_event_publish(word: *mut u32, mode: u32, value: u32);
    fn nvn_queue_forget(queue: Ptr);
    fn nvn_queue_finish(queue: Ptr);
    fn mtl_queue_forget(serial: u64);
    fn pthread_mutex_lock(mutex: Ptr) -> i32;
    fn pthread_mutex_unlock(mutex: Ptr) -> i32;

    fn feo_nvn_logging() -> i32;
    fn feo_nvn_vpool_taken(pool: Arg);
    fn feo_nvn_submit_mutex() -> Ptr;
    fn feo_nvn_queue_window_interval(window: Arg) -> i32;
    fn feo_nvn_queue_interval_changes() -> *const AtomicU64;
}

#[repr(C, packed)]
struct PoolPrefix {
    magic: u32,
    flags: u32,
    memory: *mut u8,
}

#[repr(C, packed)]
struct EventBuilder {
    pool: *const PoolPrefix,
    offset: i64,
}

#[repr(C, packed)]
struct Event {
    magic: u32,
    _pad: u32,
    value: *mut u32,
    pool: *const PoolPrefix,
    offset: i64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventBuilderSetDefaults(b: *mut EventBuilder) {
    unsafe { b.write_bytes(0, 1) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventBuilderSetStorage(
    b: *mut EventBuilder,
    pool: *const PoolPrefix,
    offset: i64,
) {
    unsafe { b.write(EventBuilder { pool, offset }) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventBuilderGetMemoryPool(b: *const EventBuilder) -> *mut PoolPrefix {
    unsafe { (*b).pool.cast_mut() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventBuilderGetMemoryOffset(b: *const EventBuilder) -> i64 {
    unsafe { (*b).offset }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventInitialize(e: *mut Event, b: *const EventBuilder) -> u8 {
    unsafe {
        let pool = (*b).pool;
        if pool.is_null() || (*pool).memory.is_null() {
            dm_log(c"[dm] [RED] EventInitialize has no storage".as_ptr());
            return 0;
        }
        // Once the pointer escapes, a virtual pool must retain its mapping.
        feo_nvn_vpool_taken(pool.cast());
        let offset = (*b).offset;
        let value = (*pool).memory.wrapping_offset(offset as isize).cast();
        (*e).magic = u32::from_le_bytes(*b"EVNT");
        (*e)._pad = 0;
        (*e).value = value;
        (*e).pool = pool;
        (*e).offset = offset;
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventGetMemoryPool(e: *const Event) -> *mut PoolPrefix {
    unsafe { (*e).pool.cast_mut() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventGetMemoryOffset(e: *const Event) -> i64 {
    unsafe { (*e).offset }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventFinalize(e: *mut Event) {
    unsafe { (*e).magic = 0 };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventGetValue(e: *const Event) -> u32 {
    unsafe { AtomicU32::from_ptr((*e).value).load(Acquire) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnEventSignal(e: *mut Event, mode: u32, value: u32) {
    unsafe { nvn_event_publish((*e).value, mode, value) };
}

#[repr(C, packed)]
struct QueueBuilder {
    device: Ptr,
    flags: u32,
    sizes: [u32; 5],
    set: [u8; 5],
    _pad: [u8; 3],
    memory: Ptr,
    memory_size: usize,
}

#[repr(C, packed)]
struct Queue {
    magic: u32,
    _pad: u32,
    device: Ptr,
    submits: u64,
    origin_ll: i32,
    _gap: u32,
    serial: u64,
}

// Both builder defaults preserve the device, even if the caller has yet
// to set it. Clear only the suffix to avoid reading an uninitialized pointer.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueBuilderSetDefaults(b: *mut QueueBuilder) {
    unsafe {
        b.cast::<u8>()
            .add(size_of::<Ptr>())
            .write_bytes(0, size_of::<QueueBuilder>() - size_of::<Ptr>())
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueBuilderSetDevice(b: *mut QueueBuilder, device: Ptr) {
    unsafe { (*b).device = device };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueBuilderSetFlags(b: *mut QueueBuilder, flags: i32) {
    unsafe { (*b).flags = flags as u32 };
}

// Unset and explicitly zero are distinct. The getters return the raw 32-bit
// size (even when unset), with a separate flag for each slot.
macro_rules! queue_size {
    ($i:literal, $set:ident, $get:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(b: *mut QueueBuilder, n: usize) {
            unsafe {
                (*b).sizes[$i] = n as u32;
                (*b).set[$i] = 1;
            }
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get(b: *const QueueBuilder, size: *mut i32) -> u8 {
            unsafe {
                size.write_unaligned((*b).sizes[$i] as i32);
                (*b).set[$i]
            }
        }
    };
}
queue_size!(
    0,
    h_nvnQueueBuilderSetCommandMemorySize,
    h_nvnQueueBuilderGetCommandMemorySize
);
queue_size!(
    1,
    h_nvnQueueBuilderSetComputeMemorySize,
    h_nvnQueueBuilderGetComputeMemorySize
);
queue_size!(
    2,
    h_nvnQueueBuilderSetControlMemorySize,
    h_nvnQueueBuilderGetControlMemorySize
);
queue_size!(
    3,
    h_nvnQueueBuilderSetRayTracingMemorySize,
    h_nvnQueueBuilderGetRayTracingMemorySize
);
queue_size!(
    4,
    h_nvnQueueBuilderSetCommandFlushThreshold,
    h_nvnQueueBuilderGetCommandFlushThreshold
);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueBuilderGetQueueMemorySize(b: *const QueueBuilder) -> usize {
    // Only command, compute and control contribute to this allocation.
    let mut total = 0;
    for (i, default) in [65536, 262144, 16384].into_iter().enumerate() {
        total += unsafe {
            if (*b).set[i] == 0 {
                default
            } else {
                (*b).sizes[i] as usize
            }
        };
    }
    total.next_multiple_of(4096)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueBuilderSetQueueMemory(
    b: *mut QueueBuilder,
    memory: Ptr,
    size: usize,
) {
    unsafe {
        (*b).memory = memory;
        (*b).memory_size = size;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueBuilderGetMemorySize(b: *const QueueBuilder) -> u32 {
    unsafe { (*b).memory_size as u32 }
}

// The host has a single submission policy. These SDK hints have no stored state.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueBuilderSetQueuePriority(_: *mut QueueBuilder, _: i32) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueBuilderSetPrimaryQueue(_: *mut QueueBuilder, _: *mut Queue) {}

// dev_t_ starts with two words (magic, flags) then the atomic origin.
// Each queue and window keeps its own snapshot even if the device changes.
unsafe fn lower_left(device: Ptr, absent: i32) -> i32 {
    if device.is_null() {
        return absent;
    }
    let origin = unsafe { AtomicU32::from_ptr(device.cast::<u32>().add(2)) };
    i32::from(origin.load(SeqCst) == 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueInitialize(q: *mut Queue, b: *const QueueBuilder) -> u8 {
    unsafe {
        let device = (*b).device;
        let origin = lower_left(device, 1);
        let serial = nvn_new_serial();
        (*q).magic = u32::from_le_bytes(*b"QUEU");
        (*q)._pad = 0;
        (*q)._gap = 0;
        (*q).device = device;
        (*q).submits = 0;
        (*q).origin_ll = origin;
        (*q).serial = serial;
        if feo_nvn_logging() != 0 {
            dm_log(
                c"[dm] [nvn] QueueInitialize %p".as_ptr(),
                q.cast::<c_void>(),
            );
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueFinalize(q: *mut Queue) {
    unsafe {
        nvn_queue_forget(q.cast());
        let mutex = feo_nvn_submit_mutex();
        pthread_mutex_lock(mutex);
        mtl_queue_forget((*q).serial);
        (*q).magic = 0;
        pthread_mutex_unlock(mutex);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueGetError(_: *mut Queue, info: *mut u8) -> u32 {
    if !info.is_null() {
        // NVNqueueErrorInfo in this header occupies exactly one byte.
        unsafe { info.write(0) };
    }
    0
}

// Metal maintains the queue state, leaving guest queue memory unused.
macro_rules! usage {
    ($name:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(_: *mut Queue) -> usize {
            0
        }
    };
}
usage!(h_nvnQueueGetTotalCommandMemoryUsed);
usage!(h_nvnQueueGetTotalControlMemoryUsed);
usage!(h_nvnQueueGetTotalComputeMemoryUsed);
usage!(h_nvnQueueGetTotalRayTracingMemoryUsed);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueResetMemoryUsageCounts(_: *mut Queue) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueFlush(_: *mut Queue) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueSetDebugLabel(_: *mut Queue, _: *const c_char) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueFinish(q: *mut Queue) {
    unsafe {
        dm_thread_native_wait(1);
        nvn_queue_finish(q.cast());
        dm_thread_native_wait(0);
    }
}

#[repr(C, packed)]
struct TexturePrefix {
    magic: u32,
    target: i32,
    format: i32,
    flags: i32,
    samples: i32,
    width: u32,
    height: u32,
}

#[repr(C, packed)]
struct WindowBuilder {
    device: Ptr,
    native: Ptr,
    count: i32,
    interval: i32,
    textures: [*const TexturePrefix; 4],
    active: i32,
    _pad: u32,
}

#[repr(C, packed)]
struct Window {
    magic: u32,
    origin_ll: i32,
    count: i32,
    interval: i32,
    lru: [u8; 4],
    crop: [i32; 4],
    offscreen: i32,
    textures: [*const TexturePrefix; 4],
    presents: u64,
    available: [u64; 4],
    pace: u64,
    ticket: [u64; 4],
    next_ticket: [u64; 4],
    active: i32,
    follow: i32,
    last_present: i32,
    _pad: u32,
    pending_acquire: Ptr,
}

const _: () = {
    assert!(size_of::<EventBuilder>() == 16 && size_of::<Event>() == 32);
    assert!(size_of::<QueueBuilder>() == 56 && size_of::<Queue>() == 40);
    assert!(size_of::<WindowBuilder>() == 64 && size_of::<Window>() == 208);
    assert!(offset_of!(Window, active) == 184);
    assert!(offset_of!(TexturePrefix, width) == 20);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowBuilderSetDefaults(b: *mut WindowBuilder) {
    unsafe {
        b.cast::<u8>()
            .add(size_of::<Ptr>())
            .write_bytes(0, size_of::<WindowBuilder>() - size_of::<Ptr>());
        (*b).interval = 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowBuilderSetDevice(b: *mut WindowBuilder, device: Ptr) {
    unsafe { (*b).device = device };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowBuilderSetNativeWindow(b: *mut WindowBuilder, native: Ptr) {
    unsafe { (*b).native = native };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowBuilderSetTextures(
    b: *mut WindowBuilder,
    n: i32,
    textures: *const *const TexturePrefix,
) {
    let count = n.clamp(0, 4);
    unsafe {
        if n != count {
            dm_log(c"[dm] [RED] WindowBuilderSetTextures count %d".as_ptr(), n);
        }
        (*b).count = count;
        for i in 0..count as usize {
            (*b).textures[i] = textures.add(i).read_unaligned();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowBuilderSetPresentInterval(b: *mut WindowBuilder, value: i32) {
    unsafe { (*b).interval = value };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowBuilderGetPresentInterval(b: *const WindowBuilder) -> i32 {
    unsafe { (*b).interval }
}

fn active_count(n: i32, total: i32, who: &core::ffi::CStr) -> i32 {
    unsafe {
        if n < 1 || (total != 0 && n > total) {
            dm_log(
                c"[dm] [RED] %s %d of %d textures: all of them stay active".as_ptr(),
                who.as_ptr(),
                n,
                total,
            );
            return 0;
        }
        if total == 0 {
            dm_log(c"[dm] [nvn] %s %d".as_ptr(), who.as_ptr(), n);
        } else if n != total {
            dm_log(
                c"[dm] [nvn] %s %d of %d textures".as_ptr(),
                who.as_ptr(),
                n,
                total,
            );
        }
    }
    n
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowBuilderSetNumActiveTextures(b: *mut WindowBuilder, n: i32) {
    unsafe {
        (*b).active = active_count(n, (*b).count, c"WindowBuilderSetNumActiveTextures");
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowBuilderGetNumActiveTextures(b: *const WindowBuilder) -> i32 {
    // A builder can receive an active count before the texture list.
    unsafe {
        if (*b).active > 0 {
            (*b).active
        } else {
            (*b).count
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowSetNumActiveTextures(w: *mut Window, n: i32) {
    unsafe {
        (*w).active = active_count(n, (*w).count, c"WindowSetNumActiveTextures");
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowGetNumActiveTextures(w: *const Window) -> i32 {
    unsafe {
        let active = (*w).active;
        if active > 0 && active < (*w).count {
            active
        } else {
            (*w).count
        }
    }
}

unsafe fn first_texture(w: *const Window) -> *const TexturePrefix {
    unsafe {
        if (*w).count != 0 {
            (*w).textures[0]
        } else {
            ptr::null()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowInitialize(w: *mut Window, b: *const WindowBuilder) -> u8 {
    unsafe {
        w.write_bytes(0, 1);
        (*w).magic = u32::from_le_bytes(*b"WIND");
        (*w).count = (*b).count;
        (*w).interval = (*b).interval;
        (*w).active = (*b).active;
        (*w).lru = [0, 1, 2, 3];
        (*w).origin_ll = lower_left((*b).device, -1);
        (*w).offscreen = dm_native_window_offscreen((*b).native);
        (*w).textures = (*b).textures;

        let label = if (*w).offscreen != 0 {
            c"off-screen "
        } else {
            c""
        };
        let t = first_texture(w);
        let (width, height, format) = if t.is_null() {
            (0, 0, 0)
        } else {
            ((*t).width as i32, (*t).height as i32, (*t).format as u32)
        };
        dm_log(c"[dm] [nvn] WindowInitialize %sswap chain %d textures (%d active), interval %d, first %dx%d format %#x".as_ptr(),
            label.as_ptr(), (*w).count, h_nvnWindowGetNumActiveTextures(w), (*w).interval, width, height, format);
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowSetDebugLabel(_: *mut Window, _: *const c_char) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowGetPresentInterval(w: *const Window) -> i32 {
    // Display mode reports the current pacing policy in 60 Hz units.
    unsafe { feo_nvn_queue_window_interval(w.cast()) }
}

#[repr(C)]
struct ModulePrefix {
    name: [c_char; 16],
    dir: *const c_char,
    base: usize,
}

unsafe extern "C" fn set_interval(w: *mut Window, value: i32, caller: Arg) {
    unsafe {
        let old = (*w).interval;
        if old != value {
            let count = (*feo_nvn_queue_interval_changes())
                .fetch_add(1, SeqCst)
                .wrapping_add(1);
            if count <= 8 || count.is_power_of_two() {
                let module = module_of(caller).cast::<ModulePrefix>();
                let (name, offset) = if module.is_null() {
                    (c"?".as_ptr(), 0)
                } else {
                    (
                        (&raw const (*module).name).cast(),
                        caller.addr().wrapping_sub((*module).base),
                    )
                };
                if count <= 8 {
                    dm_log(
                        c"[dm] [nvn] the game sets present interval %d → %d (from %s+%#llx)"
                            .as_ptr(),
                        old,
                        value,
                        name,
                        offset as u64,
                    );
                } else {
                    dm_log(c"[dm] [nvn] the game sets present interval %d → %d (from %s+%#llx, change %llu)".as_ptr(), old, value, name, offset as u64, count);
                }
            }
        }
        (*w).interval = value;
    }
}

// Pass the original caller to the diagnostic before any calls overwrite LR.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowSetPresentInterval(_: *mut Window, _: i32) {
    core::arch::naked_asm!("mov x2, x30", "b {set}", set = sym set_interval);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowSetCrop(w: *mut Window, x: i32, y: i32, width: i32, height: i32) {
    let crop = [x, y, width, height];
    unsafe {
        let previous = (*w).crop;
        if previous != crop {
            dm_log(
                c"[dm] [nvn] WindowCrop %d,%d %dx%d".as_ptr(),
                x,
                y,
                width,
                height,
            );
        }
        (*w).crop = crop;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnWindowGetCrop(w: *const Window, out: *mut [i32; 4]) {
    unsafe {
        let mut crop = (*w).crop;
        if crop[2] <= 0 || crop[3] <= 0 {
            let t = first_texture(w);
            crop = if t.is_null() {
                [0; 4]
            } else {
                [0, 0, (*t).width as i32, (*t).height as i32]
            };
        }
        out.write_unaligned(crop);
    }
}

#[cfg(feo_host_msl)]
#[path = "nvn_present.rs"]
mod present;
