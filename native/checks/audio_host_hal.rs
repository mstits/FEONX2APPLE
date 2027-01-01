//! Local AudioUnit and property-listener ABI. Unit state is snapshotted
//! before entering host callbacks, so no mock lock spans a callback.
#![allow(non_snake_case)] // Matching the Core Audio exports.
use super::*;
use std::sync::atomic::AtomicBool;

const DEVICE: u32 = 71;
const SYSTEM: u32 = 1;
const OUTPUT: u32 = 2;
const INPUT: u32 = 1;
const STREAM_FORMAT: u32 = 8;
const CHANNEL_LAYOUT: u32 = 19;
const RENDER_CALLBACK: u32 = 23;
const CURRENT_DEVICE: u32 = 2000;
const BUFFER_SIZE: u32 = u32::from_be_bytes(*b"fsiz");
const BUFFER_RANGE: u32 = u32::from_be_bytes(*b"fsz#");
const CHANNEL_MAP: u32 = u32::from_be_bytes(*b"chmp");
const DEFAULT_DEVICE: u32 = u32::from_be_bytes(*b"dOut");
const NAME: u32 = u32::from_be_bytes(*b"lnam");
const DEVICE_FORMAT: u32 = u32::from_be_bytes(*b"sfmt");
const DEVICE_LAYOUT: u32 = u32::from_be_bytes(*b"srnd");
const MPEG_5_1_A: u32 = (121 << 16) | 6;

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(super) struct StreamFormat {
    pub rate: f64,
    id: u32,
    flags: u32,
    packet_bytes: u32,
    packet_frames: u32,
    frame_bytes: u32,
    pub channels: u32,
    bits: u32,
    reserved: u32,
}
#[repr(C)]
struct BufferList {
    count: u32,
    buffer: AudioBuffer,
}
#[repr(C)]
struct AudioBuffer {
    channels: u32,
    size: u32,
    data: Ptr,
}
type Render = unsafe extern "C" fn(Ptr, *mut u32, Const, u32, u32, *mut BufferList) -> i32;
type UnitListener = unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32);
type DeviceListener = unsafe extern "C" fn(u32, u32, *const Address, Ptr) -> i32;
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Callback {
    render: Option<Render>,
    context: Ptr,
}
// SAFETY: The callback context belongs to the host. The mock stores its
// address under CURRENT and returns it only to the matching render routine.
unsafe impl Send for Callback {}
const _: () = {
    assert!(size_of::<Address>() == 12 && size_of::<StreamFormat>() == 40);
    assert!(size_of::<Callback>() == 16 && size_of::<BufferList>() == 24);
};

#[derive(Default)]
struct Unit {
    callback: Callback,
    format: StreamFormat,
    listener: Option<UnitListener>,
    buffer: u32,
    listeners: u32,
    layout: bool,
    started: bool,
}
static CURRENT: Mutex<Option<Box<Unit>>> = Mutex::new(None);
static DEVICE_CHANGE: Mutex<Option<DeviceListener>> = Mutex::new(None);
static CREATED: AtomicI32 = AtomicI32::new(0);
static DISPOSED: AtomicI32 = AtomicI32::new(0);
static STARTS: AtomicI32 = AtomicI32::new(0);
static STOPS: AtomicI32 = AtomicI32::new(0);
pub(super) static SURROUND: AtomicBool = AtomicBool::new(false);
pub(super) static FAIL_UNIT: AtomicBool = AtomicBool::new(false);
pub(super) static FAIL_PLAY: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn CFStringCreateWithCString(allocator: Const, text: Text, encoding: u32) -> Const;
}

fn component() -> Ptr {
    ptr::from_ref(&CURRENT).cast_mut().cast()
}
fn with_unit<T>(au: Ptr, f: impl FnOnce(&mut Unit) -> T) -> T {
    let mut current = CURRENT.lock().unwrap();
    let unit = current.as_deref_mut().unwrap();
    assert_eq!(ptr::from_mut(unit).cast::<c_void>(), au);
    f(unit)
}
pub(super) fn channels() -> i32 {
    if SURROUND.load(SeqCst) { 6 } else { 2 }
}
pub(super) fn current_format() -> Option<StreamFormat> {
    CURRENT.lock().unwrap().as_ref().map(|u| u.format)
}
pub(super) fn wait_for_disposal() {
    wait_until(|| {
        CURRENT.lock().unwrap().is_none() && CREATED.load(SeqCst) == DISPOSED.load(SeqCst)
    });
}
pub(super) fn balanced() -> bool {
    STARTS.load(SeqCst) == STOPS.load(SeqCst)
}
pub(super) fn change_device() {
    let listener = DEVICE_CHANGE.lock().unwrap().unwrap();
    let prop = Address {
        selector: DEFAULT_DEVICE,
        scope: u32::from_be_bytes(*b"glob"),
        element: 0,
    };
    assert_eq!(unsafe { listener(SYSTEM, 1, &prop, null_mut()) }, 0);
}
pub(super) fn change_format() {
    let (listener, p) = {
        let current = CURRENT.lock().unwrap();
        let u = current.as_deref().unwrap();
        (u.listener.unwrap(), ptr::from_ref(u).cast_mut().cast())
    };
    unsafe { listener(p, p, STREAM_FORMAT, OUTPUT, 0) };
}

// Core Audio's fixed-size properties always get an exact-size buffer from
// this host. Use unaligned accesses for property payloads typed as void *.
unsafe fn put<T: Copy>(data: Ptr, size: u32, value: T) {
    assert_eq!(size as usize, size_of::<T>());
    unsafe {
        data.cast::<T>().write_unaligned(value);
    }
}
unsafe fn get<T: Copy>(data: Const, size: u32) -> T {
    assert_eq!(size as usize, size_of::<T>());
    unsafe { data.cast::<T>().read_unaligned() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn AudioObjectGetPropertyDataSize(
    id: u32,
    p: *const Address,
    _: u32,
    _: Const,
    size: *mut u32,
) -> i32 {
    assert_eq!(id, DEVICE);
    unsafe {
        assert_eq!((*p).selector, DEVICE_LAYOUT);
        *size = size_of::<[u32; 8]>() as u32;
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn AudioObjectGetPropertyData(
    id: u32,
    p: *const Address,
    _: u32,
    _: Const,
    size: *mut u32,
    data: Ptr,
) -> i32 {
    unsafe {
        match (*p).selector {
            DEFAULT_DEVICE => {
                assert_eq!(id, SYSTEM);
                put(data, *size, DEVICE);
            }
            NAME => {
                assert_eq!(id, DEVICE);
                let value = CFStringCreateWithCString(null(), c"Mock Output".as_ptr(), 0x0800_0100);
                assert!(!value.is_null());
                put(data, *size, value);
            }
            DEVICE_FORMAT => {
                assert_eq!(id, DEVICE);
                put(
                    data,
                    *size,
                    StreamFormat {
                        rate: 48000.,
                        channels: channels() as u32,
                        ..StreamFormat::default()
                    },
                );
            }
            DEVICE_LAYOUT => {
                assert_eq!(id, DEVICE);
                put(data, *size, [MPEG_5_1_A, 0, 0, 0, 0, 0, 0, 0]);
            }
            selector => panic!("unexpected audio property {selector:#x}"),
        }
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn AudioFormatGetPropertyInfo(id: u32, n: u32, _: Const, size: *mut u32) -> i32 {
    assert_eq!(id, CHANNEL_MAP);
    assert_eq!(n as usize, 2 * size_of::<Ptr>());
    unsafe {
        *size = size_of::<[i32; 6]>() as u32;
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn AudioFormatGetProperty(
    id: u32,
    _: u32,
    _: Const,
    size: *mut u32,
    data: Ptr,
) -> i32 {
    assert_eq!(id, CHANNEL_MAP);
    unsafe {
        assert!((*size as usize) >= size_of::<[i32; 6]>());
        data.cast::<[i32; 6]>().write_unaligned([0, 1, 2, 3, 4, 5]);
    }
    0
}
#[unsafe(no_mangle)]
extern "C" fn AudioObjectAddPropertyListener(
    id: u32,
    _: *const Address,
    listener: Option<DeviceListener>,
    ctx: Ptr,
) -> i32 {
    assert!(listener.is_some() && ctx.is_null());
    if id == SYSTEM {
        *DEVICE_CHANGE.lock().unwrap() = listener;
    }
    0
}
#[unsafe(no_mangle)]
extern "C" fn AudioObjectRemovePropertyListener(
    _: u32,
    _: *const Address,
    _: Option<DeviceListener>,
    _: Ptr,
) -> i32 {
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn AudioComponentFindNext(previous: Ptr, desc: *const u32) -> Ptr {
    assert!(previous.is_null());
    unsafe {
        assert_eq!((*desc).to_be_bytes(), *b"auou");
        assert_eq!((*desc.add(1)).to_be_bytes(), *b"def ");
        assert_eq!((*desc.add(2)).to_be_bytes(), *b"appl");
    }
    component()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn AudioComponentInstanceNew(c: Ptr, out: *mut Ptr) -> i32 {
    let mut current = CURRENT.lock().unwrap();
    assert_eq!(c, component());
    assert!(current.is_none());
    if FAIL_UNIT.load(SeqCst) {
        return -27;
    }
    let unit = current.insert(Box::default());
    unsafe {
        *out = ptr::from_mut(&mut **unit).cast();
    }
    CREATED.fetch_add(1, SeqCst);
    0
}
#[unsafe(no_mangle)]
extern "C" fn AudioComponentInstanceDispose(au: Ptr) -> i32 {
    let mut current = CURRENT.lock().unwrap();
    let unit = current.take().unwrap();
    assert_eq!(ptr::from_ref(&*unit).cast_mut().cast::<c_void>(), au);
    assert!(!unit.started && unit.listeners == 0);
    DISPOSED.fetch_add(1, SeqCst);
    0
}
#[unsafe(no_mangle)]
extern "C" fn AudioUnitAddPropertyListener(
    au: Ptr,
    _: u32,
    listener: Option<UnitListener>,
    ctx: Ptr,
) -> i32 {
    assert!(listener.is_some() && ctx.is_null());
    with_unit(au, |u| {
        u.listener = listener;
        u.listeners += 1;
    });
    0
}
#[unsafe(no_mangle)]
extern "C" fn AudioUnitRemovePropertyListenerWithUserData(
    au: Ptr,
    _: u32,
    listener: Option<UnitListener>,
    ctx: Ptr,
) -> i32 {
    with_unit(au, |u| {
        assert!(ctx.is_null() && u.listeners > 0);
        assert!(std::ptr::fn_addr_eq(u.listener.unwrap(), listener.unwrap()));
        u.listeners -= 1;
    });
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn AudioUnitGetProperty(
    au: Ptr,
    id: u32,
    scope: u32,
    bus: u32,
    data: Ptr,
    size: *mut u32,
) -> i32 {
    assert_eq!(bus, 0);
    with_unit(au, |u| unsafe {
        match id {
            CURRENT_DEVICE => put(data, *size, DEVICE),
            STREAM_FORMAT => {
                assert_eq!(scope, OUTPUT);
                put(
                    data,
                    *size,
                    StreamFormat {
                        rate: 48000.,
                        ..StreamFormat::default()
                    },
                );
            }
            BUFFER_RANGE => put(data, *size, [64.0f64, 1024.0]),
            BUFFER_SIZE => put(data, *size, u.buffer),
            _ => panic!("unexpected unit property {id:#x}"),
        }
    });
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn AudioUnitSetProperty(
    au: Ptr,
    id: u32,
    scope: u32,
    bus: u32,
    data: Const,
    size: u32,
) -> i32 {
    assert_eq!(bus, 0);
    with_unit(au, |u| unsafe {
        match id {
            RENDER_CALLBACK => {
                assert_eq!(scope, INPUT);
                u.callback = get(data, size);
            }
            STREAM_FORMAT => {
                assert_eq!(scope, INPUT);
                u.format = get(data, size);
            }
            CHANNEL_LAYOUT => {
                assert_eq!(data.cast::<u32>().read_unaligned(), MPEG_5_1_A);
                u.layout = true;
            }
            BUFFER_SIZE => u.buffer = get(data, size),
            _ => panic!("unexpected unit property {id:#x}"),
        }
    });
    0
}
#[unsafe(no_mangle)]
extern "C" fn AudioUnitInitialize(au: Ptr) -> i32 {
    with_unit(au, |u| {
        assert_eq!(u.buffer, 240);
        assert_eq!(u.listeners, 2);
        assert!(u.callback.render.is_some() && !u.callback.context.is_null());
        assert_eq!(u.format.id.to_be_bytes(), *b"lpcm");
        assert_eq!(u.format.bits, 16);
        assert_eq!(u.format.flags, (1 << 2) | (1 << 3));
        assert_eq!(u.format.frame_bytes, 2 * u.format.channels);
        assert_eq!(u.layout, u.format.channels == 6);
    });
    0
}
#[unsafe(no_mangle)]
extern "C" fn AudioUnitUninitialize(_: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn AudioOutputUnitStart(au: Ptr) -> i32 {
    with_unit(au, |u| {
        assert!(!u.started);
        if FAIL_PLAY.load(SeqCst) {
            return -17;
        }
        u.started = true;
        STARTS.fetch_add(1, SeqCst);
        0
    })
}
#[unsafe(no_mangle)]
extern "C" fn AudioOutputUnitStop(au: Ptr) -> i32 {
    with_unit(au, |u| {
        assert!(u.started);
        u.started = false;
        STOPS.fetch_add(1, SeqCst);
    });
    0
}

pub(super) fn render(frames: u32, save: Option<&mut dyn Write>) -> u32 {
    let (callback, channels) = {
        let current = CURRENT.lock().unwrap();
        let u = current.as_ref().unwrap();
        assert!(u.started && frames <= 2048 && u.format.channels <= 8);
        (u.callback, u.format.channels)
    };
    let size = channels * frames * 2;
    let mut pcm = [0x5e5ei16; 2048 * 8];
    let mut list = BufferList {
        count: 1,
        buffer: AudioBuffer {
            channels,
            size,
            data: pcm.as_mut_ptr().cast(),
        },
    };
    let mut flags = 0;
    let stamp = [0u64; 8];
    // SAFETY: The bound host output stays live through this synchronous
    // callback. The byte count was checked against the PCM array above.
    let bytes = unsafe {
        let before = dm_audio_render_calls();
        assert_eq!(
            callback.render.unwrap()(
                callback.context,
                &mut flags,
                stamp.as_ptr().cast(),
                0,
                frames,
                &mut list
            ),
            0
        );
        assert_eq!(dm_audio_render_calls(), before + 1);
        std::slice::from_raw_parts(pcm.as_ptr().cast::<u8>(), size as usize)
    };
    if let Some(writer) = save {
        writer.write_all(bytes).unwrap();
    }
    checksum(bytes)
}

pub(super) fn handoff(previous: i32) {
    wait_until(|| CURRENT.lock().unwrap().as_ref().is_some_and(|u| u.started));
    for _ in 0..5000 {
        if JOINS.load(SeqCst) != previous {
            break;
        }
        assert_eq!(render(240, None), 0);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(JOINS.load(SeqCst) > previous);
}
