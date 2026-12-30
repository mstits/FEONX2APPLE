// SPDX-License-Identifier: MIT
//! Match the selected USB audio object to one physical DualSense HID pad.
//! All objects are owned just for setup, never on the real-time render thread.
use crate::{
    dualsense::{self, Audio, Candidate},
    mic::{CFGetTypeID, Object, Owned, Text, number, object_list, object_text, tag, text},
};
use core::{
    ffi::c_void,
    ptr::{self, null},
};
use std::io::Write;

const LIMIT: usize = 32;
unsafe extern "C" {
    static kCFBooleanTrue: Object;
    fn CFNumberCreate(alloc: Object, kind: isize, value: Object) -> Object;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(number: Object, kind: isize, out: *mut c_void) -> u8;
    fn CFDictionarySetValue(dict: *mut c_void, key: Object, value: Object);
}

#[cfg(test)]
use crate::mic::mocks::*;
#[cfg(not(test))]
unsafe extern "C" {
    static kIOMainPortDefault: u32;
    fn IOServiceMatching(class: *const core::ffi::c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(port: u32, matching: Object, iterator: *mut u32) -> i32;
    fn IOIteratorNext(iterator: u32) -> u32;
    fn IOObjectRelease(name: u32) -> i32;
    fn IOHIDDeviceCreate(allocator: Object, service: u32) -> Object;
    fn IOHIDDeviceGetProperty(device: Object, key: Object) -> Object;
    fn IOHIDDeviceOpen(device: Object, options: u32) -> i32;
    fn IOHIDDeviceClose(device: Object, options: u32) -> i32;
    fn IOHIDDeviceSetReport(
        device: Object,
        kind: u32,
        id: isize,
        data: *const u8,
        length: isize,
    ) -> i32;
}

// IORegistry handles have a different release operation from CF objects.
struct Service(u32);
impl Drop for Service {
    fn drop(&mut self) {
        unsafe {
            IOObjectRelease(self.0);
        }
    }
}

fn owner_box(device: u32) -> Option<u32> {
    object_list(1, tag(b"box#"))?
        .into_iter()
        .find(|&id| object_list(id, tag(b"bdv#")).is_some_and(|list| list.contains(&device)))
}

fn mentions(device: u32, key: u32, needle: &[u8]) -> bool {
    object_text(device, key).is_some_and(|s| {
        s.windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
    })
}

fn identity(device: u32, serial: &mut Text) -> Option<Audio> {
    if number(device, tag(b"tran"), None)? != tag(b"usb ") {
        return None;
    }
    let mut id = Audio {
        has_model: 0,
        vendor: 0,
        product: 0,
        location: 0,
        serial: null(),
    };
    if let Some(model) = object_text(device, tag(b"muid")) {
        // All text buffers are initialized and NUL terminated by object_text.
        id.has_model = unsafe {
            dualsense::ds_parse_model_uid_vid_pid(
                model.as_ptr().cast(),
                &mut id.vendor,
                &mut id.product,
            )
        };
    }
    if id.has_model != 0 {
        if !dualsense::supported(id.vendor, id.product) {
            return None;
        }
    } else if !mentions(device, tag(b"lmak"), b"Sony")
        && !mentions(device, tag(b"lnam"), b"DualSense")
    {
        return None;
    }
    let owner = owner_box(device);
    *serial = object_text(device, tag(b"snum"))
        .or_else(|| owner.and_then(|b| object_text(b, tag(b"snum"))))
        .unwrap_or([0; 256]);
    id.serial = serial.as_ptr().cast();
    if let Some(uid) = owner.and_then(|b| object_text(b, tag(b"buid"))) {
        unsafe {
            dualsense::ds_parse_box_uid_location(uid.as_ptr().cast(), &mut id.location);
        }
    }
    if id.location == 0
        && let Some(uid) = object_text(device, tag(b"uid "))
    {
        unsafe {
            dualsense::ds_parse_device_uid_location(
                uid.as_ptr().cast(),
                id.serial,
                &mut id.location,
            );
        }
    }
    (id.location != 0 || serial[0] != 0).then_some(id)
}

struct Keys {
    vendor: Owned,
    product: Owned,
    location: Owned,
    serial: Owned,
    transport: Owned,
    synthetic: Owned,
    page: Owned,
    usage: Owned,
}
impl Keys {
    fn new() -> Option<Self> {
        Some(Self {
            vendor: Owned::string(c"VendorID")?,
            product: Owned::string(c"ProductID")?,
            location: Owned::string(c"LocationID")?,
            serial: Owned::string(c"SerialNumber")?,
            transport: Owned::string(c"Transport")?,
            synthetic: Owned::string(c"GCSyntheticDevice")?,
            page: Owned::string(c"PrimaryUsagePage")?,
            usage: Owned::string(c"PrimaryUsage")?,
        })
    }

    fn devices(&self) -> Option<Service> {
        // IOServiceGetMatchingServices consumes the dictionary even on error.
        unsafe {
            let vendor = CFNumberCreate(null(), 9, ptr::from_ref(&dualsense::SONY).cast());
            if vendor.is_null() {
                return None;
            }
            let vendor = Owned(vendor);
            let filter = IOServiceMatching(c"IOHIDDevice".as_ptr());
            if filter.is_null() {
                return None;
            }
            CFDictionarySetValue(filter, self.vendor.0, vendor.0);
            let mut it = 0;
            if IOServiceGetMatchingServices(kIOMainPortDefault, filter, &mut it) != 0 || it == 0 {
                return None;
            }
            Some(Service(it))
        }
    }
    fn candidate(&self, device: &Owned, serial: &mut Text) -> Candidate {
        // HID properties are borrowed from the device. The serial copy
        // remains in a stable array until the matcher returns.
        let value = |key: &Owned| unsafe { IOHIDDeviceGetProperty(device.0, key.0) };
        let integer = |key: &Owned| {
            let prop = value(key);
            let mut n = 0i64;
            unsafe {
                if prop.is_null()
                    || CFGetTypeID(prop) != CFNumberGetTypeID()
                    || CFNumberGetValue(prop, 4, ptr::from_mut(&mut n).cast()) == 0
                {
                    return 0;
                }
            }
            n
        };
        *serial = unsafe { text(value(&self.serial)) }.unwrap_or([0; 256]);
        let transport = unsafe { text(value(&self.transport)) };
        Candidate {
            vendor: integer(&self.vendor) as i32,
            product: integer(&self.product) as i32,
            location: integer(&self.location) as u32,
            serial: serial.as_ptr().cast(),
            usb: transport.is_some_and(|t| t.starts_with(b"USB\0")).into(),
            synthetic: (value(&self.synthetic) == unsafe { kCFBooleanTrue }).into(),
            page: integer(&self.page) as i32,
            usage: integer(&self.usage) as i32,
        }
    }
}
fn matching(audio: &Audio) -> Option<Owned> {
    let keys = Keys::new()?;
    let iterator = keys.devices()?;
    let mut devices = Vec::with_capacity(LIMIT);
    let mut records = [Candidate::default(); LIMIT];
    let mut serials = [[0; 256]; LIMIT];
    loop {
        let next = unsafe { IOIteratorNext(iterator.0) };
        if next == 0 {
            break;
        }
        let service = Service(next);
        let index = devices.len();
        // A truncated list cannot establish a unique match.
        if index == LIMIT {
            return None;
        }
        let dev = unsafe { IOHIDDeviceCreate(null(), service.0) };
        if dev.is_null() {
            continue;
        }
        let device = Owned(dev);
        records[index] = keys.candidate(&device, &mut serials[index]);
        devices.push(device);
    }
    let index =
        unsafe { dualsense::ds_match_usb_hid(audio, records.as_ptr(), devices.len() as i32) };
    (index >= 0).then(|| devices.swap_remove(index as usize))
}

#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn dm_ds_usb_mic_enable(device: u32) {
    let mut serial = [0; 256];
    let Some(audio) = identity(device, &mut serial) else {
        return;
    };
    let Some(hid) = matching(&audio) else {
        if audio.has_model != 0 {
            let _ = writeln!(
                crate::mic::diagnostics(),
                "[dm] audio input: no unique USB DualSense match"
            );
        }
        return;
    };
    let mut report = [0; 48];
    // Shared open only. GameController may already own the device. Close
    // after the single SetState transfer even if the driver rejects it.
    let status = unsafe {
        let opened = IOHIDDeviceOpen(hid.0, 0);
        if opened == 0 {
            dualsense::ds_usb_mic_state_report(report.as_mut_ptr());
            let sent = IOHIDDeviceSetReport(
                hid.0,
                1,
                report[0] as isize,
                report.as_ptr(),
                report.len() as isize,
            );
            IOHIDDeviceClose(hid.0, 0);
            sent
        } else {
            opened
        }
    };
    if status != 0 {
        let _ = writeln!(
            crate::mic::diagnostics(),
            "[dm] audio input: DualSense microphone setup failed ({status:#x})"
        );
    } else {
        let _ = writeln!(
            crate::mic::diagnostics(),
            "[dm] audio input: DualSense built-in USB microphone selected"
        );
    }
}
