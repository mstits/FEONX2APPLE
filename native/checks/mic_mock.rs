// SPDX-License-Identifier: MIT
//! Test-only replacement for all CoreAudio, AVFAudio, IOKit and host calls.
//! Use real CF values for property lifetime and type conversion checks.
#![allow(non_snake_case, non_upper_case_globals)]
use super::*;
use std::{
    cell::RefCell,
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Usb {
    #[default]
    Off,
    Box,
    Edge,
    Serial,
    DeviceUid,
    NoModel,
    WrongVendor,
    WrongLocation,
    WrongSerial,
    Bluetooth,
    Synthetic,
    Duplicate,
    TooMany,
    OpenFailed,
    WriteFailed,
    Unidentified,
}
#[derive(Default)]
struct Scenario {
    allowed: bool,
    requested: &'static str,
    default: u32,
    uid: u32,
    device: u32,
    rate: f64,
    channels: u32,
    limit: u32,
    fault: u32,
    callback: Option<(RenderProc, usize)>,
    units: u32,
    initialized: u32,
    starts: u32,
    stops: u32,
    rendered: u32,
    delivered: u32,
    usb: Usb,
    issued: u32,
    released: u32,
    opens: u32,
    writes: u32,
    closes: u32,
}
static SERIAL: Mutex<()> = Mutex::new(());
static STATE: LazyLock<Mutex<Scenario>> = LazyLock::new(Default::default);
fn state() -> MutexGuard<'static, Scenario> {
    STATE.lock().unwrap()
}
pub(super) fn permitted() -> bool {
    state().allowed
}
pub(super) fn requested_uid() -> std::ffi::OsString {
    state().requested.into()
}

pub(super) unsafe fn AudioObjectGetPropertyDataSize(
    _: u32,
    key: *const Address,
    _: u32,
    _: Object,
    size: *mut u32,
) -> i32 {
    let address = unsafe { &*key };
    let n = match &address.selector.to_be_bytes() {
        b"stm#" => {
            assert_eq!(address.scope, tag(b"inpt"));
            4
        }
        b"box#" => {
            if matches!(
                state().usb,
                Usb::Serial | Usb::DeviceUid | Usb::Unidentified
            ) {
                0
            } else {
                8
            }
        }
        b"bdv#" => 4,
        _ => return -1,
    };
    unsafe { size.write(n) };
    0
}

pub(super) unsafe fn AudioObjectGetPropertyData(
    id: u32,
    key: *const Address,
    qlen: u32,
    qualifier: Object,
    size: *mut u32,
    data: Handle,
) -> i32 {
    let s = state();
    let address = unsafe { &*key };
    assert_eq!(address.scope, tag(b"glob"));
    let write = |n: u32| unsafe {
        assert_eq!(*size, 4);
        data.cast::<u32>().write(n);
        0
    };
    let string = match &address.selector.to_be_bytes() {
        b"dIn " => return write(s.default),
        b"uidd" => {
            assert_eq!(qlen, 8);
            let q = unsafe { text(qualifier.cast::<Object>().read()) }.unwrap();
            assert_eq!(label(&q).to_bytes(), s.requested.as_bytes());
            return write(s.uid);
        }
        b"box#" => {
            unsafe {
                assert_eq!(*size, 8);
                data.cast::<[u32; 2]>().write([700, 701]);
            }
            return 0;
        }
        b"bdv#" => return write(if id == 701 { 42 } else { 5 }),
        b"tran" => return write(if s.usb == Usb::Off { 0 } else { tag(b"usb ") }),
        b"lnam" => c"Fixture input",
        b"lmak" => c"SoNY",
        b"muid" => match s.usb {
            Usb::WrongVendor => c"Pad:9999:0ce6",
            Usb::Edge => c"Pad:54C:df2",
            Usb::NoModel => return -1,
            _ => c"Pad:054c:0CE6",
        },
        b"buid" => c"Box@80100001",
        b"snum" if matches!(s.usb, Usb::Serial | Usb::WrongSerial) => c"SER-42",
        b"uid " if s.usb == Usb::DeviceUid => c"AppleUSBAudioEngine:Sony:Pad:80100001:1,2",
        b"uid " => c"Fixture UID",
        _ => return -1,
    };
    let value = Owned::string(string).unwrap();
    unsafe {
        assert_eq!(*size, 8);
        data.cast::<Object>().write(value.0);
    }
    std::mem::forget(value);
    0
}

static LISTENERS: Mutex<Vec<(Listener, usize)>> = Mutex::new(Vec::new());
static CHANGES: AtomicUsize = AtomicUsize::new(0);
pub(super) unsafe fn AudioObjectAddPropertyListener(
    id: u32,
    key: *const Address,
    callback: Listener,
    context: Handle,
) -> i32 {
    assert_eq!(id, 1);
    assert!(matches!(
        &unsafe { (*key).selector }.to_be_bytes(),
        b"dIn " | b"dev#"
    ));
    LISTENERS
        .lock()
        .unwrap()
        .push((callback, context.expose_provenance()));
    0
}
pub(super) unsafe fn dm_audio_input_route_changed() {
    CHANGES.fetch_add(1, SeqCst);
}
pub(super) unsafe fn AudioComponentFindNext(_: Handle, desc: *const u32) -> Handle {
    assert_eq!(
        unsafe { *desc.cast::<[u32; 5]>() },
        [tag(b"auou"), tag(b"ahal"), tag(b"appl"), 0, 0]
    );
    if state().fault == 1 {
        null_mut()
    } else {
        ptr::without_provenance_mut(1)
    }
}
pub(super) unsafe fn AudioComponentInstanceNew(_: Handle, out: *mut Handle) -> i32 {
    let mut s = state();
    if s.fault == 2 {
        return -1;
    }
    s.units += 1;
    unsafe {
        out.write(ptr::without_provenance_mut(2));
    }
    0
}
pub(super) unsafe fn AudioComponentInstanceDispose(_: Handle) -> i32 {
    state().units -= 1;
    0
}
pub(super) unsafe fn AudioUnitInitialize(_: Handle) -> i32 {
    let mut s = state();
    if s.fault == 3 {
        return -1;
    }
    s.initialized += 1;
    0
}
pub(super) unsafe fn AudioUnitUninitialize(_: Handle) -> i32 {
    state().initialized -= 1;
    0
}
pub(super) unsafe fn AudioUnitSetProperty(
    _: Handle,
    key: u32,
    scope: u32,
    bus: u32,
    value: Object,
    len: u32,
) -> i32 {
    let mut s = state();
    if s.fault == key {
        return -1;
    }
    match (key, scope, bus, len) {
        (2003, 1, 1, 4) => assert_eq!(unsafe { *value.cast::<u32>() }, 1),
        (2003, 2, 0, 4) => assert_eq!(unsafe { *value.cast::<u32>() }, 0),
        (2000, 0, 0, 4) => s.device = unsafe { *value.cast::<u32>() },
        (8, 2, 1, 40) => {
            let fmt = unsafe { *value.cast::<Format>() };
            assert_eq!(
                (fmt.rate, fmt.channels, fmt.id, fmt.flags),
                (s.rate, s.channels, tag(b"lpcm"), 41)
            );
            assert_eq!(
                (
                    fmt.bits,
                    fmt.frame_bytes,
                    fmt.packet_bytes,
                    fmt.packet_frames
                ),
                (32, 4, 4, 1)
            );
        }
        (2005, 0, 0, 16) => {
            let cb = unsafe { *value.cast::<Callback>() };
            s.callback = Some((cb.render, cb.context.addr()));
        }
        _ => panic!("wrong AUHAL property"),
    }
    0
}
pub(super) unsafe fn AudioUnitGetProperty(
    _: Handle,
    key: u32,
    scope: u32,
    bus: u32,
    out: Handle,
    len: *mut u32,
) -> i32 {
    let s = state();
    if s.fault == key {
        return -1;
    }
    match (key, scope, bus, unsafe { *len }) {
        (8, 1, 1, 40) => unsafe {
            out.cast::<Format>().write(Format {
                rate: s.rate,
                channels: s.channels,
                ..Default::default()
            })
        },
        (14, 0, 0, 4) => unsafe { out.cast::<u32>().write(s.limit) },
        _ => panic!("wrong AUHAL query"),
    }
    0
}
pub(super) unsafe fn AudioOutputUnitStart(_: Handle) -> i32 {
    let mut s = state();
    s.starts += 1;
    if s.fault == 4 { -2 } else { 0 }
}
pub(super) unsafe fn AudioOutputUnitStop(_: Handle) -> i32 {
    state().stops += 1;
    0
}

fn call((callback, token): (RenderProc, usize), frames: u32) -> i32 {
    unsafe {
        callback(
            ptr::without_provenance_mut(token),
            null_mut(),
            null(),
            1,
            frames,
            null_mut(),
        )
    }
}
fn wait_for(condition: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < limit, "callback timed out");
        thread::yield_now();
    }
}
pub(super) unsafe fn AudioUnitRender(
    _: Handle,
    _: *mut u32,
    _: Object,
    bus: u32,
    frames: u32,
    out: *mut BufferList,
) -> i32 {
    let mut s = state();
    s.rendered += 1;
    let list = unsafe { &mut *out };
    assert_eq!((list.count, bus), (s.channels, 1));
    for (channel, buf) in list.buffers[..s.channels as usize].iter().enumerate() {
        assert_eq!((buf.bytes, buf.channels), (4 * frames, 1));
        let samples =
            unsafe { std::slice::from_raw_parts_mut(buf.data.cast::<f32>(), frames as usize) };
        for (i, sample) in samples.iter_mut().enumerate() {
            *sample = (i + channel) as f32;
        }
    }
    match s.fault {
        20 => return -96,
        21 => list.buffers[0].data = null_mut(),
        22 => list.buffers[0].bytes = 0,
        23 => list.count += 1,
        24 => {
            let cb = s.callback.unwrap();
            drop(s);
            assert_eq!(call(cb, frames), 0); // recursive entry must be ignored
        }
        25 => {
            drop(s);
            wait_for(|| state().stops > 0);
        }
        _ => {}
    }
    0
}
pub(super) unsafe fn dm_audio_input_process(
    planes: *const *const f32,
    channels: i32,
    frames: u32,
    rate: f64,
) {
    let mut s = state();
    assert_eq!((channels as u32, rate), (s.channels, s.rate));
    for c in 0..channels as usize {
        let p = unsafe { *planes.add(c) };
        let samples = unsafe { std::slice::from_raw_parts(p, frames as usize) };
        assert!(
            samples
                .iter()
                .enumerate()
                .all(|(i, &x)| x == (i + c) as f32)
        );
    }
    s.delivered += frames;
}

unsafe extern "C" {
    static kCFBooleanTrue: Object;
    fn CFNumberCreate(alloc: Object, kind: isize, value: Object) -> Object;
    fn CFNumberGetValue(number: Object, kind: isize, out: Handle) -> u8;
    fn CFDictionaryCreateMutable(
        alloc: Object,
        capacity: isize,
        keys: Object,
        values: Object,
    ) -> Handle;
    fn CFDictionaryGetCount(dict: Object) -> isize;
}
pub(crate) const kIOMainPortDefault: u32 = 0;
pub(crate) unsafe fn IOServiceMatching(class: *const c_char) -> Handle {
    assert_eq!(unsafe { CStr::from_ptr(class) }, c"IOHIDDevice");
    unsafe { CFDictionaryCreateMutable(null(), 0, null(), null()) }
}
pub(crate) unsafe fn IOServiceGetMatchingServices(_: u32, filter: Object, it: *mut u32) -> i32 {
    unsafe {
        assert_eq!(CFDictionaryGetCount(filter), 1);
        CFRelease(filter);
        it.write(99);
    }
    0
}
pub(crate) unsafe fn IOIteratorNext(it: u32) -> u32 {
    assert_eq!(it, 99);
    let mut s = state();
    let n = if s.usb == Usb::TooMany { 33 } else { 2 };
    if s.issued == n {
        return 0;
    }
    s.issued += 1;
    s.issued
}
pub(crate) unsafe fn IOObjectRelease(_: u32) -> i32 {
    state().released += 1;
    0
}
fn cf_number(n: i64) -> Object {
    unsafe { CFNumberCreate(null(), 4, ptr::from_ref(&n).cast()) }
}
fn number_value(obj: Object) -> i64 {
    let mut n = 0i64;
    unsafe {
        assert_ne!(CFNumberGetValue(obj, 4, ptr::from_mut(&mut n).cast()), 0);
    }
    n
}
pub(crate) unsafe fn IOHIDDeviceCreate(_: Object, service: u32) -> Object {
    cf_number(service.into())
}
thread_local! {static BORROWED:RefCell<Vec<Owned>>=const{RefCell::new(Vec::new())};}
pub(crate) unsafe fn IOHIDDeviceGetProperty(device: Object, key: Object) -> Object {
    let which = number_value(device);
    let mode = state().usb;
    let property = unsafe { text(key) }.unwrap();
    let value = match label(&property).to_bytes() {
        b"VendorID" => Owned(cf_number(0x54c)),
        b"ProductID" => Owned(cf_number(if mode == Usb::Edge { 0xdf2 } else { 0xce6 })),
        b"LocationID" => Owned(cf_number(
            if (which == 1 && mode != Usb::Duplicate) || mode == Usb::WrongLocation {
                0xd001
            } else {
                0x80100001
            },
        )),
        b"PrimaryUsagePage" => Owned(cf_number(1)),
        b"PrimaryUsage" => Owned(cf_number(5)),
        b"GCSyntheticDevice" => {
            return if mode == Usb::Synthetic {
                unsafe { kCFBooleanTrue }
            } else {
                null()
            };
        }
        b"SerialNumber" => Owned::string(if which == 1 || mode == Usb::WrongSerial {
            c"SER-7"
        } else {
            c"SER-42"
        })
        .unwrap(),
        b"Transport" => Owned::string(if mode == Usb::Bluetooth {
            c"Bluetooth"
        } else {
            c"USB"
        })
        .unwrap(),
        _ => panic!("unknown HID property"),
    };
    let result = value.0;
    BORROWED.with_borrow_mut(|v| v.push(value));
    result
}
pub(crate) unsafe fn IOHIDDeviceOpen(device: Object, options: u32) -> i32 {
    assert_eq!((number_value(device), options), (2, 0));
    let mut s = state();
    s.opens += 1;
    if s.usb == Usb::OpenFailed { -1 } else { 0 }
}
pub(crate) unsafe fn IOHIDDeviceClose(device: Object, options: u32) -> i32 {
    assert_eq!((number_value(device), options), (2, 0));
    state().closes += 1;
    0
}
pub(crate) unsafe fn IOHIDDeviceSetReport(
    device: Object,
    kind: u32,
    id: isize,
    data: *const u8,
    len: isize,
) -> i32 {
    assert_eq!((number_value(device), kind, id, len), (2, 1, 2, 48));
    let packet = unsafe { &*data.cast::<[u8; 48]>() };
    assert_eq!(&packet[..9], &[2, 192, 3, 0, 0, 0, 0, 64, 1]);
    assert!(packet[9..].iter().all(|&b| b == 0));
    let mut s = state();
    s.writes += 1;
    if s.usb == Usb::WriteFailed { -1 } else { 0 }
}
fn scenario(i: u32) -> Scenario {
    Scenario {
        allowed: true,
        requested: ["default", "missing", "chosen", ""][i as usize % 4],
        uid: if i % 4 == 2 { 55 } else { 0 },
        default: 42,
        channels: 1 + (i % 8),
        rate: [8000., 32000., 44100., 48000., 96000., 192000.][i as usize % 6],
        limit: if i.is_multiple_of(10) { 0 } else { 64 + i },
        ..Default::default()
    }
}

#[test]
fn capture_and_route() {
    let _guard = SERIAL.lock().unwrap();
    for _ in 0..200 {
        dm_audio_input_platform_listen();
    }
    let listeners = LISTENERS.lock().unwrap();
    assert_eq!(listeners.len(), 2);
    for (callback, queue) in listeners.iter() {
        unsafe {
            callback(1, 0, null(), ptr::with_exposed_provenance_mut(*queue));
        }
    }
    wait_for(|| CHANGES.load(SeqCst) == 2);
    let mut old = None;
    for i in 0..200 {
        *state() = scenario(i);
        let frames = if i.is_multiple_of(10) { 4096 } else { 64 + i };
        assert_eq!(dm_audio_input_platform_device_available(), 1);
        assert_eq!(dm_audio_input_platform_start(), -1);
        assert_eq!(dm_audio_input_platform_prepare(), 0);
        assert_eq!(dm_audio_input_platform_prepare(), 0);
        assert_eq!(dm_audio_input_platform_route_changed(), 0);
        assert_eq!(state().device, if i % 4 == 2 { 55 } else { 42 });
        assert_eq!(dm_audio_input_platform_start(), 0);
        assert_eq!(dm_audio_input_platform_start(), 0);
        let (mut name, mut uid, mut rate, mut channels) = ([0u8; 256], [0u8; 256], 0., 0);
        unsafe {
            dm_audio_input_platform_info(
                name.as_mut_ptr().cast(),
                uid.as_mut_ptr().cast(),
                &mut rate,
                &mut channels,
            );
        }
        assert_eq!(label(&name), c"Fixture input");
        assert_eq!(label(&uid), c"Fixture UID");
        assert_eq!(rate, state().rate);
        assert_eq!(channels as u32, state().channels);
        let cb = state().callback.unwrap();
        if let Some(stale) = old {
            assert_eq!(call(stale, frames + 1), 0);
        }
        old = Some(cb);
        state().fault = 24;
        assert_eq!(call(cb, 0), 0);
        assert_eq!(call(cb, frames), 0);
        assert_eq!(state().delivered, frames);
        assert_eq!(state().rendered, 1);
        state().default = 99;
        state().uid = 99;
        assert_eq!(dm_audio_input_platform_route_changed(), 1);
        state().fault = 20 + i % 4;
        assert_ne!(call(cb, if i % 5 == 0 { frames + 1 } else { frames }), 0);
        assert_eq!(dm_audio_input_platform_failed(), 1);
        assert_eq!(dm_audio_input_platform_start(), -1);
        assert_eq!(call(cb, frames), 0);
        assert_eq!(state().delivered, frames);
        dm_audio_input_platform_close();
        dm_audio_input_platform_close();
        dm_audio_input_platform_session_release();
        assert_eq!(dm_audio_input_platform_failed(), 0);
        assert_eq!(call(cb, frames), 0);
        unsafe {
            dm_audio_input_platform_info(
                name.as_mut_ptr().cast(),
                null_mut(),
                &mut rate,
                &mut channels,
            );
        }
        assert_eq!((label(&name), rate, channels), (c"unknown", 0., 0));
        let s = state();
        assert_eq!((s.units, s.initialized, s.starts, s.stops), (0, 0, 1, 1));
    }
}

#[test]
fn setup_failures_and_concurrent_close() {
    let _guard = SERIAL.lock().unwrap();
    for i in 0..200 {
        let mut config = scenario(i);
        match i % 16 {
            0 => config.allowed = false,
            1 => {
                config.default = 0;
                config.uid = 0;
            }
            2 => config.rate = f64::NAN,
            3 => config.rate = 7999.,
            4 => config.channels = 9,
            5 => config.channels = 0,
            6 => config.limit = u32::MAX,
            j => config.fault = [1, 2, 3, 4, 8, 14, 2003, 2000, 2005][j as usize - 7],
        }
        *state() = config;
        if i % 16 < 2 {
            assert_eq!(dm_audio_input_platform_device_available(), 0);
        }
        if state().fault == 4 {
            assert_eq!(dm_audio_input_platform_prepare(), 0);
            assert_eq!(dm_audio_input_platform_start(), -1);
            assert_eq!(dm_audio_input_platform_failed(), 1);
        } else {
            assert_eq!(dm_audio_input_platform_prepare(), -1);
        }
        dm_audio_input_platform_close();
        assert_eq!(state().units, 0);
        assert_eq!(state().initialized, 0);

        // Pause inside AudioUnitRender until stop. Close must defer dropping
        // the sample allocation until the producer has returned.
        *state() = scenario(i);
        assert_eq!(dm_audio_input_platform_prepare(), 0);
        assert_eq!(dm_audio_input_platform_start(), 0);
        state().fault = 25;
        let cb = state().callback.unwrap();
        let worker = thread::spawn(move || call(cb, 16));
        wait_for(|| state().rendered == 1);
        dm_audio_input_platform_close();
        assert_eq!(worker.join().unwrap(), 0);
        assert_eq!(state().delivered, 16);
        assert_eq!(state().units, 0);
    }
}

#[test]
fn usb_identity_and_lifetime() {
    let _guard = SERIAL.lock().unwrap();
    use Usb::*;
    for _ in 0..200 {
        for usb in [
            Off,
            Box,
            Edge,
            Serial,
            DeviceUid,
            NoModel,
            WrongVendor,
            WrongLocation,
            WrongSerial,
            Bluetooth,
            Synthetic,
            Duplicate,
            TooMany,
            OpenFailed,
            WriteFailed,
            Unidentified,
        ] {
            *state() = Scenario {
                usb,
                ..Default::default()
            };
            crate::mic_usb::dm_ds_usb_mic_enable(42);
            BORROWED.with_borrow_mut(Vec::clear);
            let s = state();
            let writes = u32::from(matches!(
                usb,
                Box | Edge | Serial | DeviceUid | NoModel | WriteFailed
            ));
            let opens = writes + u32::from(usb == OpenFailed);
            assert_eq!(
                (s.opens, s.writes, s.closes),
                (opens, writes, writes),
                "{usb:?}"
            );
            assert_eq!(s.released, s.issued + u32::from(s.issued > 0), "{usb:?}");
        }
    }
}
