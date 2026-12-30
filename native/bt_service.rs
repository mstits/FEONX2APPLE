// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Direct Bluetooth LE sessions for clients that bypass the SDK hooks.
//! There is no radio. The host only gives out the read ends of events.
use crate::service::{Request, Service, dm_log, hle_new_event, sf_session};
use std::{ffi::CStr, ptr::null_mut};

const OUT_OF_HANDLES: u32 = 0xce01;
const UNIMPLEMENTED: u32 = 0xf601;
const RES_FAIL: u32 = 0x2a2;
const BAD_REQUEST: u32 = 0x1ce0a;

fn unknown(service: &CStr, command: u32) -> u32 {
    unsafe {
        dm_log(
            c"[dm] [RED] %s: unimplemented command %u".as_ptr(),
            service.as_ptr(),
            command,
        );
    }
    UNIMPLEMENTED
}

fn copy_event(request: &mut Request, report_acquired: bool) -> u32 {
    let handle = unsafe { hle_new_event(null_mut()) };
    if handle == 0 {
        return OUT_OF_HANDLES;
    }
    request.out_copy = handle;
    if report_acquired {
        request.out[0] = 1;
        request.out_len = 1;
    }
    0
}

// sf_send_sync_request owns the request for the duration of each callback.
unsafe extern "C" fn bt_answer(raw: *mut Request) -> u32 {
    let Some(request) = (unsafe { raw.as_mut() }) else {
        return BAD_REQUEST;
    };
    match request.cmd {
        9 => copy_event(request, false), // RegisterBleEvent
        cmd => unknown(c"bt", cmd),
    }
}

unsafe extern "C" fn user_answer(raw: *mut Request) -> u32 {
    let Some(request) = (unsafe { raw.as_mut() }) else {
        return BAD_REQUEST;
    };
    if request.cmd != 0 {
        return unknown(c"btm:u", request.cmd);
    }
    // GetCore moves a new session to the caller. It has no per-session state.
    request.out_move = unsafe { sf_session(c"btm:uc".as_ptr(), core_answer, null_mut(), None) };
    0
}

unsafe extern "C" fn core_answer(raw: *mut Request) -> u32 {
    let Some(request) = (unsafe { raw.as_mut() }) else {
        return BAD_REQUEST;
    };
    match request.cmd {
        // Acquire the scan, connection, discovery, MTU or GATT event.
        0 | 17 | 21 | 26 | 33 => copy_event(request, true),
        4 | 7 | 9 | 36 | 37 => 0, // Stop scanning or register/unregister a GATT path.
        5 | 10 | 20 => {
            // No scan results or connected devices.
            request.out[0] = 0;
            request.out_len = 1;
            0
        }
        1..=3 | 6 | 8 | 18 | 19 => RES_FAIL, // Scan parameters, start, connect or disconnect.
        cmd => unknown(c"btm:uc", cmd),
    }
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swsf")]
pub static feo_bt_service: Service = Service::new(c"bt", bt_answer);

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swsf")]
pub static feo_btm_service: Service = Service::new(c"btm:u", user_answer);
