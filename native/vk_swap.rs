// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan swapchain ownership, FIFO pacing and presentation on the NVN path.
//! Vulkan callers keep handles alive across calls. After publication only
//! next, held and ticket can change, under the same mutex used by teardown.
//! Never hold it across display callbacks, ticket waits or a teardown park.
use std::{
    ffi::c_void,
    mem::offset_of,
    ptr::{self, null},
    sync::atomic::{AtomicU64, Ordering},
};

type Handle = *mut c_void;
type Input = *const c_void;
type Chain = *mut Swapchain;
const SUCCESS: i32 = 0;
const NOT_READY: i32 = 1;
const TIMEOUT: i32 = 2;
const INCOMPLETE: i32 = 5;
const FORMAT_NOT_SUPPORTED: i32 = -11;
const SECOND: u64 = 1_000_000_000;
const LIMIT: usize = 4;

// The host reads through presentMode for the creation diagnostic.
#[repr(C)]
pub(crate) struct CreateInfo {
    pub(crate) ty: u32,
    pub(crate) next: Input,
    pub(crate) flags: u32,
    pub(crate) surface: Handle,
    pub(crate) min_images: u32,
    pub(crate) format: u32,
    pub(crate) color_space: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) layers: u32,
    pub(crate) usage: u32,
    sharing: u32,
    family_count: u32,
    families: Input,
    transform: u32,
    alpha: u32,
    pub(crate) present_mode: u32,
}

#[repr(C)]
struct PresentInfo {
    ty: u32,
    next: Input,
    wait_count: u32,
    waits: Input,
    count: u32,
    chains: *const Chain,
    indices: *const u32,
    results: *mut i32,
}

#[repr(C)]
pub(crate) struct Image {
    pub(crate) texture: Handle, // ARC fields are touched only by the Metal bridge.
    pub(crate) format_info: Input,
    pub(crate) format: u32,
    pub(crate) ty: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) layers: u32,
    pub(crate) samples: u32,
    pub(crate) size: u64,
    pub(crate) serial: u64,
    pub(crate) usage: u32,
    pub(crate) linear: [u8; 32],
    pub(crate) swap: i32,
}

#[repr(C)]
pub(crate) struct Swapchain {
    pub(crate) count: u32,
    pub(crate) next: u32,
    pub(crate) images: [*mut Image; LIMIT],
    pub(crate) ticket: [u64; LIMIT],
    pub(crate) held: [u8; LIMIT],
    pub(crate) mutex: [u64; 8],
    pub(crate) cond: [u64; 6],
}

const _: () = {
    assert!(offset_of!(CreateInfo, present_mode) == 88);
    assert!(size_of::<Swapchain>() == 192 && offset_of!(Swapchain, mutex) == 80);
    assert!(offset_of!(Swapchain, cond) == 144 && offset_of!(Swapchain, ticket) == 40);
    assert!(size_of::<Image>() == 104 && offset_of!(Image, swap) == 100);
    assert!(offset_of!(Image, serial) == 56 && offset_of!(Image, width) == 24);
    assert!(offset_of!(CreateInfo, min_images) == 32 && offset_of!(CreateInfo, usage) == 56);
    assert!(offset_of!(PresentInfo, count) == 32 && offset_of!(PresentInfo, results) == 56);
};

unsafe extern "C" {
    fn feo_vk_swap_format(format: u32) -> Input;
    fn feo_vk_swap_alloc(size: usize) -> Handle;
    fn feo_vk_swap_textures(chain: Chain, info: *const CreateInfo);
    fn feo_vk_swap_untrack(chain: Chain) -> i32;
    fn feo_vk_swap_destroy(chain: Chain);
    fn feo_vk_swap_next() -> *const AtomicU64;
    fn feo_vk_swap_now() -> u64;
    fn feo_vk_swap_ready(ticket: u64) -> i32;
    fn feo_vk_swap_wait(ticket: u64, timeout: u64) -> i32;
    fn feo_vk_swap_sleep(ns: u64);
    fn feo_vk_swap_active() -> i32;
    fn feo_vk_swap_silent() -> i32;
    fn feo_vk_swap_tick(vsyncs: i32, timeout: u64) -> i32;
    fn feo_vk_swap_value() -> u64;
    fn feo_vk_swap_event() -> Handle;
    fn feo_vk_swap_frame_end();

    fn dm_gfx_enter();
    fn dm_gfx_leave();
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn dm_vi_layer_crop(out: *mut i32);
    fn mtl_fps_target() -> i32;
    fn mtl_present_wait(ticket: u64);
    fn mtl_present_ext(
        serial: u64,
        period: f64,
        event: Handle,
        value: u64,
        crop: *const i32,
        origin_ll: i32,
    ) -> u64;

    fn pthread_mutex_init(mutex: Handle, attr: Input) -> i32;
    fn pthread_mutex_lock(mutex: Handle) -> i32;
    fn pthread_mutex_unlock(mutex: Handle) -> i32;
    fn pthread_cond_init(cond: Handle, attr: Input) -> i32;
    fn pthread_cond_wait(cond: Handle, mutex: Handle) -> i32;
    fn pthread_cond_timedwait_relative_np(
        cond: Handle,
        mutex: Handle,
        delay: *const [i64; 2],
    ) -> i32;
    fn pthread_cond_broadcast(cond: Handle) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateSwapchainKHR(
    _: Handle,
    info: *const CreateInfo,
    _: Input,
    out: *mut Chain,
) -> i32 {
    unsafe {
        let format = feo_vk_swap_format((*info).format);
        if format.is_null() {
            return FORMAT_NOT_SUPPORTED;
        }
        let sc = feo_vk_swap_alloc(size_of::<Swapchain>()).cast::<Swapchain>();
        (*sc).count = (*info).min_images.clamp(2, LIMIT as u32);
        pthread_mutex_init((&raw mut (*sc).mutex).cast(), null());
        pthread_cond_init((&raw mut (*sc).cond).cast(), null());
        for i in 0..(*sc).count as usize {
            let im = feo_vk_swap_alloc(size_of::<Image>()).cast::<Image>();
            (*im).swap = 1;
            (*im).format_info = format;
            (*im).format = (*info).format;
            (*im).ty = 1; // VK_IMAGE_TYPE_2D
            (*im).usage = (*info).usage;
            (*im).width = (*info).width;
            (*im).height = (*info).height;
            (*im).depth = 1;
            (*im).mips = 1;
            (*im).layers = 1;
            (*im).samples = 1;
            (*sc).images[i] = im;
        }
        feo_vk_swap_textures(sc, info);
        out.write(sc);
        SUCCESS
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroySwapchainKHR(_: Handle, sc: Chain, _: Input) {
    unsafe {
        if sc.is_null() || feo_vk_swap_untrack(sc) == 0 {
            return;
        }
        for i in 0..(*sc).count as usize {
            let ticket = (*sc).ticket[i];
            if ticket != 0 {
                mtl_present_wait(ticket);
            }
        }
        feo_vk_swap_destroy(sc);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetSwapchainImagesKHR(
    _: Handle,
    sc: Chain,
    count: *mut u32,
    out: *mut *mut Image,
) -> i32 {
    unsafe {
        let n = (*sc).count;
        if out.is_null() {
            count.write(n);
            return SUCCESS;
        }
        let k = count.read().min(n);
        ptr::copy_nonoverlapping((&raw const (*sc).images).cast(), out, k as usize);
        count.write(k);
        if k < n { INCOMPLETE } else { SUCCESS }
    }
}

struct Locked(Handle);

unsafe fn lock(sc: Chain) -> Locked {
    unsafe {
        let mutex = (&raw mut (*sc).mutex).cast();
        pthread_mutex_lock(mutex);
        Locked(mutex)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0);
        }
    }
}

struct Candidate {
    index: usize,
    ticket: u64,
    ready: bool,
}

// Snapshot under lock, then prefer the first ready image in circular order.
// Keep the oldest pending ticket as a fallback, preserving order on ties.
unsafe fn pick(sc: Chain) -> Option<Candidate> {
    unsafe {
        let (start, held, tickets) = {
            let _guard = lock(sc);
            ((*sc).next, (*sc).held, (*sc).ticket)
        };
        let n = (*sc).count;
        let mut oldest: Option<Candidate> = None;
        for offset in 0..n {
            let index = (start.wrapping_add(offset) % n) as usize;
            if held[index] != 0 {
                continue;
            }
            let ticket = tickets[index];
            let ready = feo_vk_swap_ready(ticket) != 0;
            let candidate = Candidate {
                index,
                ticket,
                ready,
            };
            if ready {
                return Some(candidate);
            }
            if oldest.as_ref().is_none_or(|prev| ticket < prev.ticket) {
                oldest = Some(candidate);
            }
        }
        oldest
    }
}

unsafe fn claim(sc: Chain, c: &Candidate) -> bool {
    unsafe {
        let _guard = lock(sc);
        if (*sc).held[c.index] != 0 || (*sc).ticket[c.index] != c.ticket {
            return false;
        }
        (*sc).held[c.index] = 1;
        (*sc).next = (c.index as u32 + 1) % (*sc).count;
        true
    }
}

unsafe fn remaining(deadline: u64) -> u64 {
    if deadline == u64::MAX {
        deadline
    } else {
        deadline.saturating_sub(unsafe { feo_vk_swap_now() })
    }
}

// Use one deadline for display ticks, fallback sleep and image availability.
// Publish this proposed pacing time only after a successful blocking claim.
unsafe fn pace(deadline: u64) -> Option<u64> {
    unsafe {
        let period = SECOND / mtl_fps_target() as u64;
        if feo_vk_swap_active() != 0 {
            let cap = 2 * period;
            let left = remaining(deadline);
            if left == 0 {
                return None;
            }
            if left >= cap || feo_vk_swap_silent() == 0 {
                if feo_vk_swap_tick(60 / mtl_fps_target(), left.min(cap)) != 0 {
                    return Some(feo_vk_swap_now().wrapping_add(period));
                }
                if deadline != u64::MAX && feo_vk_swap_now() >= deadline {
                    return None;
                }
            }
        }

        let mut now = feo_vk_swap_now();
        let next_acquire = &*feo_vk_swap_next();
        let mut target = next_acquire.load(Ordering::Relaxed);
        if target > now {
            let need = target - now;
            let left = deadline.saturating_sub(now);
            if need > left {
                if left != 0 {
                    feo_vk_swap_sleep(left);
                }
                return None;
            }
            feo_vk_swap_sleep(need);
            now = feo_vk_swap_now();
            // A different swapchain may have advanced the shared pacing clock.
            target = next_acquire.load(Ordering::Relaxed);
        }
        let next = target.wrapping_add(period);
        Some(if target != 0 && now < next {
            next
        } else {
            now.wrapping_add(period)
        })
    }
}

unsafe fn timeout_or_park() -> i32 {
    unsafe {
        if dm_teardown_is_parking() != 0 {
            dm_teardown_check_current_thread();
        }
    }
    TIMEOUT
}

// Recheck after locking to avoid losing a simultaneous present or teardown.
unsafe fn wait_release(sc: Chain, deadline: u64) -> bool {
    unsafe {
        let guard = lock(sc);
        let all_held = (0..(*sc).count as usize).all(|i| (*sc).held[i] != 0);
        if all_held && dm_teardown_is_parking() == 0 {
            let cond = (&raw mut (*sc).cond).cast();
            if deadline == u64::MAX {
                pthread_cond_wait(cond, guard.0);
            } else {
                let left = remaining(deadline);
                if left == 0 {
                    return false;
                }
                let delay = [(left / SECOND) as i64, (left % SECOND) as i64];
                pthread_cond_timedwait_relative_np(cond, guard.0, &delay);
            }
        }
        let parking = dm_teardown_is_parking() != 0;
        drop(guard);
        if parking {
            dm_teardown_check_current_thread();
        }
        !parking
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkAcquireNextImageKHR(
    _: Handle,
    sc: Chain,
    timeout: u64,
    _: Handle,
    fence: *const AtomicU64,
    index: *mut u32,
) -> i32 {
    unsafe {
        let blocking = timeout != 0;
        let mut retries = (*sc).count;
        let (deadline, next) = if blocking {
            let deadline = feo_vk_swap_now().saturating_add(timeout);
            let Some(next) = pace(deadline) else {
                return timeout_or_park();
            };
            (deadline, next)
        } else {
            (0, 0)
        };
        loop {
            if blocking && dm_teardown_is_parking() != 0 {
                dm_teardown_check_current_thread();
                return TIMEOUT;
            }
            let Some(candidate) = pick(sc) else {
                if !blocking {
                    return NOT_READY;
                }
                if !wait_release(sc, deadline) {
                    return TIMEOUT;
                }
                continue;
            };
            if !candidate.ready {
                if !blocking {
                    return NOT_READY;
                }
                let left = remaining(deadline);
                if left == 0 || feo_vk_swap_wait(candidate.ticket, left) == 0 {
                    return timeout_or_park();
                }
            }
            if claim(sc, &candidate) {
                if blocking {
                    (*feo_vk_swap_next()).store(next, Ordering::Relaxed);
                }
                if let Some(f) = fence.as_ref() {
                    f.store(0, Ordering::SeqCst);
                }
                index.write(candidate.index as u32);
                return SUCCESS;
            }
            if !blocking {
                if retries == 0 {
                    return NOT_READY;
                }
                retries -= 1;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkQueuePresentKHR(_: Handle, info: *const PresentInfo) -> i32 {
    unsafe {
        dm_gfx_enter();
        let value = feo_vk_swap_value();
        let mut crop = [0; 4];
        dm_vi_layer_crop(crop.as_mut_ptr());
        let [x, y, width, height] = crop;
        for i in 0..(*info).count as usize {
            let sc = (*info).chains.add(i).read();
            let k = (*info).indices.add(i).read() as usize;
            if k < LIMIT.min((*sc).count as usize) {
                let im = (*sc).images[k];
                let fit = width > 0
                    && height > 0
                    && x.wrapping_add(width) as u32 <= (*im).width
                    && y.wrapping_add(height) as u32 <= (*im).height;
                let ticket = mtl_present_ext(
                    (*im).serial,
                    1.0 / mtl_fps_target() as f64,
                    feo_vk_swap_event(),
                    value,
                    if fit { crop.as_ptr() } else { null() },
                    0,
                );
                let _guard = lock(sc);
                (*sc).ticket[k] = ticket;
                (*sc).held[k] = 0;
                pthread_cond_broadcast((&raw mut (*sc).cond).cast());
            }
            if !(*info).results.is_null() {
                (*info).results.add(i).write(SUCCESS);
            }
        }
        dm_gfx_leave();
        feo_vk_swap_frame_end();
        SUCCESS
    }
}
