// SPDX-License-Identifier: MIT
//! macOS AUHAL capture. Control calls serialize setup and shutdown. A single
//! real-time producer borrows the prepared planes without locking or allocating.
use core::{
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    ptr::{self, null, null_mut},
    sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::SeqCst},
};
use std::{
    ffi::CString,
    io::Write,
    sync::{Mutex, MutexGuard, Once},
};

pub(crate) type Object = *const c_void;
type Handle = *mut c_void;
const CHANNELS: usize = 8;
const DEFAULT_INPUT: u32 = tag(b"dIn ");
const SYSTEM: u32 = 1;
const GLOBAL: u32 = 0;
const INPUT: u32 = 1;
const OUTPUT: u32 = 2;
const STREAM_FORMAT: u32 = 8;
const FRAMES_PER_SLICE: u32 = 14;
const CURRENT_DEVICE: u32 = 2000;
const ENABLE_IO: u32 = 2003;
const SET_INPUT_CALLBACK: u32 = 2005;
const PARAM_ERROR: i32 = -50;

pub(crate) fn diagnostics() -> impl Write {
    #[cfg(test)]
    {
        std::io::sink()
    }
    #[cfg(not(test))]
    {
        std::io::stderr()
    }
}

pub(crate) const fn tag(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}
fn global(selector: u32) -> Address {
    Address {
        selector,
        scope: tag(b"glob"),
        element: 0,
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Format {
    rate: f64,
    id: u32,
    flags: u32,
    packet_bytes: u32,
    packet_frames: u32,
    frame_bytes: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Buffer {
    channels: u32,
    bytes: u32,
    data: Handle,
}
#[repr(C)]
struct BufferList {
    count: u32,
    buffers: [Buffer; CHANNELS],
}

type RenderProc = unsafe extern "C" fn(Handle, *mut u32, Object, u32, u32, *mut BufferList) -> i32;
#[repr(C)]
#[derive(Clone, Copy)]
struct Callback {
    render: RenderProc,
    context: Handle,
}
type Listener = unsafe extern "C" fn(u32, u32, *const Address, Handle) -> i32;
const _: () = {
    assert!(size_of::<Address>() == 12 && size_of::<Format>() == 40);
    assert!(size_of::<Buffer>() == 16 && size_of::<Callback>() == 16);
    assert!(core::mem::offset_of!(BufferList, buffers) == 8);
};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(alloc: Object, bytes: *const c_char, encoding: u32) -> Object;
    fn CFStringGetCString(value: Object, out: *mut c_char, len: isize, encoding: u32) -> u8;
    pub(crate) fn CFGetTypeID(value: Object) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFRelease(value: Object);
}

#[cfg(test)]
#[path = "checks/mic_mock.rs"]
pub(crate) mod mocks;
#[cfg(test)]
use mocks::*;

#[cfg(not(test))]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        id: u32,
        address: *const Address,
        qsize: u32,
        qualifier: Object,
        size: *mut u32,
        data: Handle,
    ) -> i32;
    fn AudioObjectGetPropertyDataSize(
        id: u32,
        address: *const Address,
        qsize: u32,
        qualifier: Object,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectAddPropertyListener(
        id: u32,
        address: *const Address,
        listener: Listener,
        context: Handle,
    ) -> i32;
    fn AudioComponentFindNext(previous: Handle, desc: *const u32) -> Handle;
    fn AudioComponentInstanceNew(component: Handle, out: *mut Handle) -> i32;
    fn AudioComponentInstanceDispose(unit: Handle) -> i32;
    fn AudioUnitInitialize(unit: Handle) -> i32;
    fn AudioUnitUninitialize(unit: Handle) -> i32;
    fn AudioUnitGetProperty(
        unit: Handle,
        key: u32,
        scope: u32,
        bus: u32,
        value: Handle,
        size: *mut u32,
    ) -> i32;
    fn AudioUnitSetProperty(
        unit: Handle,
        key: u32,
        scope: u32,
        bus: u32,
        value: Object,
        size: u32,
    ) -> i32;
    fn AudioOutputUnitStart(unit: Handle) -> i32;
    fn AudioOutputUnitStop(unit: Handle) -> i32;
    fn AudioUnitRender(
        unit: Handle,
        flags: *mut u32,
        time: Object,
        bus: u32,
        frames: u32,
        output: *mut BufferList,
    ) -> i32;
    fn dm_audio_input_process(planes: *const *const f32, channels: i32, frames: u32, rate: f64);
    fn dm_audio_input_route_changed();
}
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: Handle) -> Handle;
    fn dispatch_async_f(queue: Handle, context: Handle, work: unsafe extern "C" fn(Handle));
}

#[cfg(not(test))]
fn permitted() -> bool {
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Handle;
        fn sel_registerName(name: *const c_char) -> Handle;
        fn objc_msgSend();
    }
    // The two getters have distinct arm64 return types, id and NSInteger.
    // Never call the permission request method from the engine.
    unsafe {
        let shared: unsafe extern "C" fn(Handle, Handle) -> Handle =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let permission: unsafe extern "C" fn(Handle, Handle) -> isize =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let class = objc_getClass(c"AVAudioApplication".as_ptr());
        let app = shared(class, sel_registerName(c"sharedInstance".as_ptr()));
        !app.is_null()
            && permission(app, sel_registerName(c"recordPermission".as_ptr()))
                == tag(b"grnt") as isize
    }
}

// Only owned (+1) CoreFoundation values enter this wrapper.
pub(crate) struct Owned(pub(crate) Object);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}
impl Owned {
    pub(crate) fn string(s: &CStr) -> Option<Self> {
        let p = unsafe { CFStringCreateWithCString(null(), s.as_ptr(), 0x0800_0100) };
        (!p.is_null()).then(|| Self(p))
    }
}

pub(crate) type Text = [u8; 256];
// SAFETY: value must be a live CF object (or null) for the duration.
pub(crate) unsafe fn text(value: Object) -> Option<Text> {
    let mut bytes = [0; 256];
    unsafe {
        if value.is_null()
            || CFGetTypeID(value) != CFStringGetTypeID()
            || CFStringGetCString(value, bytes.as_mut_ptr().cast(), 256, 0x0800_0100) == 0
            || bytes[0] == 0
        {
            return None;
        }
    }
    bytes[255] = 0;
    Some(bytes)
}

// CoreAudio returns a retained string for each successful string query.
pub(crate) fn object_text(device: u32, key: u32) -> Option<Text> {
    let mut value: Object = null();
    let mut size = size_of::<Object>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &global(key),
            0,
            null(),
            &mut size,
            ptr::from_mut(&mut value).cast(),
        )
    };
    if status != 0 || size != size_of::<Object>() as u32 || value.is_null() {
        return None;
    }
    let owned = Owned(value);
    unsafe { text(owned.0) }
}

pub(crate) fn number(device: u32, key: u32, qualifier: Option<&Owned>) -> Option<u32> {
    let mut id = 0u32;
    let mut size = 4;
    let (len, ptr) = qualifier.map_or((0, null()), |s| {
        (size_of::<Object>() as u32, ptr::from_ref(&s.0).cast())
    });
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &global(key),
            len,
            ptr,
            &mut size,
            ptr::from_mut(&mut id).cast(),
        )
    };
    (status == 0 && size == 4 && id != 0).then_some(id)
}

pub(crate) fn object_list(device: u32, key: u32) -> Option<Vec<u32>> {
    let address = global(key);
    let mut size = 0;
    if unsafe { AudioObjectGetPropertyDataSize(device, &address, 0, null(), &mut size) } != 0
        || size > 1024 * 1024
        || !size.is_multiple_of(4)
    {
        return None;
    }
    let mut ids = vec![0; size as usize / 4];
    if !ids.is_empty() {
        let status = unsafe {
            AudioObjectGetPropertyData(
                device,
                &address,
                0,
                null(),
                &mut size,
                ids.as_mut_ptr().cast(),
            )
        };
        if status != 0 || !size.is_multiple_of(4) || size as usize > ids.len() * 4 {
            return None;
        }
        ids.truncate(size as usize / 4);
    }
    Some(ids)
}
fn by_uid(uid: &[u8]) -> Option<u32> {
    let key = Owned::string(&CString::new(uid).ok()?)?;
    let device = number(SYSTEM, tag(b"uidd"), Some(&key))?;
    let input = Address {
        selector: tag(b"stm#"),
        scope: tag(b"inpt"),
        element: 0,
    };
    let mut size = 0;
    let status = unsafe { AudioObjectGetPropertyDataSize(device, &input, 0, null(), &mut size) };
    (status == 0 && size > 0).then_some(device)
}

#[cfg(not(test))]
fn requested_uid() -> std::ffi::OsString {
    std::env::var_os("DM_MIC_DEVICE").unwrap_or_default()
}

fn selected() -> Option<(u32, &'static str)> {
    let uid = requested_uid();
    let default = uid.is_empty() || uid == "default";
    if !default && let Some(id) = by_uid(uid.as_encoded_bytes()) {
        return Some((id, "selected"));
    }
    Some((
        number(SYSTEM, DEFAULT_INPUT, None)?,
        if default {
            "system default"
        } else {
            "fallback"
        },
    ))
}

struct Unit {
    raw: Handle,
    initialized: bool,
}
impl Drop for Unit {
    fn drop(&mut self) {
        unsafe {
            if self.initialized {
                AudioUnitUninitialize(self.raw);
            }
            AudioComponentInstanceDispose(self.raw);
        }
    }
}
impl Unit {
    fn create() -> Option<Self> {
        let desc = [tag(b"auou"), tag(b"ahal"), tag(b"appl"), 0, 0];
        let mut raw = null_mut();
        let component = unsafe { AudioComponentFindNext(null_mut(), desc.as_ptr()) };
        if component.is_null()
            || unsafe { AudioComponentInstanceNew(component, &mut raw) } != 0
            || raw.is_null()
        {
            return None;
        }
        Some(Self {
            raw,
            initialized: false,
        })
    }
    fn set<T>(&self, key: u32, scope: u32, bus: u32, value: &T) -> Option<()> {
        let status = unsafe {
            AudioUnitSetProperty(
                self.raw,
                key,
                scope,
                bus,
                ptr::from_ref(value).cast(),
                size_of::<T>() as u32,
            )
        };
        (status == 0).then_some(())
    }
    fn get<T: Default>(&self, key: u32, scope: u32, bus: u32) -> Option<T> {
        let mut value = T::default();
        let mut size = size_of::<T>() as u32;
        let status = unsafe {
            AudioUnitGetProperty(
                self.raw,
                key,
                scope,
                bus,
                ptr::from_mut(&mut value).cast(),
                &mut size,
            )
        };
        (status == 0 && size == size_of::<T>() as u32).then_some(value)
    }
}

// Only a callback holding BUSY may touch this context while published.
// The mutex owner has no sample references, even while querying metadata.
struct Stream {
    token: usize,
    unit: Handle,
    format: Format,
    max: u32,
    samples: Vec<f32>,
}
struct Device {
    unit: Unit,
    id: u32,
    format: Format,
    name: Text,
    uid: Text,
    stream: Box<UnsafeCell<Stream>>,
}
// SAFETY: AUHAL permits control from different threads. The mutex serializes
// them and close withdraws LIVE and waits for the sole producer before drop.
unsafe impl Send for Device {}
static DEVICE: Mutex<Option<Device>> = Mutex::new(None);
static LIVE: AtomicPtr<Stream> = AtomicPtr::new(null_mut());
static BUSY: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicUsize = AtomicUsize::new(1);

fn lock() -> MutexGuard<'static, Option<Device>> {
    DEVICE.lock().unwrap_or_else(|p| p.into_inner())
}

struct Producer;
impl Drop for Producer {
    fn drop(&mut self) {
        BUSY.store(false, SeqCst);
    }
}

fn render_error(status: i32) -> i32 {
    FAILED.store(true, SeqCst);
    status
}
unsafe extern "C" fn render(
    context: Handle,
    flags: *mut u32,
    time: Object,
    _bus: u32,
    frames: u32,
    _io: *mut BufferList,
) -> i32 {
    if frames == 0 || BUSY.compare_exchange(false, true, SeqCst, SeqCst).is_err() {
        return 0;
    }
    let _guard = Producer;
    let live = LIVE.load(SeqCst);
    if live.is_null() || FAILED.load(SeqCst) {
        return 0;
    }
    // SAFETY: BUSY precedes the LIVE load in the global atomic order. Close
    // removes LIVE before checking BUSY, keeping this allocation alive. The
    // token also excludes late calls from a previously disposed AUHAL unit.
    let s = unsafe { &mut *live };
    if s.token != context.addr() {
        return 0;
    }
    if frames > s.max {
        return render_error(PARAM_ERROR);
    }
    let channels = s.format.channels as usize;
    let mut list = BufferList {
        count: s.format.channels,
        buffers: [Buffer::default(); CHANNELS],
    };
    for (buf, plane) in list
        .buffers
        .iter_mut()
        .zip(s.samples.chunks_exact_mut(s.max as usize))
    {
        *buf = Buffer {
            channels: 1,
            bytes: frames * 4,
            data: plane.as_mut_ptr().cast(),
        };
    }
    let status = unsafe { AudioUnitRender(s.unit, flags, time, 1, frames, &mut list) };
    if status != 0 {
        return render_error(status);
    }
    if list.count != s.format.channels {
        return render_error(PARAM_ERROR);
    }
    let mut planes = [null(); CHANNELS];
    for (plane, buf) in planes.iter_mut().zip(&list.buffers).take(channels) {
        if buf.data.is_null()
            || !buf.data.cast::<f32>().is_aligned()
            || buf.channels != 1
            || buf.bytes < frames * 4
        {
            return render_error(PARAM_ERROR);
        }
        *plane = buf.data.cast::<f32>();
    }
    // AUHAL's returned planes are borrowed only for this synchronous call.
    unsafe {
        dm_audio_input_process(planes.as_ptr(), channels as i32, frames, s.format.rate);
    }
    0
}

fn label(bytes: &Text) -> &CStr {
    CStr::from_bytes_until_nul(bytes).unwrap_or(c"unknown")
}
fn fallback(value: &CStr) -> Text {
    let mut out = [0; 256];
    let n = value.to_bytes().len().min(255);
    out[..n].copy_from_slice(&value.to_bytes()[..n]);
    out
}
impl Device {
    fn prepare() -> Option<Self> {
        if !permitted() {
            return None;
        }
        let (id, route) = selected()?;
        crate::mic_usb::dm_ds_usb_mic_enable(id);
        let mut unit = Unit::create()?;
        unit.set(ENABLE_IO, INPUT, 1, &1u32)?;
        unit.set(ENABLE_IO, OUTPUT, 0, &0u32)?;
        unit.set(CURRENT_DEVICE, GLOBAL, 0, &id)?;
        let hardware: Format = unit.get(STREAM_FORMAT, INPUT, 1)?;
        if !(1..=CHANNELS as u32).contains(&hardware.channels)
            || !(8000.0..=192000.0).contains(&hardware.rate)
        {
            return None;
        }
        // Planar Float32 at the device rate. The shared capture engine
        // handles conversion to the requested 48 kHz stream.
        let format = Format {
            rate: hardware.rate,
            id: tag(b"lpcm"),
            flags: 1 | 8 | 32,
            packet_bytes: 4,
            packet_frames: 1,
            frame_bytes: 4,
            channels: hardware.channels,
            bits: 32,
            reserved: 0,
        };
        unit.set(STREAM_FORMAT, OUTPUT, 1, &format)?;
        let token = GENERATION.fetch_add(1, SeqCst);
        unit.set(
            SET_INPUT_CALLBACK,
            GLOBAL,
            0,
            &Callback {
                render,
                context: ptr::without_provenance_mut(token),
            },
        )?;
        if unsafe { AudioUnitInitialize(unit.raw) } != 0 {
            return None;
        }
        unit.initialized = true;
        let mut max = unit.get::<u32>(FRAMES_PER_SLICE, GLOBAL, 0)?;
        if max == 0 {
            max = 4096;
        }
        // Reject impossible driver sizes before allocation or byte conversion.
        if max > 1 << 20 {
            return None;
        }
        let count = max as usize * format.channels as usize;
        let mut samples = Vec::new();
        samples.try_reserve_exact(count).ok()?;
        samples.resize(count, 0.);
        let stream = Box::new(UnsafeCell::new(Stream {
            token,
            unit: unit.raw,
            format,
            max,
            samples,
        }));
        let name =
            object_text(id, tag(b"lnam")).unwrap_or_else(|| fallback(c"Unknown input device"));
        let uid = object_text(id, tag(b"uid ")).unwrap_or_else(|| fallback(c"unknown"));
        let _ = writeln!(
            diagnostics(),
            "[dm] audio input: opened device={:?} uid={:?} rate={:.0} channels={} ({route})",
            label(&name),
            label(&uid),
            format.rate,
            format.channels
        );
        Some(Self {
            unit,
            id,
            format,
            name,
            uid,
            stream,
        })
    }
}

unsafe extern "C" fn refresh(_: Handle) {
    unsafe { dm_audio_input_route_changed() }
}
unsafe extern "C" fn changed(_: u32, _: u32, _: *const Address, queue: Handle) -> i32 {
    // Keep route changes off the CoreAudio notification thread.
    unsafe { dispatch_async_f(queue, null_mut(), refresh) };
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_platform_listen() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        // Process-lifetime listeners also cover periods without a device.
        let queue =
            dispatch_queue_create(c"org.feonx2apple.audio-input.route".as_ptr(), null_mut());
        if queue.is_null() {
            return;
        }
        for key in [DEFAULT_INPUT, tag(b"dev#")] {
            let status = AudioObjectAddPropertyListener(SYSTEM, &global(key), changed, queue);
            if status != 0 {
                let _ = writeln!(
                    diagnostics(),
                    "[dm] audio input: cannot observe route changes ({status})"
                );
            }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_platform_failed() -> i32 {
    FAILED.load(SeqCst).into()
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_platform_device_available() -> i32 {
    (permitted() && selected().is_some()).into()
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_platform_route_changed() -> i32 {
    let device = lock();
    (FAILED.load(SeqCst)
        || device
            .as_ref()
            .is_none_or(|d| selected().map(|s| s.0) != Some(d.id)))
    .into()
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_platform_prepare() -> i32 {
    dm_audio_input_platform_listen();
    let mut slot = lock();
    if FAILED.load(SeqCst) {
        return -1;
    }
    if slot.is_none() {
        *slot = Device::prepare();
    }
    if slot.is_some() { 0 } else { -1 }
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_platform_start() -> i32 {
    let device = lock();
    let Some(d) = device.as_ref() else {
        return -1;
    };
    if FAILED.load(SeqCst) {
        return -1;
    }
    if LIVE.load(SeqCst).is_null() {
        LIVE.store(d.stream.get(), SeqCst);
        let status = unsafe { AudioOutputUnitStart(d.unit.raw) };
        if status != 0 {
            LIVE.store(null_mut(), SeqCst);
            FAILED.store(true, SeqCst);
            let _ = writeln!(
                diagnostics(),
                "[dm] audio input: AUHAL start failed ({status})"
            );
            return -1;
        }
    }
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_platform_close() {
    let mut slot = lock();
    if let Some(d) = slot.as_ref() {
        if !LIVE.swap(null_mut(), SeqCst).is_null() {
            unsafe {
                AudioOutputUnitStop(d.unit.raw);
            }
        }
        while BUSY.load(SeqCst) {
            std::thread::yield_now();
        }
        *slot = None;
    }
    FAILED.store(false, SeqCst);
}
#[unsafe(no_mangle)]
pub extern "C" fn dm_audio_input_platform_session_release() {}

/// # Safety
/// Each non-null name and UID pointer has 256 writable bytes. Non-null
/// numeric outputs must be aligned and writable as indicated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_audio_input_platform_info(
    name: *mut c_char,
    uid: *mut c_char,
    rate: *mut f64,
    channels: *mut i32,
) {
    let slot = lock();
    let device = slot.as_ref();
    unsafe {
        for (dest, value) in [
            (name, device.map(|d| &d.name)),
            (uid, device.map(|d| &d.uid)),
        ] {
            if !dest.is_null() {
                let data = value.map_or(c"unknown", label).to_bytes_with_nul();
                ptr::copy_nonoverlapping(data.as_ptr(), dest.cast(), data.len());
            }
        }
        if !rate.is_null() {
            rate.write(device.map_or(0., |d| d.format.rate));
        }
        if !channels.is_null() {
            channels.write(device.map_or(0, |d| d.format.channels as i32));
        }
    }
}
