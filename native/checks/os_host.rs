//! Compare the pinned C and Rust OS implementations with a virtual Mach clock
//! and synthetic guest pointers. The shell runner compares both traces.
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::null_mut,
    sync::atomic::{
        AtomicBool, AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    },
};

type Ptr = *mut c_void;
type Text = *const c_char;
type Allocate = extern "C" fn(Ptr, usize) -> Ptr;
type Lookup = extern "C" fn(Text) -> Text;
type Random = extern "C" fn(*mut u8, usize) -> i32;
type Generate = extern "C" fn(*mut u8, usize);

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(header: *const u8, seg: Text, sec: Text, size: *mut usize) -> *const u8;
    safe fn alarm(seconds: u32) -> u32;
    fn objmap_get(key: Ptr) -> Ptr;
    fn objmap_put(key: Ptr, value: Ptr);
    fn objmap_del(key: Ptr) -> Ptr;
    safe fn now_ns() -> u64;
    safe fn guest_ns() -> u64;
    safe fn guest_ns_at_host_time(ns: u64) -> u64;
    safe fn guest_ticks() -> u64;
    safe fn guest_clock_freeze(on: i32);
    safe fn guest_clock_freeze_for(reason: i32, on: i32);
    safe fn guest_clock_frozen() -> i32;
    safe fn guest_clock_pinned() -> i32;
    safe fn guest_clock_wait();
    safe fn guest_clock_read_wait();
    safe fn guest_applet_wait();
    safe fn dm_guest_clock_wake_teardown();
    safe fn dm_detclock_enabled() -> i32;
    safe fn dm_guest_frame() -> u64;
    safe fn dm_guest_frame_tick();
    safe fn dm_entropy64() -> u64;
    safe fn test_host_work(work: i32);
    safe fn test_reads() -> u64;
    fn test_tick(index: u32) -> u64;
}

struct Services {
    allocate: Allocate,
    lookup: Lookup,
    random: Random,
    generate: Generate,
}

fn services() -> Services {
    #[repr(C)]
    struct Import {
        name: Text,
        handler: Ptr,
    }
    #[repr(C)]
    struct Forced {
        import: Import,
        reason: Text,
        alias: Text,
    }
    unsafe fn section<T>(name: &CStr) -> &'static T {
        let mut size = 0;
        let ptr = unsafe {
            getsectiondata(
                &raw const __dso_handle,
                c"__DATA".as_ptr(),
                name.as_ptr(),
                &mut size,
            )
            .cast::<T>()
        };
        assert!(ptr.is_aligned() && !ptr.is_null());
        assert_eq!(size, size_of::<T>());
        unsafe { &*ptr }
    }
    // SAFETY: The harness links only this unit's registration sections.
    // Each handler is selected by its exact name and signature from hle_os.c.
    unsafe {
        let entries = section::<[Forced; 3]>(c"swforce");
        for row in entries {
            assert!(!row.import.name.is_null() && !row.reason.is_null());
            assert!(row.alias.is_null() && !row.import.handler.is_null());
        }
        let find = |name: &CStr| {
            let row = entries
                .iter()
                .find(|r| CStr::from_ptr(r.import.name) == name)
                .unwrap();
            println!("{name:?} {:?}", CStr::from_ptr(row.reason));
            row.import.handler
        };
        let random = section::<Import>(c"swhle");
        assert!(!random.name.is_null() && !random.handler.is_null());
        assert_eq!(CStr::from_ptr(random.name), c"getentropy");
        Services {
            allocate: std::mem::transmute::<Ptr, Allocate>(find(
                c"_ZN2nn3mem17StandardAllocator8AllocateEm",
            )),
            lookup: std::mem::transmute::<Ptr, Lookup>(find(c"getenv")),
            random: std::mem::transmute::<Ptr, Random>(random.handler),
            generate: std::mem::transmute::<Ptr, Generate>(find(
                c"_ZN2nn6crypto36GenerateCryptographicallyRandomBytesEPvm",
            )),
        }
    }
}

// The first SDK module has only the unaligned allocator. Both symbols
// should be resolved just once, even across repeated threshold crossings.
static SDK: [u8; 2] = [1, 2];
static LOOKUPS: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sdk_modules(out: *mut Ptr, max: i32) -> i32 {
    assert!(max >= 2);
    unsafe {
        out.cast::<[Ptr; 2]>().write(
            SDK.each_ref()
                .map(|x| std::ptr::from_ref(x).cast_mut().cast()),
        )
    };
    2
}
#[unsafe(no_mangle)]
unsafe extern "C" fn module_sym(module: Ptr, name: Text) -> Ptr {
    LOOKUPS.fetch_add(1, Relaxed);
    let idx = module.addr() - SDK.as_ptr().addr();
    match (unsafe { CStr::from_ptr(name) }, idx) {
        (n, 0) if n == c"_ZN2nn3mem17StandardAllocator8AllocateEm" => plain as Ptr,
        (n, 0) if n == c"_ZN2nn3mem17StandardAllocator8AllocateEmm" => null_mut(),
        (n, 1) if n == c"_ZN2nn3mem17StandardAllocator8AllocateEmm" => aligned as Ptr,
        _ => panic!("unexpected SDK lookup"),
    }
}
extern "C" fn plain(this: Ptr, size: usize) -> Ptr {
    assert_eq!(dm_guest_as_contains(stack_pointer()), 1);
    assert!(size < 65536);
    this.wrapping_byte_add(size)
}
extern "C" fn aligned(this: Ptr, size: usize, align: usize) -> Ptr {
    assert_eq!(dm_guest_as_contains(stack_pointer()), 1);
    assert!(size >= 65536);
    assert_eq!(align, 65536);
    this.wrapping_byte_add(size)
}

#[unsafe(no_mangle)]
static mut g_is_arm32: i32 = 0;
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: Text) -> Ptr {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"getenv");
    fallback as Ptr
}
extern "C" fn fallback(_: Text) -> Text {
    assert_eq!(dm_guest_as_contains(stack_pointer()), 0);
    c"fallback".as_ptr()
}
fn stack_pointer() -> usize {
    let sp;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack)) };
    sp
}
static ANCHOR: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(ANCHOR.load(Relaxed)) < 65_536)
}

fn environment(lookup: Lookup, profile: bool) {
    let value = |key: &CStr| {
        let ptr = lookup(key.as_ptr());
        assert!(!ptr.is_null());
        unsafe { CStr::from_ptr(ptr) }.to_str().unwrap()
    };
    assert_eq!(
        value(c"SOURCE"),
        if profile { "profile" } else { "override" }
    );
    assert_eq!(value(c"A"), "1");
    assert_eq!(value(c"EMPTY"), "");
    assert_eq!(value(c"MORE"), "a=b");
    assert_eq!(value(c"PREFIX"), "short");
    assert_eq!(value(c"PREFIX_PLUS"), "long");
    assert_eq!(value(c"PRE"), "fallback");
    assert_eq!(value(c""), "fallback");
    assert_eq!(value(c"bad"), "fallback");
    // No guest fallback for arm32. This flag changes only on the main thread.
    unsafe { g_is_arm32 = 1 };
    assert!(lookup(c"unknown".as_ptr()).is_null());
    assert_eq!(value(c"A"), "1");
    unsafe { g_is_arm32 = 0 };
    for i in 0..256 {
        let key = CString::new(format!("K{i}")).unwrap();
        if profile {
            assert_eq!(value(&key), "fallback");
        } else {
            assert_eq!(value(&key), format!("v{}", 17 * i));
        }
    }
}

fn libc(s: Services, deterministic: bool, profile: bool) {
    ANCHOR.store(stack_pointer(), Relaxed);
    environment(s.lookup, profile);
    for i in 0..256usize {
        let this = (0x1000 + i * 32) as Ptr;
        let size = match i {
            0 => 0,
            1 => usize::MAX,
            _ if i % 2 == 0 => 65_536 + i / 2 - 64,
            _ => i * 4_093,
        };
        assert_eq!((s.allocate)(this, size), this.wrapping_byte_add(size));
        // The two guest calls and the SVC use one deterministic stream.
        let mut bytes = [0xa5; 258];
        let start = bytes.as_mut_ptr().wrapping_add(1);
        if i % 2 == 0 {
            assert_eq!((s.random)(start, i), 0);
        } else {
            (s.generate)(start, i);
        }
        assert_eq!(bytes[0], 0xa5);
        assert!(bytes[i + 1..].iter().all(|&b| b == 0xa5));
        let entropy = dm_entropy64();
        if deterministic {
            println!("{entropy:x} {:x?}", &bytes[1..=i]);
        }
    }
    assert_eq!(LOOKUPS.load(Relaxed), 3);
    ANCHOR.store(0, Relaxed);
}

fn collisions() {
    // Select seven adjacent home slots spanning the end of the table.
    // Revisit surviving keys after every deletion, including replacements
    // behind a hole, where tombstones once introduced duplicate entries.
    const N: usize = 96;
    const MASK: usize = (1 << 18) - 1;
    let mut keys = Vec::with_capacity(N);
    for addr in (16usize..).step_by(16) {
        let hash = (addr ^ (addr >> 29)).wrapping_mul(0xbf58476d1ce4e5b9);
        if ((hash >> 40) + 4) & MASK < 7 {
            keys.push(addr as Ptr);
            if keys.len() == N {
                break;
            }
        }
    }
    let mut slots = [null_mut(); N];
    // SAFETY: The table only stores and compares these opaque pointer values.
    unsafe {
        for i in 0..256usize {
            for step in 0..N {
                let j = (i + step * 37) % N;
                slots[j] = (1 + i * N + j) as Ptr;
                objmap_put(keys[j], slots[j]);
            }
            for step in 0..N {
                let j = (i * 3 + step * 17) % N;
                assert_eq!(objmap_del(keys[j]), slots[j]);
                slots[j] = null_mut();
                let k = (j + 17) % N;
                if !slots[k].is_null() {
                    slots[k] = (i + step + 1) as Ptr;
                    objmap_put(keys[k], slots[k]);
                }
                assert!(objmap_del(keys[j]).is_null());
                for (&key, &expected) in keys.iter().zip(&slots) {
                    assert_eq!(objmap_get(key), expected);
                }
            }
        }
    }
}

static TIMEBASE: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);
static OUNCE: AtomicBool = AtomicBool::new(false);
static PRESENTS: AtomicU64 = AtomicU64::new(0);
static WATCH: AtomicU64 = AtomicU64::new(0);
static PARKING: AtomicBool = AtomicBool::new(false);
static PARKED: AtomicUsize = AtomicUsize::new(0);
static WAITING: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
unsafe extern "C" fn test_mach_timebase_info(out: *mut [u32; 2]) -> i32 {
    let pair = TIMEBASE.load(Relaxed);
    unsafe { out.write([(pair >> 32) as u32, pair as u32]) };
    0
}
#[unsafe(no_mangle)]
extern "C" fn test_mach_absolute_time() -> u64 {
    TICKS.load(Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_ounce() -> i32 {
    i32::from(OUNCE.load(Relaxed))
}
#[unsafe(no_mangle)]
extern "C" fn crash_watch_frame() {
    assert_eq!(WATCH.fetch_add(1, Relaxed), dm_guest_frame());
}
#[unsafe(no_mangle)]
extern "C" fn dm_cheats_present() {
    assert_eq!(PRESENTS.fetch_add(1, Relaxed) + 1, dm_guest_frame());
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_is_parking() -> i32 {
    i32::from(PARKING.load(Acquire))
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_check_current_thread() {
    assert!(PARKING.load(Acquire));
    PARKED.fetch_add(1, Relaxed);
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(entering: i32) {
    assert_ne!(WAITING.swap(entering != 0, Release), entering != 0);
}

fn clocks(numer: u64, denom: u64, step: u64) {
    TIMEBASE.store(numer << 32 | denom, Relaxed);
    for t in [0, 1, 2, 3, u64::MAX / 125, u64::MAX / 125 + 1, u64::MAX] {
        TICKS.store(t, Relaxed);
        assert_eq!(now_ns(), t.wrapping_mul(numer) / denom.max(1));
    }
    let mut ticks = 1_000_000_000;
    let mut history = [0u64; 4];
    for i in 0..256u64 {
        ticks += i * 137 + 101;
        TICKS.store(ticks, Relaxed);
        let before = guest_ns();
        let reason = (i % 7) as i32;
        guest_clock_freeze(1);
        guest_clock_freeze_for(reason, 1);
        ticks += i * 931 + 1;
        TICKS.store(ticks, Relaxed);
        guest_clock_freeze(i32::from(reason == 0));
        assert_eq!(guest_clock_frozen(), 1);
        assert_eq!(guest_clock_pinned(), 1);
        assert_eq!(guest_ns(), before);
        assert_eq!(guest_ns_at_host_time(0), before);
        dm_guest_frame_tick();
        assert_eq!(guest_ns(), before);
        guest_clock_freeze_for(reason, 0);
        assert_eq!(guest_clock_frozen(), 0);
        assert_eq!(guest_ns(), before);
        dm_guest_frame_tick();
        let ns = before + step;
        assert_eq!(guest_ns(), ns);
        assert_eq!(guest_ns_at_host_time(now_ns()), ns);
        assert_eq!(guest_ns_at_host_time(0), if step > 0 { ns } else { 0 });
        assert_eq!(guest_clock_pinned(), i32::from(step > 0));
        assert_eq!(dm_detclock_enabled(), i32::from(step > 0));
        assert_eq!(dm_guest_frame(), 2 * (i + 1));

        OUNCE.store(i % 2 == 1, Relaxed);
        guest_clock_read_wait();
        let system = if i % 2 == 1 { ns / 32 } else { ns * 12 / 625 };
        assert_eq!(guest_ticks(), system);
        assert_eq!(test_reads(), i + 1);
        history[(i as usize + 1) % 4] = system;
        for (j, expected) in history.iter().enumerate() {
            assert_eq!(unsafe { test_tick(j as u32) }, *expected);
        }
        println!("{before} {} {ns} {system}", now_ns());
    }
    assert_eq!(WATCH.load(Relaxed), 512);
    assert_eq!(PRESENTS.load(Relaxed), 512);
}

fn waiters() {
    let mut expected_parks = 0;
    for i in 0..256 {
        let applet = if i % 3 == 0 { 6 } else { 5 };
        let teardown = i % 5 == 0;
        guest_clock_freeze_for(1, 1);
        guest_clock_freeze_for(6, 1);
        // Host graphics work must still drain when suspended or unfocused.
        test_host_work(1);
        guest_clock_wait();
        guest_applet_wait();
        test_host_work(0);
        guest_clock_freeze_for(applet, 1);
        let worker = std::thread::spawn(move || {
            assert_eq!(test_reads(), 0);
            assert_eq!(unsafe { test_tick(1) }, 0);
            // A host waiter may pass through focus loss, but not an applet.
            test_host_work(i32::from(applet == 5));
            guest_applet_wait();
            guest_clock_read_wait();
            assert_eq!(test_reads(), 1);
            assert_eq!(unsafe { test_tick(1) }, 0);
            assert_eq!(guest_ticks(), unsafe { test_tick(1) });
        });
        // The callback provides a handshake without any scheduling sleeps.
        while !WAITING.load(Acquire) {
            std::thread::yield_now();
        }
        if teardown {
            // Both the applet waiter and the following counter read park.
            expected_parks += 2;
            PARKING.store(true, Release);
            dm_guest_clock_wake_teardown();
        } else {
            guest_clock_freeze_for(applet, 0);
            guest_clock_freeze_for(6, 0);
            guest_clock_freeze_for(1, 0);
        }
        worker.join().unwrap();
        PARKING.store(false, Release);
        assert!(!WAITING.load(Acquire));
        assert_eq!(guest_clock_frozen(), 0);
        assert_eq!(test_reads(), 256);
    }
    assert_eq!(PARKED.load(Relaxed), expected_parks);
}

fn main() {
    alarm(30);
    let mode = std::env::args().nth(1).unwrap();
    let (numer, denom, step) = match mode.as_str() {
        "apple" => (125, 3, 16_666_667),
        "identity" => (1, 1, 0x400),
        "ratio" => (37, 9, 0),
        "zero" => (19, 0, 0),
        _ => panic!("unknown mode"),
    };
    libc(services(), step != 0, mode == "apple");
    collisions();
    clocks(numer, denom, step);
    waiters();
}
