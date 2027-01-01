//! In-memory Darwin transport for the LDN comparison. Descriptor numbers
//! are tokens only. No operation forwards to a real descriptor or socket.
use super::{Arg, Info, LAN, Node, Ptr, arg};
use std::{
    cell::Cell,
    ptr,
    sync::{Condvar, LazyLock, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TCP: i32 = 101;
const UDP: i32 = 102;
const CLIENT: i32 = 103;
const READER: i32 = 104;
const WRITER: i32 = 105;
pub(super) const PEER: u32 = 0xc0000220;
const PORT: u16 = 11452;
const BUFFER: usize = 2048;
const POLLIN: i16 = 1;
const POLLOUT: i16 = 4;
const DONTWAIT: i32 = 0x80;
const SOL_SOCKET: i32 = 0xffff;
const SO_REUSEADDR: i32 = 4;
const SO_BROADCAST: i32 = 0x20;
const SO_NOSIGPIPE: i32 = 0x1022;
const SO_ERROR: i32 = 0x1007;
const IP_TTL: i32 = 4;
const IP_BOUND_IF: i32 = 25;
const IP_PKTINFO: i32 = 26;

#[repr(C)]
struct Timeval {
    sec: i64,
    usec: i32,
}
#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
#[repr(C)]
struct Address {
    len: u8,
    family: u8,
    port: u16,
    ip: u32,
    zero: [u8; 8],
}
#[repr(C)]
struct IoVec {
    data: Arg,
    len: usize,
}
#[repr(C)]
struct Message {
    name: *const Address,
    namelen: u32,
    iov: *const IoVec,
    iovlen: i32,
    control: *const PacketInfo,
    controllen: u32,
    flags: i32,
}
#[repr(C)]
struct PacketInfo {
    len: u32,
    level: i32,
    kind: i32,
    interface: u32,
    source: u32,
    destination: u32,
}
const _: () = {
    assert!(size_of::<Address>() == 16 && size_of::<PollFd>() == 8);
    assert!(size_of::<Message>() == 48 && size_of::<PacketInfo>() == 24);
};

type Peers = unsafe extern "C" fn(*mut u32, usize) -> usize;
unsafe extern "C" {
    static fixture_encode: unsafe extern "C" fn(i32, Arg, usize, *mut u8, usize, *mut usize) -> i32;
    fn pthread_self() -> Ptr;
    fn pthread_main_np() -> i32;
    fn pthread_get_stackaddr_np(thread: Ptr) -> Ptr;
    fn pthread_get_stacksize_np(thread: Ptr) -> usize;
    fn __error() -> *mut i32;
}

pub(super) enum Action {
    Listener,
    Stream,
    Eof,
    Timeout,
    Station,
}

#[derive(Default)]
pub(super) struct Transport {
    round: i32,
    target: Info,
    clock_ms: u64,
    pub(super) mode: i32,
    pub(super) no_ip: bool,
    pub(super) peers: Option<Peers>,
    pub(super) bound: u64,
    pub(super) signals: u64,
    pub(super) random_calls: u64,
    pub(super) live: usize,
    pub(super) fail: i32,
    pub(super) wire: Vec<u8>,
    pub(super) datagrams: usize,
    pub(super) stream: Vec<u8>,
    split: usize,
    pub(super) pending: bool,
    pub(super) sending: bool,
    pub(super) wake: bool,
    accepts: u32,
    request: bool,
    action: Option<Action>,
    idle: bool,
}

// A single lock protects the scripted state, including the worker handoff.
// Drop it before invoking any service or peer callback, which may reenter us.
static SIM: LazyLock<Mutex<Transport>> = LazyLock::new(|| Mutex::new(Transport::default()));
static READY: Condvar = Condvar::new();
static PARKED: Condvar = Condvar::new();
static EVENT: i32 = 0;
thread_local! {
    static NATIVE_WAIT: Cell<i32> = const { Cell::new(0) };
}

pub(super) fn sim() -> MutexGuard<'static, Transport> {
    SIM.lock().unwrap()
}

pub(super) fn event() -> Ptr {
    ptr::addr_of!(EVENT).cast_mut().cast()
}

pub(super) fn local(round: i32) -> u32 {
    0xc0000201 + round as u32 % 24
}

pub(super) fn start(round: i32, target: Info) {
    let mut s = sim();
    assert!(s.live == 0 && !s.idle && s.action.is_none());
    *s = Transport {
        round,
        target,
        // Match the reference's real-time condition deadlines to the second.
        clock_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            * 1000,
        ..Transport::default()
    };
}

pub(super) fn assert_stopped() {
    let s = sim();
    assert!(s.live == 0 && !s.idle);
    assert_eq!(NATIVE_WAIT.get(), 0);
}

pub(super) fn step(next: Action) {
    sim().schedule(next);
}

pub(super) fn settled() {
    let (s, timeout) = PARKED
        .wait_timeout_while(sim(), Duration::from_secs(5), |s| {
            !s.idle || s.action.is_some() || s.wake
        })
        .unwrap();
    assert!(
        !timeout.timed_out(),
        "worker did not park in round {}",
        s.round
    );
}

impl Transport {
    fn schedule(&mut self, next: Action) {
        assert!(self.action.is_none());
        self.action = Some(next);
        READY.notify_one();
    }

    fn packet(&mut self, data: &[u8]) {
        assert!(self.wire.len() + data.len() <= 32768);
        self.wire.extend_from_slice(data);
    }

    fn reset_stream(&mut self, kind: i32, payload: Arg, len: usize) {
        self.stream.resize(2 * BUFFER, 0);
        let mut size = 0;
        // SAFETY: both callers pass fully initialized guest records without
        // implicit padding. The encoder bounds writes by the supplied capacity.
        let result = unsafe {
            fixture_encode(
                kind,
                payload,
                len,
                self.stream.as_mut_ptr(),
                self.stream.len(),
                &mut size,
            )
        };
        assert_eq!(result, 0);
        self.stream.truncate(size);
        self.split = 1 + self.round as usize % (size - 1);
    }

    pub(super) fn station_stream(&mut self, station: &Node) {
        self.reset_stream(2, arg(station), size_of::<Node>());
    }

    pub(super) fn sync_stream(&mut self, target: &Info) {
        self.target = *target;
        self.reset_stream(3, arg(target), size_of::<Info>());
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    assert_ne!(addr, 0);
    if sim().round & 1 == 0 || unsafe { pthread_main_np() } == 0 {
        return 0;
    }
    // Exercise the big-stack entry on alternating main-thread sessions.
    unsafe {
        let thread = pthread_self();
        let top = pthread_get_stackaddr_np(thread) as usize;
        i32::from(addr < top && top - addr <= pthread_get_stacksize_np(thread))
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(enter: i32) {
    let depth = NATIVE_WAIT.get() + if enter != 0 { 1 } else { -1 };
    assert!(matches!(depth, 0 | 1));
    NATIVE_WAIT.set(depth);
}

#[unsafe(no_mangle)]
extern "C" fn hle_bind_system_event(e: Ptr, clear: i32) {
    let mut s = sim();
    assert_eq!(e, event());
    assert_eq!(clear, i32::from(s.mode == LAN));
    s.bound += 1;
}

#[unsafe(no_mangle)]
extern "C" fn hle_signal_system_event(e: Ptr) {
    assert_eq!(e, event());
    sim().signals += 1;
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_mode() -> i32 {
    sim().mode
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_set_ldn_peers(peers: Option<Peers>) {
    sim().peers = peers;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_ipconfig(ip: *mut u32, mask: *mut u32) -> i32 {
    assert!(!ip.is_null() && !mask.is_null());
    let s = sim();
    unsafe {
        *ip = local(s.round).to_be();
        *mask = if s.round & 2 != 0 {
            0
        } else {
            0xffff0000u32.to_be()
        };
    }
    if s.no_ip { -1 } else { 0 }
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_lan_peer_interface(ip: u32) -> u32 {
    if ip == PEER.to_be() { 17 } else { 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_lan_peer_addresses(out: *mut u32, capacity: usize) -> usize {
    assert_eq!(capacity, 16);
    let addresses = [0, local(sim().round), PEER + 1, PEER].map(u32::to_be);
    unsafe { out.copy_from_nonoverlapping(addresses.as_ptr(), addresses.len()) };
    addresses.len()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_gettimeofday(tv: *mut Timeval, zone: Ptr) -> i32 {
    assert!(zone.is_null());
    let ms = sim().clock_ms;
    unsafe {
        (*tv).sec = (ms / 1000) as i64;
        (*tv).usec = (ms % 1000) as i32 * 1000;
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_arc4random_buf(out: Ptr, n: usize) {
    assert_eq!(n, 16);
    let mut s = sim();
    s.random_calls += 1;
    unsafe { out.write_bytes((s.round as u64 + s.random_calls) as u8, n) };
}

#[unsafe(no_mangle)]
extern "C" fn fixture_socket(family: i32, kind: i32, protocol: i32) -> i32 {
    let mut s = sim();
    assert!(s.mode == LAN && family == 2 && protocol == 0);
    assert!(matches!(kind, 1 | 2));
    if s.fail == 1 {
        return -1;
    }
    s.live += 1;
    if kind == 1 { TCP } else { UDP }
}

#[unsafe(no_mangle)]
extern "C" fn fixture_close(fd: i32) -> i32 {
    assert!((TCP..=WRITER).contains(&fd));
    let mut s = sim();
    assert!(s.live > 0);
    s.live -= 1;
    0
}

#[unsafe(no_mangle)]
extern "C" fn fixture_flags(fd: i32, op: i32, value: i32) -> i32 {
    assert!((TCP..=WRITER).contains(&fd));
    if op == 3 {
        // F_GETFL
        return if sim().fail == 2 { -1 } else { 0 };
    }
    // F_SETFL/O_NONBLOCK or F_SETFD/FD_CLOEXEC
    assert!(matches!((op, value), (4, 4) | (2, 1)));
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_setsockopt(
    fd: i32,
    level: i32,
    option: i32,
    data: Arg,
    n: u32,
) -> i32 {
    assert!((TCP..=CLIENT).contains(&fd) && n == 4);
    let value = unsafe { data.cast::<i32>().read_unaligned() };
    let s = sim();
    if level == SOL_SOCKET {
        assert!(matches!(option, SO_REUSEADDR | SO_NOSIGPIPE | SO_BROADCAST));
        assert_eq!(value, 1);
        if option == SO_BROADCAST && s.round & 4 != 0 {
            return -1;
        }
    } else {
        assert_eq!(level, 0);
        assert!(matches!((option, value), (IP_TTL, 1) | (IP_BOUND_IF, 17)));
    }
    if s.fail == 3 { -1 } else { 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_getsockopt(
    fd: i32,
    level: i32,
    option: i32,
    data: Ptr,
    n: *mut u32,
) -> i32 {
    assert!(fd == TCP && level == SOL_SOCKET && option == SO_ERROR);
    assert_eq!(unsafe { *n }, 4);
    unsafe {
        data.cast::<i32>()
            .write(if sim().fail == 9 { 5 } else { 0 })
    }; // EIO
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_bind(fd: i32, addr: Arg, n: u32) -> i32 {
    assert_eq!(n, 16);
    let a = unsafe { &*addr.cast::<Address>() };
    assert!(a.len == 16 && a.family == 2 && a.ip == 0);
    assert!((fd == UDP && a.port == 0) || a.port == PORT.to_be());
    if sim().fail == 4 { -1 } else { 0 }
}

#[unsafe(no_mangle)]
extern "C" fn fixture_listen(fd: i32, backlog: i32) -> i32 {
    assert!(fd == TCP && backlog == 7);
    if sim().fail == 5 { -1 } else { 0 }
}

unsafe fn address(addr: Ptr, len: *mut u32, ip: u32) {
    assert_eq!(unsafe { *len }, 16);
    let value = Address {
        len: 16,
        family: 2,
        port: PORT.to_be(),
        ip: ip.to_be(),
        zero: [0; 8],
    };
    unsafe { addr.cast::<Address>().write(value) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_getsockname(fd: i32, addr: Ptr, n: *mut u32) -> i32 {
    assert_eq!(fd, TCP);
    let s = sim();
    unsafe { address(addr, n, local(s.round)) };
    if s.fail == 6 { -1 } else { 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_connect(fd: i32, addr: Arg, n: u32) -> i32 {
    assert!(fd == TCP && n == 16);
    let a = unsafe { &*addr.cast::<Address>() };
    assert!(a.ip == PEER.to_be() && a.port == PORT.to_be());
    let mut s = sim();
    if s.fail == 8 {
        unsafe { *__error() = 61 }; // ECONNREFUSED
        return -1;
    }
    s.pending = true;
    if s.fail == 9 || s.round & 1 != 0 {
        unsafe { *__error() = 36 }; // EINPROGRESS
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_accept(fd: i32, addr: Ptr, n: *mut u32) -> i32 {
    assert_eq!(fd, TCP);
    let mut s = sim();
    if s.accepts == 0 {
        return -1;
    }
    unsafe { address(addr, n, PEER + u32::from(s.accepts == 2)) };
    s.accepts -= 1;
    s.live += 1;
    CLIENT
}

#[unsafe(no_mangle)]
extern "C" fn fixture_shutdown(fd: i32, how: i32) -> i32 {
    assert!(fd == CLIENT && how == 2);
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_pipe(fds: *mut i32) -> i32 {
    let mut s = sim();
    if s.fail == 7 {
        return -1;
    }
    unsafe {
        *fds = READER;
        *fds.add(1) = WRITER;
    }
    s.live += 2;
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_write(fd: i32, data: Arg, n: usize) -> isize {
    assert!(fd == WRITER && n == 1 && unsafe { *data.cast::<u8>() } == 1);
    sim().wake = true;
    READY.notify_one();
    1
}

#[unsafe(no_mangle)]
extern "C" fn fixture_read(fd: i32, _data: Ptr, n: usize) -> isize {
    assert!(fd == READER && n == 64);
    isize::from(std::mem::take(&mut sim().wake))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_poll(fds: *mut PollFd, count: u32, wait: i32) -> i32 {
    assert!((1..=4).contains(&count));
    let fds = unsafe { std::slice::from_raw_parts_mut(fds, count as usize) };
    let mut s = sim();
    if count == 1 {
        assert_ne!(NATIVE_WAIT.get(), 0);
        if fds[0].fd == UDP {
            assert!(wait == 50 && fds[0].events == POLLIN);
            s.clock_ms += wait as u64;
            return i32::from(s.datagrams > 0);
        }
        assert!(fds[0].fd == TCP && fds[0].events == POLLOUT);
        fds[0].revents = POLLOUT;
        return 1;
    }
    assert!(wait == 250 && fds[0].fd == READER);
    s.idle = true;
    PARKED.notify_one();
    while s.action.is_none() && !s.wake && !s.pending {
        s = READY.wait(s).unwrap();
    }
    s.idle = false;
    if s.wake {
        fds[0].revents = POLLIN;
    }
    let mut task = s.action.take();
    if std::mem::take(&mut s.pending) {
        task = Some(Action::Station);
    }
    match task {
        Some(Action::Listener) => {
            assert!(count == 3 && fds[1].fd == UDP && fds[2].fd == TCP);
            s.accepts = 2;
            s.request = true;
            fds[1].revents = POLLIN;
            fds[2].revents = POLLIN;
        }
        Some(Action::Timeout) => s.clock_ms += 5001,
        Some(action) => {
            assert!(matches!(count, 4 | 2));
            fds.last_mut().unwrap().revents = POLLIN;
            if matches!(action, Action::Eof) {
                s.stream.clear();
            }
        }
        None => {}
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_sendmsg(fd: i32, msg: Arg, flags: i32) -> isize {
    let msg = unsafe { &*msg.cast::<Message>() };
    assert!(fd == UDP && flags == DONTWAIT && msg.iovlen == 1);
    assert!(msg.namelen == 16 && msg.controllen == 24 && msg.flags == 0);
    let (addr, header, iov) = unsafe { (&*msg.name, &*msg.control, &*msg.iov) };
    assert!(header.level == 0 && header.kind == IP_PKTINFO && header.len == 24);
    let mut s = sim();
    if addr.ip == PEER.to_be() {
        assert!(header.interface == 17 && header.source == 0);
    } else {
        assert!(header.interface == 0 && header.source == local(s.round).to_be());
    }
    // SAFETY: Address and PacketInfo have no implicit padding. Record only
    // the initialized bytes identified by these sendmsg lengths.
    unsafe {
        s.packet(std::slice::from_raw_parts(msg.name.cast(), 16));
        s.packet(std::slice::from_raw_parts(msg.control.cast(), 24));
        s.packet(std::slice::from_raw_parts(iov.data.cast(), iov.len));
    }
    iov.len as isize
}

#[unsafe(no_mangle)]
extern "C" fn fixture_sendto(
    _fd: i32,
    _data: Arg,
    _n: usize,
    _flags: i32,
    _addr: Arg,
    _len: u32,
) -> isize {
    panic!("unexpected unbound datagram");
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_recvfrom(
    fd: i32,
    data: Ptr,
    n: usize,
    flags: i32,
    src: Ptr,
    len: *mut u32,
) -> isize {
    assert!(fd == UDP && n == BUFFER && flags == DONTWAIT);
    let mut s = sim();
    let mut size = 0;
    if std::mem::take(&mut s.request) {
        unsafe {
            address(src, len, PEER);
            assert_eq!(
                fixture_encode(0, ptr::null(), 0, data.cast(), n, &mut size),
                0
            );
        }
    } else if s.datagrams > 0 {
        s.datagrams -= 1;
        let r = s.datagrams;
        unsafe { address(src, len, PEER + u32::from(r == 21)) };
        let mut copy = s.target;
        match r {
            0..=17 => copy.session[1] += r as u64 + 1,
            18 => copy.nodes[0].ip = 0,
            19 => copy.channel = 12,
            _ => {}
        }
        let result =
            unsafe { fixture_encode(1, arg(&copy), size_of::<Info>(), data.cast(), n, &mut size) };
        assert_eq!(result, 0);
        if r == 22 {
            size = 9;
        }
        if r == 20 {
            unsafe { *data.cast::<u8>().add(5) = 2 };
        }
    } else {
        return -1;
    }
    size as isize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_send(fd: i32, data: Arg, n: usize, flags: i32) -> isize {
    assert!(matches!(fd, TCP | CLIENT) && flags == DONTWAIT && n > 0);
    let mut s = sim();
    if fd == TCP && s.fail == 10 {
        unsafe { *__error() = 32 }; // EPIPE
        return -1;
    }
    if fd == TCP && !std::mem::replace(&mut s.sending, true) && s.round & 2 != 0 {
        unsafe { *__error() = 35 }; // EAGAIN
        return -1;
    }
    let count = if s.round & 1 != 0 { n.min(13) } else { n };
    s.packet(unsafe { std::slice::from_raw_parts(data.cast(), count) });
    count as isize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_recv(fd: i32, data: Ptr, n: usize, flags: i32) -> isize {
    let mut s = sim();
    assert!(matches!(fd, TCP | CLIENT) && flags == DONTWAIT && n >= s.stream.len());
    let split = std::mem::take(&mut s.split);
    let count = if split > 0 { split } else { s.stream.len() };
    assert!(count <= s.stream.len());
    unsafe {
        data.cast::<u8>()
            .copy_from_nonoverlapping(s.stream.as_ptr(), count)
    };
    s.stream.drain(..count);
    if split > 0 {
        s.schedule(Action::Stream);
    }
    count as isize
}
