// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Common host ABI for the service dispatcher in sf_host.rs. These records are
//! shared with C, including the entries walked as an array in __DATA,swsf.
use core::ffi::{CStr, c_char, c_void};

pub const ARUID: u64 = 0x80;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Buffer {
    pub p: *mut u8,
    pub size: u64,
}

#[repr(C)]
pub struct Request {
    pub cmd: u32,
    pub object: u32,
    pub input: *const u8,
    pub in_len: usize,
    pub copy: [u32; 4],
    pub moved: [u32; 4],
    pub ncopy: u32,
    pub nmove: u32,
    pub a: [Buffer; 4],
    pub b: [Buffer; 4],
    pub x: [Buffer; 4],
    pub na: u32,
    pub nb: u32,
    pub nx: u32,
    pub out: [u8; 0xc0],
    pub out_len: usize,
    pub out_copy: u32,
    pub out_move: u32,
    pub ctx: *mut c_void,
}

pub type Answer = unsafe extern "C" fn(*mut Request) -> u32;

#[repr(C)]
pub struct Service {
    pub name: *const c_char,
    pub answer: Answer,
}
// SAFETY: Each registration contains only an immutable static name and a code pointer.
unsafe impl Sync for Service {}
impl Service {
    pub const fn new(name: &'static CStr, answer: Answer) -> Self {
        Self {
            name: name.as_ptr(),
            answer,
        }
    }
}

#[repr(C)]
pub struct ReadOnlyShmem {
    pub bytes: *const u8,
    pub size: usize,
}
// SAFETY: The service descriptors refer to immutable process-lifetime buffers.
unsafe impl Sync for ReadOnlyShmem {}

#[repr(C)]
pub struct TransferMapping {
    pub address: usize,
    pub size: usize,
    pub next: *mut Self,
}
impl TransferMapping {
    pub const EMPTY: Self = Self {
        address: 0,
        size: 0,
        next: core::ptr::null_mut(),
    };
}

const _: () = {
    assert!(size_of::<Service>() == 16 && align_of::<Service>() == 8);
    assert!(size_of::<ReadOnlyShmem>() == 16);
    assert!(size_of::<TransferMapping>() == 24);
    assert!(size_of::<Request>() == 488);
    assert!(core::mem::offset_of!(Request, out) == 268);
    assert!(core::mem::offset_of!(Request, out_len) == 464);
};

unsafe extern "C" {
    pub fn sf_session(
        name: *const c_char,
        answer: Answer,
        ctx: *mut c_void,
        close: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> u32;
    pub fn hle_new_event(write_end: *mut u32) -> u32;
    pub fn hle_new_readonly_shmem(memory: *const ReadOnlyShmem) -> u32;
    // The host retains a pointer to each mapped node until it is unmapped.
    pub fn hle_map_transfer_memory(
        mapping: *mut TransferMapping,
        handle: u32,
        size: u64,
        owner_perm: u32,
    ) -> i32;
    pub fn hle_unmap_transfer_memory(mapping: *mut TransferMapping);
    pub fn dm_log(format: *const c_char, ...);
}
