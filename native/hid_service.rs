// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Direct HID sessions for clients that bypass the SDK hooks in hle_hid.c.
//! Like nxnative's hle_hid_sv.c, expose an empty Joy-Con mouse sensor ring.
use crate::service::{
    ARUID, ReadOnlyShmem, Request, Service, TransferMapping, dm_log, hle_map_transfer_memory,
    hle_new_readonly_shmem, hle_unmap_transfer_memory, sf_session,
};
use core::{ffi::c_void, ptr};
use std::sync::Mutex;

const CREATE_RESOURCE: u32 = 0;
const INIT_JCMS: u32 = 0xc26;
const FINI_JCMS: u32 = 0xc27;
const START_JCMS: u32 = 0xc28;
const STOP_JCMS: u32 = 0xc29;

const BAD_REQUEST: u32 = 0x1ce0a;
const BAD_ARUID: u32 = 0x60a;
const INVALID_HANDLE: u32 = 0xe401;
const OUT_OF_HANDLES: u32 = 0xce01;
const UNSUPPORTED: u32 = 0xf601;
const READ_ONLY: u32 = 1;

unsafe extern "C" {
    fn dm_guest_write_prepare(address: *mut c_void, len: usize);
}

// Match the host's zero-fill storage. A Rust immutable array would add
// 256 KiB to the executable. Only a read-only pointer is ever exposed.
const SHMEM_SIZE: usize = 0x40000;
static mut HID_BYTES: [u8; SHMEM_SIZE] = [0; SHMEM_SIZE];
static HID_MEMORY: ReadOnlyShmem = ReadOnlyShmem {
    bytes: (&raw const HID_BYTES).cast(),
    size: SHMEM_SIZE,
};

// The kernel links this record into its own list and may update its next
// pointer even between HID calls. Never borrow or move the whole record.
static JCMS_LOCK: Mutex<()> = Mutex::new(());
static mut JCMS: TransferMapping = TransferMapping::EMPTY;

fn valid_descriptors(r: &Request, copies: u32) -> bool {
    r.na == 0 && r.nb == 0 && r.nx == 0 && r.nmove == 0 && r.ncopy == copies
}

unsafe extern "C" fn applet_resource_answer(request: *mut Request) -> u32 {
    // The session dispatcher owns this request for the duration of the call.
    let Some(r) = (unsafe { request.as_mut() }) else {
        return BAD_REQUEST;
    };
    if r.cmd != 0 {
        unsafe {
            dm_log(
                c"[dm] [RED] hid:ar: unimplemented command %u".as_ptr(),
                r.cmd,
            )
        };
        return UNSUPPORTED;
    }
    if !valid_descriptors(r, 0) {
        return BAD_REQUEST;
    }
    let handle = unsafe { hle_new_readonly_shmem(&HID_MEMORY) };
    if handle == 0 {
        return OUT_OF_HANDLES;
    }
    r.out_copy = handle;
    0
}

unsafe extern "C" fn hid_server_answer(request: *mut Request) -> u32 {
    let Some(r) = (unsafe { request.as_mut() }) else {
        return BAD_REQUEST;
    };
    let (copies, required, id_offset) = match r.cmd {
        CREATE_RESOURCE | FINI_JCMS => (0, 8, 0),
        INIT_JCMS => (1, 16, 0),
        START_JCMS | STOP_JCMS => (0, 16, 8),
        _ => {
            unsafe { dm_log(c"[dm] [RED] hid: unimplemented command %u".as_ptr(), r.cmd) };
            return UNSUPPORTED;
        }
    };
    if !valid_descriptors(r, copies) || r.in_len < required || r.input.is_null() {
        return BAD_REQUEST;
    }
    // CMIF supplies a byte buffer. Both valid applet IDs fit in the low byte,
    // but all eight bytes of the ID must match.
    let aruid = unsafe { r.input.add(id_offset).cast::<u64>().read_unaligned() };
    if !matches!(aruid, 0 | ARUID) {
        return BAD_ARUID;
    }
    match r.cmd {
        CREATE_RESOURCE => {
            r.out_move = unsafe {
                sf_session(
                    c"hid:ar".as_ptr(),
                    applet_resource_answer,
                    ptr::null_mut(),
                    None,
                )
            };
        }
        INIT_JCMS => {
            let size = unsafe { r.input.add(8).cast::<u64>().read_unaligned() };
            let _guard = JCMS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mapping = &raw mut JCMS;
            // The kernel checks the size, backing and permission. Hold the
            // lock through the guest write so a concurrent finalizer waits.
            unsafe {
                if hle_map_transfer_memory(mapping, r.copy[0], size, READ_ONLY) == 0 {
                    return INVALID_HANDLE;
                }
                let bytes = (*mapping).address as *mut u8;
                let len = (*mapping).size;
                dm_guest_write_prepare(bytes.cast(), len);
                bytes.write_bytes(0, len);
            }
        }
        FINI_JCMS => {
            let _guard = JCMS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            unsafe { hle_unmap_transfer_memory(&raw mut JCMS) };
        }
        _ => {} // Start and Stop only need the applet ID check.
    }
    0
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swsf")]
pub static feo_hid_service: Service = Service::new(c"hid", hid_server_answer);
