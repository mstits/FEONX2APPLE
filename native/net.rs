// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Horizon BSD, NIFM and SSL initialization. Offline descriptors live solely
//! in this process. The transport owns 128..1024 only in LAN/online mode.
//! Guest pointers are borrowed for the duration of their ABI calls. A wait
//! releases the table lock and must never retain references into the table.
use crate::force::{Entry, service};
use core::{
    cell::{Cell, UnsafeCell},
    ffi::{CStr, c_char, c_void},
    marker::PhantomData,
    ops::{Deref, DerefMut},
    ptr::{self, null, null_mut},
    sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst},
};
use std::{collections::VecDeque, sync::OnceLock};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;

unsafe extern "C" {
    fn dm_net_mode() -> i32;
    fn dm_net_enabled() -> i32;
    fn dm_net_socket(family: i32, kind: i32, protocol: i32) -> i32;
    fn dm_net_close(fd: i32) -> i32;
    fn dm_net_bind(fd: i32, address: Arg, len: u32) -> i32;
    fn dm_net_connect(fd: i32, address: Arg, len: u32) -> i32;
    fn dm_net_listen(fd: i32, backlog: i32) -> i32;
    fn dm_net_accept(fd: i32, address: Ptr, len: *mut u32) -> i32;
    fn dm_net_name(fd: i32, address: Ptr, len: *mut u32, peer: i32) -> i32;
    fn dm_net_shutdown(fd: i32, how: i32) -> i32;
    fn dm_net_fcntl(fd: i32, cmd: i32, value: i32) -> i32;
    fn dm_net_sockopt(fd: i32, level: i32, option: i32, value: Ptr, len: *mut u32, set: i32)
    -> i32;
    fn dm_net_recv(fd: i32, buf: Ptr, len: usize, flags: i32, addr: Ptr, alen: *mut u32) -> isize;
    fn dm_net_send(fd: i32, buf: Arg, len: usize, flags: i32, addr: Arg, alen: u32) -> isize;
    fn dm_net_eventfd(initial: u64, flags: i32) -> i32;
    fn dm_net_eventfd_read(fd: i32, value: *mut u64) -> i32;
    fn dm_net_eventfd_write(fd: i32, value: u64) -> i32;
    fn dm_net_is_event(fd: i32) -> i32;
    fn dm_net_is_open(fd: i32) -> i32;
    fn dm_net_poll(fds: Ptr, n: u64, ms: i32) -> i32;
    fn dm_net_ipconfig(address: *mut u32, mask: *mut u32) -> i32;
    fn dm_net_getaddrinfo(
        host: Text,
        service: Text,
        hints: Arg,
        result: *mut Ptr,
        layout: i32,
    ) -> i32;
    fn dm_net_freeaddrinfo(result: Ptr);
    fn dm_net_gethostbyname(name: Text, cancel_id: u32) -> Ptr;
    fn dm_net_request_cancel_handle() -> u32;
    fn dm_net_cancel(id: u32) -> i32;
    fn dm_net_backend_teardown();
    fn dm_ssl_finalize() -> u32;
    fn dm_ssl_apple_teardown();
    fn guest_sym(name: Text) -> Ptr;
    fn guest_ns() -> u64;
    fn dm_detclock_enabled() -> i32;
    fn dm_guest_sleep_ns(ns: i64);
    fn dm_guest_cond_wait_ns(cv: Ptr, mutex: Ptr, ns: i64);
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn pthread_mutex_trylock(m: Ptr) -> i32;
    fn pthread_mutex_lock(m: Ptr) -> i32;
    fn pthread_mutex_unlock(m: Ptr) -> i32;
    fn pthread_cond_broadcast(cv: Ptr) -> i32;
}

const FAIL: u32 = 0x2a2;
const LOCAL: i32 = 64;
const NET: i32 = 128;
const END: i32 = 1024;
const SLOTS: usize = (NET - LOCAL) as usize;
fn enabled() -> bool {
    unsafe { dm_net_enabled() != 0 }
}
fn online() -> bool {
    unsafe { dm_net_mode() == 2 }
}
fn backend(fd: i32) -> bool {
    (NET..END).contains(&fd) && enabled()
}

// The first availability query preserves the hold for a subsequent OnHold
// query. Repeated submissions while pending must not restart the countdown.
static HOLD: AtomicI32 = AtomicI32::new(0);
static SUBMITTED: AtomicBool = AtomicBool::new(false);
static LOCAL_MODE: AtomicBool = AtomicBool::new(false);
extern "C" fn submit() {
    if enabled() {
        SUBMITTED.store(true, SeqCst);
        if HOLD.load(SeqCst) != 0 {
            return;
        }
    }
    HOLD.store(2, SeqCst);
}
extern "C" fn cancel_request() {
    if enabled() {
        SUBMITTED.store(false, SeqCst)
    }
    HOLD.store(0, SeqCst);
}
extern "C" fn on_hold() -> i32 {
    (HOLD.load(SeqCst) != 0 && HOLD.swap(0, SeqCst) != 0).into()
}
fn ready() -> bool {
    enabled()
        && SUBMITTED.load(SeqCst)
        && HOLD.load(SeqCst) == 0
        && (online() || LOCAL_MODE.load(SeqCst))
        && unsafe { dm_net_ipconfig(null_mut(), null_mut()) == 0 }
}
extern "C" fn available() -> i32 {
    if !enabled() {
        return 0;
    }
    let _ = HOLD.fetch_update(SeqCst, SeqCst, |v| (v > 0).then_some(v - 1));
    ready().into()
}
extern "C" fn handle_error() -> u32 {
    ready().into()
}
#[unsafe(no_mangle)]
extern "C" fn dm_nifm_set_local_mode(on: i32) {
    if enabled() {
        LOCAL_MODE.store(on != 0, SeqCst)
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_nifm_submit_wait() {
    if enabled() {
        SUBMITTED.store(true, SeqCst);
        HOLD.store(0, SeqCst)
    }
}
unsafe fn put<T>(out: *mut T, v: T) {
    if !out.is_null() {
        unsafe { out.write_unaligned(v) }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_nifm_config(
    ip: *mut u32,
    mask: *mut u32,
    gw: *mut u32,
    dns0: *mut u32,
    dns1: *mut u32,
) -> u32 {
    unsafe {
        for p in [ip, mask, gw, dns0, dns1] {
            put(p, 0)
        }
        let (mut a, mut m) = (0, 0);
        if dm_net_ipconfig(&mut a, &mut m) != 0 {
            return FAIL;
        }
        put(ip, a);
        put(mask, m);
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_nifm_primary(ip: *mut u32) -> u32 {
    unsafe {
        put(ip, 0);
        let mut a = 0;
        if ip.is_null() || dm_net_ipconfig(&mut a, null_mut()) != 0 {
            return FAIL;
        }
        put(ip, a);
    }
    0
}

static SSL_REFS: AtomicU64 = AtomicU64::new(0);
extern "C" fn ssl_init() -> u32 {
    if SSL_REFS.fetch_add(1, SeqCst) == 0 {
        0
    } else {
        0x1927b
    }
}
extern "C" fn ssl_limit(_: u32) -> u32 {
    ssl_init()
}
extern "C" fn ssl_fini() -> u32 {
    match SSL_REFS.fetch_update(SeqCst, SeqCst, |v| v.checked_sub(1)) {
        Err(_) => 0xca7b,
        Ok(1) => {
            unsafe { dm_ssl_finalize() };
            0
        }
        Ok(_) => 0,
    }
}
extern "C" fn init() -> u32 {
    0
}
extern "C" fn init_config(_: Arg) -> u32 {
    0
}
extern "C" fn init_internal(_: i32) -> u32 {
    0
}
extern "C" fn proxy(_: Ptr) -> u32 {
    FAIL
}
extern "C" fn register_pki(_: Ptr, _: *mut u64, _: i32) -> u32 {
    FAIL
}
unsafe extern "C" fn cert_size(out: *mut u32, _: Ptr, _: u32) -> u32 {
    unsafe { put(out, 0) };
    FAIL
}
extern "C" fn certs(_: *mut Ptr, _: *mut u8, _: u32, _: Ptr, _: u32) -> u32 {
    FAIL
}

// Horizon errno values differ from Darwin's. Keep a per-thread fallback
// and consult the guest's own libc slot outside the descriptor lock.
const BADF: i32 = 9;
const AGAIN: i32 = 11;
const NOMEM: i32 = 12;
const INVAL: i32 = 22;
const PIPE: i32 = 32;
const MSGSIZE: i32 = 90;
const NOPROTOOPT: i32 = 92;
const NOTSUP: i32 = 95;
const NETDOWN: i32 = 100;
const NOBUFS: i32 = 105;
const NOTCONN: i32 = 107;
type Answer<T> = Result<T, i32>;

thread_local! { static LAST:Cell<i32>=const{Cell::new(NETDOWN)}; }
fn guest_errno() -> *mut i32 {
    type Location = unsafe extern "C" fn() -> *mut i32;
    static LOCATION: OnceLock<Option<Location>> = OnceLock::new();
    let location = LOCATION.get_or_init(|| unsafe {
        let p = guest_sym(c"__errno_location".as_ptr());
        (!p.is_null()).then(|| core::mem::transmute::<Ptr, Location>(p))
    });
    location.map_or(null_mut(), |f| unsafe { f() })
}
#[unsafe(no_mangle)]
extern "C" fn dm_sk_errno() -> i32 {
    let e = guest_errno();
    if e.is_null() {
        LAST.get()
    } else {
        unsafe { e.read() }
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_sk_set_errno(e: i32) {
    LAST.set(e);
    unsafe { put(guest_errno(), e) }
}
fn error(e: i32) -> i32 {
    dm_sk_set_errno(e);
    -1
}
fn io_error(e: i32) -> isize {
    dm_sk_set_errno(e);
    -1
}

const NONBLOCK: i32 = 0x800;
const PEEK: i32 = 2;
const WAITALL: i32 = 0x40;
const DONTWAIT: i32 = 0x80;
const SECOND: i64 = 1_000_000_000;
const MILLIS: i64 = 1_000_000;
const DEFAULT_BUF: usize = 256 * 1024;
const EPHEMERAL: u16 = 49152;
const LOOPBACK: u32 = 0x7f000001;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Address {
    ip: u32,
    port: u16,
}
impl Address {
    unsafe fn read(addr: Arg, n: u32) -> Answer<Self> {
        if addr.is_null() || n < 16 {
            return Err(INVAL);
        }
        let b = addr.cast::<u8>();
        unsafe {
            if *b.add(1) != 2 {
                return Err(INVAL);
            }
            let ip = u32::from_be(b.add(4).cast::<u32>().read_unaligned());
            if ip != 0 && ip >> 24 != 127 {
                return Err(NETDOWN);
            }
            Ok(Self {
                ip,
                port: u16::from_be(b.add(2).cast::<u16>().read_unaligned()),
            })
        }
    }
    unsafe fn write(self, addr: Ptr, n: *mut u32) {
        if addr.is_null() || n.is_null() {
            return;
        }
        let mut bytes = [0u8; 16];
        bytes[..2].copy_from_slice(&[16, 2]);
        bytes[2..4].copy_from_slice(&self.port.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.ip.to_be_bytes());
        unsafe {
            ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                addr.cast(),
                n.read_unaligned().min(16) as usize,
            );
            n.write_unaligned(16);
        }
    }
    fn resolve(self, default: u32) -> Self {
        if self.ip == 0 {
            Self {
                ip: default,
                ..self
            }
        } else {
            self
        }
    }
    fn matches(self, dst: Self) -> bool {
        self.port == dst.port && (self.ip == 0 || self.ip == dst.ip)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Kind {
    #[default]
    Free,
    Event,
    Udp,
    Tcp,
}
use Kind::{Event, Free, Tcp, Udp};
struct Packet {
    src: Address,
    data: Vec<u8>,
}
#[derive(Default)]
struct Direction {
    data: VecDeque<u8>,
    limit: usize,
    addr: Address,
    closed: bool,
    shut: bool,
}
type Pipe = [Direction; 2];
struct Slot {
    generation: u64,
    kind: Kind,
    count: u64,
    flags: i32,
    fdflags: i32,
    local: Address,
    peer: Option<Address>,
    shut_read: bool,
    shut_write: bool,
    options: i32,
    nodelay: bool,
    linger: [i32; 2],
    rcvbuf: usize,
    sndbuf: usize,
    tos: i32,
    ttl: i32,
    mcast_ttl: i32,
    mcast_loop: i32,
    recv_ns: i64,
    send_ns: i64,
    packets: VecDeque<Packet>,
    queued: usize,
    backlog: usize,
    pending: VecDeque<usize>,
    pipe: Option<usize>,
    side: usize,
}
impl Default for Slot {
    fn default() -> Self {
        Self::EMPTY
    }
}
impl Slot {
    // Initialize in static storage. Even a first lock on a guest stack
    // must not materialize the entire descriptor table in a local frame.
    const EMPTY: Self = Self {
        generation: 0,
        kind: Free,
        count: 0,
        flags: 0,
        fdflags: 0,
        local: Address { ip: 0, port: 0 },
        peer: None,
        shut_read: false,
        shut_write: false,
        options: 0,
        nodelay: false,
        linger: [0; 2],
        rcvbuf: DEFAULT_BUF,
        sndbuf: DEFAULT_BUF,
        tos: 0,
        ttl: 64,
        mcast_ttl: 1,
        mcast_loop: 1,
        recv_ns: 0,
        send_ns: 0,
        packets: VecDeque::new(),
        queued: 0,
        backlog: 0,
        pending: VecDeque::new(),
        pipe: None,
        side: 0,
    };

    fn socket(&self) -> Answer<()> {
        if matches!(self.kind, Tcp | Udp) {
            Ok(())
        } else {
            Err(BADF)
        }
    }
    fn tcp(&self) -> Answer<()> {
        match self.kind {
            Tcp => Ok(()),
            Udp => Err(NOTSUP),
            _ => Err(BADF),
        }
    }
    fn wait_time(&self, flags: i32, timeout: i64, start: u64) -> Answer<i64> {
        if flags & DONTWAIT != 0 || self.flags & NONBLOCK != 0 {
            return Err(AGAIN);
        }
        if timeout == 0 {
            return Ok(100 * MILLIS);
        }
        remaining(timeout, start)
    }
}
fn remaining(timeout: i64, start: u64) -> Answer<i64> {
    let ns = timeout.wrapping_sub(unsafe { guest_ns() }.wrapping_sub(start) as i64);
    if ns <= 0 { Err(AGAIN) } else { Ok(ns) }
}
struct Table {
    generation: u64,
    ephemeral: u16,
    slots: [Slot; SLOTS],
    // Each live pipe has one owner per direction, including pending accepts.
    // Stable indices survive table growth and descriptor reuse.
    pipes: Vec<Option<Pipe>>,
}
impl Table {
    const fn new() -> Self {
        Self {
            generation: 0,
            ephemeral: EPHEMERAL,
            slots: [Slot::EMPTY; SLOTS],
            pipes: Vec::new(),
        }
    }
    fn allocate(&mut self, kind: Kind) -> Answer<usize> {
        let s = self.slots.iter().position(|x| x.kind == Free).ok_or(24)?;
        self.generation = self.generation.wrapping_add(1);
        self.slots[s] = Slot {
            generation: self.generation,
            kind,
            ..Slot::default()
        };
        Ok(s)
    }
    fn release(&mut self, id: usize, side: usize) {
        let p = self.pipes[id].as_mut().unwrap();
        p[side].closed = true;
        p[side].shut = true;
        if p[1 - side].closed {
            self.pipes[id] = None
        }
    }
    fn close(&mut self, s: usize) -> Answer<i32> {
        let old = std::mem::take(&mut self.slots[s]);
        if old.kind == Free {
            return Err(NETDOWN);
        }
        if let Some(id) = old.pipe {
            self.release(id, old.side)
        }
        for id in old.pending {
            self.release(id, 1)
        }
        wake();
        Ok(0)
    }
    fn free_port(&self, s: usize, addr: Address) -> bool {
        let x = &self.slots[s];
        self.slots.iter().enumerate().all(|(i, other)| {
            let both = x.options & other.options;
            i == s
                || x.kind != other.kind
                || other.side == 1
                || other.local.port != addr.port
                || (addr.ip != other.local.ip
                    && ((addr.ip != 0 && other.local.ip != 0) || both & 4 != 0))
                || both & 0x200 != 0
        })
    }
    fn bind(&mut self, s: usize, mut addr: Address) -> Answer<i32> {
        if self.slots[s].local.port != 0 {
            return Err(INVAL);
        }
        if addr.port == 0 {
            for _ in EPHEMERAL..=u16::MAX {
                addr.port = self.ephemeral;
                self.ephemeral = self.ephemeral.checked_add(1).unwrap_or(EPHEMERAL);
                if self.free_port(s, addr) {
                    self.slots[s].local = addr;
                    return Ok(0);
                }
            }
            return Err(98);
        }
        if !self.free_port(s, addr) {
            return Err(98);
        }
        self.slots[s].local = addr;
        Ok(0)
    }
    fn autobind(&mut self, s: usize) -> Answer<()> {
        if self.slots[s].local.port == 0 {
            self.bind(s, Address::default())?;
        }
        Ok(())
    }
    fn connect(&mut self, s: usize, dst: Option<Address>) -> Answer<i32> {
        let x = &self.slots[s];
        x.socket()?;
        if x.kind == Udp {
            self.autobind(s)?;
            self.slots[s].peer = dst;
            return Ok(0);
        }
        let dst = dst.ok_or(INVAL)?;
        if x.backlog != 0 {
            return Err(INVAL);
        }
        if x.peer.is_some() {
            return Err(106);
        }
        let l = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, a)| a.backlog != 0 && a.local.matches(dst))
            .min_by_key(|(_, a)| a.local.ip == 0)
            .map(|(i, _)| i)
            .ok_or(111)?;
        if self.slots[l].pending.len() >= self.slots[l].backlog {
            return Err(111);
        }
        self.autobind(s)?;
        self.slots[l].pending.try_reserve(1).map_err(|_| NOBUFS)?;
        let id = if let Some(i) = self.pipes.iter().position(Option::is_none) {
            i
        } else {
            self.pipes.try_reserve(1).map_err(|_| NOBUFS)?;
            self.pipes.push(None);
            self.pipes.len() - 1
        };
        let peer = self.slots[l].local.resolve(dst.ip);
        self.pipes[id] = Some([
            Direction {
                addr: self.slots[s].local.resolve(LOOPBACK),
                limit: self.slots[s].rcvbuf,
                ..Direction::default()
            },
            Direction {
                addr: peer,
                limit: self.slots[l].rcvbuf,
                ..Direction::default()
            },
        ]);
        self.slots[s].pipe = Some(id);
        self.slots[s].peer = Some(peer);
        self.slots[l].pending.push_back(id);
        wake();
        Ok(0)
    }
}

// Darwin arm64 pthread initializers, shared with the guest-aware host wait.
// A guard may only unlock on its acquiring thread. No table borrow survives
// Guard::wait, including when the scheduler parks a guest for teardown.
struct Shared {
    mutex: UnsafeCell<[u64; 8]>,
    cv: UnsafeCell<[u64; 6]>,
    table: UnsafeCell<Table>,
}
// SAFETY: pthreads alone touch mutex/cv storage. The guard serializes table access.
unsafe impl Sync for Shared {}
static STATE: Shared = Shared {
    mutex: UnsafeCell::new([0x32aaaba7, 0, 0, 0, 0, 0, 0, 0]),
    cv: UnsafeCell::new([0x3cb0b1bb, 0, 0, 0, 0, 0]),
    table: UnsafeCell::new(Table::new()),
};
struct Guard(PhantomData<*mut ()>);
impl Deref for Guard {
    type Target = Table;
    fn deref(&self) -> &Table {
        unsafe { &*STATE.table.get() }
    }
}
impl DerefMut for Guard {
    fn deref_mut(&mut self) -> &mut Table {
        unsafe { &mut *STATE.table.get() }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(STATE.mutex.get().cast()) };
    }
}
impl Guard {
    fn wait(&mut self, ns: i64) {
        unsafe {
            let ns = if dm_detclock_enabled() != 0 {
                ns.min(MILLIS)
            } else {
                ns
            };
            dm_guest_cond_wait_ns(STATE.cv.get().cast(), STATE.mutex.get().cast(), ns);
        }
    }
}
fn wake() {
    unsafe { pthread_cond_broadcast(STATE.cv.get().cast()) };
}
fn lock(guest: bool) -> Guard {
    let m = STATE.mutex.get().cast();
    unsafe {
        const EBUSY: i32 = 16;
        let mut status = if guest {
            pthread_mutex_trylock(m)
        } else {
            pthread_mutex_lock(m)
        };
        if guest && status == EBUSY {
            // Darwin EBUSY (16). Mirror dm_host_mutex_lock: only a contended
            // host lock releases the guest core. Use the scheduler's Mach-O TLV.
            let work: *mut AtomicI32;
            core::arch::asm!(
                "adrp x0, _dm_host_work@TLVPPAGE","ldr x0, [x0, _dm_host_work@TLVPPAGEOFF]",
                "ldr x9, [x0]","blr x9",
                lateout("x0") work,lateout("x9") _,lateout("x16") _,lateout("x17") _,lateout("x30") _
            );
            (*work).fetch_add(1, SeqCst);
            status = pthread_mutex_lock(m);
            (*work).fetch_sub(1, SeqCst);
        }
        if status != 0 {
            std::process::abort()
        }
    }
    Guard(PhantomData)
}
fn slot(fd: i32) -> Answer<usize> {
    if (LOCAL..NET).contains(&fd) {
        Ok((fd - LOCAL) as usize)
    } else {
        Err(BADF)
    }
}
fn local<T>(fd: i32, f: impl FnOnce(&mut Guard, usize) -> Answer<T>) -> Answer<T> {
    let s = slot(fd)?;
    f(&mut lock(true), s)
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_wake_teardown() {
    let _guard = lock(false);
    wake()
}
#[unsafe(no_mangle)]
extern "C" fn dm_net_teardown() {
    unsafe {
        dm_net_backend_teardown();
        dm_ssl_apple_teardown()
    }
    SUBMITTED.store(false, SeqCst);
    HOLD.store(0, SeqCst);
    LOCAL_MODE.store(false, SeqCst);
    SSL_REFS.store(0, SeqCst);
    let mut guard = lock(false);
    for x in &mut guard.slots {
        *x = Slot::default()
    }
    guard.pipes = Vec::new();
    guard.generation = 0;
    guard.ephemeral = EPHEMERAL;
    wake();
}

#[unsafe(no_mangle)]
extern "C" fn dm_sk_socket(family: i32, ty: i32, protocol: i32) -> i32 {
    if enabled() {
        return unsafe { dm_net_socket(family, ty, protocol) };
    }
    if family != 2 || ty & !0x3000000f != 0 {
        return error(NETDOWN);
    }
    let kind = match (ty & 15, protocol) {
        (1, 0 | 6) => Tcp,
        (2, 0 | 17) => Udp,
        _ => return error(NETDOWN),
    };
    let result = {
        let mut table = lock(true);
        table.allocate(kind).map(|s| {
            table.slots[s].flags = if ty & 0x20000000 != 0 { NONBLOCK } else { 0 };
            table.slots[s].fdflags = (ty >> 28) & 1;
            LOCAL + s as i32
        })
    };
    result.unwrap_or_else(error)
}
#[unsafe(no_mangle)]
extern "C" fn dm_sk_close(fd: i32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_close(fd) };
    }
    local(fd, |t, s| t.close(s)).unwrap_or_else(|_| error(NETDOWN))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_bind(fd: i32, addr: Arg, len: u32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_bind(fd, addr, len) };
    }
    unsafe { Address::read(addr, len) }
        .and_then(|a| {
            local(fd, |t, s| {
                t.slots[s].socket()?;
                t.bind(s, a)
            })
        })
        .unwrap_or_else(error)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_connect(fd: i32, addr: Arg, len: u32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_connect(fd, addr, len) };
    }
    let dst = if !addr.is_null() && len >= 2 && unsafe { *addr.cast::<u8>().add(1) } == 0 {
        None
    } else {
        match unsafe { Address::read(addr, len) } {
            Ok(a) if a.port != 0 => Some(a.resolve(LOOPBACK)),
            Ok(_) => return error(INVAL),
            Err(e) => return error(e),
        }
    };
    local(fd, |t, s| t.connect(s, dst)).unwrap_or_else(error)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_name(fd: i32, addr: Ptr, n: *mut u32, peer: i32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_name(fd, addr, n, peer) };
    }
    if addr.is_null() || n.is_null() {
        return error(INVAL);
    }
    local(fd, |t, s| {
        let x = &t.slots[s];
        x.socket()?;
        let name = if peer != 0 {
            x.peer.ok_or(NOTCONN)?
        } else {
            x.local
        };
        unsafe { name.write(addr, n) };
        Ok(0)
    })
    .unwrap_or_else(error)
}
unsafe extern "C" fn sock_name(fd: i32, addr: Ptr, n: *mut u32) -> i32 {
    unsafe { dm_sk_name(fd, addr, n, 0) }
}
unsafe extern "C" fn peer_name(fd: i32, addr: Ptr, n: *mut u32) -> i32 {
    unsafe { dm_sk_name(fd, addr, n, 1) }
}

#[unsafe(no_mangle)]
extern "C" fn dm_sk_shutdown(fd: i32, how: i32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_shutdown(fd, how) };
    }
    local(fd, |t, s| {
        let Table { slots, pipes, .. } = &mut **t;
        let x = &mut slots[s];
        x.socket()?;
        if !(0..=2).contains(&how) {
            return Err(INVAL);
        }
        x.peer.ok_or(NOTCONN)?;
        x.shut_read |= how != 1;
        if how != 0 {
            x.shut_write = true;
            if let Some(id) = x.pipe {
                pipes[id].as_mut().unwrap()[x.side].shut = true
            }
        }
        wake();
        Ok(0)
    })
    .unwrap_or_else(error)
}
#[unsafe(no_mangle)]
extern "C" fn dm_sk_listen(fd: i32, backlog: i32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_listen(fd, backlog) };
    }
    local(fd, |t, s| {
        t.slots[s].tcp()?;
        if t.slots[s].peer.is_some() {
            return Err(INVAL);
        }
        t.autobind(s)?;
        t.slots[s].backlog = backlog.clamp(1, 16) as usize;
        Ok(0)
    })
    .unwrap_or_else(error)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_accept(fd: i32, addr: Ptr, n: *mut u32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_accept(fd, addr, n) };
    }
    if !addr.is_null() && n.is_null() {
        return error(INVAL);
    }
    local(fd, |t, s| {
        t.slots[s].tcp()?;
        if t.slots[s].backlog == 0 {
            return Err(INVAL);
        }
        let generation = t.slots[s].generation;
        let start = unsafe { guest_ns() };
        loop {
            let x = &t.slots[s];
            if x.generation != generation || x.backlog == 0 {
                return Err(BADF);
            }
            if x.pending.is_empty() {
                t.wait(x.wait_time(0, x.recv_ns, start)?);
                continue;
            }
            let a = t.allocate(Tcp)?;
            let id = t.slots[s].pending.pop_front().unwrap();
            let p = t.pipes[id].as_ref().unwrap();
            let x = &t.slots[s];
            let peer = p[0].addr;
            t.slots[a] = Slot {
                kind: Tcp,
                generation: t.generation,
                pipe: Some(id),
                side: 1,
                peer: Some(peer),
                local: p[1].addr,
                flags: x.flags,
                options: x.options & !0x20,
                rcvbuf: x.rcvbuf,
                sndbuf: x.sndbuf,
                nodelay: x.nodelay,
                ..Slot::default()
            };
            unsafe { peer.write(addr, n) };
            return Ok(LOCAL + a as i32);
        }
    })
    .unwrap_or_else(error)
}
#[unsafe(no_mangle)]
extern "C" fn dm_sk_fcntl(fd: i32, cmd: i32, value: i32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_fcntl(fd, cmd, value) };
    }
    local(fd, |t, s| {
        let x = &mut t.slots[s];
        if x.kind == Free {
            return Err(BADF);
        }
        match cmd {
            1 => return Ok(x.fdflags),
            2 => x.fdflags = value & 1,
            3 if x.kind == Event => return Ok(if x.flags & 6 != 0 { NONBLOCK } else { 0 }),
            3 => return Ok(x.flags),
            4 if x.kind == Event => {
                x.flags = (x.flags & !6) | if value & NONBLOCK != 0 { 2 } else { 0 }
            }
            4 => x.flags = value & NONBLOCK,
            _ => return Err(INVAL),
        }
        Ok(0)
    })
    .unwrap_or_else(error)
}

const SOL: i32 = 0xffff;
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_setopt(fd: i32, level: i32, opt: i32, v: Arg, mut n: u32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_sockopt(fd, level, opt, v.cast_mut(), &mut n, 1) };
    }
    if v.is_null() {
        return error(INVAL);
    }
    local(fd, |t, s| {
        let Table { slots, pipes, .. } = &mut **t;
        let x = &mut slots[s];
        x.socket()?;
        let int = || {
            if n < 4 {
                Err(INVAL)
            } else {
                Ok(unsafe { v.cast::<i32>().read_unaligned() })
            }
        };
        match (level, opt) {
            (SOL, 0x1005 | 0x1006) if n >= 16 => {
                let [sec, us] = unsafe { v.cast::<[i64; 2]>().read_unaligned() };
                if !(0..i64::MAX / SECOND).contains(&sec) || !(0..MILLIS).contains(&us) {
                    return Err(INVAL);
                }
                let ns = sec * SECOND + us * 1000;
                if opt == 0x1006 {
                    x.recv_ns = ns
                } else {
                    x.send_ns = ns
                }
            }
            (SOL, 0x80) => {
                if n < 8 {
                    return Err(INVAL);
                }
                let [on, sec] = unsafe { v.cast::<[i32; 2]>().read_unaligned() };
                x.linger = [(on != 0).into(), sec]
            }
            (SOL, _) if n < 4 => return Err(NOPROTOOPT),
            (SOL, 4 | 8 | 0x20 | 0x200 | 0x800 | 0x4000 | 0x8000) => {
                if int()? != 0 {
                    x.options |= opt
                } else {
                    x.options &= !opt
                }
            }
            (SOL, 0x1001 | 0x1002) => {
                let size = int()?;
                if size <= 0 {
                    return Err(INVAL);
                }
                let size = size.min(1 << 20) as usize;
                if opt == 0x1001 {
                    x.sndbuf = size
                } else {
                    x.rcvbuf = size;
                    if let Some(id) = x.pipe {
                        let d = &mut pipes[id].as_mut().unwrap()[x.side];
                        d.limit = size.max(d.data.len());
                        wake()
                    }
                }
            }
            (6, 1) if x.kind == Tcp => x.nodelay = int()? != 0,
            (0, 3) => x.tos = int()?,
            (0, 4 | 10 | 11) => {
                let val = if opt != 4 && n == 1 {
                    unsafe { *v.cast::<u8>() as i32 }
                } else {
                    int()?
                };
                if opt == 11 {
                    x.mcast_loop = (val != 0).into()
                } else if !(0..=255).contains(&val) {
                    return Err(INVAL);
                } else if opt == 4 {
                    x.ttl = val
                } else {
                    x.mcast_ttl = val
                }
            }
            _ => return Err(NOPROTOOPT),
        }
        Ok(0)
    })
    .unwrap_or_else(error)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_getopt(fd: i32, level: i32, opt: i32, v: Ptr, n: *mut u32) -> i32 {
    if backend(fd) {
        return unsafe { dm_net_sockopt(fd, level, opt, v, n, 0) };
    }
    if v.is_null() || n.is_null() {
        return error(INVAL);
    }
    local(fd, |t, s| {
        let x = &t.slots[s];
        x.socket()?;
        let size = unsafe { n.read_unaligned() };
        let val = match (level, opt) {
            (SOL, 0x1005 | 0x1006) if size >= 16 => {
                let ns = if opt == 0x1006 { x.recv_ns } else { x.send_ns };
                unsafe {
                    put(v.cast(), [ns / SECOND, ns % SECOND / 1000]);
                    put(n, 16)
                }
                return Ok(0);
            }
            (SOL, 0x80) => {
                if size < 8 {
                    return Err(INVAL);
                }
                unsafe {
                    put(v.cast(), x.linger);
                    put(n, 8)
                }
                return Ok(0);
            }
            (SOL, _) if size < 4 => return Err(INVAL),
            (SOL, 0x1008) => {
                if x.kind == Tcp {
                    1
                } else {
                    2
                }
            }
            (SOL, 0x1007) => 0,
            (SOL, 0x1016) => {
                if x.kind == Tcp {
                    6
                } else {
                    17
                }
            }
            (SOL, 2) => (x.backlog != 0).into(),
            (SOL, 4 | 8 | 0x20 | 0x200 | 0x800) => (x.options & opt != 0).into(),
            (SOL, 0x4000 | 0x8000) => x.options & opt,
            (SOL, 0x1001) => x.sndbuf as i32,
            (SOL, 0x1002) => x.rcvbuf as i32,
            (6, 1) if x.kind == Tcp => x.nodelay.into(),
            (0, 3) => x.tos,
            (0, 4) => x.ttl,
            (0, 10 | 11) => {
                let val = if opt == 10 { x.mcast_ttl } else { x.mcast_loop };
                if size == 1 {
                    unsafe {
                        put(v.cast(), val as u8);
                        put(n, 1)
                    };
                    return Ok(0);
                }
                val
            }
            _ => return Err(NOPROTOOPT),
        };
        if size < 4 {
            return Err(INVAL);
        }
        unsafe {
            put(v.cast(), val);
            put(n, 4)
        }
        Ok(0)
    })
    .unwrap_or_else(error)
}

extern "C" fn event_fd(value: u64, flags: i32) -> i32 {
    if enabled() {
        return unsafe { dm_net_eventfd(value, flags) };
    }
    let result = {
        let mut t = lock(true);
        t.allocate(Event).map(|s| {
            t.slots[s].count = value;
            t.slots[s].flags = flags;
            LOCAL + s as i32
        })
    };
    result.unwrap_or_else(error)
}
fn counter_read(fd: i32, out: &mut u64, net: bool) -> i32 {
    if net {
        return unsafe { dm_net_eventfd_read(fd, out) };
    }
    let result = local(fd, |t, s| {
        let generation = t.slots[s].generation;
        loop {
            if unsafe { dm_teardown_is_parking() != 0 } {
                return Err(0);
            }
            let x = &mut t.slots[s];
            if x.kind != Event || x.generation != generation {
                return Err(BADF);
            }
            if x.count != 0 {
                *out = if x.flags & 1 != 0 { 1 } else { x.count };
                x.count -= *out;
                return Ok(0);
            }
            if x.flags & 6 != 0 {
                return Err(AGAIN);
            }
            t.wait(100 * MILLIS)
        }
    });
    if result == Err(0) {
        unsafe { dm_teardown_check_current_thread() };
        -1
    } else {
        result.unwrap_or_else(error)
    }
}
fn counter_write(fd: i32, value: u64, net: bool) -> i32 {
    if net {
        return unsafe { dm_net_eventfd_write(fd, value) };
    }
    local(fd, |t, s| {
        let x = &mut t.slots[s];
        if x.kind != Event {
            return Err(BADF);
        }
        x.count = x.count.wrapping_add(value);
        wake();
        Ok(0)
    })
    .unwrap_or_else(error)
}
unsafe extern "C" fn event_read(fd: i32, out: *mut u64) -> i32 {
    let mut value = 0;
    let r = counter_read(fd, &mut value, enabled());
    if r == 0 {
        unsafe { put(out, value) }
    }
    r
}
extern "C" fn event_write(fd: i32, value: u64) -> i32 {
    counter_write(fd, value, enabled())
}
fn is_event(fd: i32, net: bool) -> bool {
    if net {
        unsafe { dm_net_is_event(fd) != 0 }
    } else {
        slot(fd).is_ok_and(|s| lock(true).slots[s].kind == Event)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_read(fd: i32, buf: Ptr, n: usize) -> isize {
    let net = backend(fd);
    if !is_event(fd, net) {
        return unsafe { dm_sk_recvfrom(fd, buf, n, 0, null_mut(), null_mut()) };
    }
    if buf.is_null() || n < 8 {
        return io_error(INVAL);
    }
    let mut value = 0;
    if counter_read(fd, &mut value, net) != 0 {
        return -1;
    }
    unsafe { put(buf.cast(), value) };
    8
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_write(fd: i32, buf: Arg, n: usize) -> isize {
    let net = backend(fd);
    if !is_event(fd, net) {
        return unsafe { dm_sk_sendto(fd, buf, n, 0, null(), 0) };
    }
    if buf.is_null() || n < 8 {
        return io_error(INVAL);
    }
    let value = unsafe { buf.cast::<u64>().read_unaligned() };
    if counter_write(fd, value, net) != 0 {
        -1
    } else {
        8
    }
}

impl Table {
    unsafe fn datagram(
        &mut self,
        s: usize,
        dst: Option<Address>,
        buf: Arg,
        n: usize,
    ) -> Answer<isize> {
        let x = &self.slots[s];
        if x.kind != Udp {
            return Err(BADF);
        }
        if n > 65507 {
            return Err(MSGSIZE);
        }
        if x.shut_write {
            return Err(PIPE);
        }
        let dst = dst.or(x.peer).ok_or(89)?.resolve(LOOPBACK);
        if dst.port == 0 {
            return Err(INVAL);
        }
        self.autobind(s)?;
        let src = self.slots[s].local.resolve(LOOPBACK);
        // Prefer connected, then specifically bound sockets. An overfull
        // receiver drops this datagram without failing the sender.
        let target = self
            .slots
            .iter_mut()
            .filter(|x| {
                x.kind == Udp
                    && !x.shut_read
                    && x.local.matches(dst)
                    && x.peer.is_none_or(|a| a == src)
            })
            .min_by_key(|x| (x.peer.is_none(), x.local.ip == 0));
        if let Some(x) = target
            && x.packets.len() < 256
            && x.queued + n <= x.rcvbuf
        {
            x.packets.try_reserve(1).map_err(|_| NOBUFS)?;
            let mut data = Vec::new();
            data.try_reserve_exact(n).map_err(|_| NOBUFS)?;
            if n != 0 {
                data.extend_from_slice(unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), n) })
            }
            x.packets.push_back(Packet { src, data });
            x.queued += n;
            wake();
        }
        Ok(n as isize)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_sendto(
    fd: i32,
    buf: Arg,
    n: usize,
    flags: i32,
    addr: Arg,
    len: u32,
) -> isize {
    if backend(fd) {
        return unsafe { dm_net_send(fd, buf, n, flags, addr, len) };
    }
    if buf.is_null() && n != 0 {
        return io_error(INVAL);
    }
    if flags & !(DONTWAIT | 4 | 0x20000) != 0 {
        return io_error(NOTSUP);
    }
    let dst = if addr.is_null() {
        None
    } else {
        match unsafe { Address::read(addr, len) } {
            Ok(a) => Some(a),
            Err(e) => return io_error(e),
        }
    };
    local(fd, |t, s| {
        if t.slots[s].kind != Tcp {
            return unsafe { t.datagram(s, dst, buf, n) };
        }
        let id = t.slots[s].pipe.ok_or(NOTCONN)?;
        if n == 0 {
            return Ok(0);
        }
        let generation = t.slots[s].generation;
        let start = unsafe { guest_ns() };
        loop {
            let Table { slots, pipes, .. } = &mut **t;
            let x = &slots[s];
            if x.kind != Tcp || x.generation != generation {
                return Err(BADF);
            }
            let p = pipes[id].as_mut().unwrap();
            if x.shut_write || p[x.side].shut || p[1 - x.side].closed {
                return Err(PIPE);
            }
            let dst = &mut p[1 - x.side];
            let take = n.min(dst.limit.saturating_sub(dst.data.len()));
            if take != 0 {
                dst.data.try_reserve(take).map_err(|_| NOBUFS)?;
                dst.data
                    .extend(unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), take) });
                wake();
                return Ok(take as isize);
            }
            let wait = x.wait_time(flags, x.send_ns, start)?;
            t.wait(wait);
        }
    })
    .unwrap_or_else(io_error)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_recvfrom(
    fd: i32,
    buf: Ptr,
    n: usize,
    flags: i32,
    addr: Ptr,
    len: *mut u32,
) -> isize {
    if backend(fd) {
        return unsafe { dm_net_recv(fd, buf, n, flags, addr, len) };
    }
    if buf.is_null() && n != 0 || !addr.is_null() && len.is_null() {
        return io_error(INVAL);
    }
    if flags & !(PEEK | DONTWAIT | WAITALL) != 0 {
        return io_error(NOTSUP);
    }
    local(fd, |t, s| {
        let x = &t.slots[s];
        x.socket()?;
        if x.kind == Tcp {
            x.pipe.ok_or(NOTCONN)?;
            if n == 0 {
                return Ok(0);
            }
        } else if flags & WAITALL != 0 {
            return Err(NOTSUP);
        }
        let generation = x.generation;
        let start = unsafe { guest_ns() };
        let peek = flags & PEEK != 0;
        let mut total = 0;
        loop {
            let Table { slots, pipes, .. } = &mut **t;
            let x = &mut slots[s];
            if x.generation != generation || x.kind == Free {
                return Err(BADF);
            }
            if x.kind == Udp {
                if let Some(packet) = x.packets.front() {
                    let size = n.min(packet.data.len());
                    if size != 0 {
                        unsafe { ptr::copy_nonoverlapping(packet.data.as_ptr(), buf.cast(), size) }
                    }
                    unsafe { packet.src.write(addr, len) }
                    if !peek {
                        x.queued -= packet.data.len();
                        x.packets.pop_front();
                    }
                    return Ok(size as isize);
                }
                if x.shut_read {
                    return Ok(0);
                }
            } else {
                if x.shut_read {
                    return Ok(total as isize);
                }
                let p = pipes[x.pipe.ok_or(NOTCONN)?].as_mut().unwrap();
                let bytes = &mut p[x.side].data;
                if !bytes.is_empty() {
                    let take = (n - total).min(bytes.len());
                    let (a, b) = bytes.as_slices();
                    let first = a.len().min(take);
                    unsafe {
                        let out = buf.cast::<u8>().add(total);
                        ptr::copy_nonoverlapping(a.as_ptr(), out, first);
                        ptr::copy_nonoverlapping(b.as_ptr(), out.add(first), take - first);
                    }
                    total += take;
                    if !peek {
                        bytes.drain(..take);
                        wake()
                    }
                    if peek || flags & WAITALL == 0 || total == n {
                        break;
                    }
                    continue;
                }
                if p[1 - x.side].closed || p[1 - x.side].shut {
                    break;
                }
            }
            match x.wait_time(flags, x.recv_ns, start) {
                Ok(ns) => t.wait(ns),
                Err(_) if total > 0 => break,
                Err(e) => return Err(e),
            }
        }
        if total != 0 {
            unsafe { put(len, 0) }
        }
        Ok(total as isize)
    })
    .unwrap_or_else(io_error)
}
unsafe extern "C" fn recv(fd: i32, buf: Ptr, n: usize, flags: i32) -> isize {
    unsafe { dm_sk_recvfrom(fd, buf, n, flags, null_mut(), null_mut()) }
}
unsafe extern "C" fn send(fd: i32, buf: Arg, n: usize, flags: i32) -> isize {
    unsafe { dm_sk_sendto(fd, buf, n, flags, null(), 0) }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
const IN: i16 = 1;
const PRI: i16 = 2;
const OUT: i16 = 4;
const ERR: i16 = 8;
const HUP: i16 = 16;
const NVAL: i16 = 32;
const READ: i16 = IN | 0x40;
impl Table {
    fn readiness(&self, p: PollFd, open: &[Option<u64>; SLOTS]) -> i16 {
        let Ok(s) = slot(p.fd) else { return 0 };
        let Some(generation) = open[s] else { return 0 };
        let x = &self.slots[s];
        if x.kind == Free || x.generation != generation {
            return NVAL;
        }
        let (read, write, hup) = match x.kind {
            Tcp if x.backlog != 0 => (!x.pending.is_empty(), false, false),
            Tcp => {
                let Some(id) = x.pipe else { return 0 };
                let pair = self.pipes[id].as_ref().unwrap();
                let here = &pair[x.side];
                let peer = &pair[1 - x.side];
                (
                    !here.data.is_empty() || peer.shut || peer.closed || x.shut_read,
                    !x.shut_write && !here.shut && !peer.closed && peer.data.len() < peer.limit,
                    peer.closed,
                )
            }
            Event => (x.count != 0, true, false),
            Udp => (!x.packets.is_empty() || x.shut_read, !x.shut_write, false),
            Free => return NVAL,
        };
        let mut result = 0;
        if read {
            result |= p.events & READ
        }
        if write {
            result |= p.events & OUT
        }
        if hup {
            result |= HUP
        }
        result
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_poll(fds: Ptr, n: u64, ms: i32) -> i32 {
    if n > END as u64 || fds.is_null() && n != 0 {
        return error(INVAL);
    }
    let ms = if ms < 0 { 100 } else { ms };
    let p = if n == 0 {
        &mut []
    } else {
        unsafe { std::slice::from_raw_parts_mut(fds.cast::<PollFd>(), n as usize) }
    };
    let net = enabled() && p.iter().any(|a| (NET..END).contains(&a.fd));
    for a in &mut *p {
        a.revents = 0
    }
    if net {
        return unsafe { dm_net_poll(fds, n, ms) };
    }
    let mut t = lock(true);
    let mut open = [None; SLOTS];
    for a in &*p {
        if let Ok(i) = slot(a.fd)
            && t.slots[i].kind != Free
        {
            open[i] = Some(t.slots[i].generation)
        }
    }
    let limit = ms as i64 * MILLIS;
    if open.iter().all(Option::is_none) {
        drop(t);
        unsafe { dm_guest_sleep_ns(limit) };
        return 0;
    }
    let start = unsafe { guest_ns() };
    loop {
        let mut count = 0;
        for a in &mut *p {
            a.revents = t.readiness(*a, &open);
            count += i32::from(a.revents != 0);
        }
        if count > 0 {
            return count;
        }
        if unsafe { dm_teardown_is_parking() != 0 } {
            drop(t);
            unsafe { dm_teardown_check_current_thread() };
            return 0;
        }
        let Ok(ns) = remaining(limit, start) else {
            return 0;
        };
        t.wait(ns)
    }
}

// Keep the common local path on the stack. A 1024-entry network poll
// must fit on the smaller guest stack even when entered from another hook.
fn poll_storage<R>(capacity: usize, run: impl FnOnce(&mut [PollFd]) -> R) -> Answer<R> {
    if capacity <= SLOTS {
        return Ok(run(&mut [PollFd::default(); SLOTS][..capacity]));
    }
    let mut heap = Vec::new();
    heap.try_reserve_exact(capacity).map_err(|_| NOMEM)?;
    heap.resize(capacity, PollFd::default());
    Ok(run(&mut heap))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sk_select(
    nfds: i32,
    r: *mut u64,
    w: *mut u64,
    e: *mut u64,
    tv: *const i64,
) -> i32 {
    if nfds < 0 {
        return error(INVAL);
    }
    let ms = if tv.is_null() {
        -1
    } else {
        let [sec, us] = unsafe { tv.cast::<[i64; 2]>().read_unaligned() };
        if sec < 0 || !(0..MILLIS).contains(&us) {
            return error(INVAL);
        }
        (sec.saturating_mul(1000).saturating_add((us + 999) / 1000)).min(i32::MAX as i64) as i32
    };
    let nfds = nfds.min(END);
    let net = nfds > NET && enabled();
    let (first, limit) = if net { (0, END) } else { (LOCAL, NET) };
    let sets = [(r, IN), (w, OUT), (e, PRI)];
    poll_storage((limit - first) as usize, |p| {
        let mut count = 0;
        for fd in first..nfds.min(limit) {
            let mut events = 0;
            for (set, ask) in sets {
                if !set.is_null()
                    && unsafe { *set.add((fd >> 6) as usize) } & (1u64 << (fd & 63)) != 0
                {
                    events |= ask
                }
            }
            if events != 0 {
                p[count] = PollFd {
                    fd,
                    events,
                    revents: 0,
                };
                count += 1;
            }
        }
        if unsafe { dm_sk_poll(p.as_mut_ptr().cast(), count as u64, ms) } < 0 {
            return -1;
        }
        let p = &p[..count];
        if p.iter().any(|a| a.revents & NVAL != 0) {
            return error(BADF);
        }
        for (set, _) in sets {
            if set.is_null() {
                continue;
            }
            for i in 0..(nfds as usize).div_ceil(64) {
                let bits = (nfds as usize - i * 64).min(64);
                unsafe { *set.add(i) &= u64::MAX.checked_shl(bits as u32).unwrap_or(0) }
            }
        }
        let mut ready = 0;
        for a in p {
            let mut events = a.revents;
            if events & (ERR | HUP) != 0 {
                events |= a.events & (IN | OUT)
            }
            if events & READ != 0 {
                events |= IN
            }
            for (set, ask) in sets {
                if !set.is_null() && events & ask != 0 {
                    unsafe { *set.add((a.fd >> 6) as usize) |= 1u64 << (a.fd & 63) }
                    ready += 1;
                }
            }
        }
        ready
    })
    .unwrap_or_else(error)
}

fn untag(fd: i32) -> i32 {
    if fd & !0xffff == 0x03030000 {
        fd & 0xffff
    } else {
        fd
    }
}
unsafe extern "C" fn libc_poll(fds: Ptr, n: u64, ms: i32) -> i32 {
    if fds.is_null() || n == 0 || n > END as u64 {
        return unsafe { dm_sk_poll(fds, n, ms) };
    }
    let original = unsafe { std::slice::from_raw_parts_mut(fds.cast::<PollFd>(), n as usize) };
    if original.iter().all(|a| untag(a.fd) == a.fd) {
        return unsafe { dm_sk_poll(fds, n, ms) };
    }
    poll_storage(n as usize, |tmp| {
        for (dst, src) in tmp.iter_mut().zip(&*original) {
            dst.fd = untag(src.fd);
            dst.events = src.events
        }
        let r = unsafe { dm_sk_poll(tmp.as_mut_ptr().cast(), n, ms) };
        if r >= 0 {
            for (dst, src) in original.iter_mut().zip(tmp) {
                dst.revents = src.revents
            }
        }
        r
    })
    .unwrap_or_else(error)
}
fn owned(fd: i32) -> bool {
    if backend(fd) {
        unsafe { dm_net_is_open(fd) != 0 }
    } else {
        slot(fd).is_ok_and(|s| lock(true).slots[s].kind != Free)
    }
}
// Original nnmusl methods receive the unmodified descriptor. The guest
// fcntl ABI supplies its third argument in x2 even for variadic calls.
macro_rules! libc_method{
    ($name:ident,$sym:literal,($fd:ident $(,$arg:ident:$ty:ty)*)->$ret:ty,$handler:ident($($value:expr),*))=>{
        unsafe extern "C" fn $name($fd:i32,$($arg:$ty),*)->$ret{
            let raw=untag($fd);
            if owned(raw){
                let call:unsafe extern "C" fn(i32,$($ty),*)->$ret=$handler;
                return unsafe{call(raw,$($value),*)}
            }
            type Original=unsafe extern "C" fn(i32,$($ty),*)->$ret;
            static ORIGINAL:OnceLock<Option<Original>>=OnceLock::new();
            let original=ORIGINAL.get_or_init(||unsafe{
                let p=guest_sym($sym.as_ptr());
                (!p.is_null()).then(||core::mem::transmute::<Ptr,Original>(p))
            });
            if let Some(f)=original{unsafe{f($fd,$($arg),*)}}else{error(BADF) as $ret}
        }
    }
}
extern "C" fn raw_fcntl(fd: i32, cmd: i32, arg: isize) -> i32 {
    dm_sk_fcntl(fd, cmd, arg as i32)
}
libc_method!(libc_close,c"close",(fd)->i32,dm_sk_close());
libc_method!(libc_fcntl,c"fcntl",(fd,cmd:i32,arg:isize)->i32,raw_fcntl(cmd,arg));
libc_method!(libc_read,c"read",(fd,buf:Ptr,n:usize)->isize,dm_sk_read(buf,n));
libc_method!(libc_write,c"write",(fd,buf:Arg,n:usize)->isize,dm_sk_write(buf,n));

extern "C" fn resolver_get(_: Ptr, _: i32) -> i32 {
    error(NETDOWN)
}
extern "C" fn resolver_set(_: Arg) -> i32 {
    error(NETDOWN)
}
unsafe extern "C" fn get_info(host: Text, service: Text, hints: Arg, out: *mut Ptr) -> i32 {
    if enabled() {
        return unsafe { dm_net_getaddrinfo(host, service, hints, out, 0) };
    }
    unsafe { put(out, null_mut()) };
    4
}
unsafe extern "C" fn free_info(info: Ptr) {
    if enabled() {
        unsafe { dm_net_freeaddrinfo(info) }
    }
}
unsafe extern "C" fn get_host(host: Text) -> Ptr {
    unsafe { dm_net_gethostbyname(host, 0) }
}
unsafe extern "C" fn get_host_options(host: Text, _: Arg, _: usize) -> Ptr {
    unsafe { get_host(host) }
}
unsafe extern "C" fn get_host_cancel(host: Text, id: u32) -> Ptr {
    if online() {
        unsafe { dm_net_gethostbyname(host, id) }
    } else {
        dm_sk_set_errno(NETDOWN);
        null_mut()
    }
}
extern "C" fn request_cancel() -> u32 {
    if online() {
        unsafe { dm_net_request_cancel_handle() }
    } else {
        dm_sk_set_errno(NETDOWN);
        0
    }
}
extern "C" fn cancel(id: u32) -> i32 {
    if online() {
        unsafe { dm_net_cancel(id) }
    } else {
        error(NETDOWN)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoVec {
    base: *mut u8,
    len: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Message {
    name: Ptr,
    namelen: u32,
    iov: *const IoVec,
    iovlen: i32,
    control: Ptr,
    controllen: u32,
    flags: i32,
}
const _: () = assert!(
    size_of::<Message>() == 48
        && core::mem::offset_of!(Message, iov) == 16
        && core::mem::offset_of!(Message, controllen) == 40
        && core::mem::offset_of!(Message, flags) == 44
);
const MSG_LIMIT: usize = 16 << 20;
unsafe fn transfer(fd: i32, msg: *mut Message, flags: i32, receiving: bool) -> Answer<isize> {
    if !enabled() {
        return Ok(-1);
    }
    let (mut ty, mut len) = (0i32, 4u32);
    let datagram =
        unsafe { dm_sk_getopt(fd, SOL, 0x1008, (&raw mut ty).cast(), &mut len) } == 0 && ty == 2;
    if msg.is_null() {
        return Err(14);
    }
    let m = unsafe { msg.read_unaligned() };
    if !(0..=1024).contains(&m.iovlen) || m.iovlen != 0 && m.iov.is_null() {
        return Err(INVAL);
    }
    let mut total = 0usize;
    let iov = |i: i32| unsafe { m.iov.add(i as usize).read_unaligned() };
    for i in 0..m.iovlen {
        let v = iov(i);
        if v.len != 0 && v.base.is_null() {
            return Err(14);
        }
        total = total.saturating_add(v.len);
    }
    if total > MSG_LIMIT && datagram {
        return Err(MSGSIZE);
    }
    total = total.min(MSG_LIMIT);
    if !receiving && !m.control.is_null() && m.controllen != 0 {
        return Err(NOTSUP);
    }
    let mut buffer = Vec::<u8>::new();
    buffer.try_reserve_exact(total + 1).map_err(|_| NOMEM)?;
    let data = buffer.as_mut_ptr();
    let mut name_len = if m.name.is_null() { 0 } else { m.namelen };
    let mut cut = false;
    if receiving {
        // Probe one extra byte only for datagrams so MSG_TRUNC is accurate.
        let out = if m.name.is_null() {
            null_mut()
        } else {
            &raw mut name_len
        };
        let got = unsafe {
            dm_sk_recvfrom(
                fd,
                data.cast(),
                total + usize::from(datagram),
                flags,
                m.name,
                out,
            )
        };
        if got < 0 {
            return Ok(got);
        }
        cut = got as usize > total;
        total = total.min(got as usize);
    }
    let mut at = 0;
    for i in 0..m.iovlen {
        if at == total {
            break;
        }
        let v = iov(i);
        let size = v.len.min(total - at);
        if size == 0 {
            continue;
        }
        if v.base.is_null() {
            return Err(14);
        }
        unsafe {
            if receiving {
                ptr::copy_nonoverlapping(data.add(at), v.base, size)
            } else {
                ptr::copy_nonoverlapping(v.base, data.add(at), size)
            }
        }
        at += size;
    }
    if !receiving {
        return Ok(unsafe { dm_sk_sendto(fd, data.cast(), total, flags, m.name, name_len) });
    }
    unsafe {
        if !m.name.is_null() {
            put(&raw mut (*msg).namelen, name_len)
        }
        put(&raw mut (*msg).controllen, 0);
        put(&raw mut (*msg).flags, if cut { 0x10 } else { 0 });
    }
    Ok(total as isize)
}
unsafe extern "C" fn recv_msg(fd: i32, msg: *mut Message, flags: i32) -> isize {
    unsafe { transfer(fd, msg, flags, true) }.unwrap_or_else(io_error)
}
unsafe extern "C" fn send_msg(fd: i32, msg: *const Message, flags: i32) -> isize {
    unsafe { transfer(fd, msg.cast_mut(), flags, false) }.unwrap_or_else(io_error)
}

const BSD: &CStr = c"local BSD descriptor service; remote networking unavailable";
const SSL: &CStr = c"ssl service (cut): fails";
#[rustfmt::skip]
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_net_services:[Entry;85]=[
    service!(c"_ZN2nn6socket10InitializeERKNS0_6ConfigE", c"connects to the bsd socket service; offline, creates no session (cut)", init_config(Arg) -> u32),
    service!(c"_ZN2nn6socket8internal10InitializeEi", c"connects to the bsd socket service; offline, creates no session (cut)", init_internal(i32) -> u32),
    service!(c"_ZN2nn4nifm10InitializeEv", c"connects to the nifm network management service; offline (cut)", init() -> u32),
    service!(c"_ZN2nn4nifm20SubmitNetworkRequestEv", c"the request is on hold for the first query, then settles: unavailable offline, local-mode only in lan, full in online", submit()),
    service!(c"_ZN2nn4nifm20CancelNetworkRequestEv", c"drops the pending request", cancel_request()),
    service!(c"_ZN2nn4nifm22IsNetworkRequestOnHoldEv", c"offline: on hold for the first query after the submission", on_hold() -> i32),
    service!(c"_ZN2nn4nifm18IsNetworkAvailableEv", c"offline: the network is always unavailable; network mode: the settled request and the host interface", available() -> i32),
    service!(c"_ZN2nn4nifm31HandleNetworkRequestErrorResultEv", c"not resolved offline, shows no system network screen; network mode: resolved when available", handle_error() -> u32),
    service!(c"_ZN2nn4nifm26GetCurrentPrimaryIpAddressEPNS_6socket6InAddrE", c"offline: no IP; network mode: the host interface's IPv4 address", dm_nifm_primary(*mut u32) -> u32),
    service!(c"_ZN2nn4nifm22GetCurrentProxySettingEPNS0_12ProxySettingE", c"offline: no proxy setting", proxy(Ptr) -> u32),
    service!(c"nnsslInitialize", c"offline ssl initialization reference", ssl_init() -> u32),
    service!(c"nnsslInitializeWithConcurrencyLimit", c"offline ssl initialization reference", ssl_limit(u32) -> u32),
    service!(c"nnsslFinalize", c"releases an offline ssl initialization reference", ssl_fini() -> u32),
    service!(c"_ZN2nn6socket6SocketENS0_6FamilyENS0_4TypeENS0_8ProtocolE", BSD, dm_sk_socket(i32, i32, i32) -> i32),
    service!(c"_ZN2nn6socket4BindEiPKNS0_8SockAddrEj", BSD, dm_sk_bind(i32, Arg, u32) -> i32),
    service!(c"_ZN2nn6socket7ConnectEiPKNS0_8SockAddrEj", BSD, dm_sk_connect(i32, Arg, u32) -> i32),
    service!(c"_ZN2nn6socket6ListenEii", BSD, dm_sk_listen(i32, i32) -> i32),
    service!(c"_ZN2nn6socket6AcceptEiPNS0_8SockAddrEPj", BSD, dm_sk_accept(i32, Ptr, *mut u32) -> i32),
    service!(c"_ZN2nn6socket5CloseEi", BSD, dm_sk_close(i32) -> i32),
    service!(c"_ZN2nn6socket11GetPeerNameEiPNS0_8SockAddrEPj", BSD, peer_name(i32, Ptr, *mut u32) -> i32),
    service!(c"_ZN2nn6socket11GetSockNameEiPNS0_8SockAddrEPj", BSD, sock_name(i32, Ptr, *mut u32) -> i32),
    service!(c"_ZN2nn6socket10GetSockOptEiNS0_5LevelENS0_6OptionEPvPj", BSD, dm_sk_getopt(i32, i32, i32, Ptr, *mut u32) -> i32),
    service!(c"_ZN2nn6socket10SetSockOptEiNS0_5LevelENS0_6OptionEPKvj", BSD, dm_sk_setopt(i32, i32, i32, Arg, u32) -> i32),
    service!(c"_ZN2nn6socket5FcntlEiNS0_12FcntlCommandEz", BSD, dm_sk_fcntl(i32, i32, i32) -> i32),
    service!(c"_ZN2nn6socket11GetPeerNameEiP8sockaddrPj", BSD, peer_name(i32, Ptr, *mut u32) -> i32),
    service!(c"_ZN2nn6socket8ShutdownEiNS0_14ShutdownMethodE", BSD, dm_sk_shutdown(i32, i32) -> i32),
    service!(c"_ZN2nn6socket4ReadEiPvm", c"local UDP/EventFd (offline BSD service)", dm_sk_read(i32, Ptr, usize) -> isize),
    service!(c"_ZN2nn6socket5WriteEiPKvm", c"local UDP/EventFd (offline BSD service)", dm_sk_write(i32, Arg, usize) -> isize),
    service!(c"_ZN2nn6socket16GetHostEntByNameEPKc", c"name resolution: IPv4 literals locally, DNS in online mode", get_host(Text) -> Ptr),
    service!(c"_ZN2nn6socket12SetAllocatorEPNS_14MemoryResourceE", c"socket library allocator; no guest session", init_config(Arg) -> u32),
    service!(c"_ZN2nn6socket4PollEPNS0_6PollFdEmi", BSD, dm_sk_poll(Ptr, u64, i32) -> i32),
    service!(c"poll", BSD, libc_poll(Ptr, u64, i32) -> i32),
    service!(c"close", c"host socket close when fd is a host socket, else SDK nnmusl close", libc_close(i32) -> i32),
    service!(c"fcntl", c"host socket fcntl when fd is a host socket, else SDK nnmusl fcntl", libc_fcntl(i32, i32, isize) -> i32),
    service!(c"read", c"host socket/EventFd read when fd is a host socket, else SDK nnmusl read", libc_read(i32, Ptr, usize) -> isize),
    service!(c"write", c"host socket/EventFd write when fd is a host socket, else SDK nnmusl write", libc_write(i32, Arg, usize) -> isize),
    service!(c"_ZN2nn6socket6SelectEiPNS0_5FdSetES2_S2_PNS0_7TimeValE", BSD, dm_sk_select(i32, *mut u64, *mut u64, *mut u64, *const i64) -> i32),
    service!(c"_ZN2nn6socket7EventFdEmNS0_12EventFdFlagsE", c"a host counter descriptor: the offline service's, or the transport's in network mode", event_fd(u64, i32) -> i32),
    service!(c"_ZN2nn6socket11EventFdReadEiPm", c"reads the host counter", event_read(i32, *mut u64) -> i32),
    service!(c"_ZN2nn6socket12EventFdWriteEim", c"adds to the host counter and wakes its pollers", event_write(i32, u64) -> i32),
    service!(c"_ZN2nn6socket17ResolverGetOptionEPNS0_14ResolverOptionENS0_17ResolverOptionKeyE", BSD, resolver_get(Ptr, i32) -> i32),
    service!(c"_ZN2nn6socket17ResolverSetOptionERKNS0_14ResolverOptionE", BSD, resolver_set(Arg) -> i32),
    service!(c"_ZN2nn6socket4RecvEiPvmNS0_7MsgFlagE", c"local UDP (offline BSD service)", recv(i32, Ptr, usize, i32) -> isize),
    service!(c"_ZN2nn6socket8RecvFromEiPvmNS0_7MsgFlagEPNS0_8SockAddrEPj", c"local UDP (offline BSD service)", dm_sk_recvfrom(i32, Ptr, usize, i32, Ptr, *mut u32) -> isize),
    service!(c"_ZN2nn6socket4SendEiPKvmNS0_7MsgFlagE", c"local UDP (offline BSD service)", send(i32, Arg, usize, i32) -> isize),
    service!(c"_ZN2nn6socket11GetAddrInfoEPKcS2_PKNS0_8AddrInfoEPPS3_", c"name resolution: offline EAI_FAIL; network mode literals / DNS in online mode", get_info(Text, Text, Arg, *mut Ptr) -> i32),
    service!(c"_ZN2nn6socket12FreeAddrInfoEPNS0_8AddrInfoE", c"pairs with GetAddrInfo", free_info(Ptr)),
    service!(c"_ZN2nn6socket16GetHostEntByNameEPKcPKNS0_14ResolverOptionEm", c"name resolution: IPv4 literals locally, DNS in online mode", get_host_options(Text, Arg, usize) -> Ptr),
    service!(c"_ZN2nn6socket13GetHostByNameEPKc", c"name resolution: IPv4 literals locally, DNS in online mode", get_host(Text) -> Ptr),
    service!(c"_ZN2nn6socket13GetHostByNameEPKci", c"cancellable name resolution: offline NULL; online system DNS", get_host_cancel(Text, u32) -> Ptr),
    service!(c"_ZN2nn6socket19RequestCancelHandleEv", c"offline/LAN: 0 with ENETDOWN; online: a nonzero resolver cancel ID", request_cancel() -> u32),
    service!(c"_ZN2nn6socket6CancelEi", c"offline/LAN: -1 with ENETDOWN; online: cancels lookups using the ID", cancel(u32) -> i32),
    service!(c"_ZN2nn6socket12GetLastErrorEv", c"the game's errno in network mode; the host's copy offline", dm_sk_errno() -> i32),
    service!(c"nnsocketSocket", BSD, dm_sk_socket(i32, i32, i32) -> i32),
    service!(c"nnsocketBind", BSD, dm_sk_bind(i32, Arg, u32) -> i32),
    service!(c"nnsocketConnect", BSD, dm_sk_connect(i32, Arg, u32) -> i32),
    service!(c"nnsocketClose", BSD, dm_sk_close(i32) -> i32),
    service!(c"nnsocketGetPeerName", BSD, peer_name(i32, Ptr, *mut u32) -> i32),
    service!(c"nnsocketGetSockName", BSD, sock_name(i32, Ptr, *mut u32) -> i32),
    service!(c"nnsocketGetSockOpt", BSD, dm_sk_getopt(i32, i32, i32, Ptr, *mut u32) -> i32),
    service!(c"nnsocketSetSockOpt", BSD, dm_sk_setopt(i32, i32, i32, Arg, u32) -> i32),
    service!(c"nnsocketFcntl", BSD, dm_sk_fcntl(i32, i32, i32) -> i32),
    service!(c"nnsocketPoll", BSD, dm_sk_poll(Ptr, u64, i32) -> i32),
    service!(c"nnsocketResolverGetOption", BSD, resolver_get(Ptr, i32) -> i32),
    service!(c"nnsocketResolverSetOption", BSD, resolver_set(Arg) -> i32),
    service!(c"nnsocketRecv", c"local UDP (offline BSD service)", recv(i32, Ptr, usize, i32) -> isize),
    service!(c"nnsocketSend", c"local UDP (offline BSD service)", send(i32, Arg, usize, i32) -> isize),
    service!(c"nnsocketSendTo", c"local UDP (offline BSD service)", dm_sk_sendto(i32, Arg, usize, i32, Arg, u32) -> isize),
    service!(c"nnsocketRecvFrom", c"local UDP (offline BSD service)", dm_sk_recvfrom(i32, Ptr, usize, i32, Ptr, *mut u32) -> isize),
    service!(c"nnsocketRecvMsg", c"network mode: scatter receive through one host buffer, no ancillary data; offline (cut)", recv_msg(i32, *mut Message, i32) -> isize),
    service!(c"nnsocketSendMsg", c"network mode: gather send through one host buffer, ancillary data refused; offline (cut)", send_msg(i32, *const Message, i32) -> isize),
    service!(c"nnsocketRead", c"local UDP/EventFd (offline BSD service)", dm_sk_read(i32, Ptr, usize) -> isize),
    service!(c"nnsocketWrite", c"local UDP/EventFd (offline BSD service)", dm_sk_write(i32, Arg, usize) -> isize),
    service!(c"nnsocketGetHostByNameWithOptions", c"name resolution: IPv4 literals locally, DNS in online mode", get_host_options(Text, Arg, usize) -> Ptr),
    service!(c"nnsocketGetHostByNameCancel", c"cancellable name resolution: offline NULL; online system DNS", get_host_cancel(Text, u32) -> Ptr),
    service!(c"nnsocketRequestCancelHandle", c"offline/LAN: 0 with ENETDOWN; online: a nonzero resolver cancel ID", request_cancel() -> u32),
    service!(c"nnsocketCancel", c"offline/LAN: -1 with ENETDOWN; online: cancels lookups using the ID", cancel(u32) -> i32),
    service!(c"nnsocketGetLastErrno", c"the game's errno in network mode, as GetLastErrno reads it; the host's copy offline", dm_sk_errno() -> i32),
    service!(c"nnsocketSetLastErrno", c"the host's copy, and the game's errno in network mode", dm_sk_set_errno(i32)),
    service!(c"_ZN2nn3ssl10InitializeEv", c"ssl initialization reference", ssl_init() -> u32),
    service!(c"_ZN2nn3ssl10InitializeEj", c"ssl initialization reference", ssl_limit(u32) -> u32),
    service!(c"_ZN2nn3ssl8FinalizeEv", c"releases an ssl initialization reference", ssl_fini() -> u32),
    service!(c"_ZN2nn3ssl7Context19RegisterInternalPkiEPmNS1_11InternalPkiE", SSL, register_pki(Ptr, *mut u64, i32) -> u32),
    service!(c"_ZN2nn3ssl14BuiltInManager28GetBuiltInCertificateBufSizeEPjPNS0_15CaCertificateIdEj", SSL, cert_size(*mut u32, Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl14BuiltInManager22GetBuiltInCertificatesEPPNS1_22BuiltInCertificateInfoEPhjPNS0_15CaCertificateIdEj", SSL, certs(*mut Ptr, *mut u8, u32, Ptr, u32) -> u32),
];
