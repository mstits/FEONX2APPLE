// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Handle removal is the right to release a resource. A duplicate destroy,
//! including a post-pool-reset descriptor free, never reads the stale handle.
use super::*;
use crate::{
    vk_memory::{feo_vk_bview_tex, feo_vk_mem_buf},
    vk_swap::Swapchain,
};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

unsafe extern "C" {
    fn feo_vk_dsl_put(layout: Id);
    fn feo_vk_set_release_contents(set: Id);
    fn mtl_ext_tex_release(serial: u64);
    fn pthread_cond_destroy(cond: Id) -> i32;
    fn pthread_mutex_destroy(mu: Id) -> i32;
    fn pthread_mutex_lock(mu: Id) -> i32;
    fn pthread_mutex_unlock(mu: Id) -> i32;
    fn pthread_cond_broadcast(cond: Id) -> i32;
}

#[derive(Copy, Clone, PartialEq)]
pub(super) enum Kind {
    Memory,
    BufferView,
    Image,
    View,
    Sampler,
    Shader,
    Layout,
    Pipeline,
    Swap,
}

pub(super) static LIVE: LazyLock<Mutex<HashMap<usize, Kind>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static SETS: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub(super) fn track(handle: Id, kind: Kind) {
    if !handle.is_null() {
        LIVE.lock().unwrap().insert(handle as usize, kind);
    }
}
pub(crate) fn untrack(handle: Id) -> i32 {
    i32::from(!handle.is_null() && LIVE.lock().unwrap().remove(&(handle as usize)).is_some())
}
pub(crate) fn track_swap(handle: Id) {
    track(handle, Kind::Swap);
}
pub(crate) unsafe fn drop_swap(handle: Id) {
    unsafe {
        let sc = &mut *handle.cast::<Swapchain>();
        for &image in sc.images.iter().take(sc.count as usize) {
            if !image.is_null() {
                mtl_ext_tex_release((*image).serial);
                release((*image).texture);
                free(image.cast());
            }
        }
        pthread_cond_destroy((&raw mut sc.cond).cast());
        pthread_mutex_destroy((&raw mut sc.mutex).cast());
        free(handle);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_vk_wake_teardown() {
    unsafe {
        crate::vk_host::wake_done();
        // Keep the registry lock until the last wakeup. The swapchain mutex
        // cannot be destroyed in parallel with this traversal.
        for (&handle, &kind) in LIVE.lock().unwrap().iter() {
            if kind == Kind::Swap {
                let sc = handle as *mut Swapchain;
                let mu = (&raw mut (*sc).mutex).cast();
                pthread_mutex_lock(mu);
                pthread_cond_broadcast((&raw mut (*sc).cond).cast());
                pthread_mutex_unlock(mu);
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_dsl_track(layout: Id) {
    track(layout, Kind::Layout);
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_dsl_untrack(layout: Id) -> i32 {
    untrack(layout)
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_next_set_gen() -> u64 {
    GENERATION.fetch_add(1, SeqCst).wrapping_add(1)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_descriptor_buffer(memory: Id) -> Id {
    unsafe { feo_vk_mem_buf(memory) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_descriptor_texture(view: Id) -> Id {
    unsafe { feo_vk_bview_tex(view.cast()) }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_set_track(set: Id) {
    SETS.lock().unwrap().insert(set as usize);
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_set_untrack(set: Id) -> i32 {
    i32::from(SETS.lock().unwrap().remove(&(set as usize)))
}

/// The queue is drained and the guest is parked. Release descriptor-held
/// Metal references before the registry's own references, then discard the
/// two backing tables. Converted-image storage is released in one pass.
pub(super) unsafe fn teardown() {
    unsafe {
        for address in std::mem::take(&mut *SETS.lock().unwrap()) {
            let ptr = address as Id;
            feo_vk_set_release_contents(ptr);
            free(ptr);
        }
        for (address, kind) in std::mem::take(&mut *LIVE.lock().unwrap()) {
            let ptr = address as Id;
            match kind {
                Kind::Memory => resources::feo_vk_memory_drop(ptr.cast()),
                Kind::BufferView => resources::feo_vk_bview_drop(ptr.cast()),
                Kind::Image => resources::drop_image(ptr.cast()),
                Kind::View => resources::feo_vk_view_drop(ptr.cast()),
                Kind::Sampler => sampler::feo_vk_sampler_drop(ptr),
                Kind::Shader => shaders::drop_module(ptr.cast()),
                Kind::Layout => feo_vk_dsl_put(ptr),
                Kind::Pipeline => pipeline::feo_vk_pipe_release(ptr.cast()),
                Kind::Swap => drop_swap(ptr),
            }
        }
        GENERATION.store(0, SeqCst);
    }
}
