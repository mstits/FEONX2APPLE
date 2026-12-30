// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Direct infrared camera service. The Mac has no IR camera. Processor setup
// still validates the packed request and owns the caller's transfer mapping.
use crate::service::{
    ARUID, ReadOnlyShmem, Request, Service, TransferMapping, dm_log, hle_map_transfer_memory,
    hle_new_readonly_shmem, hle_unmap_transfer_memory,
};
use std::cell::UnsafeCell;
use std::sync::{Mutex, MutexGuard};

const CAMERAS: usize = 9;
const BAD_REQUEST: u32 = 0x1ce0a;
const BAD_HANDLE: u32 = 0x198cd;
const BAD_CONFIG: u32 = 0x19ccd;
const TRANSFER_FAILED: u32 = 0x19acd;
const NO_CAMERA_MCU: u32 = 0xdecd;
const NO_IMAGE: u32 = 0xf0cd;
const BAD_APPLET: u32 = 0x60a;

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swsf")]
pub static feo_irs_service: Service = Service::new(c"irs", irs_answer);

// Nine 0xe30-byte device records followed by 0x50 bytes of applet state.
// Each record starts with the disconnected status, with no samples.
static STATUS: [u32; 0x8000 / 4] = {
    let mut words = [0; 0x8000 / 4];
    let mut i = 0;
    while i < CAMERAS {
        words[i * (0xe30 / 4)] = 2;
        i += 1;
    }
    words
};
static MEMORY: ReadOnlyShmem = ReadOnlyShmem {
    bytes: STATUS.as_ptr().cast(),
    size: std::mem::size_of_val(&STATUS),
};

#[derive(Clone, Copy, Default)]
struct Camera {
    level: u32,
    pending: bool,
}

// The SVC keeps a linked list of these records under its own map lock.
// Their addresses must stay stable, even between requests. Keep them separate
// from the Rust state so locking a camera never forms a reference to a mapping.
struct Mappings([UnsafeCell<TransferMapping>; CAMERAS]);
// SAFETY: Only SVC map/unmap accesses the contents, under its own lock.
// The IRS state lock also serializes every request that changes a mapping.
unsafe impl Sync for Mappings {}
static MAPPINGS: Mappings = Mappings([const { UnsafeCell::new(TransferMapping::EMPTY) }; CAMERAS]);
static STATE: Mutex<[Camera; CAMERAS]> = Mutex::new(
    [Camera {
        level: 0,
        pending: false,
    }; CAMERAS],
);

fn state() -> MutexGuard<'static, [Camera; CAMERAS]> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_irs_teardown() {
    let mut cameras = state();
    for (i, camera) in cameras.iter_mut().enumerate() {
        unsafe { hle_unmap_transfer_memory(MAPPINGS.0[i].get()) };
        *camera = Camera::default();
    }
}

fn word(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(data[offset..offset + 8].try_into().unwrap())
}

fn valid_applet(data: &[u8], offset: usize) -> bool {
    matches!(word(data, offset), 0 | ARUID)
}

fn camera(data: &[u8]) -> Result<usize, u32> {
    let id = usize::from(data[0]);
    if id >= CAMERAS || data[1] != 0 {
        return Err(BAD_HANDLE);
    }
    Ok(id)
}

fn input(data: &[u8], size: usize, applet_at: usize) -> Result<usize, u32> {
    if data.len() < size {
        return Err(BAD_REQUEST);
    }
    if !valid_applet(data, applet_at) {
        return Err(BAD_APPLET);
    }
    camera(data)
}

fn control(req: &Request, data: &[u8]) -> Result<usize, u32> {
    let receive = req.cmd == 309;
    if req.na != 0
        || req.nx != 0
        || req.nb != u32::from(receive)
        || req.ncopy != 0
        || req.nmove != 0
        || (receive && req.b[0].size != 0 && req.b[0].p.is_null())
    {
        return Err(BAD_REQUEST);
    }
    input(data, 0x10, 8)
}

fn valid_exposure(config: &[u8]) -> bool {
    (7_000..=600_000).contains(&word(config, 0)) && config[8] <= 3 && (1..=16).contains(&config[9])
}

fn valid_window(rect: &[u8], min_width: i32, min_height: i32) -> bool {
    let coordinate = |i: usize| i32::from(i16::from_le_bytes([rect[i], rect[i + 1]]));
    let (x, y, w, h) = (coordinate(0), coordinate(2), coordinate(4), coordinate(6));
    x >= 0 && y >= 0 && w >= min_width && h >= min_height && x + w <= 320 && y + h <= 240
}

fn valid_crop(config: &[u8]) -> bool {
    // Firmware compares the original format as a signed byte, then uses
    // just its low five bits to shift the full-resolution dimensions.
    let original = config[0x14] as i8;
    let trimmed = config[0x15];
    if trimmed > 4 || original > trimmed as i8 {
        return false;
    }
    let shift = original & 31;
    let fits = |dimension: i32, i: usize| {
        let corner = u16::from_le_bytes([config[i], config[i + 1]]);
        i32::from(corner) <= (dimension >> shift) - (dimension >> trimmed)
    };
    fits(320, 0x16) && fits(240, 0x18)
}

fn dispatch(req: &mut Request, data: &[u8]) -> Result<(), u32> {
    match req.cmd {
        302 | 319 => {} // Activation
        303 => {
            if data.len() >= 8 && valid_applet(data, 0) {
                dm_irs_teardown();
            }
        }
        304 => req.out_copy = unsafe { hle_new_readonly_shmem(&MEMORY) },
        305 | 313 | 318 => {
            // Stop (sync/async) ignores malformed requests. Suspend reports them.
            match control(req, data) {
                Ok(id) => {
                    let _guard = state();
                    unsafe { hle_unmap_transfer_memory(MAPPINGS.0[id].get()) };
                }
                Err(error) if req.cmd == 313 => return Err(error),
                Err(_) => {}
            }
        }
        306 => {
            input(data, 0x30, 8)?;
            let config = &data[0x10..];
            if !valid_exposure(config) || config[0x1c] > 1 || !valid_window(&config[0x10..], 8, 6) {
                return Err(BAD_CONFIG);
            }
        }
        307 => {
            // Clustering validates only the handle and gain at startup.
            if data.len() < 0x38 {
                return Err(BAD_REQUEST);
            }
            camera(data)?;
            if !(1..=16).contains(&data[0x19]) {
                return Err(BAD_CONFIG);
            }
        }
        308 | 316 => {
            let extended = req.cmd == 316;
            let id = input(data, if extended { 0x38 } else { 0x30 }, 8)?;
            if req.ncopy != 1 || req.nmove != 0 {
                return Err(BAD_REQUEST);
            }
            let config = &data[0x10..];
            let valid_format = if extended {
                valid_crop(config)
            } else {
                config[0x14] <= 4
            };
            if !valid_exposure(config) || !valid_format {
                return Err(BAD_CONFIG);
            }
            let size = word(config, if extended { 0x20 } else { 0x18 });
            let _guard = state();
            if unsafe { hle_map_transfer_memory(MAPPINGS.0[id].get(), req.copy[0], size, 0) } == 0 {
                return Err(TRANSFER_FAILED);
            }
        }
        309 => {
            control(req, data)?;
            return Err(NO_IMAGE); // No sample. Leave the receive buffer untouched.
        }
        310 | 317 => {
            input(data, 0x18, 0x10)?;
        }
        311 => {
            let npad = u32::from_le_bytes(data.first_chunk().copied().ok_or(0xe401u32)?);
            let device = match npad {
                0..=7 => npad,
                0x20 => 8, // Handheld
                _ => return Err(NO_CAMERA_MCU),
            };
            req.out[..4].copy_from_slice(&device.to_le_bytes());
            req.out_len = 4;
        }
        312 => {
            input(data, 0x18, 0x10)?;
            if !valid_window(&data[4..], 1, 1) {
                return Err(BAD_CONFIG);
            }
        }
        314 => {
            let id = control(req, data)?;
            // Firmware latches the first check even when the MCU is absent.
            if !std::mem::replace(&mut state()[id].pending, true) {
                return Err(NO_CAMERA_MCU);
            }
        }
        315 => {
            let id = control(req, data)?;
            state()[id].level = u32::from_le_bytes(data[4..8].try_into().unwrap());
        }
        _ => {
            unsafe {
                dm_log(
                    c"[dm] [RED] irs: unimplemented command %u".as_ptr(),
                    req.cmd,
                )
            };
            return Err(0xf601);
        }
    }
    Ok(())
}

unsafe extern "C" fn irs_answer(req: *mut Request) -> u32 {
    let Some(req) = (unsafe { req.as_mut() }) else {
        return BAD_REQUEST;
    };
    // The dispatcher supplies a separate, packed CMIF input buffer. No
    // supported command looks beyond the first 0x38 bytes.
    let data = if req.input.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(req.input, req.in_len.min(0x38)) }
    };
    dispatch(req, data).err().unwrap_or(0)
}
