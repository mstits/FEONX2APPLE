// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Network-mode BSD transport, derived from dm/host/hle_net_backend.c.
//! The guest-facing service in net.rs handles offline sockets. Here, native
//! sockets stay nonblocking, even for guest calls that wait for readiness.
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, null, null_mut},
    sync::{
        Mutex, MutexGuard, TryLockError,
        atomic::{
            AtomicI32, AtomicPtr, AtomicU32,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
    },
};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;
type Peers = unsafe extern "C" fn(*mut u32, usize) -> usize;
type Result<T> = std::result::Result<T, i32>; // Horizon errno

const BASE: i32 = 128;
const END: i32 = 1024;
const CAP: usize = 16;
const SLICE: i32 = 100;
const STREAM: i32 = 1;
const DGRAM: i32 = 2;
const EVENT: i32 = 16;
const LAN: i32 = 1;
const SOL: i32 = 0xffff;
const NOSIGPIPE: i32 = 0x1022;
const SO_ERROR: i32 = 0x1007;
const TTL: i32 = 4;
const BOUND_IF: i32 = 25;
const PKTINFO: i32 = 26;
const PEEK: i32 = 2;
const WAITALL: i32 = 0x40;
const DONTWAIT: i32 = 0x80;
const POLLIN: i16 = 1;
const POLLOUT: i16 = 4;
const URGENT: i16 = 2 | 0x80;
const NVAL: i16 = 0x20;
const AGAIN: i32 = 11;
const BAD_FD: i32 = 9;
const UNREACHABLE: i32 = 101;
const NO_ADDRESS: i32 = 99;
const IN_PROGRESS: i32 = 115;

#[repr(C)]
struct Hooks {
    start: Option<unsafe extern "C" fn()>,
    interface: Option<unsafe extern "C" fn(u32) -> u32>,
    addresses: Option<Peers>,
    wifi: Option<unsafe extern "C" fn(*mut u32, *mut u32) -> i32>,
}

// Apple silicon Darwin layouts. Address and port fields stay in network order.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Address {
    len: u8,
    family: u8,
    port: u16,
    ip: u32,
    zero: [u8; 8],
}
#[repr(C)]
struct Interface {
    next: *const Interface,
    name: Text,
    flags: u32,
    address: *const Address,
    mask: *const Address,
    destination: Ptr,
    data: Ptr,
}
#[repr(C)]
struct Iovec {
    base: Ptr,
    len: usize,
}
#[repr(C)]
#[derive(Default)]
struct Control {
    len: u32,
    level: i32,
    kind: i32,
    index: u32,
    source: u32,
    destination: u32,
}
#[repr(C)]
struct Message {
    name: Ptr,
    name_len: u32,
    io: *mut Iovec,
    count: i32,
    control: *mut Control,
    control_len: u32,
    flags: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Kevent {
    ident: usize,
    filter: i16,
    flags: u16,
    fflags: u32,
    data: isize,
    udata: usize,
}
#[repr(C)]
#[derive(Default)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}
const _: () = {
    assert!(size_of::<Address>() == 16);
    assert!(size_of::<Interface>() == 56);
    assert!(size_of::<Control>() == 24);
    assert!(size_of::<Message>() == 48);
    assert!(size_of::<PollFd>() == 8);
    assert!(size_of::<Kevent>() == 32);
};

unsafe extern "C" {
    fn dm_sk_set_errno(error: i32);
    fn dm_guest_write_prepare(addr: Ptr, len: usize);
    fn dm_thread_native_wait(entering: i32);
    fn __error() -> *mut i32;
    fn getenv(name: Text) -> *mut c_char;
    fn clock_gettime(clock: u32, ts: *mut Timespec) -> i32;
    fn getifaddrs(list: *mut Ptr) -> i32;
    fn freeifaddrs(list: Ptr);
    fn if_nametoindex(name: Text) -> u32;
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn socketpair(domain: i32, kind: i32, protocol: i32, pair: *mut i32) -> i32;
    fn fcntl(fd: i32, command: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn shutdown(fd: i32, how: i32) -> i32;
    fn bind(fd: i32, address: Arg, len: u32) -> i32;
    fn connect(fd: i32, address: Arg, len: u32) -> i32;
    fn disconnectx(fd: i32, assoc: u32, conn: u32) -> i32;
    fn listen(fd: i32, backlog: i32) -> i32;
    fn accept(fd: i32, address: Ptr, len: *mut u32) -> i32;
    fn getsockname(fd: i32, address: Ptr, len: *mut u32) -> i32;
    fn getpeername(fd: i32, address: Ptr, len: *mut u32) -> i32;
    fn getsockopt(fd: i32, level: i32, option: i32, value: Ptr, len: *mut u32) -> i32;
    fn setsockopt(fd: i32, level: i32, option: i32, value: Arg, len: u32) -> i32;
    fn recv(fd: i32, data: Ptr, len: usize, flags: i32) -> isize;
    fn send(fd: i32, data: Arg, len: usize, flags: i32) -> isize;
    fn recvfrom(fd: i32, data: Ptr, len: usize, flags: i32, address: Ptr, alen: *mut u32) -> isize;
    fn sendto(fd: i32, data: Arg, len: usize, flags: i32, address: Arg, alen: u32) -> isize;
    fn recvmsg(fd: i32, message: Ptr, flags: i32) -> isize;
    fn sendmsg(fd: i32, message: Arg, flags: i32) -> isize;
    fn poll(fds: *mut PollFd, count: u32, timeout: i32) -> i32;
    fn kqueue() -> i32;
    fn kevent(
        fd: i32,
        changes: *const Kevent,
        nchanges: i32,
        events: *mut Kevent,
        n: i32,
        timeout: *const Timespec,
    ) -> i32;
}

// Follow dm_host_mutex_lock. Only contended locks release the guest core,
// preserving an enclosing host-work scope across the wait.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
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
            let g = m.lock().unwrap_or_else(|e| e.into_inner());
            (*work).fetch_sub(1, SeqCst);
            g
        },
    }
}

static HOOKS: AtomicPtr<Hooks> = AtomicPtr::new(null_mut());
static LDN: Mutex<Option<Peers>> = Mutex::new(None);
static MODE: AtomicI32 = AtomicI32::new(-1);
static INIT: Mutex<()> = Mutex::new(());

#[unsafe(no_mangle)]
extern "C" fn dm_net_set_lan_hooks(hooks: Arg) {
    HOOKS.store(hooks.cast_mut().cast(), Release);
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_set_ldn_peers(callback: Option<Peers>) {
    *lock(&LDN) = callback;
}
fn hooks() -> Option<&'static Hooks> {
    // net_socket.h requires process-lifetime storage for this immutable table.
    unsafe { HOOKS.load(Acquire).as_ref() }
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_mode() -> i32 {
    let mode = MODE.load(Acquire);
    if mode >= 0 {
        return mode;
    }
    let _guard = lock(&INIT);
    let mode = MODE.load(Acquire);
    if mode >= 0 {
        return mode;
    }
    let value = unsafe { getenv(c"DM_NETWORK".as_ptr()) };
    let bytes = if value.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(value) }.to_bytes()
    };
    let mode = match bytes {
        b"lan" => {
            if let Some(start) = hooks().and_then(|h| h.start) {
                unsafe { start() }
            }
            LAN
        }
        b"online" => 2,
        _ => 0,
    };
    MODE.store(mode, Release);
    mode
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_enabled() -> i32 {
    i32::from(dm_net_mode() != 0)
}
fn lan() -> bool {
    dm_net_mode() == LAN
}

// Convert Darwin errno immediately, before any cleanup can change it.
// ENOTSUP (45) and EOPNOTSUPP (102) are distinct on Darwin.
fn translate(e: i32) -> i32 {
    match e {
        0..=2 | 4..=6 | 9 | 12..=14 | 16 | 17 | 19 | 22..=24 | 32 => e,
        35 => AGAIN,
        36 => IN_PROGRESS,
        37 => 114,
        38..=44 | 46..=58 | 60 | 61 => e + 50,
        63 => 36,
        64 | 65 => e + 48,
        78 => 38,
        84 => 75,
        89 => 125,
        102 => 95,
        _ => 5,
    }
}
fn check<T: Ord + Default>(n: T) -> Result<T> {
    if n < T::default() {
        Err(translate(unsafe { *__error() }))
    } else {
        Ok(n)
    }
}
// dm_sk_set_errno can call back into guest code. Invoke it after all guards
// and borrowed descriptors have been dropped.
fn report<T: From<i8>>(r: Result<T>) -> T {
    r.unwrap_or_else(|e| {
        unsafe { dm_sk_set_errno(e) };
        T::from(-1)
    })
}
fn now() -> u64 {
    let mut t = Timespec::default();
    unsafe { clock_gettime(6, &mut t) };
    t.seconds as u64 * 1000 + t.nanos as u64 / 1_000_000
}
fn slice(timeout: i64, start: u64) -> i32 {
    if timeout < 0 {
        return SLICE;
    }
    (timeout as u64)
        .saturating_sub(now().wrapping_sub(start))
        .min(SLICE as u64) as i32
}
fn wait_poll(fds: &mut [PollFd], ms: i32) -> Result<i32> {
    let p = if fds.is_empty() {
        null_mut()
    } else {
        fds.as_mut_ptr()
    };
    unsafe {
        dm_thread_native_wait(1);
        let result = check(poll(p, fds.len() as u32, ms));
        dm_thread_native_wait(0);
        result
    }
}

impl Address {
    fn new(ip: u32, port: u16) -> Self {
        Self {
            len: 16,
            family: 2,
            ip,
            port,
            zero: [0; 8],
        }
    }
    fn arg(&self) -> Arg {
        ptr::from_ref(self).cast()
    }
    fn out(&mut self) -> Ptr {
        ptr::from_mut(self).cast()
    }
    fn read(p: Arg, len: u32) -> Result<Self> {
        if p.is_null() {
            return Err(14);
        }
        if len < 16 {
            return Err(22);
        }
        // BSD accepts an uninitialized length byte. Never forward it or
        // guest padding to Darwin.
        let a = p.cast::<Self>();
        unsafe {
            if (&raw const (*a).family).read() != 2 {
                return Err(97);
            }
            let port = (&raw const (*a).port).read_unaligned();
            let ip = (&raw const (*a).ip).read_unaligned();
            Ok(Self::new(ip, port))
        }
    }
    fn write(self, p: Ptr, n: *mut u32) {
        if p.is_null() || n.is_null() {
            return;
        }
        let a = Self::new(self.ip, self.port);
        unsafe {
            ptr::copy_nonoverlapping(
                a.arg().cast::<u8>(),
                p.cast(),
                n.read_unaligned().min(16) as usize,
            );
            n.write_unaligned(16);
        }
    }
}
fn name(fd: i32, peer: bool) -> Result<Address> {
    let mut a = Address::default();
    let mut n = 16;
    unsafe {
        check(if peer {
            getpeername(fd, a.out(), &mut n)
        } else {
            getsockname(fd, a.out(), &mut n)
        })?
    };
    Ok(a)
}
fn source(fd: i32) -> u32 {
    name(fd, false).map_or(0, |a| a.ip)
}

// Both the discovery fallback and nifm use only eligible broadcast-capable
// IPv4 adapters. A missing or non-IPv4 mask does not disqualify a local IP.
fn interfaces(route: bool, mut visit: impl FnMut(Text, u32, u32, u32) -> bool) {
    unsafe {
        let mut list = null_mut();
        if getifaddrs(&mut list) != 0 {
            return;
        }
        let route = if route { route_source() } else { 0 };
        let mut cursor = list.cast::<Interface>().cast_const();
        while let Some(iface) = cursor.as_ref() {
            cursor = iface.next;
            if iface.address.is_null()
                || (*iface.address).family != 2
                // Require UP, RUNNING, BROADCAST. Exclude LOOPBACK and POINTOPOINT.
                || iface.flags & 0x5b != 0x43
                || iface.name.is_null()
            {
                continue;
            }
            let name = CStr::from_ptr(iface.name).to_bytes();
            if [b"pdp".as_slice(), b"utun", b"ipsec", b"awdl", b"llw"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                continue;
            }
            let mask = if !iface.mask.is_null() && (*iface.mask).family == 2 {
                (*iface.mask).ip
            } else {
                0
            };
            if visit(iface.name, (*iface.address).ip, mask, route) {
                break;
            }
        }
        freeifaddrs(list);
    }
}
fn loopback(ip: u32) -> bool {
    ip.to_ne_bytes()[0] == 127
}
fn lo0() -> u32 {
    static INDEX: AtomicU32 = AtomicU32::new(0);
    let mut index = INDEX.load(Relaxed);
    if index == 0 {
        index = unsafe { if_nametoindex(c"lo0".as_ptr()) };
        INDEX.store(index, Relaxed);
    }
    index
}
fn local_interface(addr: u32, directed: bool) -> u32 {
    if addr == 0 {
        return 0;
    }
    if loopback(addr) {
        return if directed { 0 } else { lo0() };
    }
    let mut index = 0;
    interfaces(false, |name, ip, mask, _| {
        let matches = if directed {
            mask != 0 && u32::from_be(!mask) > 1 && addr == (ip | !mask)
        } else {
            addr == ip
        };
        if matches {
            index = unsafe { if_nametoindex(name) }
        }
        index != 0
    });
    index
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_lan_peer_interface(addr: u32) -> u32 {
    if loopback(addr) {
        return lo0();
    }
    if let Some(callback) = hooks().and_then(|h| h.interface) {
        return unsafe { callback(addr) };
    }
    if addr == 0 || addr == u32::MAX || u32::from_be(addr) >> 28 == 14 {
        return 0;
    }
    let (mut index, mut best) = (0, 0);
    interfaces(false, |name, ip, mask, _| {
        if ip == addr {
            index = 0;
            return true;
        }
        let prefix = u32::from_be(mask);
        let network = ip & mask;
        let broadcast = ip | !mask;
        if mask != 0
            && (!prefix) > 1
            && addr & mask == network
            && addr != network
            && addr != broadcast
            && (index == 0 || prefix > best)
        {
            index = unsafe { if_nametoindex(name) };
            best = prefix;
        }
        false
    });
    index
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_lan_peer_addresses(out: *mut u32, cap: usize) -> usize {
    hooks()
        .and_then(|h| h.addresses)
        .map_or(0, |callback| unsafe { callback(out, cap) })
}

#[derive(Default)]
struct Config {
    at: u64,
    pair: Option<(u32, u32)>,
}
static CONFIG: Mutex<Config> = Mutex::new(Config { at: 0, pair: None });
fn route_source() -> u32 {
    // The route's source address is the local endpoint of a UDP connect
    // to a documentation address. This lookup sends no payload.
    let Ok(fd) = Fd::new(unsafe { socket(2, DGRAM, 0) }) else {
        return 0;
    };
    let dst = Address::new(0xc0000201u32.to_be(), 9u16.to_be());
    if unsafe { connect(fd.0, dst.arg(), 16) } != 0 {
        return 0;
    }
    name(fd.0, false)
        .ok()
        .filter(|a| a.family == 2)
        .map_or(0, |a| a.ip)
}
fn write_if<T>(p: *mut T, value: T) {
    if !p.is_null() {
        unsafe { p.write_unaligned(value) }
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_ipconfig(address: *mut u32, mask: *mut u32) -> i32 {
    write_if(address, 0);
    write_if(mask, 0);
    if dm_net_enabled() == 0 {
        return -1;
    }
    if lan()
        && let Some(wifi) = hooks().and_then(|h| h.wifi)
        && unsafe { wifi(address, mask) } == 0
    {
        return 0;
    }
    let mut cache = lock(&CONFIG);
    let time = now();
    if cache.at == 0 || time.wrapping_sub(cache.at) >= 1000 {
        let mut pair = None;
        interfaces(true, |_, ip, mask, route| {
            if pair.is_none() || ip == route {
                pair = Some((ip, mask))
            }
            route == 0 || ip == route
        });
        *cache = Config {
            at: time.max(1),
            pair,
        };
    }
    if let Some((ip, m)) = cache.pair {
        write_if(address, ip);
        write_if(mask, m);
        0
    } else {
        -1
    }
}

// Each table entry owns its descriptor. Calls duplicate it under the lock,
// then validate the generation after waits, even if the number was reused.
struct Fd(i32);
impl Fd {
    fn new(fd: i32) -> Result<Self> {
        check(fd).map(Self)
    }
    fn release(self) -> i32 {
        let fd = self.0;
        std::mem::forget(self);
        fd
    }
    fn configure(&self) -> Result<()> {
        unsafe {
            check(fcntl(self.0, 4, 4))?; // F_SETFL, O_NONBLOCK
            check(fcntl(self.0, 2, 1))?; // F_SETFD, FD_CLOEXEC
        }
        set_int(self.0, SOL, NOSIGPIPE, 1)
    }
}
impl Drop for Fd {
    fn drop(&mut self) {
        unsafe { close(self.0) };
    }
}
fn set_int(fd: i32, level: i32, option: i32, value: u32) -> Result<()> {
    check(unsafe { setsockopt(fd, level, option, ptr::from_ref(&value).cast(), 4) })?;
    Ok(())
}
#[derive(Clone, Copy, Default, PartialEq)]
enum Connection {
    #[default]
    None,
    Native,
    Broadcast,
}
#[derive(Clone, Copy)]
struct Slot {
    fd: i32,
    peer: i32,
    generation: u64,
    kind: i32,
    nonblock: bool,
    send_ms: i64,
    recv_ms: i64,
    count: u64,
    semaphore: bool,
    broadcast: bool,
    dontroute: bool,
    ttl: i32,
    no_offload: i32,
    connecting: bool,
    connect_error: i32,
    listener: bool,
    bound: u32,
    scope: u32,
    connection: Connection,
    remote: Address,
}
impl Slot {
    const fn new(kind: i32, nonblock: bool) -> Self {
        Self {
            fd: -1,
            peer: -1,
            generation: 0,
            kind,
            nonblock,
            send_ms: -1,
            recv_ms: -1,
            count: 0,
            semaphore: false,
            broadcast: false,
            dontroute: false,
            ttl: 64,
            no_offload: 0,
            connecting: false,
            connect_error: 0,
            listener: false,
            bound: 0,
            scope: 0,
            connection: Connection::None,
            remote: Address {
                len: 0,
                family: 0,
                port: 0,
                ip: 0,
                zero: [0; 8],
            },
        }
    }
    fn live(&self, generation: u64) -> bool {
        self.fd >= 0 && self.generation == generation
    }
    fn on_link(&self) -> bool {
        self.connection != Connection::Native
            || (self.scope != 0 && dm_net_lan_peer_interface(self.remote.ip) == self.scope)
    }
    fn set_scope(&mut self, fd: i32, index: u32) -> Result<()> {
        if self.scope != index {
            set_int(fd, 0, BOUND_IF, index)?;
            self.scope = index;
        }
        Ok(())
    }
    fn publish(mut self, fd: Fd) -> Result<i32> {
        let isolated = lan();
        fd.configure()?;
        if isolated && self.kind != EVENT {
            set_int(fd.0, 0, TTL, 1)?;
            if self.kind == DGRAM {
                set_int(fd.0, 0, PKTINFO, 1)?
            }
        }
        let mut slots = lock(&SLOTS);
        let i = slots.iter().position(|s| s.fd < 0).ok_or(24)?;
        self.fd = fd.release();
        self.generation = slots[i].generation.wrapping_add(1);
        slots[i] = self;
        Ok(BASE + i as i32)
    }
}
static SLOTS: Mutex<[Slot; (END - BASE) as usize]> =
    Mutex::new([Slot::new(0, false); (END - BASE) as usize]);
fn index(guest: i32) -> Result<usize> {
    if (BASE..END).contains(&guest) {
        Ok((guest - BASE) as usize)
    } else {
        Err(BAD_FD)
    }
}
struct Borrow {
    fd: Fd,
    index: usize,
    generation: u64,
    kind: i32,
    nonblock: bool,
    send_ms: i64,
    recv_ms: i64,
}
impl Borrow {
    fn get(guest: i32, any: bool) -> Result<Self> {
        let index = index(guest)?;
        let slots = lock(&SLOTS);
        let s = &slots[index];
        if s.fd < 0 {
            return Err(BAD_FD);
        }
        if !any && s.kind == EVENT {
            return Err(88);
        }
        let fd = Fd::new(unsafe { fcntl(s.fd, 67, 0) }).map_err(|e| if e == 0 { 5 } else { e })?;
        Ok(Self {
            fd,
            index,
            generation: s.generation,
            kind: s.kind,
            nonblock: s.nonblock,
            send_ms: s.send_ms,
            recv_ms: s.recv_ms,
        })
    }
    fn socket(guest: i32) -> Result<Self> {
        Self::get(guest, false)
    }
    fn with<T>(&self, op: impl FnOnce(&mut Slot) -> Result<T>) -> Result<T> {
        let mut slots = lock(&SLOTS);
        let s = &mut slots[self.index];
        if !s.live(self.generation) {
            return Err(BAD_FD);
        }
        op(s)
    }
    fn live(&self) -> bool {
        lock(&SLOTS)[self.index].live(self.generation)
    }
    fn wait(&self, events: i16, timeout: i64, start: u64) -> Result<()> {
        let isolated = lan() && self.kind != EVENT;
        loop {
            if isolated {
                let s = self.with(|s| Ok(*s))?;
                if !s.on_link() {
                    return Err(UNREACHABLE);
                }
            } else if !self.live() {
                return Err(BAD_FD);
            }
            let ms = slice(timeout, start);
            if ms == 0 {
                return Err(AGAIN);
            }
            let mut p = PollFd {
                fd: self.fd.0,
                events,
                revents: 0,
            };
            let ready = match wait_poll(std::slice::from_mut(&mut p), ms) {
                Err(4) => continue,
                Err(0) => return Err(5),
                other => other?,
            };
            if !self.live() {
                return Err(BAD_FD);
            }
            if ready != 0 {
                return Ok(());
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_socket(family: i32, kind: i32, protocol: i32) -> i32 {
    report((|| {
        if family != 2 {
            return Err(97);
        }
        let base = kind & 15;
        if kind & !0x3000_000f != 0 {
            return Err(22);
        }
        if !matches!(base, STREAM | DGRAM) {
            return Err(94);
        }
        if protocol != 0 && protocol != if base == STREAM { 6 } else { 17 } {
            return Err(93);
        }
        let fd = Fd::new(unsafe { socket(2, base, protocol) })?;
        Slot::new(base, kind & 0x2000_0000 != 0).publish(fd)
    })())
}
fn close_slot(guest: i32, generation: Option<u64>) -> Result<i32> {
    let i = index(guest)?;
    let (fd, peer) = {
        let mut slots = lock(&SLOTS);
        let s = &mut slots[i];
        if s.fd < 0 || generation.is_some_and(|g| s.kind == EVENT || s.generation != g) {
            return Err(BAD_FD);
        }
        (std::mem::replace(&mut s.fd, -1), s.peer)
    };
    unsafe {
        if peer >= 0 {
            close(peer);
        }
        shutdown(fd, 2);
        check(close(fd))
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_close(guest: i32) -> i32 {
    report(close_slot(guest, None))
}

// TLS owns its duplicate and can release only the original generation.
// Neither operation writes the guest's socket errno.
#[unsafe(no_mangle)]
extern "C" fn dm_net_dup_native(guest: i32, generation: *mut u64) -> i32 {
    let Ok(r) = Borrow::socket(guest) else {
        return -1;
    };
    write_if(generation, r.generation);
    r.fd.release()
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_close_generation(guest: i32, generation: u64) -> i32 {
    close_slot(guest, Some(generation)).unwrap_or(-1)
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_bind(guest: i32, addr: Arg, len: u32) -> i32 {
    report((|| {
        let a = Address::read(addr, len)?;
        let r = Borrow::socket(guest)?;
        let fd = r.fd.0;
        let bind_addr = || check(unsafe { bind(fd, a.arg(), 16) });
        if !lan() {
            return bind_addr();
        }
        let scope = local_interface(a.ip, false);
        r.with(|s| {
            if a.ip != 0 && scope == 0 {
                return Err(NO_ADDRESS);
            }
            if s.connection == Connection::Native || s.listener {
                return Err(22);
            }
            let previous = s.scope;
            s.set_scope(fd, scope)?;
            if let Err(e) = bind_addr() {
                let _ = s.set_scope(fd, previous);
                return Err(e);
            }
            s.bound = a.ip;
            Ok(0)
        })
    })())
}
fn is_broadcast(ip: u32) -> bool {
    ip == u32::MAX || local_interface(ip, true) != 0
}
fn socket_error(fd: i32) -> Result<()> {
    let mut e = 0;
    check(unsafe { getsockopt(fd, SOL, SO_ERROR, ptr::from_mut(&mut e).cast(), &mut 4) })?;
    if e != 0 { Err(translate(e)) } else { Ok(()) }
}
impl Slot {
    fn connect_lan(
        &mut self,
        fd: i32,
        a: Address,
        index: u32,
        broadcast: bool,
        local: u32,
    ) -> Result<()> {
        if self.listener {
            return Err(95);
        }
        if self.connecting {
            return Err(114);
        }
        if index == 0 && (!broadcast || self.kind != DGRAM) {
            return Err(UNREACHABLE);
        }
        if self.bound != 0 && (local == 0 || (index != 0 && local != index)) {
            return Err(NO_ADDRESS);
        }
        if self.connection == Connection::Native {
            if self.kind == STREAM {
                // tcp_connection_info.tcpi_state is the first byte.
                let mut info = [0u8; 112];
                check(unsafe { getsockopt(fd, 6, 0x106, info.as_mut_ptr().cast(), &mut 112) })?;
                match info[0] {
                    0 => {}
                    2 | 3 => return Err(114),
                    _ => return Err(106),
                }
            } else {
                check(unsafe { disconnectx(fd, 0, 0) })?;
            }
            self.connection = Connection::None;
        }
        if index == 0 {
            self.set_scope(fd, local)?;
            self.connection = Connection::Broadcast;
            self.remote = a;
            return Ok(());
        }
        self.set_scope(fd, index)?;
        let result = check(unsafe { connect(fd, a.arg(), 16) });
        if let Err(e) = result
            && (self.kind != STREAM || e != IN_PROGRESS)
        {
            let _ = self.set_scope(fd, local);
            return Err(e);
        }
        self.connection = Connection::Native;
        self.remote = a;
        if self.kind == DGRAM && self.bound != 0 && source(fd) != self.bound {
            if unsafe { disconnectx(fd, 0, 0) } == 0 {
                self.connection = Connection::None
            }
            return Err(NO_ADDRESS);
        }
        result.map(|_| ())
    }
}
fn start_connect(guest: i32, addr: Arg, len: u32) -> Result<i32> {
    let a = Address::read(addr, len)?;
    let r = Borrow::socket(guest)?;
    let fd = r.fd.0;
    if !lan() {
        let start = now();
        let result = check(unsafe { connect(fd, a.arg(), 16) });
        if result != Err(IN_PROGRESS) || r.nonblock {
            return result;
        }
        r.wait(POLLOUT, r.send_ms, start)?;
        socket_error(fd)?;
        return Ok(0);
    }
    let index = dm_net_lan_peer_interface(a.ip);
    let broadcast = index == 0 && is_broadcast(a.ip);
    let bound = r.with(|s| Ok(s.bound))?;
    let local = local_interface(bound, false);
    let wait = r.with(|s| {
        let result = s.connect_lan(fd, a, index, broadcast, local);
        if result == Err(IN_PROGRESS) && r.kind == STREAM && !r.nonblock {
            s.connecting = true;
            s.connect_error = 0;
            Ok(true)
        } else {
            result.map(|_| false)
        }
    })?;
    if wait {
        let ready = r.wait(POLLOUT, r.send_ms, now());
        let (result, scope, ip) = r.with(|s| {
            let result = ready.and_then(|_| socket_error(fd)).and_then(|_| {
                if s.connect_error != 0 {
                    return Err(s.connect_error);
                }
                name(fd, true).map(|_| ())
            });
            s.connecting = false;
            Ok((result, s.scope, s.remote.ip))
        })?;
        let result = result.and_then(|_| {
            if scope != 0 && dm_net_lan_peer_interface(ip) == scope {
                Ok(())
            } else {
                Err(UNREACHABLE)
            }
        });
        if let Err(e) = result {
            let _ = r.with(|s| {
                s.connection = Connection::None;
                Ok(())
            });
            return Err(e);
        }
    }
    Ok(0)
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_connect(guest: i32, addr: Arg, len: u32) -> i32 {
    report(start_connect(guest, addr, len))
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_listen(guest: i32, backlog: i32) -> i32 {
    report(Borrow::socket(guest).and_then(|r| {
        let start = || check(unsafe { listen(r.fd.0, backlog) });
        if !lan() {
            return start();
        }
        r.with(|s| {
            if s.kind != STREAM || s.connection != Connection::None {
                return Err(95);
            }
            start()?;
            s.listener = true;
            Ok(0)
        })
    }))
}
fn accept_socket(guest: i32, addr: Ptr, len: *mut u32) -> Result<i32> {
    if !addr.is_null() && len.is_null() {
        return Err(14);
    }
    let r = Borrow::socket(guest)?;
    let start = now();
    let isolated = lan();
    loop {
        let mut child = Slot::new(STREAM, r.nonblock);
        if isolated {
            r.with(|s| {
                child.nonblock = s.nonblock;
                child.dontroute = s.dontroute;
                child.ttl = s.ttl;
                child.broadcast = s.broadcast;
                child.no_offload = s.no_offload;
                Ok(())
            })?;
        }
        let mut a = Address::default();
        let mut n = 16;
        let fd = match Fd::new(unsafe { accept(r.fd.0, a.out(), &mut n) }) {
            Err(AGAIN) if !child.nonblock => {
                r.wait(POLLIN, r.recv_ms, start)?;
                continue;
            }
            other => other?,
        };
        if isolated {
            if n != 16 || a.family != 2 {
                continue;
            }
            let index = dm_net_lan_peer_interface(a.ip);
            if index == 0
                || local_interface(source(fd.0), false) != index
                || child.set_scope(fd.0, index).is_err()
            {
                continue;
            }
            child.connection = Connection::Native;
            child.remote = a;
        }
        let result = child.publish(fd)?;
        a.write(addr, len);
        return Ok(result);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_accept(guest: i32, addr: Ptr, len: *mut u32) -> i32 {
    report(accept_socket(guest, addr, len))
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_name(guest: i32, addr: Ptr, len: *mut u32, peer: i32) -> i32 {
    report((|| {
        if addr.is_null() || len.is_null() {
            return Err(14);
        }
        let r = Borrow::socket(guest)?;
        let query = || name(r.fd.0, peer != 0);
        let a = if !lan() {
            query()?
        } else {
            r.with(|s| {
                if peer != 0 && s.kind == DGRAM {
                    return if s.connection == Connection::None {
                        Err(107)
                    } else {
                        Ok(s.remote)
                    };
                }
                let mut a = query()?;
                if peer == 0 && s.bound != 0 {
                    a.ip = s.bound
                }
                Ok(a)
            })?
        };
        a.write(addr, len);
        Ok(0)
    })())
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_shutdown(guest: i32, how: i32) -> i32 {
    if !(0..=2).contains(&how) {
        return report(Err(22));
    }
    report(Borrow::socket(guest).and_then(|r| {
        let stop = || check(unsafe { shutdown(r.fd.0, how) });
        if lan() { r.with(|_| stop()) } else { stop() }
    }))
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_fcntl(guest: i32, cmd: i32, value: i32) -> i32 {
    report(Borrow::get(guest, true).and_then(|r| match cmd {
        1 => Ok(1),
        2 => Ok(0),
        3 => Ok(if r.nonblock { 0x802 } else { 2 }),
        4 if value & !0x803 == 0 => r.with(|s| {
            s.nonblock = value & 0x800 != 0;
            Ok(0)
        }),
        _ => Err(22),
    }))
}

fn message_flags(flags: i32, sending: bool) -> Result<i32> {
    let allowed = 7 | WAITALL | DONTWAIT | if sending { 0x20000 } else { 0 };
    if flags & !allowed != 0
        || (sending && flags & (PEEK | WAITALL) != 0)
        || flags & (PEEK | WAITALL) == (PEEK | WAITALL)
    {
        return Err(95);
    }
    // MSG_DONTROUTE bypasses the bound interface. TTL and IP_BOUND_IF
    // already enforce the hop limit and routing in LAN mode.
    Ok(flags & if flags & 4 != 0 && lan() { 3 } else { 7 })
}
impl Message {
    fn new(name: Ptr, io: &mut Iovec, control: &mut Control) -> Self {
        Self {
            name,
            name_len: 16,
            io,
            count: 1,
            control,
            control_len: 24,
            flags: 0,
        }
    }
}
impl Slot {
    // Hold the table lock across peek, discard and consume. Only a packet
    // admitted on the expected interface may reach the guest buffer.
    fn udp_head(&self, fd: i32) -> Result<Option<Address>> {
        for _ in 0..16 {
            let mut from = Address::default();
            let mut byte = 0u8;
            let p = ptr::from_mut(&mut byte).cast();
            let mut io = Iovec { base: p, len: 1 };
            let mut info = Control::default();
            let mut msg = Message::new(from.out(), &mut io, &mut info);
            let got =
                check(unsafe { recvmsg(fd, ptr::from_mut(&mut msg).cast(), PEEK | DONTWAIT) })?;
            if got == 0 && msg.name_len == 0 && msg.control_len == 0 {
                return Ok(None);
            }
            if msg.name_len == 16
                && from.family == 2
                && msg.flags & 0x20 == 0
                && msg.control_len >= size_of::<Control>() as u32
                && info.level == 0
                && info.kind == PKTINFO
                && info.len == 24
                && info.index != 0
                && info.index == dm_net_lan_peer_interface(from.ip)
                && (self.bound == 0 || self.bound == info.destination)
                && (self.connection != Connection::Native
                    || (info.index == self.scope
                        && from.ip == self.remote.ip
                        && from.port == self.remote.port))
            {
                return Ok(Some(from));
            }
            check(unsafe { recv(fd, p, 1, DONTWAIT) })?;
        }
        Err(AGAIN)
    }
}
fn receive(
    guest: i32,
    buf: Ptr,
    len: usize,
    flags: i32,
    addr: Ptr,
    alen: *mut u32,
) -> Result<isize> {
    if (buf.is_null() && len != 0) || (!addr.is_null() && alen.is_null()) {
        return Err(14);
    }
    if len > isize::MAX as usize {
        return Err(22);
    }
    let host = message_flags(flags, false)?;
    let r = Borrow::socket(guest)?;
    let start = now();
    let isolated = lan();
    let fd = r.fd.0;
    let blocking = !r.nonblock && flags & DONTWAIT == 0;
    let mut total = 0;
    let mut source = None;
    loop {
        let out = buf.wrapping_byte_add(total);
        let remaining = len - total;
        unsafe { dm_guest_write_prepare(out, remaining) }
        let result = if isolated {
            r.with(|s| {
                if !s.on_link() {
                    return Err(UNREACHABLE);
                }
                if r.kind == DGRAM {
                    source = s.udp_head(fd)?;
                    if source.is_none() {
                        return Ok(0);
                    }
                }
                check(unsafe { recv(fd, out, remaining, host | DONTWAIT) })
            })
        } else {
            let mut from = Address::default();
            let mut n = 16;
            let (p, l) = if addr.is_null() {
                (null_mut(), null_mut())
            } else {
                (from.out(), ptr::from_mut(&mut n))
            };
            let result = check(unsafe { recvfrom(fd, out, remaining, host, p, l) });
            if result.is_ok() && r.kind == DGRAM && n == 16 && from.family == 2 {
                source = Some(from)
            }
            result
        };
        let err = match result {
            Ok(got) => {
                total += got as usize;
                if got == 0 || r.kind != STREAM || flags & WAITALL == 0 || !blocking || total == len
                {
                    break;
                }
                continue;
            }
            Err(AGAIN) if blocking => match r.wait(POLLIN, r.recv_ms, start) {
                Ok(()) => continue,
                Err(e) => e,
            },
            Err(e) => e,
        };
        // A partial MSG_WAITALL read succeeds without overwriting errno.
        if total == 0 {
            return Err(err);
        }
        break;
    }
    if !addr.is_null() {
        if let Some(a) = source {
            a.write(addr, alen)
        } else {
            write_if(alen, 0)
        }
    }
    Ok(total as isize)
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_recv(
    guest: i32,
    buf: Ptr,
    len: usize,
    flags: i32,
    addr: Ptr,
    alen: *mut u32,
) -> isize {
    report(receive(guest, buf, len, flags, addr, alen))
}
struct Broadcast {
    index: u32,
    peers: [u32; CAP],
    count: usize,
}
impl Broadcast {
    // Discovery and LDN can take other locks. Fetch both lists before
    // entering the descriptor table, including virtual connected UDP peers.
    fn load(dest: u32) -> Self {
        let index = if dest != u32::MAX {
            local_interface(dest, true)
        } else {
            let mut ip = 0;
            if dm_net_ipconfig(&mut ip, null_mut()) == 0 {
                local_interface(ip, false)
            } else {
                0
            }
        };
        let mut peers = [0; CAP];
        let mut count = dm_net_lan_peer_addresses(peers.as_mut_ptr(), CAP).min(CAP);
        let callback = *lock(&LDN);
        if count < CAP
            && let Some(list) = callback
        {
            let mut extra = [0; CAP];
            let n = unsafe { list(extra.as_mut_ptr(), CAP) };
            for &ip in &extra[..n.min(CAP)] {
                if ip != 0 && !peers[..count].contains(&ip) {
                    peers[count] = ip;
                    count += 1;
                    if count == CAP {
                        break;
                    }
                }
            }
        }
        Self {
            index,
            peers,
            count,
        }
    }
}
fn tolerable(e: i32) -> bool {
    matches!(e, 13 | 1 | 113 | 101 | 99 | 100 | 112 | 92)
}
struct Payload {
    fd: i32,
    buf: Arg,
    len: usize,
    flags: i32,
}
impl Payload {
    fn send(&self) -> Result<isize> {
        check(unsafe { send(self.fd, self.buf, self.len, self.flags) })
    }
    fn udp(&self, s: &Slot, dst: Address, index: u32) -> Result<isize> {
        if s.bound != 0 && index != s.scope {
            return Err(NO_ADDRESS);
        }
        let mut io = Iovec {
            base: self.buf.cast_mut(),
            len: self.len,
        };
        let mut info = Control {
            len: 24,
            kind: PKTINFO,
            index: if s.bound == 0 { index } else { 0 },
            source: s.bound,
            ..Control::default()
        };
        let msg = Message::new(dst.arg().cast_mut(), &mut io, &mut info);
        check(unsafe { sendmsg(self.fd, ptr::from_ref(&msg).cast(), self.flags) })
    }
    fn fanout(&self, s: &Slot, dest: Address, b: &Broadcast) -> Result<isize> {
        if !s.broadcast {
            return Err(13);
        }
        let mut sent = false;
        let mut error = None;
        let index = if s.bound == 0 { b.index } else { s.scope };
        if index != 0
            && !loopback(s.bound)
            && (dest.ip == u32::MAX || s.bound == 0 || b.index == s.scope)
        {
            match self.udp(s, dest, index) {
                Ok(_) => sent = true,
                Err(e) if tolerable(e) => {}
                Err(e) => error = Some(e),
            }
        }
        for &ip in &b.peers[..b.count] {
            let index = dm_net_lan_peer_interface(ip);
            if index == 0 || (s.bound != 0 && index != s.scope) {
                continue;
            }
            match self.udp(s, Address::new(ip, dest.port), index) {
                Ok(_) => sent = true,
                Err(e) => error = Some(e),
            }
        }
        if !sent && let Some(e) = error {
            return Err(e);
        }
        Ok(self.len as isize)
    }
    fn send_lan(
        &self,
        s: &Slot,
        dst: Option<Address>,
        index: u32,
        fanout: Option<&Broadcast>,
    ) -> Result<isize> {
        if s.connection == Connection::Native {
            if dst.is_some() {
                return Err(106);
            }
            if !s.on_link() {
                return Err(UNREACHABLE);
            }
            return self.send();
        }
        if s.kind == STREAM {
            return if dst.is_some() { Err(107) } else { self.send() };
        }
        let a = match dst {
            Some(a) if index != 0 => return self.udp(s, a, index),
            Some(a) => a,
            None if s.connection == Connection::Broadcast => s.remote,
            None => return Err(89),
        };
        self.fanout(s, a, fanout.ok_or(UNREACHABLE)?)
    }
}
fn transmit(guest: i32, buf: Arg, len: usize, flags: i32, addr: Arg, alen: u32) -> Result<isize> {
    if buf.is_null() && len != 0 {
        return Err(14);
    }
    if len > isize::MAX as usize {
        return Err(22);
    }
    let dst = if addr.is_null() {
        None
    } else {
        Some(Address::read(addr, alen)?)
    };
    let host = message_flags(flags, true)?;
    let r = Borrow::socket(guest)?;
    if r.kind == DGRAM && len > 65507 {
        return Err(90);
    }
    let start = now();
    let payload = Payload {
        fd: r.fd.0,
        buf,
        len,
        flags: host,
    };
    let isolated = lan();
    let index = if isolated {
        dst.map_or(0, |a| dm_net_lan_peer_interface(a.ip))
    } else {
        0
    };
    let mut broadcast = dst
        .filter(|a| isolated && index == 0 && is_broadcast(a.ip))
        .map(|a| Broadcast::load(a.ip));
    loop {
        let result = if isolated {
            let mut need = None;
            let result = r.with(|s| {
                if dst.is_none() && s.connection == Connection::Broadcast && broadcast.is_none() {
                    need = Some(s.remote.ip);
                    return Ok(0);
                }
                payload.send_lan(s, dst, index, broadcast.as_ref())
            });
            if let Some(ip) = need {
                broadcast = Some(Broadcast::load(ip));
                continue;
            }
            result
        } else if let Some(a) = dst {
            check(unsafe { sendto(r.fd.0, buf, len, host, a.arg(), 16) })
        } else {
            payload.send()
        };
        if result != Err(AGAIN) || r.nonblock || flags & DONTWAIT != 0 {
            return result;
        }
        r.wait(POLLOUT, r.send_ms, start)?;
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_send(
    guest: i32,
    buf: Arg,
    len: usize,
    flags: i32,
    addr: Arg,
    alen: u32,
) -> isize {
    report(transmit(guest, buf, len, flags, addr, alen))
}

fn timeout_option(
    r: &Borrow,
    sending: bool,
    value: Ptr,
    len: *mut u32,
    n: u32,
    set: bool,
) -> Result<i32> {
    if set {
        let ms = match n {
            4 => i64::from(unsafe { value.cast::<u32>().read_unaligned() }),
            16 => {
                let [sec, usec] = unsafe { value.cast::<[i64; 2]>().read_unaligned() };
                if !(0..=i64::from(i32::MAX / 1000)).contains(&sec)
                    || !(0..1_000_000).contains(&usec)
                {
                    return Err(22);
                }
                sec * 1000 + (usec + 999) / 1000
            }
            _ => return Err(22),
        };
        let ms = if ms == 0 { -1 } else { ms };
        r.with(|s| {
            if sending {
                s.send_ms = ms
            } else {
                s.recv_ms = ms
            }
            Ok(0)
        })
    } else {
        let ms = if sending { r.send_ms } else { r.recv_ms }.max(0);
        if n >= 16 {
            write_if(value.cast(), [ms / 1000, ms % 1000 * 1000]);
            write_if(len, 16)
        } else if n >= 4 {
            write_if(value.cast(), ms as u32);
            write_if(len, 4)
        } else {
            return Err(22);
        }
        Ok(0)
    }
}
fn socket_option(
    guest: i32,
    level: i32,
    option: i32,
    value: Ptr,
    len: *mut u32,
    set: bool,
) -> Result<i32> {
    if value.is_null() || len.is_null() {
        return Err(14);
    }
    let r = Borrow::socket(guest)?;
    let n = unsafe { len.read_unaligned() };
    // Whitelist guest options even when the Darwin numbers match.
    // The type numbers SOCK_STREAM (1) and SOCK_DGRAM (2) are identical.
    let size = match (level, option) {
        (SOL, 0x1005 | 0x1006) => return timeout_option(&r, option == 0x1005, value, len, n, set),
        (SOL, 2 | 0x1007 | 0x1008) if set => return Err(92),
        (SOL, 128) | (0, 12 | 13) => 8,
        (0, 10 | 11) => 1,
        (SOL, 1 | 2 | 4 | 8 | 16 | 32 | 256 | 512 | 0x800)
        | (SOL, 0x1001..=0x1004 | 0x1007 | 0x1008 | 0x4000 | 0x8000)
        | (6, 1 | 2)
        | (0, 3 | 4 | 9) => 4,
        _ => return Err(92),
    };
    if n < size || (set && n != size) {
        return Err(22);
    }
    let isolated = !matches!((level, option), (SOL, 0x4000 | 0x8000)) && lan();
    if isolated && set && level == 0 && matches!(option, 12 | 13) {
        return Err(92);
    }
    if !set {
        unsafe { dm_guest_write_prepare(value, size as usize) }
    }
    let read = || unsafe { value.cast::<i32>().read_unaligned() };
    let write = |v: i32| {
        write_if(value.cast(), v);
        write_if(len, 4)
    };
    r.with(|s| {
        match (level, option) {
            (SOL, 0x4000 | 0x8000) => {
                if set {
                    s.no_offload = (s.no_offload & !option) | if read() != 0 { option } else { 0 }
                } else {
                    write(s.no_offload & option)
                }
            }
            (SOL, 16) if isolated => {
                if set {
                    s.dontroute = read() != 0
                } else {
                    write(i32::from(s.dontroute))
                }
            }
            (0, TTL) if isolated => {
                if set {
                    let v = read();
                    if !(0..=255).contains(&v) {
                        return Err(22);
                    }
                    s.ttl = v;
                } else {
                    write(s.ttl)
                }
            }
            (SOL, 32) if isolated && !set => write(i32::from(s.broadcast)),
            _ => {
                let host = if level == SOL && option == 0x800 {
                    NOSIGPIPE
                } else {
                    option
                };
                if set {
                    // A guest clearing SO_NOSIGPIPE must still get EPIPE.
                    if host == NOSIGPIPE {
                        set_int(r.fd.0, SOL, host, 1)?
                    } else {
                        let result = check(unsafe { setsockopt(r.fd.0, level, host, value, size) });
                        if level == SOL && option == 32 {
                            if let Err(e) = result
                                && !(isolated && tolerable(e))
                            {
                                return Err(e);
                            }
                            s.broadcast = read() != 0;
                        } else {
                            result?;
                        }
                    }
                } else {
                    let mut actual = size;
                    check(unsafe { getsockopt(r.fd.0, level, host, value, &mut actual) })?;
                    write_if(len, actual);
                    if level == SOL && option == SO_ERROR && actual == 4 {
                        let e = translate(read());
                        if s.connecting && e != 0 {
                            s.connect_error = e
                        }
                        write(e);
                    }
                }
            }
        }
        Ok(0)
    })
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_sockopt(
    guest: i32,
    level: i32,
    option: i32,
    value: Ptr,
    len: *mut u32,
    set: i32,
) -> i32 {
    report(socket_option(guest, level, option, value, len, set != 0))
}

// Darwin poll cannot reliably report TCP urgent data. Include a kqueue
// descriptor in the wait, and request EVFILT_EXCEPT only for those streams.
fn poll_many(fds: Ptr, count: u64, timeout: i32) -> Result<i32> {
    if count > END as u64 {
        return Err(22);
    }
    if count != 0 && fds.is_null() {
        return Err(14);
    }
    let count = count as usize;
    let guest = fds.cast::<PollFd>();
    let mut host = Vec::new();
    let mut refs = Vec::new();
    let mut queue: Option<Fd> = None;
    host.try_reserve_exact(count + 1).map_err(|_| 12)?;
    refs.try_reserve_exact(count).map_err(|_| 12)?;
    host.resize(
        count,
        PollFd {
            fd: -1,
            events: 0,
            revents: 0,
        },
    );
    let mut invalid = 0;
    for (i, p) in host.iter_mut().enumerate() {
        let g = unsafe { guest.add(i) };
        // Snapshot only input fields. The caller can leave revents uninitialized.
        let fd = unsafe { (&raw const (*g).fd).read_unaligned() };
        if index(fd).is_err() {
            continue;
        }
        let events = unsafe { (&raw const (*g).events).read_unaligned() };
        let out = unsafe { &raw mut (*g).revents };
        write_if(out, 0);
        let Ok(r) = Borrow::get(fd, true) else {
            write_if(out, NVAL);
            invalid += 1;
            continue;
        };
        p.fd = r.fd.0;
        p.events = events & (1 | 4 | 0x40 | 0x100);
        let urgent = events & URGENT;
        if r.kind == STREAM && urgent != 0 {
            let q = match &mut queue {
                Some(fd) => fd,
                None => queue.insert(Fd::new(unsafe { kqueue() })?),
            };
            let watch = Kevent {
                ident: p.fd as usize,
                filter: -15, // EVFILT_EXCEPT
                flags: 0x21, // EV_ADD | EV_CLEAR
                fflags: 2,   // NOTE_OOB
                data: 0,
                udata: i,
            };
            check(unsafe { kevent(q.0, &watch, 1, null_mut(), 0, null()) })?;
        }
        refs.push((i, urgent, r));
    }
    if let Some(q) = &queue {
        host.push(PollFd {
            fd: q.0,
            events: POLLIN,
            revents: 0,
        })
    }
    let start = now();
    loop {
        let ms = if invalid != 0 {
            0
        } else {
            slice(i64::from(timeout), start)
        };
        match wait_poll(&mut host, ms) {
            Err(4) => continue,
            result => {
                result?;
            }
        }
        if let Some(q) = &queue
            && host[count].revents != 0
        {
            let mut got = [Kevent::default(); 16];
            loop {
                let n =
                    unsafe { kevent(q.0, null(), 0, got.as_mut_ptr(), 16, &Timespec::default()) };
                if n <= 0 {
                    break;
                }
                for event in &got[..n as usize] {
                    if event.flags & 0xc000 == 0 && event.fflags & 2 != 0 {
                        let i = event.udata;
                        if let Ok(k) = refs.binary_search_by_key(&i, |v| v.0) {
                            host[i].revents |= refs[k].1
                        }
                    }
                }
            }
        }
        let mut result = invalid;
        for &(i, _, ref r) in &refs {
            let bits = if r.live() {
                host[i].revents & 0x1ff
            } else {
                NVAL
            };
            unsafe { (&raw mut (*guest.add(i)).revents).write_unaligned(bits) };
            result += i32::from(bits != 0);
        }
        if result != 0
            || timeout == 0
            || (timeout > 0 && now().wrapping_sub(start) >= timeout as u64)
        {
            return Ok(result);
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_poll(fds: Ptr, count: u64, timeout: i32) -> i32 {
    report(poll_many(fds, count, timeout))
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_is_open(guest: i32) -> i32 {
    i32::from(index(guest).is_ok_and(|i| lock(&SLOTS)[i].fd >= 0))
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_is_event(guest: i32) -> i32 {
    i32::from(index(guest).is_ok_and(|i| {
        let slots = lock(&SLOTS);
        slots[i].fd >= 0 && slots[i].kind == EVENT
    }))
}
fn signal(fd: i32) {
    unsafe { send(fd, c"".as_ptr().cast(), 1, DONTWAIT) };
}

// A socket pair contributes exactly one readable byte to poll while the
// counter is positive. Its peer and counter share the table lock.
#[unsafe(no_mangle)]
extern "C" fn dm_net_eventfd(initial: u64, flags: i32) -> i32 {
    report((|| {
        let mut pair = [-1; 2];
        check(unsafe { socketpair(1, STREAM, 0, pair.as_mut_ptr()) })?;
        let (read, write) = (Fd(pair[0]), Fd(pair[1]));
        write.configure()?;
        if initial != 0 {
            signal(write.0)
        }
        let mut s = Slot::new(EVENT, flags & 6 != 0);
        s.peer = write.0;
        s.count = initial;
        s.semaphore = flags & 1 != 0;
        let guest = s.publish(read)?;
        write.release();
        Ok(guest)
    })())
}
fn event(guest: i32, value: *mut u64, add: Option<u64>) -> Result<i32> {
    if add == Some(u64::MAX) {
        return Err(22);
    }
    let i = index(guest)?;
    let mut generation = None;
    loop {
        let mut slots = lock(&SLOTS);
        let s = &mut slots[i];
        if s.fd < 0 || generation.is_some_and(|g| g != s.generation) {
            return Err(BAD_FD);
        }
        if s.kind != EVENT {
            return Err(22);
        }
        generation = Some(s.generation);
        if let Some(amount) = add {
            if amount <= (u64::MAX - 1).wrapping_sub(s.count) {
                if s.count == 0 && amount != 0 {
                    signal(s.peer)
                }
                s.count = s.count.wrapping_add(amount);
                return Ok(0);
            }
        } else if s.count != 0 {
            let take = if s.semaphore { 1 } else { s.count };
            s.count -= take;
            if s.count == 0 {
                let mut bytes = [0u8; 16];
                while unsafe { recv(s.fd, bytes.as_mut_ptr().cast(), bytes.len(), DONTWAIT) } > 0 {}
            }
            drop(slots);
            write_if(value, take);
            return Ok(0);
        }
        if s.nonblock {
            return Err(AGAIN);
        }
        drop(slots);
        if add.is_some() {
            let _ = wait_poll(&mut [], SLICE);
        } else {
            let r = Borrow::get(guest, true)?;
            if Some(r.generation) != generation {
                return Err(BAD_FD);
            }
            r.wait(POLLIN, -1, now())?;
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_eventfd_read(guest: i32, value: *mut u64) -> i32 {
    report(event(guest, value, None))
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_eventfd_write(guest: i32, value: u64) -> i32 {
    report(event(guest, null_mut(), Some(value)))
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_backend_teardown() {
    let _guard = lock(&INIT);
    let mut slots = lock(&SLOTS);
    for s in slots.iter_mut() {
        if s.fd >= 0 {
            unsafe {
                if s.kind == EVENT {
                    close(s.fd);
                    close(s.peer);
                } else {
                    shutdown(s.fd, 2);
                    close(s.fd);
                }
            }
        }
        s.fd = -1;
        s.generation = s.generation.wrapping_add(1);
    }
    MODE.store(-1, Release);
    *lock(&LDN) = None;
    drop(slots);
    *lock(&CONFIG) = Config::default();
}
