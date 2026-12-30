//! Compare callback arguments, entire reply buffers and session lifetimes.
//! The C oracle and Rust dispatcher each run in a separate process.
#[cfg(sf_native)]
#[path = "../force.rs"]
mod force;
#[allow(dead_code)]
#[path = "../service.rs"]
mod service;
#[cfg(sf_native)]
#[path = "../sf_host.rs"]
mod sf_host;

use service::{Answer, Request, sf_session};
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    io::Write,
    ptr::null_mut,
    sync::{
        Barrier,
        atomic::{AtomicI32, AtomicU32, Ordering::Relaxed},
    },
};

type Text = *const c_char;
type Callback = unsafe extern "C" fn(*mut c_void);
#[repr(C)]
struct Entry {
    name: Text,
    handler: *const c_void,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const u8;
    static mut g_is_arm32: i32;
    static mut g_guest32_base: *mut u8;
    fn sf_session_lifecycle(
        name: Text,
        answer: Answer,
        ctx: *mut c_void,
        close: Callback,
        stop: Callback,
        teardown: Callback,
    ) -> u32;
    fn sf_send_sync_request(h: u32, message: *mut u32, size: u64) -> u32;
    fn dm_sf_stop_all();
    fn dm_sf_teardown();
}

type SendRequest = unsafe extern "C" fn(u32, *mut u32, u64) -> u32;
type Close = unsafe extern "C" fn(u32);
const INVALID: u32 = 0xe401;
const SFCI: u32 = 0x49434653;
const SFCO: u32 = 0x4f434653;

fn handlers(names: &str) -> BTreeMap<String, *const c_void> {
    let mut entries = BTreeMap::new();
    let mut size = 0;
    // SAFETY: The fixture links just the dispatcher into swforce.
    unsafe {
        let table = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        )
        .cast::<Entry>();
        assert!(!table.is_null() && table.is_aligned());
        assert_eq!(size, size_of::<[Entry; 13]>());
        for row in std::slice::from_raw_parts(table, 13) {
            assert!(!row.handler.is_null() && row.alias.is_null());
            let name = CStr::from_ptr(row.name).to_str().unwrap();
            let reason = CStr::from_ptr(row.reason);
            assert!(entries.insert(name, (row.handler, reason)).is_none());
        }
    }
    let mut functions = BTreeMap::new();
    for row in std::fs::read_to_string(names).unwrap().lines() {
        let (key, name) = row.split_once(' ').unwrap();
        let (handler, reason) = entries.remove(name).expect("unregistered HLE");
        println!("{name} {reason:?}");
        assert!(functions.insert(key.to_owned(), handler).is_none());
    }
    assert!(entries.is_empty());
    functions
}

static SDK: AtomicI32 = AtomicI32::new(16);
static EVENTS: AtomicU32 = AtomicU32::new(0x1000);
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_major() -> i32 {
    SDK.load(Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn hle_new_event(write: *mut u32) -> u32 {
    assert!(write.is_null());
    EVENTS.fetch_add(1, Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr & 0xff == 1)
}
#[unsafe(no_mangle)]
extern "C" fn module_of(addr: *const c_void) -> *mut c_void {
    if addr.addr() & 0xff == 2 {
        std::ptr::dangling_mut()
    } else {
        null_mut()
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_resolve_36(a: u64, n: u64) -> u64 {
    println!("restore {a} {n}");
    a | (7 << 36)
}

// No descriptor address is dereferenced. Normalize ARM32 host addresses to
// offsets from the test allocation so ASLR cannot affect the comparison.
#[unsafe(no_mangle)]
unsafe extern "C" fn check_answer(request: *mut Request) -> u32 {
    let q = unsafe { &mut *request };
    let data = unsafe { std::slice::from_raw_parts(q.input, q.in_len) };
    println!(
        "{} {} {:?} {} {:?} {} {:?} {} {} {}",
        q.cmd, q.object, data, q.ncopy, q.copy, q.nmove, q.moved, q.nx, q.na, q.nb
    );
    for buf in q.x.iter().chain(&q.a).chain(&q.b) {
        let offset = if buf.p.is_null() || unsafe { g_is_arm32 } == 0 {
            buf.p.addr()
        } else {
            buf.p.addr() - unsafe { g_guest32_base }.addr()
        };
        println!("{offset} {}", buf.size);
    }
    assert_eq!((q.out_len, q.out_copy, q.out_move), (0, 0, 0));
    assert_eq!(q.out, [0; 192]);
    for (i, byte) in q.out.iter_mut().enumerate() {
        *byte = (q.cmd ^ i as u32) as u8;
    }
    q.out_len = [0, 1, 17, 127, 192, 193, 48][q.cmd as usize % 7];
    if q.cmd & 1 != 0 {
        q.out_copy = 0x2000 | q.cmd;
    }
    if q.cmd & 2 != 0 {
        q.out_move = 0x3000 | q.cmd;
    }
    if q.cmd.is_multiple_of(11) { 0x801 } else { 0 }
}

// Include more than four descriptors and handles: the decoder reports four
// of each kind, but must still advance over every record to locate SFCI.
fn mixed(send: SendRequest, h: u32, n: u32, domain: bool) {
    let mut msg = [0xccccccccu32; 1056];
    let (nx, na, nb, nw) = (n % 7, n / 4 % 6, n / 5 % 8, n / 3 % 3);
    msg[0] = (4 + (n & 2)) | nx << 16 | na << 20 | nb << 24 | nw << 28;
    msg[1] = 0;
    let mut i = 2;
    if !n.is_multiple_of(3) {
        let (pid, copy, moved) = (n & 1, n / 5 % 6, n / 7 % 7);
        msg[1] = 1 << 31;
        msg[i] = pid | copy << 1 | moved << 5;
        i += 1 + 2 * pid as usize;
        for k in 0..copy + moved {
            msg[i] = 0x4100 + k + n;
            i += 1;
        }
    }
    for k in 0..nx + na + nb + nw {
        let lo = if (n + k).is_multiple_of(17) {
            0
        } else {
            0x100 + k
        };
        let (mid, hi) = if lo == 0 {
            (0, 0)
        } else {
            (n % 16, (n + k) % 3 * 19)
        };
        if k < nx {
            msg[i] = (n * 233 + k) << 16 | mid << 12 | hi << 6 | k;
            msg[i + 1] = lo;
            i += 2;
        } else {
            msg[i] = n.wrapping_mul(0x19283746) ^ k;
            msg[i + 1] = lo;
            msg[i + 2] = mid << 28 | (k % 16) << 24 | hi << 2 | 3;
            i += 3;
        }
    }
    let data = i;
    i = i.next_multiple_of(4);
    if domain {
        msg[i..i + 4].copy_from_slice(&[1, 0x54321100 + n, 0, n]);
        i += 4;
    }
    msg[i..i + 4].copy_from_slice(&[SFCI, n + 1, 0xabcd0000 | n, n + 2]);
    i += 4;
    for k in 0..n % 20 {
        msg[i] = n << 8 | k;
        i += 1;
    }
    msg[1] |= (i - data) as u32;
    let size = [i * 4, 512, 1023, 4096, 4192][n as usize % 5].max(64);
    let before = msg;
    let result = unsafe { send(h, msg.as_mut_ptr(), size as u64) };
    assert_eq!(result, 0);
    assert_eq!(
        &msg[size.min(4096).div_ceil(4)..],
        &before[size.min(4096).div_ceil(4)..]
    );
    // Compare all bytes, including padding past non-word-aligned sizes.
    let bytes = unsafe { std::slice::from_raw_parts(msg.as_ptr().cast::<u8>(), size_of_val(&msg)) };
    std::io::stdout().write_all(bytes).unwrap();
}

fn simple(send: SendRequest, h: u32, command: u32) -> [u32; 64] {
    let mut message = [0; 64];
    message[0] = 4;
    message[1] = 8;
    message[4] = SFCI;
    message[6] = command;
    assert_eq!(unsafe { send(h, message.as_mut_ptr(), 256) }, 0);
    assert_eq!(message[4], SFCO);
    println!("{message:?}");
    message
}

struct Lifecycle {
    gate: Barrier,
    stops: AtomicU32,
    closes: AtomicU32,
    teardowns: AtomicU32,
    end: AtomicU32,
    release: Close,
}
unsafe extern "C" fn stop(p: *mut c_void) {
    let state = unsafe { &*p.cast::<Lifecycle>() };
    state.stops.fetch_add(1, Relaxed);
    let h = state.end.swap(0, Relaxed);
    if h != 0 {
        // A callback may close its own handle. It must remain alive until
        // stop returns, even when there is no other reference.
        unsafe { (state.release)(h) };
        assert_eq!(state.closes.load(Relaxed), 1);
    }
}
unsafe extern "C" fn teardown(p: *mut c_void) {
    unsafe { &*p.cast::<Lifecycle>() }
        .teardowns
        .fetch_add(1, Relaxed);
}
unsafe extern "C" fn close(p: *mut c_void) {
    unsafe { &*p.cast::<Lifecycle>() }
        .closes
        .fetch_add(1, Relaxed);
}
unsafe extern "C" fn parked(r: *mut Request) -> u32 {
    let s = unsafe { &*(*r).ctx.cast::<Lifecycle>() };
    s.gate.wait();
    s.gate.wait();
    assert_eq!(s.closes.load(Relaxed), 0);
    0
}

fn lifecycle(send: SendRequest, release: Close, n: u32) {
    let state = Lifecycle {
        gate: Barrier::new(2),
        stops: 0.into(),
        closes: 0.into(),
        teardowns: 0.into(),
        end: 0.into(),
        release,
    };
    // The shared context lives until all requests complete and teardown returns.
    unsafe {
        let start = || {
            sf_session_lifecycle(
                c"lifecycle".as_ptr(),
                parked,
                (&raw const state).cast_mut().cast(),
                close,
                stop,
                teardown,
            )
        };
        for slot in 0..n % 64 {
            let handle = sf_session(c"idle".as_ptr(), check_answer, null_mut(), None);
            assert_eq!(handle, 0xd0000 + slot);
        }
        let h = start();
        assert_eq!(h, 0xd0000 + n % 64);
        std::thread::scope(|s| {
            s.spawn(|| simple(send, h, n));
            state.gate.wait();
            release(h);
            dm_sf_stop_all();
            assert_eq!(state.stops.load(Relaxed), 1);
            assert_eq!(state.closes.load(Relaxed), 0);
            assert_eq!(start(), h);
            state.gate.wait();
        });
        assert_eq!(state.closes.load(Relaxed), 1);
        let reentrant = n & 1;
        if reentrant == 1 {
            state.end.store(h, Relaxed);
        }
        dm_sf_stop_all();
        dm_sf_teardown();
        assert_eq!(state.stops.load(Relaxed), 2);
        assert_eq!(state.closes.load(Relaxed), 1 + reentrant);
        assert_eq!(state.teardowns.load(Relaxed), 1 - reentrant);
    }
}

#[cfg(sf_native)]
fn truncated() {
    unsafe {
        let h = sf_session(c"short".as_ptr(), check_answer, null_mut(), None);
        assert_eq!(sf_send_sync_request(h, null_mut(), 64), INVALID);
        // Cut the message inside the handle list, an X or A descriptor,
        // the CMIF header or the argument payload. Each vector ends at the
        // declared size so ASan can detect reads past any of those boundaries.
        for n in 0usize..200 {
            let (moved, nx, na) = (n % 16, 1 + n % 15, 1 + n / 3 % 15);
            let p = 5 + 15 + moved;
            let data = p + 2 * nx + 3 * na;
            let cm = data.next_multiple_of(4);
            let len = [p - 1, p + 2 * nx - 1, data - 1, cm + 3, cm + 7][n % 5];
            let mut msg = vec![0u32; len];
            msg[0] = 4 | (nx as u32) << 16 | (na as u32) << 20;
            msg[1] = (1 << 31) | (cm + 8 - data) as u32;
            msg[2] = 1 | 15 << 1 | (moved as u32) << 5;
            if len > cm {
                msg[cm] = SFCI;
            }
            let original = msg.clone();
            assert_eq!(
                sf_send_sync_request(h, msg.as_mut_ptr(), msg.len() as u64 * 4),
                INVALID
            );
            assert_eq!(msg, original);
        }
        dm_sf_teardown();
    }
}

fn main() {
    let names = std::env::args().nth(1).unwrap();
    #[cfg(sf_native)]
    if names == "--truncated" {
        return truncated();
    }
    let entries = handlers(&names);
    macro_rules! get {
        ($name:literal, ($($arg:ty),*) $(-> $result:ty)?) => {
            std::mem::transmute::<*const c_void, unsafe extern "C" fn($($arg),*) $(-> $result)?>(entries[$name])
        };
    }
    let mut region = [0u8; 4096];
    // All callbacks use the ABI of the matching HLE_FORCE entry. No worker
    // runs until the synthetic descriptor mapping has been reset.
    unsafe {
        let connect = get!("sf_Connect", (*mut u32, Text) -> u32);
        let release = get!("sf_Close", (u32));
        let size = get!("sf_PtrBuf", (*mut u16, u32) -> u32);
        let domain = get!("sf_ToDomain", (*mut u32, u32) -> u32);
        let duplicate = get!("sf_Dup", (*mut u32, u32) -> u32);
        let tagged = get!("sf_DupEx", (*mut u32, u32, u32) -> u32);
        let send = get!("sf_Send", (u32, *mut u32, u64) -> u32);
        assert_eq!(get!("sf_InitRes", () -> u32)(), 0);
        assert_eq!(get!("applet_CamBegin", () -> u32)(), 0);
        let mut h = 0;
        assert_eq!(get!("cam_Context", (*mut u32) -> u32)(&mut h), 0);
        for cmd in [3, 4, 21, 29, 7, 12] {
            let reply = simple(send, h, cmd);
            assert_eq!(reply[6], if matches!(cmd, 3 | 4 | 21) { 0 } else { 0x7c4 });
        }
        release(h);
        assert_eq!(get!("cam_ContextEnd", () -> u32)(), 0);
        assert_eq!(get!("applet_CamEnd", () -> u32)(), 0);
        for name in [
            c"olsc:u",
            c"caps:su",
            c"caps:u",
            c"caps:a",
            c"caps:c",
            c"caps:sc",
            c"caps:ss",
            c"notif:a",
            c"mnpp:app",
            c"fixture",
        ] {
            assert_eq!(connect(&mut h, name.as_ptr()), 0);
            simple(send, h, 65);
            release(h);
        }
        assert_eq!(connect(&mut h, c"none".as_ptr()), 0xe15);
        assert_eq!(connect(&mut h, b"mnpp:app".as_ptr().cast()), 0);
        release(h);
        for missing in [0, h - 1, h, h + 64, u32::MAX] {
            let (mut out, mut s) = (123, 42);
            assert_eq!(size(&mut s, missing), 0x2a2);
            assert_eq!(domain(&mut out, missing), 0x2a2);
            assert_eq!(duplicate(&mut out, missing), 0x2a2);
            assert_eq!((out, s), (123, 42));
            assert_eq!(send(missing, null_mut(), 64), INVALID);
            release(missing);
        }

        g_guest32_base = region.as_mut_ptr();
        for n in 0..200 {
            SDK.store(if n % 2 == 0 { 0 } else { 16 }, Relaxed);
            g_is_arm32 = i32::from(n % 5 == 0);
            let session = sf_session(
                c"synthetic:long-name".as_ptr(),
                check_answer,
                null_mut(),
                None,
            );
            let (mut copy, mut tagged_copy, mut object, mut pointer) = (0, 0, 0, 123);
            assert_eq!(session, 0xd0000);
            assert_eq!(size(&mut pointer, session), 0);
            assert_eq!(pointer, 0);
            assert_eq!(duplicate(&mut copy, session), 0);
            assert_eq!(domain(&mut object, copy), 0);
            assert_eq!(object, 1);
            assert_eq!(tagged(&mut tagged_copy, copy, n), 0);
            assert_eq!((copy, tagged_copy), (session + 1, session + 2));
            release(copy);
            mixed(send, session, n, false);
            mixed(sf_send_sync_request, tagged_copy, n, true);

            // Wrong CMIF magic, unknown/closed message types, short requests
            // and data word counts too large for the supplied buffer.
            let mut bad = [0u32; 16];
            bad[0] = [4, 9, 2, 4, 6][n as usize % 5];
            bad[1] = if n % 5 == 4 { 1023 } else { 8 };
            let len = if n % 5 == 3 { 63 } else { 64 };
            let expected = if n % 5 == 2 { 0xf601 } else { INVALID };
            assert_eq!(send(session, bad.as_mut_ptr(), len), expected);
            bad[0] = 4;
            bad[1] = 12;
            bad[4] = 2;
            assert_eq!(send(tagged_copy, bad.as_mut_ptr(), 64), 0);
            assert_eq!(&bad[..4], &[0; 4]);
            release(session);
            release(tagged_copy);
        }
        g_is_arm32 = 0;
        g_guest32_base = null_mut();
        for n in 0..200 {
            lifecycle(send, release, n);
        }
        get!("sf_FinRes", ())();
    }
}
