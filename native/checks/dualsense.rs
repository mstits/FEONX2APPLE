// SPDX-License-Identifier: MIT
//! Differential checks against dualsense_mic_mac.c. All records are local
//! fixtures. Neither side talks to a controller or an audio device.
use std::{
    ffi::{CString, c_char},
    ptr::{null, null_mut},
};

type Text = *const c_char;

#[repr(C)]
#[derive(Clone, Copy)]
struct Audio {
    has_model: i32,
    vendor: i32,
    product: i32,
    location: u32,
    serial: Text,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Candidate {
    vendor: i32,
    product: i32,
    location: u32,
    serial: Text,
    usb: i32,
    synthetic: i32,
    page: i32,
    usage: i32,
}

unsafe extern "C" {
    fn ds_usb_mic_state_report(out: *mut u8);
    fn ds_parse_model_uid_vid_pid(uid: Text, vendor: *mut i32, product: *mut i32) -> i32;
    fn ds_parse_box_uid_location(uid: Text, location: *mut u32) -> i32;
    fn ds_parse_device_uid_location(uid: Text, serial: Text, location: *mut u32) -> i32;
    fn ds_match_usb_hid(audio: *const Audio, records: *const Candidate, count: i32) -> i32;
    fn reference_report(out: *mut u8);
    fn reference_model(uid: Text, vendor: *mut i32, product: *mut i32) -> i32;
    fn reference_box(uid: Text, location: *mut u32) -> i32;
    fn reference_device(uid: Text, serial: Text, location: *mut u32) -> i32;
    fn reference_match(audio: *const Audio, records: *const Candidate, count: i32) -> i32;
}

fn report(fill: u8) {
    let mut a = [fill; 50];
    let mut b = a;
    // Both pointers address exactly 48 writable bytes between guards.
    unsafe {
        reference_report(a[1..].as_mut_ptr());
        ds_usb_mic_state_report(b[1..].as_mut_ptr());
    }
    assert_eq!(a, b);
    assert_eq!([b[0], b[49]], [fill; 2]);
}

fn parsers(uid: Text, serial: Text) {
    // Check failure writes as well as return codes. Nonzero sentinels must
    // survive rejection, including when only one model field is malformed.
    let mut a = (-1, -2, 0xdead_beef, 0xcafe_d00d);
    let mut b = a;
    unsafe {
        let x = (
            reference_model(uid, &mut a.0, &mut a.1),
            reference_box(uid, &mut a.2),
            reference_device(uid, serial, &mut a.3),
        );
        let y = (
            ds_parse_model_uid_vid_pid(uid, &mut b.0, &mut b.1),
            ds_parse_box_uid_location(uid, &mut b.2),
            ds_parse_device_uid_location(uid, serial, &mut b.3),
        );
        assert_eq!((x, a), (y, b));
    }
}

fn compare(audio: &Audio, pads: &[Candidate]) -> i32 {
    let count = pads.len() as i32;
    let expected = unsafe { reference_match(audio, pads.as_ptr(), count) };
    let actual = unsafe { ds_match_usb_hid(audio, pads.as_ptr(), count) };
    assert_eq!(expected, actual);
    actual
}

fn main() {
    let serials = [
        null(),
        c"".as_ptr(),
        c"11AA".as_ptr(),
        c"11aa".as_ptr(),
        c"SER-A".as_ptr(),
        c"SER-B".as_ptr(),
    ];
    let absent = serials[1];
    parsers(null(), null());
    for uid in [
        c"",
        c"AppleUSBAudioEngine:",
        c"AppleUSBAudioEngine::::f:,",
        c"@FFFFFFFF",
        c"@0",
        c":0:0",
        c"1:2",
        c":1:+2",
        c"@+2",
        c"\xff:01:02",
    ] {
        parsers(uid.as_ptr(), null());
    }
    unsafe {
        let mut field = -1;
        assert_eq!(
            ds_parse_model_uid_vid_pid(c":1:2".as_ptr(), null_mut(), &mut field),
            0
        );
        assert_eq!(
            ds_parse_model_uid_vid_pid(c":1:2".as_ptr(), &mut field, null_mut()),
            0
        );
        assert_eq!(field, -1);
        assert_eq!(ds_parse_box_uid_location(c"@1".as_ptr(), null_mut()), 0);
        assert_eq!(
            ds_parse_device_uid_location(
                c"AppleUSBAudioEngine:a:b:1:2".as_ptr(),
                null(),
                null_mut()
            ),
            0
        );
        ds_usb_mic_state_report(null_mut());
    }
    for trial in 0..256usize {
        report(trial as u8);
        let location = (trial as u32).wrapping_mul(0x9e37_79b9) | 1;
        let vendor = (location >> 16) as u16;
        let product = location as u16;
        let serial = serials[trial % serials.len()];
        let interface = ["0", "1,2", "3", ",", " ", "abc", "1X", ""][trial % 8];
        let mut forms = vec![
            format!("USB:Game:Pad:{vendor:04X}:{product:x}"),
            format!("USB:Game:Pad:{vendor:05X}:{product:x}"),
            format!("USB:Game:Pad:{vendor:04X}:{product:05x}"),
            format!("USB@A@{location:08x}"),
            format!("USB@{location:09X}"),
            format!("AppleUSBAudioEngine:Maker:Pad:{location:08X}:1,2"),
            format!("AppleUSBAudioEngine:Maker:Game:Pad:{location:X}:{interface}"),
            format!("AppleUSBAudioEngine:Pad:{location:X}:3"),
            format!("AppleUSBAudioEngine:Maker:Pad:{location:X}:"),
        ];
        for form in forms.drain(..) {
            let mut bytes = form.into_bytes();
            let uid = CString::new(bytes.clone()).unwrap();
            parsers(uid.as_ptr(), null());
            parsers(uid.as_ptr(), serial);
            let pos = (trial * 97) % bytes.len();
            bytes[pos] = (trial as u8).max(1);
            parsers(CString::new(bytes).unwrap().as_ptr(), absent);
        }
        let product = if trial % 2 == 0 { 0xce6 } else { 0xdf2 };
        let selected = Candidate {
            vendor: 0x54c,
            product,
            location,
            serial: c"SER-A".as_ptr(),
            usb: 1,
            synthetic: 0,
            page: 1,
            usage: 4 + (trial % 2) as i32,
        };
        let audio = Audio {
            has_model: 1,
            vendor: selected.vendor,
            product,
            location,
            serial: selected.serial,
        };
        let ignored = Candidate {
            synthetic: 1,
            ..selected
        };
        let mut pads = [ignored; 64];
        let choice = trial % pads.len();
        let other = (choice + 1) % pads.len();
        pads[choice] = selected;
        assert_eq!(compare(&audio, &pads), choice as i32);
        pads[other] = selected;
        assert_eq!(compare(&audio, &pads), -1);
        pads[other] = ignored;
        for invalid in [
            Candidate { usb: 0, ..selected },
            Candidate {
                page: 12,
                ..selected
            },
            Candidate {
                usage: 6,
                ..selected
            },
            Candidate {
                vendor: 0,
                ..selected
            },
            Candidate {
                product: 0x9cc,
                ..selected
            },
            Candidate {
                location: 0,
                ..selected
            },
            Candidate {
                serial: c"SER-B".as_ptr(),
                ..selected
            },
        ] {
            pads[choice] = invalid;
            assert_eq!(compare(&audio, &pads), -1);
        }
        for id in serials {
            for hid in serials {
                pads[choice] = Candidate {
                    serial: hid,
                    ..selected
                };
                for port in [0, location, location ^ 2] {
                    let device = Audio {
                        serial: id,
                        location: port,
                        has_model: (trial % 2) as i32,
                        ..audio
                    };
                    compare(&device, &pads);
                }
            }
        }
        // No candidate should be consumed on absent or nonpositive inputs.
        unsafe {
            assert_eq!(ds_match_usb_hid(null(), pads.as_ptr(), 64), -1);
            assert_eq!(ds_match_usb_hid(&audio, null(), 64), -1);
            assert_eq!(ds_match_usb_hid(&audio, pads.as_ptr(), -1), -1);
        }
        assert_eq!(compare(&audio, &[]), -1);
    }
    println!(
        "DualSense: 256 report and UID trials, 27,648 serial/location combinations, unique and ambiguous 64-entry tables matched"
    );
}
