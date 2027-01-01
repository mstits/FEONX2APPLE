//! Synthetic SDK, PCM queue and event table for the pinned renderer and the
//! Rust renderer. Exercise the actual swforce trampolines on both sides.
use std::{
    arch::{global_asm, naked_asm},
    ffi::{CStr, c_char, c_void},
    ptr::{self, null, null_mut},
    slice,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

type Ptr = *mut c_void;
type Const = *const c_void;
type Param = *const u8;
type Text = *const c_char;
const COUNT: usize = 25;
const ROUNDS: usize = 240;
const SDK_BYTES: usize = 0x80000;
const COMMAND_BYTES: usize = 1024;
const FAIL: u32 = 0x2a2;
const BUSY: u32 = 0x499;

#[repr(C)]
struct Entry {
    name: Text,
    handler: Ptr,
    reason: Text,
    alias: Text,
}
#[repr(C)]
struct Buffer {
    next: Ptr,
    data: Param,
    cap: usize,
    size: usize,
    offset: usize,
}
#[repr(C)]
struct Span {
    data: Ptr,
    len: usize,
}
const _: () = {
    assert!(size_of::<Entry>() == 32);
    assert!(size_of::<Buffer>() == 40);
    assert!(size_of::<Span>() == 16);
};

unsafe extern "C" {
    static __dso_handle: u8;
    static feo_audren_services: [Entry; COUNT];
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const Entry;
    fn pthread_mutex_lock(lock: Ptr) -> i32;
    fn ref_size(p: Param, rev: u32) -> usize;
    fn dm_audren_work_size(p: Param, rev: u32) -> usize;
    fn ref_output();
    fn dm_audio_device_changed();
    fn ref_input();
    fn dm_audio_input_device_changed();
    fn ref_pause(on: i32);
    fn dm_audren_pause(on: i32);
    fn ref_stop();
    fn dm_audren_stop_all();
    fn ref_teardown();
    fn dm_audren_teardown_post();
}

// Stable Rust cannot export a C __thread slot. Match the pin's Darwin TLV.
global_asm!(
    ".tbss _dm_host_work$tlv$init, 4, 2",
    ".section __DATA,__thread_vars,thread_local_variables",
    ".p2align 3",
    ".globl _dm_host_work",
    "_dm_host_work:",
    ".quad __tlv_bootstrap, 0, _dm_host_work$tlv$init",
    ".text",
);

// The order and signatures follow hle_audren.c and feo_audren_services.
// Build both dispatch tables only after comparing every registration.
macro_rules! services {
    ($($index:literal $field:ident : fn($($arg:ty),*) $(-> $out:ty)?;)+) => {
        struct Services {
            $($field: extern "C" fn($($arg),*) $(-> $out)?,)+
        }
        impl Services {
            fn new(entries: &[Entry]) -> Self {
                // SAFETY: Only the two validated swforce tables are passed
                // here. Each handler is called with its pinned C ABI.
                Self {
                    $($field: unsafe {
                        std::mem::transmute::<Ptr, extern "C" fn($($arg),*) $(-> $out)?>(
                            entries[$index].handler,
                        )
                    },)+
                }
            }
        }
    };
}
services! {
    0 work_size: fn(Param) -> usize;
    1 open: fn(*mut Ptr, Ptr, Param, Ptr, usize) -> u32;
    2 open0: fn(*mut Ptr, Param, Ptr, usize) -> u32;
    3 close: fn(Ptr, Ptr);
    4 allocate: fn(Ptr) -> Ptr;
    5 impl_exec: fn(Ptr) -> u32;
    6 sys_exec: fn(Ptr) -> u32;
    7 update: fn(Ptr, Ptr, usize, Ptr, usize, Const, usize) -> u32;
    8 list: fn(Ptr, i32) -> i32;
    9 active: fn(Ptr);
    10 list12: fn(Ptr, i32) -> i32;
    11 active12: fn(Ptr);
    12 channels: fn() -> i32;
    13 set_volume: fn(Const, f32);
    14 volume: fn(Const) -> f32;
    15 set_auto: fn(u32);
    16 auto: fn() -> u32;
    17 notify: fn(Ptr) -> u32;
    18 notify21: fn(Ptr) -> u32;
    19 release21: fn(Ptr);
    20 notify_in: fn(Ptr) -> u32;
    21 notify_in21: fn(Ptr) -> u32;
    22 release_in21: fn(Ptr);
    23 notify7: fn(Ptr);
    24 channels7: fn() -> i32;
}

fn tables() -> [Services; 2] {
    let mut bytes = 0;
    // SAFETY: Only these two producers contribute to the immutable section.
    // Both keep registration records contiguous even under AddressSanitizer.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut bytes,
        );
        assert!(!p.is_null() && p.is_aligned());
        assert_eq!(bytes, size_of::<[Entry; 2 * COUNT]>());
        let (a, b) = slice::from_raw_parts(p, 2 * COUNT).split_at(COUNT);
        let candidate = feo_audren_services.as_ptr();
        let (pin, rust) = if ptr::eq(a.as_ptr(), candidate) {
            (b, a)
        } else {
            (a, b)
        };
        assert_eq!(rust.as_ptr(), candidate);
        for (left, right) in pin.iter().zip(rust) {
            for entry in [left, right] {
                assert!(!entry.name.is_null() && !entry.reason.is_null());
                assert!(!entry.handler.is_null() && entry.alias.is_null());
            }
            assert_eq!(CStr::from_ptr(left.name), CStr::from_ptr(right.name));
            assert_eq!(CStr::from_ptr(left.reason), CStr::from_ptr(right.reason));
        }
        [Services::new(pin), Services::new(rust)]
    }
}

static TABLES: OnceLock<[Services; 2]> = OnceLock::new();
static RUST: AtomicBool = AtomicBool::new(false);
static SDK: OnceLock<usize> = OnceLock::new();

fn sdk() -> usize {
    *SDK.get().unwrap()
}
fn services() -> &'static Services {
    &TABLES.get_or_init(tables)[RUST.load(SeqCst) as usize]
}

#[repr(C, align(16))]
struct Aligned<const N: usize>([u8; N]);
#[repr(C, align(4096))]
struct Work([u8; SDK_BYTES]);

// The main thread sets up guest storage between runs. A single render
// worker owns the command and mix buffers until synchronous shutdown.
static mut IMPLEMENTATION: Aligned<0x550> = Aligned([0; 0x550]);
static mut COMMANDS: Aligned<COMMAND_BYTES> = Aligned([0; COMMAND_BYTES]);
static mut EVENT: Aligned<128> = Aligned([0; 128]);
static mut WORK: Work = Work([0; SDK_BYTES]);
static mut MIX: [i32; 8192] = [0; 8192];
fn implementation() -> Ptr {
    (&raw mut IMPLEMENTATION).cast()
}
fn system() -> Ptr {
    implementation().wrapping_byte_add(0x50)
}
fn commands() -> Ptr {
    (&raw mut COMMANDS).cast()
}
fn event() -> Ptr {
    (&raw mut EVENT).cast()
}

static OWNED: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static BOUND: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static NESTED: AtomicBool = AtomicBool::new(false);
static FAIL_OPEN: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static MANUAL: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
static STARTS: AtomicUsize = AtomicUsize::new(0);
static JOINS: AtomicUsize = AtomicUsize::new(0);
static CLEARS: AtomicUsize = AtomicUsize::new(0);
static ATTACHES: AtomicUsize = AtomicUsize::new(0);
static PROCESSED: AtomicUsize = AtomicUsize::new(0);
static WRITTEN: AtomicUsize = AtomicUsize::new(0);
static SERIAL: AtomicU64 = AtomicU64::new(0);
static SIGNALS: AtomicU64 = AtomicU64::new(0);
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static QUEUE: [AtomicPtr<c_void>; 4] = [const { AtomicPtr::new(null_mut()) }; 4];
static SAVED: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
static NONSILENT: AtomicUsize = AtomicUsize::new(0);

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(_: usize) -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(_: i32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_host_lock(mutex: Ptr) {
    assert_eq!(unsafe { pthread_mutex_lock(mutex) }, 0);
}
#[unsafe(no_mangle)]
extern "C" fn module_of(_: Const) -> Ptr {
    null_mut()
}
#[unsafe(no_mangle)]
extern "C" fn objmap_put(key: Const, value: Ptr) {
    assert_eq!(key, value.cast_const());
    assert!(OWNED.swap(value, SeqCst).is_null());
}
#[unsafe(no_mangle)]
extern "C" fn objmap_del(key: Const) -> Ptr {
    OWNED
        .compare_exchange(key.cast_mut(), null_mut(), SeqCst, SeqCst)
        .unwrap_or(null_mut())
}
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    WRITTEN.load(SeqCst) as u64 * 5_000_000
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_route() -> i32 {
    if sdk() & 1 != 0 { 6 } else { 2 }
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_input_watch() {}
#[unsafe(no_mangle)]
extern "C" fn hle_bind_system_event(ev: Ptr, _: i32) {
    assert!(!ev.is_null());
    SERIAL.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn hle_clear_system_event(ev: Ptr) {
    assert_eq!(ev, BOUND.load(SeqCst));
    CLEARS.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn hle_dup_readable_handle(handle: u32) -> u32 {
    handle + 1
}
#[unsafe(no_mangle)]
extern "C" fn hle_system_event_binding(_: Ptr) -> u64 {
    SERIAL.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event_binding(id: u64) -> i32 {
    SIGNALS.fetch_add(id, SeqCst);
    i32::from(id != 0)
}

fn thread_token() -> Ptr {
    ptr::from_ref(&THREAD).cast_mut().cast()
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_thread_spawn(
    entry: extern "C" fn(Ptr),
    ctx: Ptr,
    priority: i32,
    stack: usize,
) -> Ptr {
    assert!(!MANUAL.load(SeqCst));
    assert_eq!((priority, stack), (9, 0x10000));
    STARTS.fetch_add(1, SeqCst);
    if RUNNING.load(SeqCst) {
        // The renderer owns ctx through the matching join.
        let address = ctx.expose_provenance();
        let child = thread::spawn(move || entry(ptr::with_exposed_provenance_mut(address)));
        assert!(THREAD.lock().unwrap().replace(child).is_none());
    }
    thread_token()
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_thread_join(token: Ptr) {
    assert_eq!(token, thread_token());
    if RUNNING.load(SeqCst) {
        let child = THREAD.lock().unwrap().take().unwrap();
        child.join().unwrap();
    }
    JOINS.fetch_add(1, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_open_sink() -> Ptr {
    QUEUE.as_ptr().cast_mut().cast()
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_start(key: Ptr) {
    assert_eq!(key, dm_pcmout_open_sink());
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_close(key: Ptr) {
    assert_eq!(key, dm_pcmout_open_sink());
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_wake(key: Ptr) {
    assert_eq!(key, dm_pcmout_open_sink());
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_wait(key: Ptr, ms: i32) {
    assert_eq!(key, dm_pcmout_open_sink());
    assert_eq!(ms, 10);
    thread::sleep(Duration::from_micros(100));
}
#[unsafe(no_mangle)]
extern "C" fn dm_pcmout_released(key: Ptr) -> Ptr {
    assert_eq!(key, dm_pcmout_open_sink());
    let n = WRITTEN.load(SeqCst);
    if n < ROUNDS {
        QUEUE[n % 4].load(SeqCst)
    } else {
        null_mut()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_pcmout_append(key: Ptr, buf: Ptr) -> i32 {
    assert_eq!(key, dm_pcmout_open_sink());
    let n = WRITTEN.load(SeqCst);
    assert!(n < ROUNDS);
    // SAFETY: The callback borrows a renderer-owned descriptor and samples
    // for the duration of this call. Only its identity stays in the queue.
    let b = unsafe { &*buf.cast::<Buffer>() };
    assert!(b.size <= 1024 * 16 && b.size <= b.cap && !b.data.is_null());
    if n < 4 {
        for slot in &QUEUE[..n] {
            assert_ne!(slot.load(SeqCst), buf);
        }
    }
    QUEUE[n % 4].store(buf, SeqCst);
    let bytes = unsafe { slice::from_raw_parts(b.data, b.size) };
    let mut saved = SAVED.lock().unwrap();
    if RUST.load(SeqCst) {
        assert_eq!(saved[n].len(), b.size);
        assert!(saved[n] == bytes, "PCM differs at block {n}");
        if bytes.iter().any(|&v| v != 0) {
            NONSILENT.fetch_add(1, SeqCst);
        }
    } else {
        assert_eq!(n, saved.len());
        saved.push(bytes.to_vec());
    }
    WRITTEN.fetch_add(1, SeqCst);
    1
}

fn put32(buffer: &mut [u8], i: usize, value: u32) {
    buffer[i..i + 4].copy_from_slice(&value.to_ne_bytes());
}
fn put16(buffer: &mut [u8], i: usize, value: usize) {
    buffer[i..i + 2].copy_from_slice(&(value as u16).to_ne_bytes());
}

extern "C" fn generate(sys: Ptr, buffer: Ptr, len: usize) -> usize {
    assert!(LOCKED.load(SeqCst));
    assert_eq!((sys, buffer, len), (system(), commands(), COMMAND_BYTES));
    let n = WRITTEN.load(SeqCst);
    let sdk = sdk();
    let count = 1 + n % 6;
    let samples = if n != 0 && n.is_multiple_of(41) {
        1025
    } else {
        1 + n * 73 % 681
    };
    let rate = if n != 0 && n.is_multiple_of(31) {
        22050
    } else if n.is_multiple_of(3) {
        32000
    } else {
        48000
    };
    // SAFETY: Generation holds the simulated SDK lock. No other thread
    // accesses these buffers until processing and capture have completed.
    let mix = unsafe { slice::from_raw_parts_mut((&raw mut MIX).cast::<i32>(), 8192) };
    for (i, sample) in mix.iter_mut().enumerate() {
        *sample = ((i * 337 + n * 991) % 175441) as i32 - 87720;
    }
    let data = unsafe { slice::from_raw_parts_mut(buffer.cast::<u8>(), len) };
    data.fill(0);
    put32(data, 4, 6);
    data[8..16].copy_from_slice(&mix.as_mut_ptr().expose_provenance().to_ne_bytes());
    put32(data, 16, 8);
    put32(data, 20, samples as u32);
    put32(data, 24, rate);
    let mut pos = 32;
    for i in 0..6 {
        let sink = i == 3;
        let size = if !sink {
            32
        } else {
            match sdk {
                4 => 0x130,
                5 => 0x138,
                21 => 0x140,
                _ => 0x148,
            }
        };
        let id = if !sink {
            i
        } else {
            match sdk {
                ..=5 => 15,
                6..=8 => 16,
                20.. => 20,
                _ => 19,
            }
        };
        let on = u8::from(!sink || !n.is_multiple_of(17));
        let q = &mut data[pos..pos + size];
        if sdk != 21 {
            put32(q, 0, 0xcafebabe);
        }
        match sdk {
            ..=6 => {
                put16(q, 4, size);
                put16(q, 6, id);
                q[16] = on;
            }
            21 => {
                q[0] = on;
                q[1] = id as u8;
                put16(q, 2, size);
            }
            _ => {
                q[4] = on;
                q[5] = id as u8;
                put16(q, 6, size);
            }
        }
        if sink {
            let at = match sdk {
                ..=5 => 0x120,
                21 => 0x128,
                _ => 0x130,
            };
            put32(q, at, count as u32);
            for j in 0..6 {
                let ch = (j + n) % 8;
                if sdk == 4 {
                    q[at + 4 + j] = ch as u8;
                } else {
                    put16(q, at + 4 + 2 * j, ch);
                }
            }
        }
        // Incomplete startup and a malformed tail after earlier valid commands.
        if i == 5 && n.is_multiple_of(23) {
            q.fill(0);
        }
        pos += size;
    }
    pos
}
extern "C" fn generate_span(sys: Ptr, buffer: Ptr, len: usize) -> Span {
    Span {
        data: buffer,
        len: generate(sys, buffer, len),
    }
}
extern "C" fn mode(sys: Ptr) -> i32 {
    assert_eq!(sys, system());
    1
}
extern "C" fn cbuf(_: Ptr) -> Ptr {
    commands()
}
extern "C" fn capacity(_: Ptr) -> usize {
    COMMAND_BYTES
}
extern "C" fn limit(processor: Ptr, v: u32) {
    assert!(processor.addr().is_multiple_of(16));
    assert_eq!(v, u32::MAX);
}
extern "C" fn setup(_: Ptr, data: Param, len: usize) {
    assert!(!LOCKED.load(SeqCst));
    assert_eq!(data, commands().cast::<u8>().cast_const());
    assert!(len <= COMMAND_BYTES);
}
extern "C" fn process(_: Ptr) {
    PROCESSED.fetch_add(1, SeqCst);
}
extern "C" fn take_lock(p: Ptr) {
    assert_eq!(p, system().wrapping_byte_add(0x2d8));
    assert!(!LOCKED.swap(true, SeqCst));
}
extern "C" fn unlock(p: Ptr) {
    assert_eq!(p, system().wrapping_byte_add(0x2d8));
    assert!(LOCKED.swap(false, SeqCst));
}
extern "C" fn render(_: Ptr, _: Ptr) {
    let api = services();
    if WRITTEN.load(SeqCst) & 1 != 0 {
        assert_eq!((api.impl_exec)(implementation()), 0);
    } else {
        assert_eq!((api.sys_exec)(system()), 0);
    }
}

// These are inspected by the two SDK prologue detectors. Keep the ADD that
// identifies the embedded system and the skipped update-lock call intact.
#[unsafe(naked)]
unsafe extern "C" fn impl_exec(_: Ptr) -> u32 {
    naked_asm!("add x8,x0,#0x50", "mov x0,#43", "ret");
}
#[unsafe(naked)]
unsafe extern "C" fn update(_: Ptr, _: Ptr, _: usize, _: Ptr, _: usize, _: Const, _: usize) -> u32 {
    naked_asm!("b 2f","mov x8,x0","add x9,x8,#0x2d8","mov x0,x9","bl {}","2: mov x0,x2","ret",sym take_lock);
}
extern "C" fn manual_exec(_: Ptr) -> u32 {
    assert!(MANUAL.load(SeqCst));
    42
}
unsafe extern "C" fn backend(p: Param) -> usize {
    // Each open/work-size request supplies a full SDK parameter record.
    assert_eq!(unsafe { (*p.add(0x2c), *p.add(0x30)) }, (1, 1));
    SDK_BYTES
}
unsafe extern "C" fn plain(h: *mut Ptr, p: Param, storage: Ptr, n: usize) -> u32 {
    if storage.is_null() || n < unsafe { backend(p) } || FAIL_OPEN.load(SeqCst) {
        return FAIL;
    }
    assert!(storage.addr().is_multiple_of(4096));
    // SAFETY: The open caller supplied the two-word output handle.
    unsafe {
        h.write(storage);
        h.add(1).write(system());
    }
    0
}
unsafe extern "C" fn open_event(h: *mut Ptr, ev: Ptr, p: Param, storage: Ptr, n: usize) -> u32 {
    BOUND.store(ev, SeqCst);
    assert_eq!(ev == event(), MANUAL.load(SeqCst));
    if NESTED.load(SeqCst) {
        (services().open0)(h, p, storage, n)
    } else {
        unsafe { plain(h, p, storage, n) }
    }
}
extern "C" fn close_sdk(obj: Ptr, state: Ptr) {
    assert!(!obj.is_null());
    assert_eq!(state, system());
}
extern "C" fn destroy(ev: Ptr) {
    assert!(!ev.is_null());
}
extern "C" fn read_handle(ev: Ptr) -> u32 {
    assert_eq!(ev, BOUND.load(SeqCst));
    33
}
extern "C" fn attach(ev: Ptr, handle: u32, managed: i32, clear: i32) {
    assert_eq!((ev, handle, clear), (event(), 34, 1));
    assert_ne!(managed, 0);
    ATTACHES.fetch_add(1, SeqCst);
}
extern "C" fn allocate(mgr: Ptr) -> Ptr {
    assert!(!mgr.is_null());
    mgr
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: Text) -> Ptr {
    // SAFETY: SDK names and registration strings are static C strings.
    let name = unsafe { CStr::from_ptr(name) };
    let functions = [
        backend as Ptr,
        open_event as Ptr,
        plain as Ptr,
        close_sdk as Ptr,
        allocate as Ptr,
        impl_exec as Ptr,
        if MANUAL.load(SeqCst) {
            manual_exec as Ptr
        } else {
            null_mut()
        },
        update as Ptr,
    ];
    for (entry, function) in unsafe { &feo_audren_services }.iter().zip(functions) {
        if unsafe { CStr::from_ptr(entry.name) } == name {
            return function;
        }
    }
    let name = name.to_str().unwrap();
    for (part, function) in [
        ("ExecuteAudioRendererRendering", render as Ptr),
        ("DestroySystemEvent", destroy as Ptr),
        ("GetReadableHandle", read_handle as Ptr),
        ("AttachReadableHandle", attach as Ptr),
        (
            "GenerateCommandENS",
            if sdk() >= 20 {
                generate_span as Ptr
            } else {
                null_mut()
            },
        ),
        ("GenerateCommandEP", generate as Ptr),
        ("GetExecutionMode", mode as Ptr),
        ("GetRenderingDevice", mode as Ptr),
        ("GetCommandBufferWorkBufferSize", capacity as Ptr),
        ("GetCommandBufferWorkBuffer", cbuf as Ptr),
        ("SetProcessTimeMax", limit as Ptr),
        ("5Setup", setup as Ptr),
        ("7Process", process as Ptr),
        ("MutexType4Lock", take_lock as Ptr),
        ("MutexType6Unlock", unlock as Ptr),
    ] {
        if name.contains(part) {
            return function;
        }
    }
    null_mut()
}

fn test_devices() -> u64 {
    let api = services();
    let rust = RUST.load(SeqCst);
    let mut events = [[0u8; 128]; 12];
    let ev = events.each_mut().map(|event| event.as_mut_ptr().cast());
    let mut expected = [0u8; 512];
    let speaker = b"AudioBuiltInSpeakerOutput";
    expected[..speaker.len()].copy_from_slice(speaker);
    SERIAL.store(0, SeqCst);
    SIGNALS.store(0, SeqCst);
    for i in 0..ROUNDS as i32 {
        let mut names = [0u8; 512];
        let p = names.as_mut_ptr().cast();
        assert_eq!((api.list)(null_mut(), 1), 0);
        assert_eq!((api.list12)(p, -i), 0);
        assert_eq!((api.list)(p, 2), 1);
        assert_eq!(names, expected);
        (api.active)(names.as_mut_ptr().cast());
        (api.active12)(names.as_mut_ptr().cast());
        assert_eq!(names, expected);
        assert_eq!((api.channels)(), dm_audio_route());
        assert_eq!((api.channels7)(), dm_audio_route());
        let volume = (i - 43) as f32 / 128.0;
        (api.set_volume)(null(), volume);
        assert_eq!((api.volume)(null()), volume);
        (api.set_auto)(i as u32);
        assert_eq!((api.auto)(), (i & 1) as u32);
        assert_eq!((api.notify)(ev[0]), 0);
        assert_eq!((api.notify21)(ev[1]), BUSY);
        (api.notify7)(ev[1]);
        unsafe {
            if rust {
                dm_audio_device_changed()
            } else {
                ref_output()
            }
        }
        (api.release21)(ev[0]);
        assert_eq!((api.notify_in)(ev[2]), if i == 0 { 0 } else { BUSY });
        assert_eq!((api.notify_in21)(null_mut()), FAIL);
        for (j, &slot) in ev.iter().enumerate().skip(3) {
            assert_eq!((api.notify_in21)(slot), if j == 11 { FAIL } else { 0 });
        }
        assert_eq!((api.notify_in21)(ev[3]), BUSY);
        unsafe {
            if rust {
                dm_audio_input_device_changed()
            } else {
                ref_input()
            }
        }
        for &slot in &ev[3..] {
            (api.release_in21)(slot);
        }
    }
    SIGNALS.load(SeqCst)
}

fn run() {
    let api = services();
    let rust = RUST.load(SeqCst);
    let mut parameters = [
        48000u32, 240, 4, 1, 8, 1, 0, 0, 0, 2, 4, 0, 0, 0x38564552, 0, 0,
    ];
    let param = parameters.as_ptr().cast();
    let bytes = (api.work_size)(param);
    assert_eq!(bytes, unsafe { ref_size(param, parameters[13]) });
    assert!(bytes < SDK_BYTES);
    assert!((api.allocate)(null_mut()).is_null());
    assert_eq!((api.allocate)(event()), event());
    for counter in [&STARTS, &JOINS, &CLEARS, &ATTACHES, &PROCESSED, &WRITTEN] {
        counter.store(0, SeqCst);
    }
    let mut handle = [null_mut(); 2];
    let work = (&raw mut WORK).cast();
    assert_eq!(
        (api.open0)(handle.as_mut_ptr(), param, work, bytes - 4096),
        FAIL
    );
    FAIL_OPEN.store(true, SeqCst);
    assert_eq!(
        (api.open)(handle.as_mut_ptr(), event(), param, work, bytes),
        FAIL
    );
    FAIL_OPEN.store(false, SeqCst);
    assert!(OWNED.load(SeqCst).is_null());
    assert_eq!(STARTS.load(SeqCst), 0);
    for i in 0..ROUNDS {
        NESTED.store(i & 1 != 0, SeqCst);
        let manual = i % 3 == 0;
        MANUAL.store(manual, SeqCst);
        parameters[11..13].fill(manual.into());
        let param = parameters.as_ptr().cast();
        let n = if manual || i % 5 == 2 {
            SDK_BYTES
        } else {
            bytes
        };
        let has_event = i % 4 != 0;
        let clears = CLEARS.load(SeqCst);
        let attaches = ATTACHES.load(SeqCst);
        let delta = usize::from(!manual && has_event);
        let result = if has_event {
            (api.open)(handle.as_mut_ptr(), event(), param, work, n)
        } else {
            (api.open0)(handle.as_mut_ptr(), param, work, n)
        };
        assert_eq!(result, 0);
        assert_eq!(
            handle[0],
            if n == SDK_BYTES {
                work
            } else {
                OWNED.load(SeqCst)
            }
        );
        assert_eq!(ATTACHES.load(SeqCst), attaches + delta);
        let update = |n| (api.update)(system(), null_mut(), n, null_mut(), 0, null(), 0);
        assert_eq!(update(91), 91);
        assert_eq!(CLEARS.load(SeqCst), clears);
        assert_eq!(update(0), 0);
        assert_eq!(CLEARS.load(SeqCst), clears + delta);
        if manual {
            assert_eq!((api.sys_exec)(system()), 42);
            assert_eq!((api.impl_exec)(implementation()), 43);
        }
        (api.close)(handle[0], handle[1]);
        assert!(OWNED.load(SeqCst).is_null());
        assert_eq!(STARTS.load(SeqCst), JOINS.load(SeqCst));
    }
    MANUAL.store(false, SeqCst);
    parameters[11..13].fill(0);
    let param = parameters.as_ptr().cast();
    // SAFETY: No worker is active. Each aligned field lies within the
    // implementation and remains available until stop and close complete.
    unsafe {
        let sys = system().cast::<u8>();
        sys.add(0x48).cast::<u32>().write(1);
        sys.add(0x4c).cast::<u32>().write(1);
        sys.add(0xf8).cast::<Ptr>().write(commands());
        sys.add(0x100).cast::<usize>().write(COMMAND_BYTES);
    }
    RUNNING.store(true, SeqCst);
    let pause = if rust { dm_audren_pause } else { ref_pause };
    unsafe { pause(1) };
    assert_eq!((api.open0)(handle.as_mut_ptr(), param, work, SDK_BYTES), 0);
    thread::sleep(Duration::from_millis(2));
    assert_eq!(WRITTEN.load(SeqCst), 0);
    unsafe { pause(0) };
    for _ in 0..5000 {
        if WRITTEN.load(SeqCst) >= ROUNDS {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(WRITTEN.load(SeqCst), ROUNDS);
    unsafe {
        if rust {
            dm_audren_stop_all()
        } else {
            ref_stop()
        }
    }
    (api.close)(handle[0], handle[1]);
    assert_eq!(STARTS.load(SeqCst), JOINS.load(SeqCst));
    assert_eq!(PROCESSED.load(SeqCst), ROUNDS);
    assert!(!LOCKED.load(SeqCst));
    assert!(THREAD.lock().unwrap().is_none());
    if rust {
        assert!(NONSILENT.load(SeqCst) > 150);
    } else {
        assert_eq!(SAVED.lock().unwrap().len(), ROUNDS);
    }
    RUNNING.store(false, SeqCst);
    unsafe {
        if rust {
            dm_audren_teardown_post()
        } else {
            ref_teardown()
        }
    }
    assert_eq!((api.volume)(null()), 1.0);
    assert_eq!((api.auto)(), 0);
}

pub fn main() {
    SDK.set(std::env::args().nth(1).unwrap().parse().unwrap())
        .unwrap();
    TABLES.get_or_init(tables);
    for i in 0..4096u32 {
        let mut parameters: [u32; 11] =
            std::array::from_fn(|j| (i * 239 + j as u32 * 877) % 0x10001);
        if i % 47 == 0 {
            parameters[i as usize % 11] = u32::MAX;
        }
        parameters[8] = 0xffffff00 | (i & 1);
        let revision = 0x30564552 + ((i % 17) << 24);
        let param = parameters.as_ptr().cast();
        // The work-size API is defined for a 44-byte parameter prefix.
        unsafe {
            assert_eq!(
                ref_size(param, revision),
                dm_audren_work_size(param, revision)
            );
        }
    }
    let expected = test_devices();
    run();
    RUST.store(true, SeqCst);
    assert_eq!(test_devices(), expected);
    run();
}
