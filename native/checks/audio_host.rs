//! Run both hosts through the pin's swforce ABI, entirely on mock devices.
//! The caller owns the guest window, event and descriptor storage until the
//! corresponding close, release or synchronous teardown has finished.
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::{CStr, CString, c_char, c_void},
    fs::File,
    io::{BufWriter, Write},
    os::fd::IntoRawFd,
    ptr::{self, null, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicI32, Ordering::SeqCst},
    },
    time::Duration,
};
#[path = "audio_host_capture.rs"]
mod capture;
#[path = "audio_host_hal.rs"]
mod hal;
#[path = "audio_host_play.rs"]
mod play;

type Ptr = *mut c_void;
type Const = *const c_void;
type Text = *const c_char;
const SERVICES: usize = 80;
const ROUNDS: i32 = 240;
const FAIL: u32 = 0x2a2;
const SLOT: usize = 2304;
const WINDOW: usize = 34 * SLOT;

#[repr(C, align(16))]
struct Aligned<const N: usize>([u8; N]);

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Buffer {
    next: Ptr,
    data: Ptr,
    cap: u64,
    size: u64,
    offset: u64,
}
impl Buffer {
    fn pcm(data: *mut i16, size: usize) -> Self {
        Self {
            data: data.cast(),
            cap: size as u64,
            size: size as u64,
            ..Self::default()
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Format {
    format: i32,
    channels: i32,
    rate: i32,
}

#[repr(C)]
#[derive(Debug, Default, PartialEq)]
struct Stats(i64, i64, i64);

#[repr(C)]
struct Props {
    name: [c_char; 256],
    min_ns: i64,
    word_108: u32,
    pad: u32,
}
impl Props {
    fn new() -> Self {
        Self {
            name: [0; 256],
            min_ns: 0,
            word_108: 0,
            pad: 0,
        }
    }
}
const _: () = {
    assert!(size_of::<Buffer>() == 40 && size_of::<Format>() == 12);
    assert!(size_of::<Stats>() == 24 && size_of::<Props>() == 272);
};

#[repr(C)]
struct Entry {
    name: Text,
    handler: Ptr,
    reason: Text,
    alias: Text,
}
struct Audio {
    table: &'static [Entry],
    reached: [Cell<bool>; SERVICES],
}

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const Entry;
    fn pthread_key_create(key: *mut usize, destructor: extern "C" fn(Ptr)) -> i32;
    fn pthread_setspecific(key: usize, value: Const) -> i32;
    fn pthread_mutex_lock(mutex: Ptr) -> i32;
    fn setenv(key: Text, value: Text, overwrite: i32) -> i32;
    fn unsetenv(key: Text) -> i32;
    fn close(fd: i32) -> i32;
    fn dm_audio_io_buffer_hint(frames: u32);
    fn dm_audio_stop_all();
    fn dm_audio_mute_set(on: i32);
    fn dm_audio_muted() -> i32;
    fn dm_audio_reset();
    fn dm_audio_route_changed();
    fn dm_audio_route() -> i32;
    fn dm_audio_output_channels() -> i32;
    fn dm_audio_render_calls() -> u64;
    fn dm_audio_pause(on: i32);
    fn dm_audio_suspend(on: i32);
    fn dm_pcmout_open(channels: i32) -> Ptr;
    fn dm_pcmout_open_sink() -> Ptr;
    fn dm_pcmout_start(key: Ptr);
    fn dm_pcmout_wake(key: Ptr);
    fn dm_pcmout_wait(key: Ptr, ms: i32);
    fn dm_pcmout_close(key: Ptr);
    fn dm_pcmout_append(key: Ptr, buffer: *mut Buffer) -> i32;
    fn dm_pcmout_released(key: Ptr) -> *mut Buffer;
}

impl Audio {
    fn new() -> Self {
        let mut size = 0;
        // SAFETY: Only the selected host registers this immutable Mach-O
        // section. Its entries have process lifetime and no inter-entry gaps.
        let table = unsafe {
            let p = getsectiondata(
                &raw const __dso_handle,
                c"__DATA".as_ptr(),
                c"swforce".as_ptr(),
                &mut size,
            );
            assert!(!p.is_null() && p.is_aligned());
            assert_eq!(size, size_of::<[Entry; SERVICES]>());
            std::slice::from_raw_parts(p, SERVICES)
        };
        Self {
            table,
            reached: [const { Cell::new(false) }; SERVICES],
        }
    }

    fn lookup(&self, name: &CStr, why: &CStr) -> Ptr {
        for (entry, hit) in self.table.iter().zip(&self.reached) {
            // SAFETY: Registration names and reasons are static C strings.
            unsafe {
                assert!(!entry.name.is_null());
                if CStr::from_ptr(entry.name) == name {
                    assert!(
                        !entry.reason.is_null()
                            && !entry.handler.is_null()
                            && entry.alias.is_null()
                    );
                    assert_eq!(CStr::from_ptr(entry.reason), why);
                    hit.set(true);
                    return entry.handler;
                }
            }
        }
        panic!("unregistered: {name:?}")
    }
}

// The generated input contains only the pinned declarations. A new C type
// requires an explicit ABI mapping here before either client can compile.
macro_rules! abi {
    ([void]) => { () };
    ([int]) => { i32 };
    ([unsigned]) => { u32 };
    ([Result]) => { u32 };
    ([float]) => { f32 };
    ([bool]) => { bool };
    ([size_t]) => { usize };
    ([uint32_t]) => { u32 };
    ([uint64_t]) => { u64 };
    ([int64_t]) => { i64 };
    ([char *]) => { *mut c_char };
    ([const char *]) => { Text };
    ([uint8_t *]) => { *mut u8 };
    ([const uint8_t *]) => { *const u8 };
    ([const int32_t *]) => { *const i32 };
    ([void *]) => { Ptr };
    ([const void *]) => { Const };
    ([void *const *]) => { *const Ptr };
    ([aout_buf *]) => { *mut Buffer };
    ([const aout_buf *]) => { *const Buffer };
    ([vdev_props *]) => { *mut Props };
    ([os_stats]) => { Stats };
    ([os_format]) => { Format };
    ([const os_format *]) => { *const Format };
}

macro_rules! service {
    ($label:ident,$name:literal,$why:literal,$ret:tt $(,$arg:ident:$ty:tt)*) => {
        impl Audio {
            #[allow(non_snake_case,clippy::too_many_arguments)] // Pinned HLE declarations.
            unsafe fn $label(&self,$($arg:abi!($ty)),*) -> abi!($ret) {
                type Call=unsafe extern "C" fn($(abi!($ty)),*) -> abi!($ret);
                // SAFETY: Lookup verifies the pin's name and reason for this
                // exact signature. Its entry forwards the original arguments.
                unsafe { std::mem::transmute::<Ptr,Call>(self.lookup($name,$why))($($arg),*) }
            }
        }
    };
}
include!(env!("FEO_AUDIO_CALLS"));

// Darwin TLS for dm_host_thread_join, and the no-op variadic logger. The
// fixture simulates no guest scheduler and never switches off a host stack.
core::arch::global_asm!(
    ".tbss _dm_host_work$tlv$init, 4, 2",
    ".section __DATA,__thread_vars,thread_local_variables",
    ".p2align 3",
    ".globl _dm_host_work",
    "_dm_host_work:",
    ".quad __tlv_bootstrap, 0, _dm_host_work$tlv$init",
    ".text",
    ".p2align 2",
    ".globl _dm_log",
    "_dm_log: ret",
);

// hle.h supplies the same pass-throughs on the reference side.
#[cfg(feo_audio_rust)]
core::arch::global_asm!(
    ".text",
    ".p2align 2",
    ".globl _dm_bigstack_enter",
    "_dm_bigstack_enter: br x16",
    ".globl _dm_bigstack_enter_n",
    "_dm_bigstack_enter_n: br x16",
    ".globl _dm_bigstack_caller",
    "_dm_bigstack_caller: ret",
);

#[unsafe(no_mangle)]
static mut g_is_arm32: i32 = 0;
#[unsafe(no_mangle)]
static mut g_guest32_base: *mut u8 = null_mut();

unsafe fn descriptor(offset: usize) -> Ptr {
    assert!((1..WINDOW).contains(&offset));
    unsafe {
        if g_is_arm32 != 0 {
            ptr::without_provenance_mut(offset)
        } else {
            g_guest32_base.add(offset).cast()
        }
    }
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0u32, |h, &b| h.wrapping_mul(33).wrapping_add(u32::from(b)))
}

// SAFETY: Called only on fully initialized, padding-free arrays and Props.
unsafe fn digest<T>(value: &T) -> u32 {
    checksum(unsafe { std::slice::from_raw_parts(ptr::from_ref(value).cast(), size_of::<T>()) })
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    for _ in 0..5000 {
        if condition() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(condition());
}

static MAP: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
#[unsafe(no_mangle)]
extern "C" fn objmap_get(key: Const) -> Ptr {
    MAP.lock()
        .unwrap()
        .get(&key.addr())
        .copied()
        .map_or(null_mut(), ptr::with_exposed_provenance_mut)
}
#[unsafe(no_mangle)]
extern "C" fn objmap_put(key: Const, value: Ptr) {
    assert!(!key.is_null() && !value.is_null());
    let mut map = MAP.lock().unwrap();
    assert!(map.len() < 48 && map.insert(key.addr(), value.expose_provenance()).is_none());
}
#[unsafe(no_mangle)]
extern "C" fn objmap_del(key: Const) -> Ptr {
    MAP.lock()
        .unwrap()
        .remove(&key.addr())
        .map_or(null_mut(), ptr::with_exposed_provenance_mut)
}

static WORKER: OnceLock<usize> = OnceLock::new();
static EVENT: AtomicI32 = AtomicI32::new(0);
static BINDS: AtomicI32 = AtomicI32::new(0);
static SIGNALS: AtomicI32 = AtomicI32::new(0);
static REARMED: AtomicI32 = AtomicI32::new(0);
static DESTROYS: AtomicI32 = AtomicI32::new(0);
static TEARDOWNS: AtomicI32 = AtomicI32::new(0);
static MOVES: AtomicI32 = AtomicI32::new(0);
static JOINS: AtomicI32 = AtomicI32::new(0);
fn event() -> Ptr {
    EVENT.as_ptr().cast()
}
extern "C" fn exited(_: Ptr) {
    JOINS.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_host_helper_qos(q: u32) {
    assert_eq!(q, 0x21);
    let worker = WORKER.get().unwrap();
    assert_eq!(
        unsafe { pthread_setspecific(*worker, ptr::from_ref(worker).cast()) },
        0
    );
}
#[unsafe(no_mangle)]
extern "C" fn hle_bind_system_event(ev: Ptr, ac: i32) {
    assert_eq!(ev, event());
    assert_eq!(ac, 1);
    BINDS.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn hle_destroy_system_event(ev: Ptr) {
    assert_eq!(ev, event());
    DESTROYS.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event(ev: Ptr) {
    assert_eq!(ev, event());
    SIGNALS.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_bound_system_event(ev: Ptr) -> i32 {
    assert_eq!(ev, event());
    REARMED.fetch_add(1, SeqCst);
    1
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_device_changed() {
    MOVES.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(_: i32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_host_lock(m: Ptr) {
    assert_eq!(unsafe { pthread_mutex_lock(m) }, 0);
}
#[unsafe(no_mangle)]
extern "C" fn module_of(_: Const) -> Ptr {
    null_mut()
}
// Only explicit device changes can advance the stall watchdog in this test.
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    1_000_000_000
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().unwrap();
    assert!(args.next().is_none());
    let dump = CString::new(path.as_encoded_bytes()).unwrap();
    let mut render_path = path;
    render_path.push(".renders");
    assert!(render_path.len() < 1024);
    let mut renders = BufWriter::new(File::create(render_path).unwrap());
    let api = Audio::new();
    let mut guest = Box::new(Aligned([0u8; WINDOW]));
    // SAFETY: The isolated process changes its environment only between
    // device sessions. All guest addresses refer to this live allocation.
    unsafe {
        let mut key = 0;
        assert_eq!(pthread_key_create(&mut key, exited), 0);
        WORKER.set(key).unwrap();
        g_guest32_base = guest.0.as_mut_ptr();
        assert_ne!(dm_audio_muted(), 0);
        assert_eq!(setenv(c"DM_AUDIO".as_ptr(), c"1".as_ptr(), 1), 0);
        assert_eq!(setenv(c"DM_AUDIO_DUMP".as_ptr(), dump.as_ptr(), 1), 0);
        for mode in 0..7 {
            play::active_output(&api, mode, &mut renders);
        }
        assert_eq!(close(renders.into_inner().unwrap().into_raw_fd()), 0);
        play::devices(&api);
        assert_eq!(setenv(c"DM_AUDIO".as_ptr(), c"0".as_ptr(), 1), 0);
        assert_eq!(unsetenv(c"DM_AUDIO_DUMP".as_ptr()), 0);
        dm_audio_pause(1);
        for i in 0..ROUNDS {
            capture::input_buffers(&api, i);
            capture::input_stream(&api, i);
            play::output_buffers(&api, i);
            play::output_stream(&api, i);
        }
        dm_audio_stop_all();
        for i in 0..ROUNDS {
            play::reset_queues(&api, i);
        }
        g_guest32_base = null_mut();
    }
    assert!(api.reached.iter().all(Cell::get));
    assert!(MAP.lock().unwrap().is_empty());
    println!(
        "events {} {} {} {}",
        BINDS.load(SeqCst),
        REARMED.load(SeqCst),
        DESTROYS.load(SeqCst),
        TEARDOWNS.load(SeqCst)
    );
}
