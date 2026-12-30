//! Check both Mach-O service tables through the real guarded stack switch.
//! The network-mode flag is a local stub. No connections or accounts are used.
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

type P = *mut c_void;
type Text = *const c_char;
const OK: u32 = 0;
const FAIL: u32 = 0x2a2;
#[repr(C)]
struct Entry {
    name: Text,
    handler: P,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        len: *mut usize,
    ) -> *const Entry;
}

fn services() -> BTreeMap<&'static str, P> {
    let mut size = 0;
    let mut names = BTreeMap::new();
    let mut handlers = BTreeMap::new();
    // SAFETY: each binary links only this unit's immutable arm64 entries.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        );
        assert!(p.is_aligned() && !p.is_null());
        assert_eq!(size_of::<Entry>(), 32);
        assert_eq!(size, 51 * size_of::<Entry>());
        for entry in std::slice::from_raw_parts(p, 51) {
            assert!(entry.alias.is_null() && !entry.handler.is_null());
            assert!(!entry.name.is_null() && !entry.reason.is_null());
            let name = CStr::from_ptr(entry.name).to_str().unwrap();
            let reason = CStr::from_ptr(entry.reason);
            assert!(names.insert(name, (entry.handler, reason)).is_none());
        }
        for line in include_str!(env!("FEO_FRIENDS_NAMES")).lines() {
            let (id, name) = line.split_once(' ').unwrap();
            let (handler, reason) = names.remove(name).unwrap();
            assert!(handlers.insert(id, handler).is_none());
            println!("{name} {reason:?}");
        }
    }
    assert!(names.is_empty());
    handlers
}

thread_local! {
    static STACK: Cell<usize> = const { Cell::new(0) };
    static ENTRIES: Cell<usize> = const { Cell::new(0) };
    static NETWORK: Cell<bool> = const { Cell::new(false) };
    static SIGNAL: Cell<P> = const { Cell::new(null_mut()) };
    static BOUND: Cell<P> = const { Cell::new(null_mut()) };
    static WAITING: Cell<bool> = const { Cell::new(false) };
}

// Only the Rust service serializes event creation. During the contention
// check, hold the first constructor open until the scheduler sees its peer
// leave the runnable set. The peer must resume before its own SDK callback.
static PHASE: AtomicUsize = AtomicUsize::new(0);
fn wait_for(phase: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while PHASE.load(SeqCst) != phase {
        assert!(
            Instant::now() < deadline,
            "event stalled before phase {phase}"
        );
        std::thread::yield_now();
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(entering: i32) {
    assert!(!guest(sp()));
    match entering {
        1 => {
            assert!(!WAITING.replace(true));
            assert_eq!(PHASE.swap(3, SeqCst), 2);
        }
        0 => {
            assert!(WAITING.replace(false));
            assert_eq!(PHASE.swap(5, SeqCst), 4);
        }
        _ => panic!("invalid wait state"),
    }
}

fn sp() -> usize {
    let addr: usize;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) addr, options(nostack, nomem)) };
    addr
}
fn guest(addr: usize) -> bool {
    STACK.get() != 0 && STACK.get().abs_diff(addr) < 65_536
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    ENTRIES.set(ENTRIES.get() + 1);
    assert_eq!(guest(addr), STACK.get() != 0);
    i32::from(guest(addr))
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_enabled() -> i32 {
    assert!(!guest(sp()));
    i32::from(NETWORK.get())
}
#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event(ev: P) {
    assert!(!guest(sp()));
    assert!(SIGNAL.replace(ev).is_null());
}
#[unsafe(no_mangle)]
extern "C" fn hle_bind_system_event(ev: P, auto: i32) {
    assert!(!guest(sp()));
    assert_eq!(auto, 0);
    assert!(BOUND.replace(ev).is_null());
    assert!(!ev.is_null() && ev.addr().is_multiple_of(16));
    assert!(!WAITING.get());
    match PHASE.load(SeqCst) {
        0 => {}
        1 => {
            PHASE.store(2, SeqCst);
            wait_for(3);
            PHASE.store(4, SeqCst);
        }
        5 => PHASE.store(6, SeqCst),
        other => panic!("event constructor overlapped at phase {other}"),
    }
}

fn contention(get: impl Fn() -> P + Sync, expected: P) {
    let expected = expected.addr();
    let call = || {
        let event = get();
        assert_eq!(event.addr(), expected);
        assert_eq!(BOUND.replace(null_mut()), event);
        assert!(!WAITING.get());
    };
    for i in 0..200 {
        PHASE.store(1, SeqCst);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                STACK.set(if i % 2 == 0 { sp() } else { 0 });
                wait_for(2);
                call();
            });
            STACK.set(if i % 2 == 0 { 0 } else { sp() });
            call();
        });
        assert_eq!(PHASE.swap(0, SeqCst), 6);
    }
}

type Key = unsafe extern "C" fn(P, P, i32) -> u32;

// Every worker visits the same eight user slots in a different order. Both
// implementations use random per-run UUIDs, so compare identities by slot.
fn users(key: Key) -> [[u8; 16]; 8] {
    let gate = Barrier::new(8);
    std::thread::scope(|s| {
        let mut jobs = vec![];
        for start in 0..8 {
            let gate = &gate;
            jobs.push(s.spawn(move || {
                NETWORK.set(true);
                let mut ids = [[0u8; 16]; 8];
                gate.wait();
                for i in 0..256 {
                    let j = (start + i) % 8;
                    let mut uid = [0u8; 16];
                    uid[15] = j as u8;
                    let mut buf = [0u8; 64];
                    assert_eq!(
                        unsafe { key(buf.as_mut_ptr().cast(), uid.as_mut_ptr().cast(), 0) },
                        OK
                    );
                    if i < 8 {
                        ids[j].copy_from_slice(&buf[16..32]);
                    }
                    assert_eq!(buf[16..32], ids[j]);
                }
                ids
            }));
        }
        let expected = jobs.pop().unwrap().join().unwrap();
        assert_eq!(expected.iter().collect::<BTreeSet<_>>().len(), 8);
        for job in jobs {
            assert_eq!(job.join().unwrap(), expected);
        }
        expected
    })
}

fn main() {
    let table = services();
    let mut tested = BTreeSet::new();
    // SAFETY: typed by the matching h_fr_* signatures in hle_friends.c.
    macro_rules! get {
        ($name:expr, ($($arg:ty),*) $(-> $res:ty)?) => {{
            let id = $name;
            tested.insert(id);
            std::mem::transmute::<P, unsafe extern "C" fn($($arg),*) $(-> $res)?>(table[id])
        }};
    }
    let key = unsafe { get!("GetPHKey", (P, P, i32) -> u32) };
    let anon = unsafe { get!("GetPHKeyNoUid", (P, i32) -> u32) };
    let ids = users(key);
    let mut anonymous = [0u8; 64];
    NETWORK.set(true);
    assert_eq!(unsafe { anon(anonymous.as_mut_ptr().cast(), 0) }, OK);
    assert!(ids.iter().all(|id| *id != anonymous[16..32]));
    let mut events = [null_mut(); 2];

    for i in 0..512usize {
        let j = i / 2;
        let local = [0, 1, 0x100, 0x101, -1, -256, 0xff, i32::MIN][j % 8];
        let n = (j as i32).wrapping_mul(0x1734_91ef);
        let size = usize::MAX.wrapping_mul(j);
        let online = !j.is_multiple_of(3);
        NETWORK.set(online);
        STACK.set(if i % 2 == 0 { 0 } else { sp() });
        ENTRIES.set(0);
        let sentry = (j as u8).wrapping_mul(23) | 1;
        let mut obj = [sentry; 512];
        let mut buf = [sentry; 512];
        let a = obj.as_mut_ptr().cast();
        let b = buf.as_mut_ptr().cast();
        let mut uid = [0u8; 16];
        let slot = j % 10;
        uid[15] = slot as u8;
        let initial_uid = uid;
        let u = if slot == 9 {
            null_mut()
        } else {
            uid.as_mut_ptr().cast()
        };
        let absent = j.is_multiple_of(7);
        let mut count = [n; 3];

        let mut flag = [sentry; 3];

        let mut sz = size;
        let minus = n.wrapping_neg();
        // Invoke each registration once. Sentries surround every output.
        unsafe {
            get!("Initialize", ())();
            for name in ["AcCtor", "AcDtor", "NqCtor", "NqDtor", "NqFini"] {
                get!(name, (P))(a);
            }
            for name in [
                "AcCancel",
                "NqInitNoUid",
                "NqClear",
                "UpInitNoUid",
                "UpCommit",
            ] {
                assert_eq!(get!(name, (P) -> u32)(a), OK);
            }
            for name in [
                "AcResult",
                "ListEnsureNoUid",
                "BlockedEnsureNoUid",
                "FriendUpdate",
                "ShowList",
                "ShowBlocked",
                "ShowRecv",
                "StartFaced",
                "ShowSend",
                "OpenSession",
                "CloseSession",
            ] {
                assert_eq!(get!(name, (P) -> u32)(a), FAIL);
            }
            for name in ["OpenSessionNoUid", "CloseSessionNoUid"] {
                assert_eq!(get!(name, () -> u32)(), FAIL);
            }
            for name in ["NqInit", "UpInit"] {
                assert_eq!(get!(name, (P, P) -> u32)(a, u), OK);
            }
            assert_eq!(get!("UpDesc", (P, Text) -> u32)(a, c"offline".as_ptr()), OK);
            assert_eq!(get!("BlockedEnsure", (P, P) -> u32)(a, u), FAIL);
            assert_eq!(get!("NqPop", (P, P) -> u32)(a, b), FAIL);
            assert_eq!(get!("AcGetEv", (P, P) -> u32)(a, b), OK);
            assert_eq!(SIGNAL.replace(null_mut()), b);
            for (index, id) in ["NqGetEv", "InvEv"].into_iter().enumerate() {
                let ev = if index == 0 {
                    get!(id, (P) -> P)(a)
                } else {
                    get!(id, () -> P)()
                };
                assert_eq!(BOUND.replace(null_mut()), ev);
                if i == 0 {
                    events[index] = ev;
                }
                assert_eq!(events[index], ev);
            }
            assert_ne!(events[0], events[1]);
            assert_eq!(
                get!("InvPop", (P, *mut usize, P, usize) -> i32)(u, &mut sz, b, size),
                0
            );
            assert_eq!(sz, size);
            assert_eq!(
                get!("StartInv", (P, i32, P, P, usize) -> u32)(u, n, a, b, size),
                FAIL
            );
            assert_eq!(
                get!("SendInv", (P, P, i32, P, P, usize) -> u32)(u, a, n, b, b, size),
                FAIL
            );
            for name in ["ShowDetail", "StartSend"] {
                assert_eq!(get!(name, (P, P, P, P) -> u32)(u, a, b, b), FAIL);
            }
            assert_eq!(
                get!("GetProfileList", (P, P, P, P, i32) -> u32)(a, b, u, b, n),
                FAIL
            );
            assert_eq!(
                get!("GetProfileListNoUid", (P, P, P, i32) -> u32)(a, b, b, n),
                FAIL
            );
            assert_eq!(
                get!("UpdateFriendInfo", (P, P, P, i32) -> u32)(a, u, b, n),
                FAIL
            );
            assert_eq!(
                get!("UpdateFriendInfoNoUid", (P, P, i32) -> u32)(a, b, n),
                FAIL
            );
            for name in ["GetFriendList", "GetBlocked4", "GetBlocked"] {
                count[1] = 77;
                let cp = if absent {
                    null_mut()
                } else {
                    &raw mut count[1]
                };
                let code = match name {
                    "GetFriendList" => {
                        get!(name, (*mut i32, P, i32, i32, P) -> u32)(cp, b, n, minus, a)
                    }
                    "GetBlocked4" => get!(name, (*mut i32, P, i32, i32) -> u32)(cp, b, n, minus),
                    _ => get!(name, (*mut i32, P, P, i32, i32) -> u32)(cp, b, u, n, minus),
                };
                assert_eq!(code, if name == "GetBlocked" { FAIL } else { OK });
                assert_eq!(count, [n, if absent { 77 } else { 0 }, n]);
            }
            for name in [
                "ListAvailNoUid",
                "BlockedAvailNoUid",
                "BlockedAvail",
                "ProfileImageUrl",
            ] {
                flag[1] = sentry;
                let fp = if absent { null_mut() } else { &raw mut flag[1] };
                let code = match name {
                    "BlockedAvail" => get!(name, (*mut u8, P) -> u32)(fp, u),
                    "ProfileImageUrl" => get!(name, (P, *mut u8, i32) -> u32)(a, fp, n),
                    _ => get!(name, (*mut u8) -> u32)(fp),
                };
                assert_eq!(code, OK);
                assert_eq!(flag, [sentry, if absent { sentry } else { 0 }, sentry]);
            }
            assert_eq!(
                get!("AddPlayHistory", (P, P, P) -> u32)(b, a, b),
                if online { OK } else { FAIL }
            );
            for first in [true, false] {
                let mut out = [sentry; 66];
                let p = if absent {
                    null_mut()
                } else {
                    out.as_mut_ptr().add(1).cast()
                };
                // Read the Uid before writing a possibly overlapping record.
                let overlap = first && !absent && online && slot < 8 && j.is_multiple_of(2);
                let user = if overlap {
                    out[1..17].copy_from_slice(&initial_uid);
                    p
                } else {
                    u
                };
                let result = if first {
                    key(p, user, local)
                } else {
                    anon(p, local)
                };
                if online && !absent {
                    assert_eq!(result, OK);
                    let expected = if first && slot < 8 {
                        &ids[slot][..]
                    } else {
                        &anonymous[16..32]
                    };
                    assert!(out[3] <= 7);
                    let mut bytes = [0u8; 66];
                    bytes[0] = sentry;
                    bytes[65] = sentry;
                    bytes[1..6].copy_from_slice(&[1, 1, out[3], 0, u8::from(local as u8 != 0)]);
                    bytes[17..33].copy_from_slice(expected);
                    assert_eq!(out, bytes);
                } else {
                    assert_eq!(result, FAIL);
                    assert_eq!(out, [sentry; 66]);
                }
            }
        }
        assert_eq!(ENTRIES.get(), 51);
        assert_eq!(tested.len(), 51);
        assert_eq!(obj, [sentry; 512]);
        assert_eq!(buf, [sentry; 512]);
        assert_eq!(uid, initial_uid);
    }
    if std::env::args().nth(1).as_deref() == Some("rust") {
        let notify = unsafe { get!("NqGetEv", (P) -> P) };
        let invite = unsafe { get!("InvEv", () -> P) };
        contention(|| unsafe { notify(null_mut()) }, events[0]);
        contention(|| unsafe { invite() }, events[1]);
    }
}
