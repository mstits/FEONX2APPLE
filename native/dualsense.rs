// SPDX-License-Identifier: MIT
//! Correlate macOS USB audio records with a unique physical DualSense.
//! The caller owns the device handles and sends the report. These helpers
//! only inspect borrowed records and construct bytes, without device I/O.
use core::{
    ffi::{CStr, c_char, c_int},
    mem::offset_of,
    slice,
};

pub(crate) const SONY: c_int = 0x054c;
const DUALSENSE: c_int = 0x0ce6;
const EDGE: c_int = 0x0df2;
const REPORT: [u8; 48] = {
    let mut packet = [0; 48];
    packet[0] = 0x02; // SetState
    packet[1] = 0xc0; // apply volume and audio control
    packet[2] = 0x03; // apply the zeroed mute light and mute controls
    packet[7] = 0x40; // microphone volume
    packet[8] = 0x01; // built-in microphone, no echo or noise processing
    packet
};

#[repr(C)]
pub struct Audio {
    pub(crate) has_model: c_int,
    pub(crate) vendor: c_int,
    pub(crate) product: c_int,
    pub(crate) location: u32,
    pub(crate) serial: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Candidate {
    pub(crate) vendor: c_int,
    pub(crate) product: c_int,
    pub(crate) location: u32,
    pub(crate) serial: *const c_char,
    pub(crate) usb: c_int,
    pub(crate) synthetic: c_int,
    pub(crate) page: c_int,
    pub(crate) usage: c_int,
}
const _: () = {
    assert!(size_of::<Audio>() == 24 && offset_of!(Audio, serial) == 16);
    assert!(size_of::<Candidate>() == 40 && offset_of!(Candidate, serial) == 16);
    assert!(offset_of!(Candidate, usb) == 24 && offset_of!(Candidate, usage) == 36);
};

pub(crate) fn supported(vendor: c_int, product: c_int) -> bool {
    vendor == SONY && matches!(product, DUALSENSE | EDGE)
}

// A CoreAudio name can contain arbitrary bytes. Only the trailing hardware
// identifier has an ASCII grammar. Do not trim whitespace or accept signs.
fn hex(field: &[u8], limit: usize) -> Option<u32> {
    if field.is_empty() || field.len() > limit {
        return None;
    }
    field.iter().try_fold(0u32, |value, &byte| {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return None,
        };
        Some((value << 4) | u32::from(digit))
    })
}

fn model(uid: &[u8]) -> Option<(c_int, c_int)> {
    let mut parts = uid.rsplitn(3, |&b| b == b':');
    let product = hex(parts.next()?, 4)?;
    let vendor = hex(parts.next()?, 4)?;
    parts.next()?; // require a second delimiter even for an empty name
    Some((vendor as c_int, product as c_int))
}

fn location(field: &[u8]) -> Option<u32> {
    hex(field, 8).filter(|id| *id != 0)
}

fn device(uid: &[u8]) -> Option<u32> {
    let usb = uid.strip_prefix(b"AppleUSBAudioEngine:")?;
    let mut parts = usb.rsplitn(3, |&b| b == b':');
    let interfaces = parts.next()?;
    if interfaces.is_empty() || !interfaces.iter().all(|&b| b == b',' || b.is_ascii_digit()) {
        return None;
    }
    let id = location(parts.next()?)?;
    // Require at least a maker/product separator before the location.
    parts.next()?.contains(&b':').then_some(id)
}

// SAFETY: each non-null pointer must be NUL-terminated and readable for
// the duration of the borrow. Only borrow within the originating ABI call.
unsafe fn bytes<'a>(s: *const c_char) -> Option<&'a [u8]> {
    if s.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(s) }.to_bytes())
    }
}

/// # Safety
/// A non-null output must have room for the complete 48-byte report.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_usb_mic_state_report(out: *mut u8) {
    if !out.is_null() {
        unsafe { out.cast::<[u8; 48]>().write(REPORT) };
    }
}

/// # Safety
/// Non-null input is a readable C string. Non-null outputs are writable integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_parse_model_uid_vid_pid(
    uid: *const c_char,
    vendor: *mut c_int,
    product: *mut c_int,
) -> c_int {
    if vendor.is_null() || product.is_null() {
        return 0;
    }
    let Some((v, p)) = (unsafe { bytes(uid) }).and_then(model) else {
        return 0;
    };
    unsafe {
        vendor.write(v);
        product.write(p);
    }
    1
}

/// # Safety
/// Non-null input is a readable C string. Non-null output is a writable u32.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_parse_box_uid_location(uid: *const c_char, out: *mut u32) -> c_int {
    if out.is_null() {
        return 0;
    }
    let Some(name) = (unsafe { bytes(uid) }) else {
        return 0;
    };
    let Some(at) = name.iter().rposition(|&b| b == b'@') else {
        return 0;
    };
    let Some(id) = location(&name[at + 1..]) else {
        return 0;
    };
    unsafe { out.write(id) };
    1
}

/// # Safety
/// Non-null inputs are readable C strings. Non-null output is a writable u32.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_parse_device_uid_location(
    uid: *const c_char,
    serial: *const c_char,
    out: *mut u32,
) -> c_int {
    // When the device has a serial, the UID embeds it in the location
    // field. Even an all-hex serial must never select a USB port.
    if out.is_null() || uid.is_null() || (!serial.is_null() && unsafe { serial.read() } != 0) {
        return 0;
    }
    let Some(id) = (unsafe { bytes(uid) }).and_then(device) else {
        return 0;
    };
    unsafe { out.write(id) };
    1
}

/// # Safety
/// Non-null inputs describe one audio device and a readable array of count
/// candidates. Their non-null serial pointers remain valid C strings during
/// this call. All records are borrowed and remain owned by the caller.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_match_usb_hid(
    audio: *const Audio,
    candidates: *const Candidate,
    count: c_int,
) -> c_int {
    if count <= 0 || candidates.is_null() || audio.is_null() {
        return -1;
    }
    let a = unsafe { &*audio };
    if a.has_model != 0 && !supported(a.vendor, a.product) {
        return -1;
    }
    let serial = unsafe { bytes(a.serial) }.filter(|s| !s.is_empty());
    if a.location == 0 && serial.is_none() {
        return -1;
    }

    let records = unsafe { slice::from_raw_parts(candidates, count as usize) };
    let mut found = -1;
    for (i, c) in records.iter().enumerate() {
        if c.usb == 0
            || c.synthetic != 0
            || c.page != 1
            || !matches!(c.usage, 4 | 5)
            || !supported(c.vendor, c.product)
            || (a.has_model != 0 && c.product != a.product)
            || (a.location != 0 && c.location != a.location)
        {
            continue;
        }
        if let Some(expected) = serial {
            let observed = unsafe { bytes(c.serial) }.filter(|s| !s.is_empty());
            // A matching location is sufficient when HID omits its serial.
            // If both serials are present they must agree, even on that port.
            if observed.is_some_and(|s| s != expected) || (a.location == 0 && observed.is_none()) {
                continue;
            }
        }
        if found >= 0 {
            return -1;
        } // ambiguous, never choose the first pad
        found = i as c_int;
    }
    found
}
