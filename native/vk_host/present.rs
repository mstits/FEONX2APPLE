// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Presentation shares the host's display link, texture handles and event
//! timeline. Do not hold the queue lock while waiting for a display tick.
use super::*;
use crate::{
    vk_format::{Format, feo_vk_fmt_of},
    vk_swap::{CreateInfo, Swapchain},
};

unsafe extern "C" {
    fn mtl_ext_tex(tex: Id) -> u64;
    fn mtl_present_texture_ready(ticket: u64, copy: u64) -> i32;
    fn mtl_present_wait_timeout(ticket: u64, timeout: u64) -> i32;
    fn mtl_link_active() -> i32;
    fn mtl_link_silent() -> i32;
    fn mtl_link_wait_tick(vsyncs: i32, timeout: u64) -> i32;
    fn nanosleep(delay: *const [i64; 2], remaining: *mut [i64; 2]) -> i32;
    fn dm_guest_frame_tick();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_format(format: u32) -> *const Format {
    unsafe {
        device::init();
        let f = feo_vk_fmt_of(format);
        if !f.is_null() && (*f).pixel != 0 {
            return f;
        }
        log!("[RED] swap chain format %d not mapped", format as i32);
        ptr::null()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_alloc(size: usize) -> Id {
    unsafe { allocate(size) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_textures(chain: *mut Swapchain, info: *const CreateInfo) {
    unsafe {
        pool(|| {
            for i in 0..(*chain).count as usize {
                let image = (*chain).images[i];
                let pixel = (*(*image).format_info.cast::<Format>()).pixel;
                let usage = 5 | if (*image).usage & 8 != 0 { 2 } else { 0 };
                let td = pass::texture_descriptor(pixel, (*image).width, (*image).height, usage);
                (*image).texture = msg!(device(),"newTextureWithDescriptor:"=>Id,td=>Id);
                (*image).serial = mtl_ext_tex((*image).texture);
            }
        });
        device::track_swap(chain.cast());
        log!(
            "swap chain %ux%u format %d, %u images (at least %u requested), present mode %d",
            (*info).width,
            (*info).height,
            (*info).format as i32,
            (*chain).count,
            (*info).min_images,
            (*info).present_mode as i32
        );
    }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_swap_untrack(chain: Id) -> i32 {
    device::untrack(chain)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_destroy(chain: Id) {
    unsafe { device::drop_swap(chain) }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_swap_next() -> *const AtomicU64 {
    &NEXT_ACQUIRE
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_now() -> u64 {
    unsafe { now_ns() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_ready(ticket: u64) -> i32 {
    i32::from(ticket == 0 || unsafe { mtl_present_texture_ready(ticket, 0) } != 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_wait(ticket: u64, timeout: u64) -> i32 {
    i32::from(ticket == 0 || unsafe { mtl_present_wait_timeout(ticket, timeout) } != 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_sleep(ns: u64) {
    let time = [(ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64];
    unsafe {
        nanosleep(&time, null_mut());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_active() -> i32 {
    unsafe { mtl_link_active() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_silent() -> i32 {
    unsafe { mtl_link_silent() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_tick(vsyncs: i32, timeout: u64) -> i32 {
    unsafe { mtl_link_wait_tick(vsyncs, timeout) }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_swap_value() -> u64 {
    queue::ticket()
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_swap_event() -> Id {
    device::event()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_swap_frame_end() {
    static PREVIOUS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    let f = FRAMES.fetch_add(1, Relaxed) + 1;
    if f <= 3 || f.is_multiple_of(300) {
        let counters = [
            &N_DRAW,
            &N_SKIP,
            &N_DISPATCH,
            &N_SKIP_DISPATCH,
            &N_PASS,
            &N_JOIN,
            &N_SUBMIT,
            &N_COPY,
        ];
        let [draw, skip, dispatch, miss, passes, join, submit, copy] = std::array::from_fn(|i| {
            let n = counters[i].load(Relaxed);
            n.wrapping_sub(PREVIOUS[i].swap(n, Relaxed))
        });
        unsafe {
            log!(
                "frame %llu: draws %llu (skipped %llu), dispatches %llu (skipped %llu), passes %llu (and %llu joined to the one before), submits %llu, copies %llu (since the last record, %llu frames); pipelines so far %llu, buffer memory %.1f MB",
                f,
                draw,
                skip,
                dispatch,
                miss,
                passes,
                join,
                submit,
                copy,
                if f <= 3 { 1u64 } else { 300u64 },
                device::N_PSO.load(Relaxed),
                device::MEM_BYTES.load(Relaxed) as f64 / 1048576.
            );
        }
    }
    unsafe {
        dm_guest_frame_tick();
    }
}
