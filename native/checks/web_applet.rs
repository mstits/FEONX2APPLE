//! Exercise the linked web registration table using an inert mock viewer.
//! Both executables emit deterministic callback traces and byte-level results.
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    fs,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    time::{Duration, Instant},
};

type P = *mut c_void;
type Text = *const c_char;
#[repr(C)]
struct Entry {
    name: Text,
    handler: P,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(h: *const u8, seg: Text, sec: Text, size: *mut usize) -> *const Entry;
    fn dm_web_message(data: *const u8, n: usize);
    fn dm_web_ended(reason: u32, url: Text);
    fn dm_web_failed(why: Text);
    fn dm_web_wake_teardown();
}

fn registry() -> BTreeMap<&'static str, P> {
    let mut n = 0;
    let mut entries = BTreeMap::new();
    let mut table = BTreeMap::new();
    // SAFETY: Exactly one implementation's immutable table is linked.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut n,
        );
        assert!(!p.is_null() && p.is_aligned());
        assert_eq!(n, 14 * size_of::<Entry>());
        for e in std::slice::from_raw_parts(p, 14) {
            assert!(!e.handler.is_null() && e.alias.is_null());
            let key = CStr::from_ptr(e.name).to_str().unwrap();
            assert!(
                entries
                    .insert(key, (e.handler, CStr::from_ptr(e.reason)))
                    .is_none()
            );
        }
    }
    for line in include_str!(env!("FEO_WEB_NAMES")).lines() {
        let (id, name) = line.split_once(' ').unwrap();
        let (handler, why) = entries.remove(name).unwrap();
        println!("{name} {why:?}");
        assert!(table.insert(id, handler).is_none());
    }
    assert!(entries.is_empty());
    table
}

static GUEST: AtomicUsize = AtomicUsize::new(0);
static EVENT: AtomicUsize = AtomicUsize::new(0);
static HELD: AtomicBool = AtomicBool::new(false);
static OPEN: AtomicBool = AtomicBool::new(false);
static REFUSE: AtomicBool = AtomicBool::new(false);
static PARK: AtomicBool = AtomicBool::new(false);
static WAITING: AtomicBool = AtomicBool::new(false);

fn sp() -> usize {
    let n;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) n, options(nostack, nomem)) };
    n
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(address: usize) -> i32 {
    i32::from(GUEST.load(SeqCst).abs_diff(address) < 65536)
}

// Only the Rust implementation serializes creation of a shared SDK event.
// Keep the first bind inside the guest callback until its peer gives up
// its virtual core. The peer may resume only after the first event clear.
static PHASE: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static CONTENDER: Cell<bool> = const { Cell::new(false) };
}

fn await_phase(expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while PHASE.load(SeqCst) != expected {
        assert!(
            Instant::now() < deadline,
            "event stalled before phase {expected}"
        );
        std::thread::yield_now();
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(entering: i32) {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    assert!(CONTENDER.get());
    match entering {
        1 => assert_eq!(PHASE.swap(3, SeqCst), 2),
        0 => assert_eq!(PHASE.swap(5, SeqCst), 4),
        _ => panic!("invalid wait state"),
    }
}

#[unsafe(no_mangle)]
extern "C" fn hle_bind_system_event(event: P, auto: i32) {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    assert!(!event.is_null() && event.addr().is_multiple_of(16));
    assert_eq!(auto, 0);
    let old = EVENT.swap(event.addr(), SeqCst);
    assert!(old == 0 || old == event.addr());
    if PHASE.load(SeqCst) != 0 {
        if CONTENDER.get() {
            assert_eq!(PHASE.swap(6, SeqCst), 5);
        } else {
            assert_eq!(PHASE.swap(2, SeqCst), 1);
            await_phase(3);
        }
    }
    println!("bind");
}
#[unsafe(no_mangle)]
extern "C" fn hle_clear_system_event(event: P) {
    assert_eq!(event.addr(), EVENT.load(SeqCst));
    if PHASE.load(SeqCst) != 0 {
        let after = if CONTENDER.get() { 7 } else { 4 };
        assert_eq!(PHASE.swap(after, SeqCst), after - 1);
    }
    println!("clear");
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event(event: P) {
    assert_eq!(event.addr(), EVENT.load(SeqCst));
    println!("signal");
}
#[unsafe(no_mangle)]
extern "C" fn dm_input_hold(on: i32) {
    assert_ne!(HELD.swap(on != 0, SeqCst), on != 0);
    println!("hold {on}");
}
#[unsafe(no_mangle)]
extern "C" fn front_web_open(
    dir: Text,
    path: Text,
    cb: Text,
    hidden: i32,
    opts: *const [u32; 2],
) -> i32 {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    unsafe {
        println!(
            "open {:?} {:?} {:?} {hidden} {:?}",
            CStr::from_ptr(dir),
            CStr::from_ptr(path),
            CStr::from_ptr(cb),
            *opts
        );
    }
    if REFUSE.load(SeqCst) {
        return -1;
    }
    assert!(!OPEN.swap(true, SeqCst));
    0
}
#[unsafe(no_mangle)]
extern "C" fn front_web_show() {
    assert!(OPEN.load(SeqCst) && HELD.load(SeqCst));
    println!("show");
}
#[unsafe(no_mangle)]
extern "C" fn front_web_close() {
    println!("close {}", OPEN.swap(false, SeqCst));
}
#[unsafe(no_mangle)]
extern "C" fn front_web_send(data: *const u8, len: usize) {
    assert!(OPEN.load(SeqCst));
    if data.is_null() {
        assert_eq!(len, 0);
        println!("send null");
    } else {
        println!("send {:?}", unsafe {
            std::slice::from_raw_parts(data, len)
        });
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_is_parking() -> i32 {
    let parked = PARK.load(SeqCst);
    WAITING.store(true, SeqCst);
    parked.into()
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_check_current_thread() {
    assert!(PARK.swap(false, SeqCst));
    println!("park");
    // The guest would park here. End its synthetic session so the test returns.
    unsafe { dm_web_ended(2, null()) };
}

#[repr(align(16))]
struct Arg([u8; 8192]);

fn argument(i: usize) -> Arg {
    let mut bytes = Arg([0; 8192]);
    let mut n = 0u16;
    let mut at = 8;
    let mut put = |tag: u16, value: &[u8]| {
        bytes.0[at..at + 2].copy_from_slice(&tag.to_le_bytes());
        bytes.0[at + 2..at + 4].copy_from_slice(&(value.len() as u16).to_le_bytes());
        bytes.0[at + 8..at + 8 + value.len()].copy_from_slice(value);
        at += value.len() + 8;
        n += 1;
    };
    let path = match i % 16 {
        0 => String::from("missing.html"),
        1 => String::from("/outside"),
        2 => String::from("../outside"),
        3 => String::new(),
        4 => String::from("index.html\0ignored"),
        5 => String::from("leaf.html#chapter"),
        6 => String::from("folder"),
        7 => String::from("only.html?query"),
        8 => String::from("bad.html"),
        _ => format!("index.html?i={i}#a"),
    };
    put(6, path.as_bytes());
    put(6, b"missing.html");
    if i.is_multiple_of(3) {
        put(3, b"local:test/\0ignored");
    }
    if i.is_multiple_of(9) {
        put(3, &[b'q'; 1050]);
    }
    put(0x41, &((i % 2) as u32).to_le_bytes());
    put(0x1c, &(i as u32).wrapping_mul(0x1000101).to_le_bytes());
    if !i.is_multiple_of(7) {
        put(0x1d, &[255, 1]);
    }
    put(0x1d, &(i as u32).to_le_bytes());
    bytes.0[..2].copy_from_slice(&n.to_le_bytes());
    if i % 16 == 8 {
        bytes.0[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
    }
    bytes
}

fn main() {
    for dir in [
        "html/html-document",
        "html/html15/html-document",
        "html/folder",
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    for path in [
        "html/index.html",
        "html/html-document/index.html",
        "html/html15/html-document/leaf.html",
        "html/only.html",
        "outside",
    ] {
        fs::write(path, b"fixture").unwrap();
    }
    let table = registry();
    macro_rules! api {
        ($name:literal, $signature:ty) => {
            unsafe { std::mem::transmute::<P, $signature>(table[$name]) }
        };
    }
    let ctor = api!("h_webs_Ctor", extern "C" fn(P));
    let dtor = api!("h_webs_Dtor", extern "C" fn(P));
    let size = api!("h_webs_WorkSize", extern "C" fn() -> usize);
    let init = api!("h_webs_Init", extern "C" fn(P, P, usize));
    let fini = api!("h_webs_Fini", extern "C" fn(P));
    let start = api!("h_webs_Start", extern "C" fn(P, *mut P, *const u8) -> u32);
    let show = api!("h_webs_Appear", extern "C" fn(P) -> u32);
    let send = api!("h_webs_Send", extern "C" fn(P, *const u8, usize) -> u32);
    let recv = api!(
        "h_webs_Recv",
        extern "C" fn(P, *mut usize, *mut u8, usize) -> u32
    );
    let needs = api!("h_webs_Needs", extern "C" fn(P) -> u32);
    let req = api!("h_webs_ReqExit", extern "C" fn(P));
    let wait = api!("h_webs_Wait", extern "C" fn(P, P) -> u32);
    let sync = api!("h_web_Offline", extern "C" fn(P, *const u8) -> u32);
    let gen0 = api!("h_web_OfflineGen0", extern "C" fn(P, *const u8) -> u32);
    if std::env::args().nth(1).as_deref() == Some("--contention") {
        let missing = argument(0);
        let begin = || {
            let mut event = null_mut();
            assert_eq!(start(null_mut(), &mut event, missing.0.as_ptr()), 0);
            assert_eq!(event.addr(), EVENT.load(SeqCst));
        };
        for i in 0..400 {
            PHASE.store(1, SeqCst);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    CONTENDER.set(true);
                    await_phase(2);
                    GUEST.store(if i % 2 == 0 { sp() } else { 0 }, SeqCst);
                    begin();
                    GUEST.store(0, SeqCst);
                });
                begin();
            });
            assert_eq!(PHASE.swap(0, SeqCst), 7);
            assert_eq!(needs(null_mut()), 1);
            fini(null_mut());
            assert_eq!(needs(null_mut()), 0);
        }
        return;
    }
    let mut session = [0u64; 26];
    let s = session.as_mut_ptr().cast();
    let mut long_url = [b'a'; 4312];
    long_url[4311] = 0;
    for guarded in [false, true] {
        GUEST.store(if guarded { sp() } else { 0 }, SeqCst);
        for i in 0..256usize {
            // No other thread exists during these environment updates.
            unsafe {
                std::env::remove_var("DM_HTML");
                std::env::remove_var("DM_ROMFS");
                std::env::remove_var("DM_ROOT");
                match i % 3 {
                    0 => std::env::set_var("DM_HTML", "html"),
                    1 => std::env::set_var("DM_ROMFS", "./romfs///"),
                    _ => std::env::set_var("DM_ROOT", "."),
                }
            }
            REFUSE.store(i.is_multiple_of(11), SeqCst);
            let arg = argument(i);
            ctor(s);
            assert_eq!(size(), 0xd0);
            init(s, null_mut(), 0);
            let mut ev = null_mut();
            let begin = |e| assert_eq!(start(s, e, arg.0.as_ptr()), 0);
            begin(&mut ev);
            assert_eq!(ev.addr(), EVENT.load(SeqCst));
            if i.is_multiple_of(9) {
                begin(null_mut());
            }
            assert_eq!(needs(s), 1);
            assert_eq!(send(s, b"before\0more".as_ptr(), 11), 1);
            assert_eq!(send(s, null(), 30), 1);
            if i.is_multiple_of(5) {
                unsafe { dm_web_failed(null()) };
            }
            for j in 0..(i % 48) {
                let bytes = [i as u8, j as u8, 0, 255, b'a', b'b', b'c', b'd'];
                unsafe { dm_web_message(bytes.as_ptr(), (j * 5 + i) % 9) };
            }
            if i.is_multiple_of(2) || i % 3 == 1 {
                assert_eq!(show(s), 1);
            }
            assert_eq!(send(s, b"after".as_ptr(), 3), 1);
            if i.is_multiple_of(7) {
                unsafe { dm_web_failed(c"mock".as_ptr()) };
            }
            let mut received = 0usize;
            loop {
                let mut storage = [0xacu8; 16];
                let mut count = usize::MAX;
                let n = (i + received) % 13;
                let dest = if i.is_multiple_of(13) {
                    null_mut()
                } else {
                    storage.as_mut_ptr()
                };
                let out = if i.is_multiple_of(17) {
                    null_mut()
                } else {
                    &mut count
                };
                let available = recv(s, out, dest, n);
                println!("recv {available} {count} {storage:?}");
                if available == 0 {
                    break;
                }
                received += 1;
                assert!(received <= 32);
            }
            if i.is_multiple_of(4) {
                req(s);
            } else if i.is_multiple_of(5) {
                fini(s);
            } else {
                let url = if i % 7 == 1 {
                    long_url.as_ptr().cast()
                } else {
                    c"local:exit".as_ptr()
                };
                unsafe { dm_web_ended((i % 5) as u32, url) };
            }
            unsafe {
                dm_web_message(b"late".as_ptr(), 4);
                dm_web_failed(null());
            }
            if needs(s) != 0 {
                let mut result = [0xa5a5_a5a5_a5a5_a5a5u64; 516];
                assert_eq!(wait(s, result.as_mut_ptr().cast()), 0);
                println!("result {result:?}");
                assert_eq!(result[514..], [0xa5a5_a5a5_a5a5_a5a5u64; 2]);
            }
            assert_eq!(needs(s), 0);
            assert!(!HELD.load(SeqCst) && !OPEN.load(SeqCst));
            fini(s);
            dtor(s);
        }
        REFUSE.store(false, SeqCst);
        let missing = argument(0);
        assert_eq!(sync(null_mut(), missing.0.as_ptr()), 0x2a2);
        assert_eq!(gen0(null_mut(), missing.0.as_ptr()), 0x2a2);
        // Start a hidden page, park the guest during its wait and verify the
        // wake, teardown check and result dispatch cannot lose each other.
        let arg = argument(9);
        assert_eq!(start(s, null_mut(), arg.0.as_ptr()), 0);
        WAITING.store(false, SeqCst);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !WAITING.load(SeqCst) {
                    assert!(Instant::now() < deadline, "no teardown poll during wait");
                    std::thread::yield_now();
                }
                PARK.store(true, SeqCst);
                unsafe { dm_web_wake_teardown() };
            });
            assert_eq!(wait(s, null_mut()), 0);
        });
        assert!(!PARK.load(SeqCst));
        assert_eq!(needs(s), 0);
        GUEST.store(0, SeqCst);
    }
}
