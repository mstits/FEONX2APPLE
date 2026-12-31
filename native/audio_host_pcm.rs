// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// The renderer supplies host-owned descriptors. The registry key is a
// private AudioOut object retained until the renderer closes its sink.

unsafe fn pcmout_open(channels: i32, sink: bool) -> Ptr {
    let source = if sink { AU_DEVICE_SINK } else { AU_PCM_OUT };
    let param = [0u32, channels as u16 as u32];
    unsafe {
        let key: Ptr = calloc(1, 64).cast();
        if key.is_null()
            || au_open_impl(
                key,
                null_mut(),
                c"AudioRenderer".as_ptr(),
                param.as_ptr().cast(),
                null_mut(),
                source,
                true,
                false,
            ) != RES_OK
        {
            die!(c"host PCM output cannot be opened");
        }
        key
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_open(channels: i32) -> Ptr {
    unsafe { pcmout_open(channels, false) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_open_sink() -> Ptr {
    // Six surround channels and the two-channel fold share each frame.
    unsafe { pcmout_open(8, true) }
}

// Host teardown may have detached the output even while a waiter still
// holds its opaque key. Never read guest fields from these keys.
unsafe fn pcm_output<T>(key: Ptr, absent: T, op: impl FnOnce(*mut Aout) -> T) -> T {
    unsafe {
        let _guard = lock(&raw mut AOS_LOCK);
        let a = ao_find_locked(key);
        if a.is_null() { absent } else { op(a) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_wait(key: Ptr, ms: i32) {
    unsafe {
        // Retain across the unlocked wait so concurrent close can release
        // the output's semaphore reference and wake other waiters.
        let sem = pcm_output(key, null_mut(), |a| {
            let sem = (*a).rel_sem;
            if !sem.is_null() {
                dispatch_retain(sem);
            }
            sem
        });
        if !sem.is_null() {
            dispatch_semaphore_wait(sem, dispatch_time(0, i64::from(ms) * 1_000_000));
            dispatch_release(sem);
        }
    }
}

unsafe fn pcm_wake(a: *mut Aout) {
    unsafe {
        if !(*a).rel_sem.is_null() {
            dispatch_semaphore_signal((*a).rel_sem);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_wake(key: Ptr) {
    unsafe { pcm_output(key, (), |a| pcm_wake(a)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_start(key: Ptr) {
    unsafe {
        au_start_at(key, null_mut());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_close(key: Ptr) {
    unsafe {
        au_close(key, null_mut());
        free(key);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_append(key: Ptr, buffer: Ptr) -> i32 {
    unsafe { pcm_output(key, 0, |a| au_append(a, buffer.cast()) as i32) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_released(key: Ptr) -> Ptr {
    unsafe { pcm_output(key, null_mut(), |a| au_pop_released(a, null_mut()).cast()) }
}

// Background suspension keeps consuming at real-time speed. A user pause
// takes precedence and freezes both consumers without discarding buffers.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_audio_suspend(on: i32) {
    let on = on != 0;
    unsafe {
        let _guard = lock(&raw mut AOS_LOCK);
        if SUSPENDED == on {
            return;
        }
        SUSPENDED = on;
        if !on {
            route_sync(dm_audio_output_channels(), 0);
        }
        for a in AOS {
            if a.is_null() || (*a).au.is_null() || PAUSED {
                continue;
            }
            if on {
                au_halt(a);
                if (*a).backend == BK_NONE && (*a).state.load(SeqCst) == STATE_STARTED {
                    null_start(a);
                }
            } else if (*a).backend == BK_NULL {
                au_request_start(a);
            }
        }
        let action = if on {
            c"suspended (background / interruption)"
        } else {
            c"resumed (foreground / interruption ended)"
        };
        log!(c"audio %s", action.as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_audio_pause(on: i32) {
    let on = on != 0;
    unsafe {
        let _guard = lock(&raw mut AOS_LOCK);
        if PAUSED == on {
            return;
        }
        PAUSED = on;
        if !on {
            route_sync(dm_audio_output_channels(), 0);
        }
        for a in AOS {
            if a.is_null() {
                continue;
            }
            let started = (*a).state.load(SeqCst) == STATE_STARTED;
            if on {
                if started {
                    au_halt(a);
                    if (*a).backend == BK_NULL {
                        null_stop(a);
                    }
                }
                // Wake renderer waiters immediately so they can park.
                pcm_wake(a);
            } else if started {
                if (*a).backend == BK_NONE {
                    null_start(a);
                }
                if (*a).backend == BK_NULL {
                    au_request_start(a);
                }
            }
        }
    }
}
