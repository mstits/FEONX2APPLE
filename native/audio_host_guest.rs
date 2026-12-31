// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// AudioOut SDK entry points. Guest parameter and buffer descriptors retain
// their SDK layouts. The final lr argument comes from the ARM64 call shim.

const AU_DEVICE_NAME: &CStr = c"DeviceOut";

fn os_rate_ok(rate: i32) -> bool {
    matches!(
        rate,
        8000 | 11025 | 12000 | 16000 | 22050 | 24000 | 32000 | 44100 | 48000
    )
}

unsafe extern "C" fn h_au_InitParam(param: *mut u8) {
    // Zero rate and channels request the system defaults.
    unsafe { param.write_bytes(0, 8) }
}

unsafe extern "C" fn h_au_List(info: *mut c_char, n: i32) -> i32 {
    if n < 1 || info.is_null() {
        return 0;
    }
    unsafe {
        info.write_bytes(0, 256);
        ptr::copy_nonoverlapping(
            AU_DEVICE_NAME.as_ptr(),
            info,
            AU_DEVICE_NAME.to_bytes().len(),
        );
    }
    1
}

unsafe extern "C" fn h_au_Open(g: Ptr, ev: Ptr, name: Text, param: *const u8, lr: Ptr) -> u32 {
    unsafe {
        au_open_impl(
            g,
            ev,
            name,
            param,
            dm_bigstack_caller(lr),
            AU_GUEST_AUDIO_OUT,
            false,
            false,
        )
    }
}

unsafe extern "C" fn h_au_Open4(g: Ptr, name: Text, param: *const u8, lr: Ptr) -> u32 {
    unsafe { h_au_Open(g, null_mut(), name, param, lr) }
}

unsafe extern "C" fn h_au_OpenDef(g: Ptr, ev: Ptr, param: *const u8, lr: Ptr) -> u32 {
    unsafe { h_au_Open(g, ev, null(), param, lr) }
}

unsafe extern "C" fn h_au_OpenDef0(g: Ptr, param: *const u8, lr: Ptr) -> u32 {
    unsafe { h_au_Open(g, null_mut(), null(), param, lr) }
}

unsafe extern "C" fn h_au_Start(g: Ptr, lr: Ptr) -> u32 {
    unsafe { au_start_at(g, dm_bigstack_caller(lr)) }
}

unsafe extern "C" fn h_au_Stop(g: Ptr, lr: Ptr) {
    unsafe { au_stop_at(g, dm_bigstack_caller(lr)) }
}

unsafe extern "C" fn h_au_Flush(g: Ptr) -> bool {
    unsafe {
        lookup(g, false, |a| {
            (*a).state.load(Acquire) == STATE_STARTED && au_flush_locked(a)
        })
    }
}

unsafe extern "C" fn h_au_Close(g: Ptr, lr: Ptr) {
    unsafe { au_close(g, dm_bigstack_caller(lr)) }
}

unsafe extern "C" fn h_au_State(g: ConstPtr) -> i32 {
    unsafe { lookup(g, STATE_STOPPED, |a| (*a).state.load(Acquire)) }
}

unsafe extern "C" fn h_au_BufCount(g: ConstPtr) -> u32 {
    unsafe {
        lookup(g, 0, |a| {
            // Include a partly played staged buffer even after the consumer
            // has advanced head. The ring counters wrap independently.
            let played = (*a).q_played.load(Acquire);
            let head = (*a).q_head.load(Acquire);
            let tail = (*a).q_tail.load(Acquire);
            let guest = (*a)
                .guest_in_q
                .load(Acquire)
                .wrapping_add(head.wrapping_sub(played));
            if guest == 0 {
                u32::from(tail != played)
            } else {
                guest
            }
        })
    }
}

unsafe extern "C" fn h_au_Played(g: ConstPtr) -> u64 {
    unsafe {
        lookup(g, 0, |a| {
            (*a).played_bytes.load(Relaxed) / (size_of::<i16>() as u64 * (*a).ch as u64)
        })
    }
}

unsafe extern "C" fn h_au_Name(_g: ConstPtr) -> Text {
    AU_DEVICE_NAME.as_ptr()
}

unsafe extern "C" fn h_au_SetVol(g: Ptr, v: f32) {
    // Preserve negative zero. Negative gains and NaNs mute this output.
    let gain = if v >= 0.0 { v } else { 0.0 };
    unsafe { lookup(g, (), |a| (*a).vol.store(gain.to_bits(), Relaxed)) }
}

unsafe extern "C" fn h_au_GetVol(g: ConstPtr) -> f32 {
    unsafe { lookup(g, 1.0, |a| f32::from_bits((*a).vol.load(Relaxed))) }
}

unsafe extern "C" fn h_au_Append(g: Ptr, buffer: *mut AoutBuf) -> u32 {
    unsafe { lookup(g, 0, |a| au_append(a, buffer)) }
}

unsafe extern "C" fn h_au_Contains(g: ConstPtr, buffer: *const AoutBuf) -> bool {
    // A released descriptor still belongs to the output until reclaimed.
    // Check the pending ring first so a concurrent release cannot hide it.
    unsafe {
        lookup(g, false, |a| {
            let _guard = lock(&raw mut (*a).m);
            let mut i = (*a).q_head.load(Acquire);
            let end = (*a).q_tail.load(Relaxed);
            while i != end {
                if ptr::eq((*a).q[idx(i)].load(Relaxed), buffer) {
                    return true;
                }
                i = i.wrapping_add(1);
            }
            let mut i = (*a).rel_head.load(Relaxed);
            let end = (*a).rel_tail.load(Acquire);
            while i != end {
                if ptr::eq((*a).rel[idx(i)], buffer) {
                    return true;
                }
                i = i.wrapping_add(1);
            }
            let mut i = (*a).early_head;
            while i != (*a).early_tail {
                if ptr::eq((*a).early[idx(i)], buffer) {
                    return true;
                }
                i = i.wrapping_add(1);
            }
            false
        })
    }
}

unsafe extern "C" fn h_au_Released(g: Ptr) -> *mut AoutBuf {
    unsafe {
        let (buffer, event) = lookup(g, (null_mut(), null_mut()), |a| {
            let mut more = 0;
            let buffer = au_pop_released(a, &mut more);
            (buffer, if more != 0 { (*a).event } else { null_mut() })
        });
        // Auto-clear clients can wait once per descriptor. Re-signal before
        // returning and after releasing the output registry lock.
        if !event.is_null() {
            hle_signal_bound_system_event(event);
        }
        buffer
    }
}
