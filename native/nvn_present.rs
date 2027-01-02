// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Present submits one image. The acquire side uses two receipts per slot,
// since presenting the next image can be what releases the previous one.
use super::{
    Arg, AtomicU64, Ptr, Queue, SeqCst, TexturePrefix, Window, dm_log, lower_left,
    pthread_mutex_lock, pthread_mutex_unlock,
};
use crate::{
    nvn_present_config as config, nvn_present_display as display, nvn_present_stats as stats,
};
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};

#[repr(C)]
struct Timing {
    screen_at: *const AtomicU64,
    hz: *const AtomicI32,
    holds: *mut u8,
    extended_ms: *mut f64,
}

unsafe extern "C" {
    static feo_nvn_present_timing: Timing;
    fn feo_nvn_acquire_mu() -> Ptr;
    fn feo_nvn_present_dump();
    fn feo_nvn_present_summary(frame: u64);
    fn feo_nvn_present_period(window: Arg) -> u64;
    fn feo_nvn_present_interval(window: Arg) -> i32;
    fn feo_nvn_present_native_120() -> i32;
    fn dm_gfx_enter();
    fn dm_gfx_leave();
    fn dm_vi_layer_crop(out: *mut i32);
    fn dm_vi_frame_queued(number: u64, at: u64, grid: u64, tick: u64);
    fn dm_vi_frame_ticket(number: u64, ticket: u64);
    fn dm_nvn_frame_count() -> u64;
    fn dm_detclock_enabled() -> i32;
    fn guest_ns() -> u64;
    fn now_ns() -> u64;
    fn nvn_queue_present(q: Ptr, t: Arg, seconds: f64, crop: *const i32, origin: i32) -> u64;
    fn nvn_queue_present_ref(receipt: u64);
    fn nvn_queue_present_release(receipt: u64);
    fn nvn_vrr_fps() -> i32;
    // native/pacing.rs, whose nvn_pacer contains just its target.
    fn nvn_pace(target: *mut u64, now: u64, period: u64) -> u64;
    fn nvn_pace_follow(target: *mut u64, now: u64);
}

unsafe fn crop(window: [i32; 4], texture: *const TexturePrefix) -> [i32; 4] {
    if window[2] != 0 || window[3] != 0 {
        return window;
    }
    let mut layer = [0; 4];
    unsafe { dm_vi_layer_crop(layer.as_mut_ptr()) };
    let [x, y, width, height] = layer;
    if width == 0 || height == 0 {
        return window;
    }
    let (tw, th) = unsafe { ((*texture).width as i32, (*texture).height as i32) };
    if i64::from(x) + i64::from(width) > i64::from(tw)
        || i64::from(y) + i64::from(height) > i64::from(th)
    {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Relaxed) {
            unsafe {
                dm_log(c"[dm] [RED] vi layer crop %d,%d %dx%d does not fit the window texture %dx%d: the present shows the whole texture".as_ptr(),x,y,width,height,tw,th);
            }
        }
        return window;
    }
    layer
}

unsafe fn enqueue(queue: *mut Queue, w: *mut Window, i: usize) {
    unsafe {
        let texture = (*w).textures[i];
        let rect = crop((*w).crop, texture);
        let mut origin = (*w).origin_ll;
        if origin < 0 {
            origin = lower_left((*queue).device, 0);
        }
        let seconds = feo_nvn_present_period(w.cast()) as f64 / 1e9;
        let receipt =
            nvn_queue_present(queue.cast(), texture.cast(), seconds, rect.as_ptr(), origin);

        // The queue can take its own lock before acq_mu. Retain the possible
        // successor up front and do all releases after dropping acq_mu.
        nvn_queue_present_ref(receipt);
        let mutex = feo_nvn_acquire_mu();
        pthread_mutex_lock(mutex);
        let previous = (*w).last_present.wrapping_sub(1) as usize;
        let successor = previous < 4 && previous != i && (*w).ticket[previous] != 0;
        let mut old = [0; 3];
        if successor {
            old[0] = (*w).next_ticket[previous];
            (*w).next_ticket[previous] = receipt;
        }
        old[1] = (*w).ticket[i];
        old[2] = (*w).next_ticket[i];
        (*w).next_ticket[i] = 0;
        (*w).ticket[i] = receipt;
        (*w).last_present = i as i32 + 1;
        pthread_mutex_unlock(mutex);
        if !successor {
            nvn_queue_present_release(receipt);
        }
        for ticket in old {
            if ticket != 0 {
                nvn_queue_present_release(ticket);
            }
        }
    }
}

unsafe fn schedule(w: *mut Window, i: usize, presented: bool, frame: u64) {
    unsafe {
        let period = feo_nvn_present_period(w.cast());
        let now = if dm_detclock_enabled() != 0 {
            guest_ns()
        } else {
            now_ns()
        };
        // The global frame number continues through a window recreation.
        let ring = (frame.wrapping_add(1) % 16) as usize;
        let state = &feo_nvn_present_timing;
        *state.holds.add(ring) = feo_nvn_present_interval(w.cast()) as u8;
        *state.extended_ms.add(ring) = if nvn_vrr_fps() != 0 || feo_nvn_present_native_120() != 0 {
            period as f64 / 1e6
        } else {
            0.0
        };

        // Start on the phase of the screen that released this frame's
        // acquire. A display-link-paced frame restarts the fallback beat.
        let mut target = (*w).pace.max((*state.screen_at).swap(0, SeqCst));
        let mutex = feo_nvn_acquire_mu();
        pthread_mutex_lock(mutex);
        let follow = (*w).follow != 0;
        pthread_mutex_unlock(mutex);
        let slot = if follow {
            nvn_pace_follow(&mut target, now);
            now
        } else {
            now.wrapping_add(nvn_pace(&mut target, now, period))
        };
        (*w).pace = target;

        // VI needs a vsync grid only when this clock owns the timing. Even
        // an invalid image advances frame history, with a zero receipt.
        let hz = if dm_detclock_enabled() == 0 && !follow && period != 0 {
            (*state.hz).load(Relaxed)
        } else {
            0
        };
        let number = dm_nvn_frame_count();
        if hz > 0 {
            let rate = if feo_nvn_present_native_120() != 0 {
                120
            } else {
                hz as u64
            };
            dm_vi_frame_queued(number, now, target, 1_000_000_000 / rate);
        } else {
            dm_vi_frame_queued(number, 0, 0, 0);
        }
        if !presented {
            dm_vi_frame_ticket(dm_nvn_frame_count(), 0);
        }
        if i < 4 {
            pthread_mutex_lock(mutex);
            (*w).available[i] = if period == 0 {
                0
            } else {
                slot.wrapping_add(period)
            };
            pthread_mutex_unlock(mutex);
        }
        display::observe(frame, slot, period);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueuePresentTexture(queue: *mut Queue, w: *mut Window, index: i32) {
    unsafe {
        let presents = (*w).presents.wrapping_add(1);
        (*w).presents = presents;
        if (*w).offscreen != 0 {
            return;
        }
        config::begin(w.cast(), presents);
        dm_gfx_enter();
        let start = now_ns();
        let presented = (index as usize) < 4 && index < (*w).count;
        if presented {
            enqueue(queue, w, index as usize);
        }
        dm_gfx_leave();
        config::finish(queue.cast());
        let frame = stats::collect(w.cast(), start);
        feo_nvn_present_dump();
        if dm_nvn_frame_count().is_multiple_of(300) {
            feo_nvn_present_summary(dm_nvn_frame_count());
        }
        schedule(w, index as usize, presented, frame);
        stats::complete(now_ns());
    }
}
