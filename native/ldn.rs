// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Local wireless service, derived from dm/host/hle_ldn.c. Only isolated
//! LAN mode enables ldn_mitm. The guest owns no Darwin socket or worker.
use crate::{
    control_path::control_path,
    force::{Entry, service},
    game_profile::dm_game_cur,
};
use std::{
    ffi::{CString, c_char, c_void},
    fs::File,
    net::Ipv4Addr,
    os::unix::fs::FileExt,
    ptr,
    sync::{
        Condvar, LazyLock, Mutex, MutexGuard, TryLockError,
        atomic::{
            AtomicI32, AtomicU32,
            Ordering::{Relaxed, SeqCst},
        },
    },
    thread::{Builder, JoinHandle},
    time::Duration,
};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Mac = [u8; 6];
type Peers = unsafe extern "C" fn(*mut u32, usize) -> usize;
const FAIL: u32 = 0x2a2;
const INVALID_STATE: u32 = 0x40cb;
const CONNECT_FAILED: u32 = 0x82cb;
const INVALID_ARG: u32 = 0xc0cb;
const PORT: u16 = 11452;
const SCAN: u8 = 0;
const SCAN_RESP: u8 = 1;
const CONNECT: u8 = 2;
const SYNC: u8 = 3;
const MAGIC: u32 = 0x11451400;
const BUFFER: usize = 2048;
const HEADER: usize = 12;
const PAYLOAD: usize = 1536;
const CLIENTS: usize = 7;
const PEERS: usize = 16;

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn dm_thread_native_wait(enter: i32);
    fn dm_net_mode() -> i32;
    fn dm_net_ipconfig(ip: *mut u32, mask: *mut u32) -> i32;
    fn dm_net_set_ldn_peers(callback: Option<Peers>);
    fn dm_net_lan_peer_interface(ip: u32) -> u32;
    fn dm_net_lan_peer_addresses(out: *mut u32, capacity: usize) -> usize;
    fn hle_bind_system_event(event: Ptr, auto: i32);
    fn hle_signal_system_event(event: Ptr);
    fn arc4random_buf(buf: Ptr, len: usize);
}

macro_rules! log {
    ($($args:tt)*) => {{
        if let Ok(line) = CString::new(format!($($args)*)) {
            unsafe {dm_log(c"[dm] ldn: %s".as_ptr(),line.as_ptr())}
        }
    }};
}
fn lan() -> bool {
    unsafe { dm_net_mode() == 1 }
}
fn local_ip() -> Option<(u32, u32)> {
    let (mut ip, mut mask) = (0, 0);
    if unsafe { dm_net_ipconfig(&mut ip, &mut mask) } != 0 || ip == 0 {
        return None;
    }
    Some((
        ip,
        if mask == 0 {
            0xffffff00u32.to_be()
        } else {
            mask
        },
    ))
}
fn lcid(id: u64) -> u64 {
    if id != u64::MAX {
        return id;
    }
    // AutoLocalCommunicationId selects LocalCommunicationId[0].
    let mut bytes = [0u8; 8];
    if File::open(control_path())
        .and_then(|f| f.read_at(&mut bytes, 0x30b0))
        .ok()
        == Some(8)
        && u64::from_le_bytes(bytes) != 0
    {
        return u64::from_le_bytes(bytes);
    }
    unsafe { (*dm_game_cur()).program_id }
}
fn mac(ip: u32) -> Mac {
    let [a, b, c, d] = ip.to_be_bytes();
    [2, 0, a, b, c, d]
}

// All reserved bytes are explicit. Node and Info double as the wire
// payloads on little-endian Apple silicon. All bit patterns are valid.
#[repr(C)]
#[derive(Clone, Copy)]
struct Node {
    ip: u32,
    mac: Mac,
    id: u8,
    connected: u8,
    user: [u8; 33],
    reserved: u8,
    version: u16,
    pad: [u8; 16],
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Intent {
    id: u64,
    reserved: u16,
    scene: u16,
    pad: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Config {
    intent: Intent,
    channel: i16,
    max: u8,
    reserved: u8,
    version: u16,
    pad: [u8; 10],
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Parameter {
    data: [u8; 16],
    session: [u64; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Ssid {
    length: u8,
    raw: [u8; 33],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Filter {
    intent: Intent,
    session: [u64; 2],
    kind: u32,
    bssid: Mac,
    ssid: Ssid,
    reserved: [u8; 16],
    flag: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    intent: Intent,
    session: [u64; 2],
    bssid: Mac,
    ssid: Ssid,
    channel: i16,
    level: i8,
    kind: u8,
    reserved: u32,
    parameter: [u8; 16],
    mode: u16,
    policy: u8,
    pad: [u8; 3],
    max: u8,
    count: u8,
    nodes: [Node; 8],
    reserved2: u16,
    adv_len: u16,
    adv: [u8; 384],
    pad2: [u8; 148],
}
const _: () = {
    assert!(size_of::<Intent>() == 16 && size_of::<Config>() == 32);
    assert!(size_of::<Parameter>() == 32 && size_of::<Filter>() == 0x60);
    assert!(size_of::<Node>() == 0x40 && size_of::<Info>() == 0x480);
    assert!(std::mem::offset_of!(Info, nodes) == 0x68);
    assert!(std::mem::offset_of!(Info, adv) == 0x26c);
};
macro_rules! payload {
    ($ty:ty) => {
        impl $ty {
            // SAFETY: these integer-only layouts have no implicit padding.
            fn bytes(&self) -> &[u8] {
                unsafe { std::slice::from_raw_parts(ptr::from_ref(self).cast(), size_of::<Self>()) }
            }
            fn decode(data: &[u8]) -> Option<Self> {
                (data.len() == size_of::<Self>())
                    .then(|| unsafe { data.as_ptr().cast::<Self>().read_unaligned() })
            }
        }
    };
}
payload!(Info);
payload!(Node);
impl Default for Info {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}
impl Node {
    fn vacant(id: u8) -> Self {
        Self {
            id,
            ..unsafe { std::mem::zeroed() }
        }
    }
    fn new(id: u8, ip: u32, mac: Mac, name: &[u8], version: u16) -> Self {
        let mut node = Self {
            ip,
            mac,
            connected: 1,
            version,
            ..Self::vacant(id)
        };
        node.user[..32].copy_from_slice(&name[..32]);
        node
    }
}
impl Info {
    fn sanitize(&mut self, ip: u32) {
        self.ssid.length = self.ssid.length.min(32);
        self.ssid.raw[32] = 0;
        self.max = self.max.min(8);
        self.count = self.count.min(8);
        self.adv_len = self.adv_len.min(384);
        for node in &mut self.nodes {
            node.user[32] = 0;
        }
        if self.count > 0 && self.nodes[0].ip == 0 {
            self.nodes[0].ip = ip;
        }
    }
    fn matches(&self, f: &Filter, private: bool) -> bool {
        let flag = f.flag;
        let len = f.ssid.length.min(32) as usize;
        (flag & 1 == 0 || lcid(f.intent.id) == lcid(self.intent.id))
            && (flag & 2 == 0 || f.session == self.session)
            && (flag & 4 == 0 || f.kind & u32::from(self.kind) != 0)
            && (flag & 8 == 0 || !private || f.bssid == self.bssid)
            && (flag & 16 == 0
                || (f.ssid.length == self.ssid.length && f.ssid.raw[..len] == self.ssid.raw[..len]))
            && (flag & 32 == 0 || f.intent.scene == self.intent.scene)
    }
    fn parameter(&self) -> Parameter {
        Parameter {
            data: self.parameter,
            session: self.session,
        }
    }
    fn config(&self) -> Config {
        Config {
            intent: self.intent,
            channel: self.channel,
            max: self.max,
            version: self.nodes[0].version,
            ..Default::default()
        }
    }
}

// The second octet of a zero run counts *additional* zeros. Stop encoding
// as soon as the compressed form would be no smaller than the original.
fn compress(data: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut pos = 0;
    let mut input = data.iter().copied().peekable();
    while let Some(b) = input.next() {
        *out.get_mut(pos)? = b;
        pos += 1;
        if b == 0 {
            let mut extra = 0u8;
            while extra < 255 && input.next_if_eq(&0).is_some() {
                extra += 1;
            }
            *out.get_mut(pos)? = extra;
            pos += 1;
        }
    }
    Some(pos)
}
fn encode(kind: u8, data: &[u8], pkt: &mut [u8; BUFFER]) -> usize {
    debug_assert!(data.len() <= PAYLOAD);
    let body = &mut pkt[HEADER..HEADER + data.len()];
    let (len, plain) = match compress(data, body) {
        Some(n) if n < data.len() => (n, data.len()),
        _ => {
            body.copy_from_slice(data);
            (data.len(), 0)
        }
    };
    pkt[..4].copy_from_slice(&MAGIC.to_le_bytes());
    pkt[4] = kind;
    pkt[5] = u8::from(plain != 0);
    pkt[6..8].copy_from_slice(&(len as u16).to_le_bytes());
    pkt[8..10].copy_from_slice(&(plain as u16).to_le_bytes());
    pkt[10..12].fill(0);
    HEADER + len
}
struct Frame {
    kind: u8,
    used: usize,
    len: usize,
}
// Incomplete TCP frames stay queued. Invalid frames close only this stream.
fn parse(buf: &[u8], out: &mut [u8; PAYLOAD]) -> Result<Option<Frame>, ()> {
    if buf.len() < HEADER {
        return Ok(None);
    }
    let len = u16::from_le_bytes([buf[6], buf[7]]) as usize;
    if buf[..4] != MAGIC.to_le_bytes() || len > BUFFER - HEADER {
        return Err(());
    }
    let used = HEADER + len;
    let Some(body) = buf.get(HEADER..used) else {
        return Ok(None);
    };
    let size = match buf[5] {
        0 if len <= PAYLOAD => {
            out[..len].copy_from_slice(body);
            len
        }
        1 => {
            let plain = u16::from_le_bytes([buf[8], buf[9]]) as usize;
            let dst = out.get_mut(..plain).ok_or(())?;
            let mut pos = 0;
            let mut input = body.iter();
            while let Some(&b) = input.next() {
                let count = if b == 0 {
                    1 + usize::from(*input.next().ok_or(())?)
                } else {
                    1
                };
                dst.get_mut(pos..pos + count).ok_or(())?.fill(b);
                pos += count;
            }
            if pos != plain {
                return Err(());
            }
            plain
        }
        _ => return Err(()),
    };
    Ok(Some(Frame {
        kind: buf[4],
        used,
        len: size,
    }))
}

// Darwin arm64 socket ABI. Addresses here are always in network byte order.
const AF_INET: i32 = 2;
const SOCK_STREAM: i32 = 1;
const SOCK_DGRAM: i32 = 2;
const SOL_SOCKET: i32 = 0xffff;
const SO_REUSEADDR: i32 = 4;
const SO_BROADCAST: i32 = 0x20;
const SO_NOSIGPIPE: i32 = 0x1022;
const SO_ERROR: i32 = 0x1007;
const IP_TTL: i32 = 4;
const IP_BOUND_IF: i32 = 25;
const IP_PKTINFO: i32 = 26;
const MSG_DONTWAIT: i32 = 0x80;
const EINTR: i32 = 4;
const EAGAIN: i32 = 35;
const EINPROGRESS: i32 = 36;
const ETIMEDOUT: i32 = 60;
const POLLIN: i16 = 1;
const POLLOUT: i16 = 4;
const PEER_EVENTS: i16 = POLLIN | 8 | 16; // POLLERR | POLLHUP
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Address {
    len: u8,
    family: u8,
    port: u16,
    ip: u32,
    zero: [u8; 8],
}
impl Address {
    fn new(ip: u32, port: u16) -> Self {
        Self {
            len: 16,
            family: AF_INET as u8,
            port: port.to_be(),
            ip,
            zero: [0; 8],
        }
    }
    fn valid(&self, len: u32) -> bool {
        len == 16 && self.family == AF_INET as u8
    }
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
    local: u32,
    destination: u32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
#[repr(C)]
struct Timeval {
    sec: i64,
    usec: i32,
}
const _: () = {
    assert!(size_of::<Address>() == 16 && size_of::<PollFd>() == 8);
    assert!(size_of::<Message>() == 48 && size_of::<PacketInfo>() == 24);
};
unsafe extern "C" {
    fn __error() -> *mut i32;
    fn gettimeofday(tv: *mut Timeval, tz: Ptr) -> i32;
    fn socket(family: i32, kind: i32, protocol: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn setsockopt(fd: i32, level: i32, name: i32, value: Arg, len: u32) -> i32;
    fn getsockopt(fd: i32, level: i32, name: i32, value: Ptr, len: *mut u32) -> i32;
    fn bind(fd: i32, addr: Arg, len: u32) -> i32;
    fn listen(fd: i32, backlog: i32) -> i32;
    fn accept(fd: i32, peer: Ptr, len: *mut u32) -> i32;
    fn connect(fd: i32, addr: Arg, len: u32) -> i32;
    fn getsockname(fd: i32, addr: Ptr, len: *mut u32) -> i32;
    fn close(fd: i32) -> i32;
    fn shutdown(fd: i32, how: i32) -> i32;
    fn send(fd: i32, data: Arg, len: usize, flags: i32) -> isize;
    fn recv(fd: i32, data: Ptr, len: usize, flags: i32) -> isize;
    fn sendmsg(fd: i32, msg: Arg, flags: i32) -> isize;
    fn sendto(fd: i32, data: Arg, len: usize, flags: i32, to: Arg, addrlen: u32) -> isize;
    fn recvfrom(fd: i32, data: Ptr, len: usize, flags: i32, from: Ptr, addrlen: *mut u32) -> isize;
    fn poll(fds: *mut PollFd, count: u32, timeout: i32) -> i32;
    fn pipe(pair: *mut i32) -> i32;
    fn read(fd: i32, data: Ptr, len: usize) -> isize;
    fn write(fd: i32, data: Arg, len: usize) -> isize;
}
fn now_ms() -> u64 {
    let mut tv = Timeval { sec: 0, usec: 0 };
    unsafe { gettimeofday(&mut tv, ptr::null_mut()) };
    tv.sec as u64 * 1000 + tv.usec as u64 / 1000
}
fn errno() -> i32 {
    unsafe { *__error() }
}
fn waiting<T>(f: impl FnOnce() -> T) -> T {
    unsafe { dm_thread_native_wait(1) };
    let value = f();
    unsafe { dm_thread_native_wait(0) };
    value
}
fn ready(fds: &mut [PollFd], timeout: u64, guest: bool) -> Result<i32, i32> {
    let mut run = || {
        let n = unsafe { poll(fds.as_mut_ptr(), fds.len() as u32, timeout as i32) };
        if n < 0 { Err(errno()) } else { Ok(n) }
    };
    if guest { waiting(run) } else { run() }
}
impl PollFd {
    fn input(fd: i32) -> Self {
        Self {
            fd,
            events: POLLIN,
            revents: 0,
        }
    }
    fn output(fd: i32, ms: u64, guest: bool) -> Result<i32, i32> {
        ready(
            &mut [Self {
                fd,
                events: POLLOUT,
                revents: 0,
            }],
            ms,
            guest,
        )
    }
}
struct Fd(i32);
impl Drop for Fd {
    fn drop(&mut self) {
        unsafe { close(self.0) };
    }
}
impl Fd {
    fn open(kind: i32) -> Option<Self> {
        let fd = unsafe { socket(AF_INET, kind, 0) };
        (fd >= 0).then(|| Self(fd))
    }
    fn nonblocking(&self) -> bool {
        const F_GETFL: i32 = 3;
        const F_SETFL: i32 = 4;
        const F_SETFD: i32 = 2;
        const O_NONBLOCK: i32 = 4;
        unsafe {
            let fl = fcntl(self.0, F_GETFL);
            fl >= 0
                && fcntl(self.0, F_SETFL, fl | O_NONBLOCK) >= 0
                && fcntl(self.0, F_SETFD, 1i32) >= 0
        }
    }
    fn set(&self, level: i32, name: i32, value: u32) -> bool {
        unsafe { setsockopt(self.0, level, name, ptr::from_ref(&value).cast(), 4) == 0 }
    }
    fn defaults(&self) -> bool {
        self.nonblocking() && self.set(SOL_SOCKET, SO_NOSIGPIPE, 1) && self.set(0, IP_TTL, 1)
    }
    fn bind(&self, port: u16) -> bool {
        let addr = Address::new(0, port);
        unsafe { bind(self.0, ptr::from_ref(&addr).cast(), 16) == 0 }
    }
    fn connect(&self, to: Address) -> Result<(), i32> {
        if unsafe { connect(self.0, ptr::from_ref(&to).cast(), 16) } == 0 {
            return Ok(());
        }
        let err = errno();
        if err != EINPROGRESS {
            return Err(err);
        }
        let deadline = now_ms() + 3000;
        loop {
            let now = now_ms();
            if now >= deadline {
                return Err(ETIMEDOUT);
            }
            if PollFd::output(self.0, (deadline - now).min(100), true).unwrap_or(0) > 0 {
                let mut error = 0i32;
                if unsafe {
                    getsockopt(
                        self.0,
                        SOL_SOCKET,
                        SO_ERROR,
                        ptr::from_mut(&mut error).cast(),
                        &mut 4,
                    )
                } < 0
                {
                    return Err(errno());
                }
                return if error == 0 { Ok(()) } else { Err(error) };
            }
        }
    }
    fn send_tcp(&self, pkt: &[u8], guest: bool) -> bool {
        let deadline = now_ms() + 500;
        let mut rest = pkt;
        while !rest.is_empty() {
            let n = unsafe { send(self.0, rest.as_ptr().cast(), rest.len(), MSG_DONTWAIT) };
            if n > 0 {
                rest = &rest[n as usize..];
                continue;
            }
            if n == 0 {
                return false;
            }
            match errno() {
                EINTR => continue,
                EAGAIN => {
                    let now = now_ms();
                    if now >= deadline
                        || !matches!(
                            PollFd::output(self.0, (deadline - now).min(50), guest),
                            Ok(_) | Err(EINTR)
                        )
                    {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }
    fn send_udp(&self, pkt: &[u8], to: Address, interface: u32, local: u32) -> Result<(), i32> {
        let data = pkt.as_ptr().cast();
        let result = if interface == 0 && local == 0 {
            unsafe {
                sendto(
                    self.0,
                    data,
                    pkt.len(),
                    MSG_DONTWAIT,
                    ptr::from_ref(&to).cast(),
                    16,
                )
            }
        } else {
            let io = IoVec {
                data,
                len: pkt.len(),
            };
            let control = PacketInfo {
                len: 24,
                level: 0,
                kind: IP_PKTINFO,
                interface,
                local: if interface == 0 { local } else { 0 },
                destination: 0,
            };
            let msg = Message {
                name: &to,
                namelen: 16,
                iov: &io,
                iovlen: 1,
                control: &control,
                controllen: 24,
                flags: 0,
            };
            unsafe { sendmsg(self.0, ptr::from_ref(&msg).cast(), MSG_DONTWAIT) }
        };
        if result < 0 { Err(errno()) } else { Ok(()) }
    }
    fn datagrams(&self, kind: u8, mut visit: impl FnMut(Address, &[u8])) {
        let mut pkt = [0; BUFFER];
        let mut body = [0; PAYLOAD];
        for _ in 0..16 {
            let mut src = Address::default();
            let mut len = 16;
            let n = unsafe {
                recvfrom(
                    self.0,
                    pkt.as_mut_ptr().cast(),
                    pkt.len(),
                    MSG_DONTWAIT,
                    ptr::from_mut(&mut src).cast(),
                    &mut len,
                )
            };
            if n < 0 {
                break;
            }
            if src.valid(len)
                && unsafe { dm_net_lan_peer_interface(src.ip) } != 0
                && let Ok(Some(frame)) = parse(&pkt[..n as usize], &mut body)
                && frame.kind == kind
            {
                visit(src, &body[..frame.len]);
            }
        }
    }
}

struct Stream {
    fd: Fd,
    bytes: [u8; 2 * BUFFER],
    len: usize,
}
impl Stream {
    fn new(fd: Fd) -> Self {
        Self {
            fd,
            bytes: [0; 2 * BUFFER],
            len: 0,
        }
    }
    fn receive(&mut self) -> bool {
        let remaining = &mut self.bytes[self.len..];
        if remaining.is_empty() {
            return false;
        }
        let n = unsafe {
            recv(
                self.fd.0,
                remaining.as_mut_ptr().cast(),
                remaining.len(),
                MSG_DONTWAIT,
            )
        };
        if n <= 0 {
            return n < 0 && matches!(errno(), EAGAIN | EINTR);
        }
        self.len += n as usize;
        true
    }
    fn next(&mut self, body: &mut [u8; PAYLOAD]) -> Result<Option<Frame>, ()> {
        let frame = parse(&self.bytes[..self.len], body)?;
        if let Some(f) = &frame {
            self.bytes.copy_within(f.used..self.len, 0);
            self.len -= f.used;
        }
        Ok(frame)
    }
}

// Keep both pipe ends alive until after join, even on an early worker
// exit. A worker owns its sockets and borrows only the pipe read end.
struct Wake {
    reader: Fd,
    writer: Fd,
}
impl Wake {
    fn open() -> Option<Self> {
        let mut pair = [-1; 2];
        if unsafe { pipe(pair.as_mut_ptr()) } < 0 {
            return None;
        }
        let wake = Self {
            reader: Fd(pair[0]),
            writer: Fd(pair[1]),
        };
        (wake.reader.nonblocking() && wake.writer.nonblocking()).then_some(wake)
    }
    fn signal(&self) {
        unsafe { write(self.writer.0, ptr::from_ref(&1u8).cast(), 1) };
    }
    fn drain(fd: i32) {
        let mut data = [0u8; 64];
        while unsafe { read(fd, data.as_mut_ptr().cast(), data.len()) } > 0 {}
    }
}
struct Worker {
    wake: Wake,
    handle: JoinHandle<()>,
}
impl Worker {
    fn spawn(wake: Wake, run: impl FnOnce(i32) + Send + 'static) -> Option<Self> {
        let fd = wake.reader.0;
        let handle = Builder::new().spawn(move || run(fd)).ok()?;
        Some(Self { wake, handle })
    }
}
#[repr(i32)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    None,
    Init,
    Ap,
    Created,
    Station,
    Connected,
}
use State::{Ap, Connected, Created, Init, Station};

#[derive(Default)]
struct Room {
    state: State,
    reason: i32,
    restriction: i32,
    event: usize,
    info: Info,
    changes: [u8; 8],
    filters: Vec<Mac>,
    worker: Option<Worker>,
    stopping: bool,
    dirty: bool,
    reject: u8,
    reader_open: bool,
}
impl Room {
    fn clear_info(&mut self) {
        self.info = Info::default();
        self.changes.fill(0);
    }
    fn wake(&self) {
        if let Some(w) = &self.worker {
            w.wake.signal();
        }
    }
    fn changed(&mut self) -> usize {
        if self.state != Created {
            return 0;
        }
        self.dirty = true;
        self.wake();
        self.event
    }
    fn active(&self) -> bool {
        matches!(self.state, Created | Connected)
    }
}
static ROOM: LazyLock<Mutex<Room>> = LazyLock::new(|| Mutex::new(Room::default()));
static CHANGE: Condvar = Condvar::new();
static LOG_SCAN: AtomicU32 = AtomicU32::new(0);
static LOG_AP: AtomicU32 = AtomicU32::new(0);
static LOG_ADV: AtomicU32 = AtomicU32::new(0);
type Guard = MutexGuard<'static, Room>;
fn lock() -> Guard {
    ROOM.lock().unwrap_or_else(|e| e.into_inner())
}
fn guest_lock() -> Guard {
    match ROOM.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        // Mirror dm_host_mutex_lock. Preserve an enclosing host work scope
        // and avoid entering the scheduler while handling a roster query.
        Err(TryLockError::WouldBlock) => unsafe {
            let work: *const AtomicI32;
            std::arch::asm!(
                "adrp x0, _dm_host_work@TLVPPAGE",
                "ldr x0, [x0, _dm_host_work@TLVPPAGEOFF]",
                "ldr x9, [x0]",
                "blr x9",
                lateout("x0") work, lateout("x9") _, lateout("x16") _,
                lateout("x17") _, lateout("x30") _,
            );
            (*work).fetch_add(1, SeqCst);
            let g = lock();
            (*work).fetch_sub(1, SeqCst);
            g
        },
    }
}
fn lifecycle() -> Guard {
    let mut g = guest_lock();
    while g.stopping {
        g = waiting(|| CHANGE.wait(g).unwrap_or_else(|e| e.into_inner()));
    }
    g
}
fn stop(mut g: Guard) -> Guard {
    if let Some(worker) = g.worker.take() {
        g.stopping = true;
        worker.wake.signal();
        drop(g);
        let _ = waiting(|| worker.handle.join());
        g = guest_lock();
        g.stopping = false;
        g.dirty = false;
        g.reject = 0;
        g.reader_open = false;
        CHANGE.notify_all();
    }
    g
}
fn signal(event: usize) {
    if event != 0 {
        unsafe { hle_signal_system_event(event as Ptr) };
    }
}
fn notify(g: Guard) -> u32 {
    let event = g.event;
    drop(g);
    signal(event);
    0
}

unsafe extern "C" fn room_peers(out: *mut u32, cap: usize) -> usize {
    if out.is_null() || cap == 0 {
        return 0;
    }
    let here = local_ip().map_or(0, |(ip, _)| u32::from_be(ip));
    let g = guest_lock();
    if !g.active() {
        return 0;
    }
    let mut peers = [0u32; 8];
    let mut n = 0;
    for node in g.info.nodes {
        let ip = node.ip.to_be();
        if node.connected != 0 && node.ip != 0 && node.ip != here && !peers[..n].contains(&ip) {
            peers[n] = ip;
            n += 1;
            if n == cap {
                break;
            }
        }
    }
    unsafe { ptr::copy_nonoverlapping(peers.as_ptr(), out, n) };
    n
}

// The AP polls the listener and all client sockets on a single worker.
// Socket index and assigned NetworkInfo slot have independent lifetimes.
struct Client {
    stream: Stream,
    ip: u32,
    opened: u64,
    slot: usize,
}
type Clients = [Option<Client>; CLIENTS];
fn broadcast(clients: &Clients, snapshot: &Info) {
    let mut pkt = [0; BUFFER];
    let len = encode(SYNC, snapshot.bytes(), &mut pkt);
    for client in clients.iter().flatten() {
        let fd = &client.stream.fd;
        if client.slot != 0 && !fd.send_tcp(&pkt[..len], false) {
            // An out-of-step station is removed by the next poll.
            unsafe { shutdown(fd.0, 2) };
        }
    }
}
fn remove(clients: &mut Clients, i: usize) {
    let Some(client) = clients[i].take() else {
        return;
    };
    let slot = client.slot;
    drop(client);
    if slot == 0 {
        return;
    }
    let mut g = lock();
    if g.info.nodes[slot].connected != 0 {
        g.info.nodes[slot] = Node::vacant(slot as u8);
        if g.info.count > 1 {
            g.info.count -= 1;
        }
        g.changes[slot] |= 2;
    }
    let (snap, event) = (g.info, g.event);
    drop(g);
    broadcast(clients, &snap);
    signal(event);
}
fn admit(clients: &mut Clients, i: usize, req: Node) -> bool {
    let Some(client) = clients[i].as_mut() else {
        return false;
    };
    let ip = client.ip;
    let mac = if req.mac == [0; 6] { mac(ip) } else { req.mac };
    let mut g = lock();
    let allowed = match g.info.policy {
        1 => false,
        2 => !g.filters.contains(&mac),
        3 => g.filters.contains(&mac),
        _ => true,
    };
    if g.state != Created || !allowed || g.info.count >= g.info.max {
        return false;
    }
    let Some(slot) = (1..usize::from(g.info.max.min(8))).find(|&j| g.info.nodes[j].connected == 0)
    else {
        return false;
    };
    g.info.nodes[slot] = Node::new(slot as u8, ip, mac, &req.user, req.version);
    g.info.count += 1;
    g.changes[slot] |= 1;
    let (snap, event) = (g.info, g.event);
    drop(g);
    client.slot = slot;
    broadcast(clients, &snap);
    signal(event);
    true
}
fn client_input(clients: &mut Clients, i: usize, now: u64, events: i16) -> bool {
    let Some(client) = clients[i].as_mut() else {
        return true;
    };
    if client.slot == 0 && now.wrapping_sub(client.opened) > 5000 {
        return false;
    }
    if events & PEER_EVENTS == 0 {
        return true;
    }
    if !client.stream.receive() {
        return false;
    }
    let mut body = [0; PAYLOAD];
    while let Some(c) = clients[i].as_mut() {
        match c.stream.next(&mut body) {
            Ok(None) => break,
            Err(()) => return false,
            Ok(Some(frame)) => {
                if frame.kind == CONNECT
                    && c.slot == 0
                    && let Some(req) = Node::decode(&body[..frame.len])
                    && !admit(clients, i, req)
                {
                    return false;
                }
            }
        }
    }
    true
}
fn accept_clients(tcp: &Fd, clients: &mut Clients) {
    loop {
        let mut addr = Address::default();
        let mut len = 16;
        let fd = unsafe { accept(tcp.0, ptr::from_mut(&mut addr).cast(), &mut len) };
        if fd < 0 {
            break;
        }
        let fd = Fd(fd);
        let interface = unsafe { dm_net_lan_peer_interface(addr.ip) };
        if !addr.valid(len)
            || unsafe { dm_net_lan_peer_interface(addr.ip) } == 0
            || !fd.defaults()
            || interface == 0
            || !fd.set(0, IP_BOUND_IF, interface)
        {
            continue;
        }
        if let Some(slot) = clients.iter_mut().find(|s| s.is_none()) {
            *slot = Some(Client {
                stream: Stream::new(fd),
                ip: u32::from_be(addr.ip),
                opened: now_ms(),
                slot: 0,
            });
        }
    }
}
fn answer_scan(udp: &Fd, from: Address) {
    let g = lock();
    if g.state != Created {
        return;
    }
    let snap = g.info;
    drop(g);
    let interface = unsafe { dm_net_lan_peer_interface(from.ip) };
    let mut pkt = [0; BUFFER];
    let n = encode(SCAN_RESP, snap.bytes(), &mut pkt);
    let rc = udp.send_udp(&pkt[..n], from, interface, 0);
    if LOG_AP.fetch_add(1, Relaxed) < 8 {
        log!(
            "ap scan reply to {}:{} {} (errno {}, if={}, lcid {:016x}, scene {}, adv {} bytes)",
            Ipv4Addr::from(u32::from_be(from.ip)),
            u16::from_be(from.port),
            if rc.is_ok() { "ok" } else { "failed" },
            rc.err().unwrap_or_default(),
            interface,
            snap.intent.id,
            snap.intent.scene,
            snap.adv_len
        );
    }
}
fn ap_worker(wake: i32, tcp: Fd, udp: Fd) {
    let mut clients: Clients = [const { None }; CLIENTS];
    loop {
        let mut g = lock();
        if g.stopping {
            break;
        }
        let dirty = std::mem::take(&mut g.dirty);
        let mask = std::mem::take(&mut g.reject);
        let snap = g.info;
        drop(g);
        let mut dropped = false;
        for i in 0..CLIENTS {
            if clients[i]
                .as_ref()
                .is_some_and(|c| mask & (1 << c.slot) != 0)
            {
                remove(&mut clients, i);
                dropped = true;
            }
        }
        if dirty && !dropped {
            broadcast(&clients, &snap);
        }
        let mut fds = [PollFd::default(); 3 + CLIENTS];
        let mut map = [0; CLIENTS];
        fds[0] = PollFd::input(wake);
        fds[1] = PollFd::input(udp.0);
        fds[2] = PollFd::input(tcp.0);
        let mut count = 3;
        for (i, c) in clients.iter().enumerate() {
            if let Some(c) = c {
                map[count - 3] = i;
                fds[count] = PollFd::input(c.stream.fd.0);
                count += 1;
            }
        }
        match ready(&mut fds[..count], 250, false) {
            Err(EINTR) => continue,
            Err(_) => break,
            Ok(_) => {}
        }
        if fds[0].revents & POLLIN != 0 {
            Wake::drain(wake);
        }
        if fds[1].revents & POLLIN != 0 {
            udp.datagrams(SCAN, |from, _| answer_scan(&udp, from));
        }
        if fds[2].revents & POLLIN != 0 {
            accept_clients(&tcp, &mut clients);
        }
        let now = now_ms();
        for (p, i) in fds[3..count].iter().zip(map) {
            if !client_input(&mut clients, i, now, p.revents) {
                remove(&mut clients, i);
            }
        }
    }
}

fn station_update(mut next: Info) -> bool {
    next.sanitize(0);
    let mut g = lock();
    if g.stopping {
        return false;
    }
    for (i, node) in next.nodes.iter().enumerate() {
        let was = g.state != Station && g.info.nodes[i].connected != 0;
        let now = node.connected != 0;
        if was != now {
            g.changes[i] |= if now { 1 } else { 2 };
        }
    }
    g.info = next;
    if g.state == Station {
        g.state = Connected;
    }
    CHANGE.notify_all();
    let event = g.event;
    drop(g);
    signal(event);
    true
}
fn station_worker(wake: i32, fd: Fd) {
    let mut stream = Stream::new(fd);
    let mut body = [0u8; PAYLOAD];
    'reader: while !lock().stopping {
        let mut fds = [PollFd::input(wake), PollFd::input(stream.fd.0)];
        match ready(&mut fds, 250, false) {
            Err(EINTR) => continue,
            Err(_) => break,
            Ok(_) => {}
        }
        if fds[0].revents & POLLIN != 0 {
            Wake::drain(wake);
        }
        if fds[1].revents & PEER_EVENTS == 0 {
            continue;
        }
        if !stream.receive() {
            break;
        }
        loop {
            match stream.next(&mut body) {
                Err(()) => break 'reader,
                Ok(None) => break,
                Ok(Some(frame)) => {
                    if frame.kind == SYNC
                        && let Some(next) = Info::decode(&body[..frame.len])
                        && !station_update(next)
                    {
                        break 'reader;
                    }
                }
            }
        }
    }
    drop(stream);
    let mut g = lock();
    g.reader_open = false;
    let mut event = 0;
    if !g.stopping && g.state == Connected {
        g.state = Station;
        g.reason = 4;
        event = g.event;
    }
    CHANGE.notify_all();
    drop(g);
    signal(event);
}

// Guest pointers are borrowed only for one ABI call. Copy integer-only
// records with unaligned access, and never retain guest references in a worker.
unsafe fn read_arg<T: Copy>(p: Arg) -> T {
    unsafe { p.cast::<T>().read_unaligned() }
}
unsafe fn put<T>(p: *mut T, v: T) {
    if !p.is_null() {
        unsafe { p.write_unaligned(v) };
    }
}

extern "C" fn init() -> u32 {
    if !lan() {
        return FAIL;
    }
    unsafe { dm_net_set_ldn_peers(Some(room_peers)) };
    let mut g = lifecycle();
    if g.state != State::None {
        return INVALID_STATE;
    }
    *g = Room {
        state: Init,
        event: g.event,
        ..Default::default()
    };
    for counter in [&LOG_AP, &LOG_ADV, &LOG_SCAN] {
        counter.store(0, Relaxed);
    }
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_ldn_teardown() {
    let mut g = stop(lifecycle());
    *g = Room {
        reason: g.reason,
        ..Default::default()
    };
}
extern "C" fn state() -> i32 {
    guest_lock().state as i32
}
extern "C" fn reason() -> i32 {
    guest_lock().reason
}
unsafe extern "C" fn attach(event: Ptr) {
    let enabled = lan();
    unsafe { hle_bind_system_event(event, enabled.into()) };
    if enabled {
        guest_lock().event = event as usize;
    }
}
extern "C" fn protocol(value: u32) -> u32 {
    if !lan() {
        return FAIL;
    }
    if value > 4 {
        return INVALID_ARG;
    }
    if guest_lock().state == Init {
        0
    } else {
        INVALID_STATE
    }
}
extern "C" fn restriction(value: i32) -> u32 {
    if !lan() {
        return FAIL;
    }
    if !matches!(value, 0 | 1) {
        return INVALID_ARG;
    }
    let mut g = guest_lock();
    if g.state != Init {
        return INVALID_STATE;
    }
    g.restriction = value;
    0
}
fn open_role(next: State) -> u32 {
    if !lan() {
        return FAIL;
    }
    let mut g = lifecycle();
    if g.state != Init {
        return INVALID_STATE;
    }
    g.state = next;
    g.reason = 0;
    if next == Ap {
        g.clear_info();
    }
    notify(g)
}
extern "C" fn open_ap() -> u32 {
    open_role(Ap)
}
extern "C" fn open_station() -> u32 {
    open_role(Station)
}
fn leave(valid: &[State], next: State) -> u32 {
    if !lan() {
        return FAIL;
    }
    let g = lifecycle();
    if !valid.contains(&g.state) {
        return INVALID_STATE;
    }
    let mut g = stop(g);
    g.state = next;
    if next == Station {
        g.reason = 1;
    }
    g.clear_info();
    notify(g)
}
extern "C" fn close_ap() -> u32 {
    leave(&[Ap, Created], Init)
}
extern "C" fn close_station() -> u32 {
    leave(&[Station, Connected], Init)
}
extern "C" fn disconnect() -> u32 {
    leave(&[Connected], Station)
}
extern "C" fn destroy() -> u32 {
    leave(&[Created], Ap)
}

fn listeners() -> Option<(Fd, Fd, u16, Wake)> {
    let tcp = Fd::open(SOCK_STREAM);
    let udp = Fd::open(SOCK_DGRAM);
    let (tcp, udp) = (tcp?, udp?);
    if !tcp.defaults()
        || !udp.defaults()
        || !tcp.set(SOL_SOCKET, SO_REUSEADDR, 1)
        || !udp.set(SOL_SOCKET, SO_REUSEADDR, 1)
        || !tcp.bind(PORT)
        || unsafe { listen(tcp.0, CLIENTS as i32) } < 0
    {
        return None;
    }
    let mut bound = Address::default();
    if unsafe { getsockname(tcp.0, ptr::from_mut(&mut bound).cast(), &mut 16) } < 0
        || bound.port == 0
    {
        return None;
    }
    let port = u16::from_be(bound.port);
    if !udp.bind(port) {
        return None;
    }
    Some((tcp, udp, port, Wake::open()?))
}
fn random_parameter() -> Parameter {
    let mut p = Parameter::default();
    unsafe {
        arc4random_buf(p.session.as_mut_ptr().cast(), 16);
        arc4random_buf(p.data.as_mut_ptr().cast(), 16);
    }
    p
}
unsafe extern "C" fn create(cfg: Arg, sec: Arg, user: Arg) -> u32 {
    unsafe { create_private(cfg, sec, ptr::null(), user, 0, ptr::null()) }
}
unsafe extern "C" fn create_private(
    cfg: Arg,
    sec: Arg,
    param: Arg,
    user: Arg,
    _count: i32,
    _addresses: Arg,
) -> u32 {
    if !lan() {
        return FAIL;
    }
    if cfg.is_null() || sec.is_null() || user.is_null() {
        return INVALID_ARG;
    }
    let Some((ip, _)) = local_ip() else {
        return FAIL;
    };
    let mut g = lifecycle();
    if g.state != Ap {
        return INVALID_STATE;
    }
    let Some((tcp, udp, port, wake)) = listeners() else {
        return FAIL;
    };
    let cfg: Config = unsafe { read_arg(cfg) };
    let param: Parameter = if param.is_null() {
        random_parameter()
    } else {
        unsafe { read_arg(param) }
    };
    let ip = u32::from_be(ip);
    let mut info = Info {
        intent: Intent {
            id: lcid(cfg.intent.id),
            ..cfg.intent
        },
        session: param.session,
        parameter: param.data,
        bssid: mac(ip),
        channel: if cfg.channel == 0 { 6 } else { cfg.channel },
        level: 3,
        kind: 2,
        mode: unsafe { read_arg::<u16>(sec) }.max(1),
        policy: if g.info.policy <= 3 { g.info.policy } else { 0 },
        adv_len: g.info.adv_len,
        adv: g.info.adv,
        max: if (1..=8).contains(&cfg.max) {
            cfg.max
        } else {
            8
        },
        count: 1,
        nodes: std::array::from_fn(|i| Node::vacant(i as u8)),
        ..Default::default()
    };
    info.ssid.length = 32;
    info.ssid.raw[..32]
        .copy_from_slice(format!("{:016x}{:016x}", param.session[0], param.session[1]).as_bytes());
    let name: [u8; 32] = unsafe { read_arg(user) };
    info.nodes[0] = Node::new(0, ip, info.bssid, &name, cfg.version);
    let Some(worker) = Worker::spawn(wake, move |fd| ap_worker(fd, tcp, udp)) else {
        return FAIL;
    };
    g.worker = Some(worker);
    g.info = info;
    g.changes = [1, 0, 0, 0, 0, 0, 0, 0];
    g.state = Created;
    notify(g);
    log!(
        "created network on port {} (lcid {:016x}, scene {}, max {} nodes, adv {} bytes)",
        port,
        info.intent.id,
        info.intent.scene,
        info.max,
        info.adv_len
    );
    0
}

#[derive(Default)]
struct Probes {
    peers: usize,
    sent: usize,
    error: i32,
}
impl Probes {
    fn send(&mut self, fd: &Fd, local: u32, mask: u32, broadcast: bool) {
        let mut pkt = [0; BUFFER];
        let n = encode(SCAN, &[], &mut pkt);
        let pkt = &pkt[..n];
        if broadcast {
            let directed = local | !mask;
            if directed != 0
                && directed != local
                && fd
                    .send_udp(pkt, Address::new(directed, PORT), 0, local)
                    .is_ok()
            {
                self.sent += 1;
            }
            if fd
                .send_udp(pkt, Address::new(u32::MAX, PORT), 0, local)
                .is_ok()
            {
                self.sent += 1;
            }
        }
        let mut peers = [0; PEERS];
        self.peers = unsafe { dm_net_lan_peer_addresses(peers.as_mut_ptr(), PEERS) };
        for ip in peers.into_iter().take(self.peers) {
            if ip == 0 || ip == local {
                continue;
            }
            let interface = unsafe { dm_net_lan_peer_interface(ip) };
            if interface == 0 {
                continue;
            }
            match fd.send_udp(pkt, Address::new(ip, PORT), interface, 0) {
                Ok(()) => self.sent += 1,
                Err(e) if self.error == 0 => self.error = e,
                _ => {}
            }
        }
    }
}

unsafe fn discover(out: Ptr, count: *mut i32, max: i32, filter: Arg, private: bool) -> u32 {
    unsafe { put(count, 0) };
    if !lan() {
        return FAIL;
    }
    if out.is_null() || count.is_null() || max <= 0 {
        return INVALID_ARG;
    }
    if guest_lock().state == State::None {
        return INVALID_STATE;
    }
    let Some((local, mask)) = local_ip() else {
        return 0;
    };
    let Some(fd) = Fd::open(SOCK_DGRAM) else {
        return FAIL;
    };
    if !fd.defaults() {
        return FAIL;
    }
    let bcast = fd.set(SOL_SOCKET, SO_BROADCAST, 1);
    if !fd.bind(0) {
        return FAIL;
    }
    let start = now_ms();
    let mut next = start;
    let mut probes = Probes::default();
    let mut found = Vec::<Info>::with_capacity(16);
    loop {
        let now = now_ms();
        if now >= next {
            probes.send(&fd, local, mask, bcast);
            next = now + 200;
        }
        let elapsed = now.saturating_sub(start);
        if elapsed >= 800 {
            break;
        }
        if ready(&mut [PollFd::input(fd.0)], (800 - elapsed).min(50), true).unwrap_or(0) <= 0 {
            continue;
        }
        fd.datagrams(SCAN_RESP, |source, body| {
            let Some(mut info) = Info::decode(body) else {
                return;
            };
            info.sanitize(u32::from_be(source.ip));
            if let Some(prev) = found
                .iter_mut()
                .find(|prev| prev.session == info.session && prev.nodes[0].ip == info.nodes[0].ip)
            {
                *prev = info;
            } else if found.len() < 16 {
                found.push(info);
            }
        });
    }
    drop(fd);
    let f = if filter.is_null() {
        unsafe { std::mem::zeroed::<Filter>() }
    } else {
        unsafe { read_arg(filter) }
    };
    let mut written = 0;
    for info in found
        .iter()
        .filter(|i| i.matches(&f, private))
        .take(max as usize)
    {
        unsafe { out.cast::<Info>().add(written).write_unaligned(*info) };
        written += 1;
    }
    unsafe { put(count, written as i32) };
    if LOG_SCAN.fetch_add(1, Relaxed) < 16 {
        log!(
            "scan{} peers={} sent={} bcast={} rx={} matched={} (flag=0x{:x} lcid={:016x} scene={} nettype={} {}={})",
            if private { "(private)" } else { "" },
            probes.peers,
            probes.sent,
            bcast as u8,
            found.len(),
            written,
            f.flag,
            lcid(f.intent.id),
            f.intent.scene,
            f.kind,
            if probes.error == 0 { "ok" } else { "err" },
            probes.error
        );
        if written == 0
            && let Some(first) = found.first()
        {
            log!(
                "scan filtered out {} network(s) (first: lcid={:016x} scene={} nettype={} adv={})",
                found.len(),
                first.intent.id,
                first.intent.scene,
                first.kind,
                first.adv_len
            );
        }
    }
    0
}
unsafe extern "C" fn scan(out: Ptr, n: *mut i32, max: i32, f: Arg, _channel: i32) -> u32 {
    unsafe { discover(out, n, max, f, false) }
}
unsafe extern "C" fn scan_private(out: Ptr, n: *mut i32, max: i32, f: Arg, _channel: i32) -> u32 {
    unsafe { discover(out, n, max, f, true) }
}

unsafe extern "C" fn join_room(info: Arg, _sec: Arg, user: Arg, version: i32, _opt: i32) -> u32 {
    if !lan() {
        return FAIL;
    }
    if info.is_null() || user.is_null() {
        return INVALID_ARG;
    }
    let info: Info = unsafe { read_arg(info) };
    if info.count == 0 || info.nodes[0].ip == 0 {
        return CONNECT_FAILED;
    }
    let Some((local, _)) = local_ip() else {
        return CONNECT_FAILED;
    };
    let host = info.nodes[0].ip.to_be();
    let interface = unsafe { dm_net_lan_peer_interface(host) };
    if unsafe { dm_net_lan_peer_interface(host) } == 0 || interface == 0 {
        return CONNECT_FAILED;
    }
    let g = lifecycle();
    if g.state != Station {
        return INVALID_STATE;
    }
    drop(stop(g));
    let Some(fd) = Fd::open(SOCK_STREAM) else {
        return CONNECT_FAILED;
    };
    if !fd.defaults() || !fd.set(0, IP_BOUND_IF, interface) {
        return CONNECT_FAILED;
    }
    let address = Ipv4Addr::from(info.nodes[0].ip);
    if let Err(err) = fd.connect(Address::new(host, PORT)) {
        log!("connect to {address}:{PORT} failed (tcp errno {err}, if={interface})");
        return CONNECT_FAILED;
    }
    let name: [u8; 32] = unsafe { read_arg(user) };
    let ip = u32::from_be(local);
    let node = Node::new(0, ip, mac(ip), &name, version as u16);
    let mut pkt = [0; BUFFER];
    let n = encode(CONNECT, node.bytes(), &mut pkt);
    if !fd.send_tcp(&pkt[..n], true) {
        log!(
            "connect to {address}:{PORT} failed (send Connect errno {})",
            errno()
        );
        return CONNECT_FAILED;
    }

    let mut g = lifecycle();
    if g.state != Station || g.worker.is_some() {
        return INVALID_STATE;
    }
    let Some(wake) = Wake::open() else {
        return CONNECT_FAILED;
    };
    g.reason = 0;
    g.changes.fill(0);
    let Some(worker) = Worker::spawn(wake, move |wake| station_worker(wake, fd)) else {
        return CONNECT_FAILED;
    };
    let reader = worker.handle.thread().id();
    // A close and reopen may race the first Sync. A waiter must never
    // claim a new connection or join a replacement worker.
    let current = |g: &Room| {
        g.worker
            .as_ref()
            .is_some_and(|w| w.handle.thread().id() == reader)
    };
    g.worker = Some(worker);
    g.reader_open = true;
    // Stop waiting when the peer closes, even if no Sync ever arrived.
    let (mut g, _) = waiting(|| {
        CHANGE
            .wait_timeout_while(g, Duration::from_secs(2), |g| {
                g.state == Station && g.reader_open && current(g)
            })
            .unwrap_or_else(|e| e.into_inner())
    });
    let connected = g.state == Connected && current(&g);
    let (count, max) = (g.info.count, g.info.max);
    if !connected && current(&g) {
        g = stop(g);
    }
    drop(g);
    if connected {
        log!("connected to {address}:{PORT} ({count}/{max} nodes)");
        0
    } else {
        log!("connect to {address}:{PORT} failed (no SyncNetwork)");
        CONNECT_FAILED
    }
}
unsafe extern "C" fn join_private(
    cfg: Arg,
    sec: Arg,
    param: Arg,
    user: Arg,
    version: i32,
    opt: i32,
) -> u32 {
    if !lan() {
        return FAIL;
    }
    if cfg.is_null() || sec.is_null() || param.is_null() || user.is_null() {
        return INVALID_ARG;
    }
    if guest_lock().state != Station {
        return INVALID_STATE;
    }
    let intent = unsafe { read_arg::<Config>(cfg) }.intent;
    let session = unsafe { read_arg::<Parameter>(param) }.session;
    let f = Filter {
        intent,
        session,
        kind: 2,
        flag: 1 | 2 | 4 | 32,
        ..unsafe { std::mem::zeroed() }
    };
    let mut target = Info::default();
    let mut n = 0;
    let rc = unsafe {
        discover(
            ptr::from_mut(&mut target).cast(),
            &mut n,
            1,
            ptr::from_ref(&f).cast(),
            true,
        )
    };
    if rc != 0 {
        return if rc == INVALID_STATE {
            rc
        } else {
            CONNECT_FAILED
        };
    }
    if n < 1 {
        log!(
            "private connect: no room matching lcid {:016x} scene {}",
            lcid(intent.id),
            intent.scene
        );
        return CONNECT_FAILED;
    }
    log!(
        "private connect: matched room for lcid {:016x} scene {}, joining",
        lcid(intent.id),
        intent.scene
    );
    unsafe { join_room(ptr::from_ref(&target).cast(), sec, user, version, opt) }
}

unsafe extern "C" fn network_info(out: Ptr) -> u32 {
    unsafe { network_updates(out, ptr::null_mut(), 0) }
}
unsafe extern "C" fn network_updates(out: Ptr, updates: Ptr, count: i32) -> u32 {
    if !lan() {
        return FAIL;
    }
    if out.is_null() || (!updates.is_null() && count < 0) {
        return INVALID_ARG;
    }
    let mut g = guest_lock();
    if !g.active() {
        return INVALID_STATE;
    }
    unsafe { put(out.cast(), g.info) };
    if !updates.is_null() && count > 0 {
        for (i, &change) in g.changes.iter().take(count as usize).enumerate() {
            unsafe { put(updates.cast::<u64>().add(i), u64::from(change)) };
        }
        g.changes.fill(0);
    }
    0
}
unsafe extern "C" fn ipv4(ip: *mut u32, mask: *mut u32) -> u32 {
    unsafe {
        put(ip, 0);
        put(mask, 0);
    }
    if !lan() {
        return FAIL;
    }
    if guest_lock().state == State::None {
        return INVALID_STATE;
    }
    let Some((addr, subnet)) = local_ip() else {
        return FAIL;
    };
    unsafe {
        put(ip, u32::from_be(addr));
        put(mask, u32::from_be(subnet));
    }
    0
}
unsafe fn field<T>(out: Ptr, f: fn(&Info) -> T) -> u32 {
    if !lan() {
        return FAIL;
    }
    if out.is_null() {
        return INVALID_ARG;
    }
    let g = guest_lock();
    if !g.active() {
        return INVALID_STATE;
    }
    unsafe { put(out.cast(), f(&g.info)) };
    0
}
unsafe extern "C" fn parameter(out: Ptr) -> u32 {
    unsafe { field(out, Info::parameter) }
}
unsafe extern "C" fn config(out: Ptr) -> u32 {
    unsafe { field(out, Info::config) }
}
unsafe extern "C" fn advertise(data: Arg, len: u64) -> u32 {
    if !lan() {
        return FAIL;
    }
    if (len != 0 && data.is_null()) || len > 384 {
        return INVALID_ARG;
    }
    let mut g = guest_lock();
    let state = g.state;
    if !matches!(state, Ap | Created) {
        return INVALID_STATE;
    }
    g.info.adv.fill(0);
    if len != 0 {
        unsafe { ptr::copy_nonoverlapping(data.cast(), g.info.adv.as_mut_ptr(), len as usize) };
    }
    g.info.adv_len = len as u16;
    let event = g.changed();
    drop(g);
    signal(event);
    if LOG_ADV.fetch_add(1, Relaxed) < 8 {
        log!("set advertise data ({} bytes, state {})", len, state as i32);
    }
    0
}
extern "C" fn policy(p: i32) -> u32 {
    if !lan() {
        return FAIL;
    }
    if !(0..=3).contains(&p) {
        return INVALID_ARG;
    }
    let mut g = guest_lock();
    if g.state == State::None {
        return INVALID_STATE;
    }
    g.info.policy = p as u8;
    let event = g.changed();
    drop(g);
    signal(event);
    0
}
extern "C" fn add_filter(value: u64) -> u32 {
    if !lan() {
        return FAIL;
    }
    let mut g = guest_lock();
    if g.state == State::None {
        return INVALID_STATE;
    }
    let [a, b, c, d, e, f, _, _] = value.to_le_bytes();
    let mac = [a, b, c, d, e, f];
    if !g.filters.contains(&mac) {
        if g.filters.len() >= 8 {
            return FAIL;
        }
        g.filters.push(mac);
    }
    0
}
extern "C" fn clear_filters() -> u32 {
    if !lan() {
        return FAIL;
    }
    let mut g = guest_lock();
    if g.state == State::None {
        return INVALID_STATE;
    }
    g.filters.clear();
    0
}
extern "C" fn reject(ip: u32) -> u32 {
    if !lan() {
        return FAIL;
    }
    let mut g = guest_lock();
    if g.state != Created {
        return INVALID_STATE;
    }
    let mut mask = 0;
    for (i, node) in g.info.nodes.iter().enumerate().skip(1) {
        if node.connected != 0 && node.ip == ip {
            mask |= 1 << i;
        }
    }
    if mask != 0 {
        g.reject |= mask;
        g.wake();
    }
    0
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
pub(crate) static feo_ldn_services:[Entry;29]=[
service!(c"_ZN2nn3ldn10InitializeEv", c"local wireless: offline cut; ldn_mitm LAN protocol under DM_NETWORK=lan", init() -> u32),
service!(c"_ZN2nn3ldn11SetProtocolENS0_8ProtocolE", c"local wireless: accepts guest protocol selection without changing the LAN transport", protocol(u32) -> u32),
service!(c"_ZN2nn3ldn8FinalizeEv", c"local wireless: closes active AP/station sessions", dm_ldn_teardown()),
service!(c"_ZN2nn3ldn8GetStateEv", c"local wireless: current nn::ldn::State (0 offline)", state() -> i32),
service!(c"_ZN2nn3ldn22AttachStateChangeEventEPNS_2os15SystemEventTypeE", c"local wireless state event: quiet offline; autoclear signaled on state/node changes in DM_NETWORK=lan", attach(Ptr)),
service!(c"_ZN2nn3ldn11OpenStationEv", c"local wireless: station role under DM_NETWORK=lan, else offline cut", open_station() -> u32),
service!(c"_ZN2nn3ldn12CloseStationEv", c"local wireless: closes station role", close_station() -> u32),
service!(c"_ZN2nn3ldn15OpenAccessPointEv", c"local wireless: access point role under DM_NETWORK=lan, else offline cut", open_ap() -> u32),
service!(c"_ZN2nn3ldn16CloseAccessPointEv", c"local wireless: closes access point role", close_ap() -> u32),
service!(c"_ZN2nn3ldn10DisconnectEv", c"local wireless: leaves joined network", disconnect() -> u32),
service!(c"_ZN2nn3ldn14DestroyNetworkEv", c"local wireless: tears down hosted network", destroy() -> u32),
service!(c"_ZN2nn3ldn4ScanEPNS0_11NetworkInfoEPiiRKNS0_10ScanFilterEi", c"local wireless scan: ldn_mitm UDP Scan under DM_NETWORK=lan, else 0 found (cut)", scan(Ptr, *mut i32, i32, Arg, i32) -> u32),
service!(c"_ZN2nn3ldn11ScanPrivateEPNS0_11NetworkInfoEPiiRKNS0_10ScanFilterEi", c"local wireless private scan: shares Scan under DM_NETWORK=lan, else 0 found (cut)", scan_private(Ptr, *mut i32, i32, Arg, i32) -> u32),
service!(c"_ZN2nn3ldn13CreateNetworkERKNS0_13NetworkConfigERKNS0_14SecurityConfigERKNS0_10UserConfigE", c"local wireless: creates hosted LAN room under DM_NETWORK=lan, else offline cut", create(Arg, Arg, Arg) -> u32),
service!(c"_ZN2nn3ldn20CreateNetworkPrivateERKNS0_13NetworkConfigERKNS0_14SecurityConfigERKNS0_17SecurityParameterERKNS0_10UserConfigEiPKNS0_12AddressEntryE", c"local wireless: creates hosted private LAN room under DM_NETWORK=lan, else offline cut", create_private(Arg, Arg, Arg, Arg, i32, Arg) -> u32),
service!(c"_ZN2nn3ldn7ConnectERKNS0_11NetworkInfoERKNS0_14SecurityConfigERKNS0_10UserConfigEiNS0_13ConnectOptionE", c"local wireless: connects to scanned host over TCP 11452 under DM_NETWORK=lan, else offline cut", join_room(Arg, Arg, Arg, i32, i32) -> u32),
service!(c"_ZN2nn3ldn14ConnectPrivateERKNS0_13NetworkConfigERKNS0_14SecurityConfigERKNS0_17SecurityParameterERKNS0_10UserConfigEiNS0_13ConnectOptionE", c"local wireless: connects to room matching NetworkConfig and SecurityParameter over TCP 11452 under DM_NETWORK=lan, else offline cut", join_private(Arg, Arg, Arg, Arg, i32, i32) -> u32),
service!(c"_ZN2nn3ldn14GetNetworkInfoEPNS0_11NetworkInfoE", c"local wireless: current NetworkInfo", network_info(Ptr) -> u32),
service!(c"_ZN2nn3ldn14GetNetworkInfoEPNS0_11NetworkInfoEPNS0_16NodeLatestUpdateEi", c"local wireless: current NetworkInfo with per-node change tracking", network_updates(Ptr, Ptr, i32) -> u32),
service!(c"_ZN2nn3ldn14GetIpv4AddressEPNS0_11Ipv4AddressEPNS0_10SubnetMaskE", c"local wireless: host IPv4 address and mask (host byte order)", ipv4(*mut u32, *mut u32) -> u32),
service!(c"_ZN2nn3ldn20GetSecurityParameterEPNS0_17SecurityParameterE", c"local wireless: security parameter of active room", parameter(Ptr) -> u32),
service!(c"_ZN2nn3ldn16SetAdvertiseDataEPKvm", c"local wireless: updates AP advertise data and syncs stations", advertise(Arg, u64) -> u32),
service!(c"_ZN2nn3ldn19GetDisconnectReasonEv", c"local wireless: last disconnect reason", reason() -> i32),
service!(c"_ZN2nn3ldn20AddAcceptFilterEntryENS0_10MacAddressE", c"local wireless: adds MAC entry to AP accept filter", add_filter(u64) -> u32),
service!(c"_ZN2nn3ldn17ClearAcceptFilterEv", c"local wireless: clears AP accept filter", clear_filters() -> u32),
service!(c"_ZN2nn3ldn22SetStationAcceptPolicyENS0_12AcceptPolicyE", c"local wireless: sets AP station accept policy", policy(i32) -> u32),
service!(c"_ZN2nn3ldn6RejectENS0_11Ipv4AddressE", c"local wireless: disconnects station matching IPv4 address", reject(u32) -> u32),
service!(c"_ZN2nn3ldn16GetNetworkConfigEPNS0_13NetworkConfigE", c"local wireless: network config of active room", config(Ptr) -> u32),
service!(c"_ZN2nn3ldn32SetWirelessControllerRestrictionENS0_29WirelessControllerRestrictionE", c"local wireless: records wireless controller restriction policy (no host controller limit)", restriction(i32) -> u32),
];
