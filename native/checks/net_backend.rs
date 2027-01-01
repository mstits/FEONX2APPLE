//! Offline Darwin BSD transport comparison. Both backends use this same
//! fixture. No descriptor represents an OS handle and no clock advances
//! except under test control. The shell driver audits imports before launch.
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("The BSD transport fixture requires Apple silicon macOS");

use std::{
    arch::global_asm,
    cell::RefCell,
    ffi::{CStr, c_char, c_void},
    fmt::Write,
    mem::{size_of_val, take},
    ptr::{self, null, null_mut},
    slice,
};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Peers = unsafe extern "C" fn(*mut u32, usize) -> usize;
const FD_BASE: i32 = 128;
const FD_END: i32 = 1024;
const LAN: i32 = 1;
const ONLINE: i32 = 2;
const PEER_CAP: usize = 16;
const MAX_FDS: usize = 4096;

// Reserved documentation networks. IPs here are in host order.
const LOCAL: u32 = 0xc0000202;
const SECOND: u32 = 0xc0000210;
const PEER: u32 = 0xc0000203;
const FAR: u32 = 0xc6336401;
const STREAM: i32 = 1;
const DGRAM: i32 = 2;
const PAIR: i32 = 3;
const QUEUE: i32 = 4;
const SOL_SOCKET: i32 = 0xffff;
const SO_ERROR: i32 = 0x1007;
const SO_TYPE: i32 = 0x1008;
const IP_PKTINFO: i32 = 26;
const MSG_PEEK: i32 = 2;
const MSG_DONTWAIT: i32 = 0x80;
const EINTR: i32 = 4;
const EMFILE: i32 = 24;
const EAGAIN: i32 = 35;
const EINPROGRESS: i32 = 36;
const ECONNREFUSED: i32 = 61;

#[repr(C)]
struct Hooks {
    start: extern "C" fn(),
    interface: extern "C" fn(u32) -> u32,
    addresses: Peers,
    wifi: unsafe extern "C" fn(*mut u32, *mut u32) -> i32,
}

unsafe extern "C" {
    fn __error() -> *mut i32;
    fn dm_net_set_lan_hooks(hooks: Arg);
    fn dm_net_set_ldn_peers(callback: Option<Peers>);
    fn dm_net_mode() -> i32;
    fn dm_net_enabled() -> i32;
    fn dm_net_ipconfig(address: *mut u32, mask: *mut u32) -> i32;
    fn dm_net_lan_peer_addresses(out: *mut u32, cap: usize) -> usize;
    fn dm_net_lan_peer_interface(addr: u32) -> u32;
    fn dm_net_socket(family: i32, kind: i32, protocol: i32) -> i32;
    fn dm_net_close(guest: i32) -> i32;
    fn dm_net_dup_native(guest: i32, generation: *mut u64) -> i32;
    fn dm_net_close_generation(guest: i32, generation: u64) -> i32;
    fn dm_net_bind(guest: i32, addr: Arg, len: u32) -> i32;
    fn dm_net_connect(guest: i32, addr: Arg, len: u32) -> i32;
    fn dm_net_listen(guest: i32, backlog: i32) -> i32;
    fn dm_net_accept(guest: i32, addr: Ptr, len: *mut u32) -> i32;
    fn dm_net_name(guest: i32, addr: Ptr, len: *mut u32, peer: i32) -> i32;
    fn dm_net_shutdown(guest: i32, how: i32) -> i32;
    fn dm_net_fcntl(guest: i32, cmd: i32, value: i32) -> i32;
    fn dm_net_recv(
        guest: i32,
        buf: Ptr,
        len: usize,
        flags: i32,
        addr: Ptr,
        alen: *mut u32,
    ) -> isize;
    fn dm_net_send(guest: i32, buf: Arg, len: usize, flags: i32, addr: Arg, alen: u32) -> isize;
    fn dm_net_sockopt(
        guest: i32,
        level: i32,
        option: i32,
        value: Ptr,
        len: *mut u32,
        set: i32,
    ) -> i32;
    fn dm_net_poll(fds: Ptr, count: u64, timeout: i32) -> i32;
    fn dm_net_is_open(guest: i32) -> i32;
    fn dm_net_is_event(guest: i32) -> i32;
    fn dm_net_eventfd(initial: u64, flags: i32) -> i32;
    fn dm_net_eventfd_read(guest: i32, value: *mut u64) -> i32;
    fn dm_net_eventfd_write(guest: i32, value: u64) -> i32;
    fn dm_net_backend_teardown();
}

// Stable Rust cannot export a C __thread slot or define a C-variadic function.
// Darwin arm64 passes the sole variadic int in the first stack slot. Tail-call
// the fixed-arity Rust mock with its third argument in w2.
global_asm!(
    ".tbss _dm_host_work$tlv$init, 4, 2",
    ".section __DATA,__thread_vars,thread_local_variables",
    ".p2align 3",
    ".globl _dm_host_work",
    "_dm_host_work:",
    ".quad __tlv_bootstrap, 0, _dm_host_work$tlv$init",
    ".text",
    ".p2align 2",
    ".globl _fixture_fcntl",
    "_fixture_fcntl:",
    "ldr w2, [sp]",
    "b {}",
    sym fcntl,
);

#[repr(C)]
#[derive(Default)]
struct Address {
    len: u8,
    family: u8,
    port: u16,
    ip: u32,
    pad: [u8; 8],
}
impl Address {
    fn endpoint(ip: u32, trial: i32) -> Self {
        Self {
            len: 16,
            family: 2,
            port: (2300 + trial as u16).to_be(),
            ip: ip.to_be(),
            pad: [0; 8],
        }
    }
    fn filled(b: u8) -> Self {
        Self {
            len: b,
            family: b,
            port: u16::from_ne_bytes([b; 2]),
            ip: u32::from_ne_bytes([b; 4]),
            pad: [b; 8],
        }
    }
}
#[repr(C)]
#[derive(Default)]
struct Interface {
    next: *mut Interface,
    name: *const c_char,
    flags: u32,
    address: *mut Address,
    mask: *mut Address,
    destination: Ptr,
    data: Ptr,
}
#[repr(C)]
#[derive(Default)]
struct Interfaces {
    list: [Interface; 4],
    addresses: [Address; 4],
    masks: [Address; 4],
}
#[repr(C)]
struct IoVec {
    data: Ptr,
    len: usize,
}
#[repr(C)]
struct Control {
    len: u32,
    level: i32,
    kind: i32,
    // Darwin in_pktinfo fields, following the cmsghdr.
    info: [u32; 3],
}
#[repr(C)]
struct Message {
    name: *mut Address,
    name_len: u32,
    io: *const IoVec,
    count: i32,
    control: *mut Control,
    control_len: u32,
    flags: i32,
}
#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
#[repr(C, packed(4))]
struct Event {
    ident: usize,
    filter: i16,
    flags: u16,
    fflags: u32,
    data: isize,
    user: usize,
}
#[repr(C)]
struct Timespec {
    sec: i64,
    nano: i64,
}

const _: () = {
    assert!(size_of::<Address>() == 16);
    assert!(size_of::<Interface>() == 56);
    assert!(size_of::<IoVec>() == 16);
    assert!(size_of::<Control>() == 24);
    assert!(size_of::<Message>() == 48);
    assert!(size_of::<PollFd>() == 8);
    assert!(size_of::<Event>() == 32);
    assert!(size_of::<Timespec>() == 16);
};

#[derive(Default)]
struct Descriptor {
    live: bool,
    kind: i32,
    root: usize,
    mate: usize,
    bytes: usize,
}
#[derive(Default)]
struct Fixture {
    fds: Vec<Descriptor>,
    trial: i32,
    mode: i32,
    error: i32,
    waiting: bool,
    active: usize,
    interfaces: Vec<*mut Interfaces>,
    starts: usize,
    fail_open: i32,
    fail_dup: i32,
    fail_option: i32,
    fail_connect: i32,
    fail_send: i32,
    fail_receive: i32,
    so_error: i32,
    refuse_first: i32,
    drop_count: i32,
    eof: bool,
    polls: usize,
    interrupt: bool,
    reuse: i32,
    timeout: bool,
    urgent: bool,
    packet: i32,
    received: i32,
    ticks: u64,
    watched: usize,
    consume_error: i32,
    lose_peer: bool,
    offline: bool,
}

impl Fixture {
    fn reset_table(&mut self) {
        assert_eq!(self.active, 0);
        self.fds.clear();
        self.fds.push(Descriptor::default()); // zero is never a valid descriptor
    }
    fn descriptor(&mut self, kind: i32) -> i32 {
        let root = self.fds.len();
        assert!(root < MAX_FDS);
        self.fds.push(Descriptor {
            live: true,
            kind,
            root,
            ..Default::default()
        });
        self.active += 1;
        root as i32
    }
    fn root(&self, fd: i32) -> usize {
        assert!(fd > 0 && (fd as usize) < self.fds.len());
        let slot = &self.fds[fd as usize];
        assert!(slot.live);
        slot.root
    }
    fn drained(&self) {
        assert!(!self.waiting);
        assert_eq!(self.active, 0);
        assert!(self.fds.iter().all(|fd| !fd.live));
        assert!(self.interfaces.is_empty());
        assert_eq!(self.reuse, 0);
    }
}

thread_local! {
    static FIXTURE: RefCell<Fixture> = RefCell::default();
}
// Never keep this borrow across a guest call. Poll can reenter the backend.
fn fixture<T>(run: impl FnOnce(&mut Fixture) -> T) -> T {
    FIXTURE.with_borrow_mut(run)
}

macro_rules! trace {
    ($result:expr) => {{
        let result = $result;
        let error = fixture(|s| s.error);
        println!("L{} {result} {error}", line!());
    }};
}

fn arg<T>(v: &T) -> Arg {
    ptr::from_ref(v).cast()
}
fn out<T>(v: &mut T) -> Ptr {
    ptr::from_mut(v).cast()
}

fn dump(bytes: &[u8]) {
    let mut line = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        write!(line, "{byte:02x}").unwrap();
    }
    println!("{line}");
}

// SAFETY: Only use with fully initialized values whose layout has no padding.
unsafe fn dump_value<T>(value: &T) {
    dump(unsafe { slice::from_raw_parts(arg(value).cast(), size_of_val(value)) });
}

fn failure<T: From<i8>>(code: i32) -> T {
    // Darwin's thread-local errno, also read by the backend under test.
    unsafe {
        *__error() = code;
    }
    T::from(-1)
}

#[unsafe(no_mangle)]
extern "C" fn dm_sk_set_errno(error: i32) {
    fixture(|s| s.error = error);
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_write_prepare(p: Ptr, len: usize) {
    assert!(!p.is_null() || len == 0);
    println!("prepare {len}");
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(entering: i32) {
    fixture(|s| {
        assert_eq!(entering, i32::from(!s.waiting));
        s.waiting = entering != 0;
    });
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_getenv(name: *const c_char) -> *mut c_char {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"DM_NETWORK");
    match fixture(|s| s.mode) {
        LAN => c"lan".as_ptr().cast_mut(),
        ONLINE => c"online".as_ptr().cast_mut(),
        3 => c"invalid".as_ptr().cast_mut(),
        _ => null_mut(),
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_clock_gettime(clock: u32, ts: *mut Timespec) -> i32 {
    assert_eq!(clock, 6); // CLOCK_MONOTONIC
    let ms = fixture(|s| s.ticks as i64);
    unsafe {
        ts.write(Timespec {
            sec: ms / 1000,
            nano: ms % 1000 * 1_000_000,
        })
    };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_getifaddrs(list: *mut *mut Interface) -> i32 {
    let trial = fixture(|s| s.trial);
    if trial == 239 {
        return failure(12); // ENOMEM
    }
    let names = [c"utun0", c"en1", c"en2", c"en3"];
    let data = Box::into_raw(Box::new(Interfaces {
        list: Default::default(),
        addresses: [FAR, SECOND, LOCAL, FAR + 1].map(|ip| Address::endpoint(ip, trial)),
        masks: [0xffffff00, 0xffff0000, 0xffffff00, 0xffffff00]
            .map(|mask| Address::endpoint(mask, trial)),
    }));
    // Establish the interior pointers only after giving the allocation to
    // the fixture. Its first field is the linked list returned to the caller.
    let base = data.cast::<Interface>();
    unsafe {
        let addresses = (&raw mut (*data).addresses).cast::<Address>();
        let masks = (&raw mut (*data).masks).cast::<Address>();
        for (i, name) in names.into_iter().enumerate() {
            let last = i == 3;
            base.add(i).write(Interface {
                next: if last { null_mut() } else { base.add(i + 1) },
                name: name.as_ptr(),
                // UP | RUNNING | BROADCAST and one POINTTOPOINT interface.
                flags: 1 | 0x40 | 2 | if last { 0x10 } else { 0 },
                address: addresses.add(i),
                mask: masks.add(i),
                ..Default::default()
            });
        }
        list.write(base);
    }
    fixture(|s| s.interfaces.push(data));
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_freeifaddrs(list: *mut Interface) {
    assert!(!list.is_null());
    let data = fixture(|s| {
        let i = s
            .interfaces
            .iter()
            .position(|p| p.cast::<Interface>() == list)
            .expect("unknown interface list");
        s.interfaces.swap_remove(i)
    });
    // All pointers passed to the caller belong to this one allocation.
    unsafe { drop(Box::from_raw(data)) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_if_nametoindex(name: *const c_char) -> u32 {
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"lo0" => 1,
        b"en2" => 4,
        _ => 3,
    }
}

#[unsafe(no_mangle)]
extern "C" fn fixture_socket(domain: i32, kind: i32, protocol: i32) -> i32 {
    assert_eq!(domain, 2);
    assert!(matches!(kind, STREAM | DGRAM) && matches!(protocol, 0 | 6 | 17));
    fixture(|s| {
        if s.fail_open != 0 {
            failure(s.fail_open)
        } else {
            s.descriptor(kind)
        }
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_socketpair(
    domain: i32,
    kind: i32,
    protocol: i32,
    pair: *mut i32,
) -> i32 {
    assert_eq!((domain, kind, protocol), (1, STREAM, 0));
    fixture(|s| {
        let a = s.descriptor(PAIR);
        let b = s.descriptor(PAIR);
        s.fds[a as usize].mate = b as usize;
        s.fds[b as usize].mate = a as usize;
        unsafe { pair.cast::<[i32; 2]>().write([a, b]) };
    });
    0
}

extern "C" fn fcntl(fd: i32, cmd: i32, value: i32) -> i32 {
    fixture(|s| {
        let id = s.root(fd);
        if cmd == 67 {
            // F_DUPFD_CLOEXEC
            assert_eq!(value, 0);
            if s.fail_dup != 0 {
                return failure(s.fail_dup);
            }
            let copy = s.descriptor(s.fds[id].kind);
            s.fds[copy as usize].root = id;
            return copy;
        }
        assert!(matches!((cmd, value), (4, 4) | (2, 1))); // O_NONBLOCK or FD_CLOEXEC
        0
    })
}
#[unsafe(no_mangle)]
extern "C" fn fixture_close(fd: i32) -> i32 {
    fixture(|s| {
        s.root(fd);
        s.fds[fd as usize].live = false;
        s.active -= 1;
    });
    0
}
#[unsafe(no_mangle)]
extern "C" fn fixture_shutdown(fd: i32, how: i32) -> i32 {
    println!("shutdown {} {how}", fixture(|s| s.root(fd)));
    0
}

unsafe fn trace_target(fd: i32, address: *const Address, len: u32) {
    assert!(!address.is_null() && len == 16);
    let a = unsafe { &*address };
    assert_eq!((a.len, a.family), (16, 2));
    println!(
        "endpoint {} {} {}",
        fixture(|s| s.root(fd)),
        u32::from_be(a.ip),
        u16::from_be(a.port)
    );
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_bind(fd: i32, address: *const Address, len: u32) -> i32 {
    unsafe { trace_target(fd, address, len) };
    if fixture(|s| s.trial) == 231 {
        failure(48) // EADDRINUSE
    } else {
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_connect(fd: i32, address: *const Address, len: u32) -> i32 {
    unsafe { trace_target(fd, address, len) };
    let err = fixture(|s| s.fail_connect);
    if err != 0 { failure(err) } else { 0 }
}
#[unsafe(no_mangle)]
extern "C" fn fixture_disconnectx(fd: i32, assoc: u32, conn: u32) -> i32 {
    assert_ne!(fixture(|s| s.root(fd)), 0);
    assert_eq!((assoc, conn), (0, 0));
    0
}
#[unsafe(no_mangle)]
extern "C" fn fixture_listen(fd: i32, backlog: i32) -> i32 {
    println!("listen {} {backlog}", fixture(|s| s.root(fd)));
    0
}

unsafe fn name_result(fd: i32, a: *mut Address, len: *mut u32, ip: u32) -> i32 {
    let trial = fixture(|s| {
        assert_ne!(s.root(fd), 0);
        s.trial
    });
    if a.is_null() {
        assert!(len.is_null());
    } else {
        assert!(!len.is_null());
        assert_eq!(unsafe { *len }, 16);
        unsafe { a.write(Address::endpoint(ip, trial)) };
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_getsockname(fd: i32, a: *mut Address, len: *mut u32) -> i32 {
    let ip = if fixture(|s| s.trial) == 230 {
        SECOND
    } else {
        LOCAL
    };
    unsafe { name_result(fd, a, len, ip) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_getpeername(fd: i32, a: *mut Address, len: *mut u32) -> i32 {
    unsafe { name_result(fd, a, len, PEER) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_accept(fd: i32, a: *mut Address, len: *mut u32) -> i32 {
    let result = fixture(|s| {
        if s.refuse_first > 0 {
            s.refuse_first -= 1;
            if s.refuse_first == 1 {
                return Err(EAGAIN);
            }
        }
        s.received += 1;
        if s.received > 3 {
            return Err(53); // ECONNABORTED
        }
        Ok(if s.received == 1 && s.trial & 1 != 0 {
            FAR
        } else {
            PEER
        })
    });
    match result {
        Err(e) => failure(e),
        Ok(ip) => {
            unsafe { name_result(fd, a, len, ip) };
            fixture(|s| s.descriptor(STREAM))
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_setsockopt(fd: i32, level: i32, option: i32, p: Arg, len: u32) -> i32 {
    let (id, err) = fixture(|s| (s.root(fd), s.fail_option));
    print!("set {id} {level} {option} ");
    assert!(!p.is_null());
    dump(unsafe { slice::from_raw_parts(p.cast(), len as usize) });
    if err != 0 { failure(err) } else { 0 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_getsockopt(
    fd: i32,
    level: i32,
    option: i32,
    p: Ptr,
    len: *mut u32,
) -> i32 {
    assert!(!p.is_null() && !len.is_null());
    let n = unsafe { *len } as usize;
    fixture(|s| {
        let id = s.root(fd);
        println!("get {id} {level} {option} {n}");
        unsafe { p.cast::<u8>().write_bytes(s.trial as u8, n) };
        if (level, option) == (6, 0x106) {
            // Darwin tcp_connection_info.tcpi_state
            assert_eq!(n, 112);
            unsafe { p.cast::<u8>().write((s.trial % 6) as u8) };
        }
        if level == SOL_SOCKET && matches!(option, SO_ERROR | SO_TYPE) {
            assert!(n >= 4);
            let value = if option == SO_ERROR {
                s.so_error
            } else {
                s.fds[id].kind
            };
            unsafe { p.cast::<i32>().write_unaligned(value) };
        }
        if s.fail_option != 0 {
            failure(s.fail_option)
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_send(fd: i32, buf: Arg, len: usize, flags: i32) -> isize {
    fixture(|s| {
        let id = s.root(fd);
        println!("send {id} {flags} {len}");
        if s.fds[id].kind == PAIR {
            assert_eq!((len, flags), (1, MSG_DONTWAIT));
            assert!(!buf.is_null());
            assert_eq!(unsafe { *buf.cast::<u8>() }, 0);
            let mate = s.fds[id].mate;
            s.fds[mate].bytes += 1;
        }
        if s.fail_send != 0 {
            failure(take(&mut s.fail_send))
        } else {
            len as isize
        }
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_sendto(
    fd: i32,
    p: Arg,
    len: usize,
    flags: i32,
    a: *const Address,
    n: u32,
) -> isize {
    unsafe {
        trace_target(fd, a, n);
        fixture_send(fd, p, len, flags)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_sendmsg(fd: i32, message: *const Message, flags: i32) -> isize {
    let m = unsafe { &*message };
    assert_eq!((m.count, m.control_len), (1, 24));
    assert!(!m.io.is_null() && !m.control.is_null());
    let control = unsafe { m.control.read_unaligned() };
    assert_eq!(
        (control.kind, control.level, control.len),
        (IP_PKTINFO, 0, 24)
    );
    let io = unsafe { &*m.io };
    unsafe {
        dump_value(&control.info);
        fixture_sendto(fd, io.data, io.len, flags, m.name, m.name_len)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_recv(fd: i32, buf: Ptr, len: usize, flags: i32) -> isize {
    fixture(|s| {
        let id = s.root(fd);
        println!("recv {id} {flags} {len}");
        if s.fds[id].kind == PAIR {
            if s.fds[id].bytes == 0 {
                return failure(EAGAIN);
            }
            s.fds[id].bytes -= 1;
            return 1;
        }
        if s.drop_count > 0 {
            s.drop_count -= 1;
            return 1;
        }
        let packet = s.packet;
        s.packet += 1;
        if s.fail_receive != 0 {
            return failure(take(&mut s.fail_receive));
        }
        if packet == 1 && s.trial % 8 == 0 {
            return failure(EAGAIN);
        }
        let n = len.min(5);
        if n != 0 {
            assert!(!buf.is_null());
            unsafe { buf.cast::<u8>().write_bytes((s.trial + packet) as u8, n) };
        }
        n as isize
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_recvfrom(
    fd: i32,
    buf: Ptr,
    len: usize,
    flags: i32,
    a: *mut Address,
    n: *mut u32,
) -> isize {
    unsafe {
        name_result(fd, a, n, PEER);
        fixture_recv(fd, buf, len, flags)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_recvmsg(fd: i32, message: *mut Message, flags: i32) -> isize {
    assert_eq!(flags, MSG_PEEK | MSG_DONTWAIT);
    let m = unsafe { &mut *message };
    assert_eq!(m.count, 1);
    assert!(!m.io.is_null());
    assert_eq!(unsafe { (*m.io).len }, 1);
    let (eof, drops) = fixture(|s| (s.eof, s.drop_count));
    if eof {
        m.name_len = 0;
        m.control_len = 0;
        return 0;
    }
    unsafe { name_result(fd, m.name, &mut m.name_len, PEER) };
    assert!(!m.control.is_null() && m.control_len == 24);
    let mut h = Control {
        len: 24,
        level: 0,
        kind: IP_PKTINFO,
        info: [4, 0, LOCAL.to_be()],
    };
    if drops > 0 {
        match drops % 4 {
            0 => h.info[0] = 5,
            1 => h.kind = 0,
            2 => m.flags = 0x20, // MSG_CTRUNC
            _ => m.name_len = 0,
        }
    }
    unsafe { m.control.write_unaligned(h) };
    1
}

#[unsafe(no_mangle)]
extern "C" fn fixture_kqueue() -> i32 {
    fixture(|s| s.descriptor(QUEUE))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_kevent(
    fd: i32,
    change: *const Event,
    count: i32,
    events: *mut Event,
    n: i32,
    delay: *const Timespec,
) -> i32 {
    fixture(|s| {
        assert_ne!(s.root(fd), 0);
        if count != 0 {
            assert_eq!((count, n), (1, 0));
            assert!(!change.is_null() && delay.is_null());
            let change = unsafe { &*change };
            assert_eq!(change.filter, -15); // EVFILT_EXCEPT
            assert_eq!(change.fflags, 2); // NOTE_OOB
            assert_eq!(change.flags, 0x21); // EV_ADD | EV_CLEAR
            s.watched = change.user;
            s.urgent = true;
            return 0;
        }
        assert!(n == 16 && !delay.is_null());
        let delay = unsafe { &*delay };
        assert_eq!((delay.sec, delay.nano), (0, 0));
        if !take(&mut s.urgent) {
            return 0;
        }
        let flags = if s.trial & 8 != 0 { 0x8000 } else { 0 }; // EV_EOF
        assert!(!events.is_null());
        unsafe {
            events.write(Event {
                ident: 0,
                filter: -15,
                flags,
                fflags: 2,
                data: 0,
                user: s.watched,
            })
        };
        1
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_poll(fds: *mut PollFd, count: u32, ms: i32) -> i32 {
    let interrupt = fixture(|s| {
        assert!(s.waiting && (0..=100).contains(&ms));
        s.polls += 1;
        assert!(s.polls < 100);
        println!("wait {count} {ms}");
        s.ticks += ms as u64;
        take(&mut s.interrupt)
    });
    if interrupt {
        return failure(EINTR);
    }

    // While the backend is outside its table lock a second guest may
    // consume SO_ERROR, lose a peer or replace the very slot being polled.
    let consume = fixture(|s| take(&mut s.consume_error));
    if consume != 0 {
        let mut value = 0i32;
        let mut len = 4;
        trace!(unsafe {
            dm_net_sockopt(consume, SOL_SOCKET, SO_ERROR, out(&mut value), &mut len, 0)
        });
        println!("concurrent error {value}");
        fixture(|s| s.so_error = 0);
    }
    let reuse = fixture(|s| {
        if take(&mut s.lose_peer) {
            s.offline = true;
        }
        take(&mut s.reuse)
    });
    if reuse != 0 {
        assert_eq!(unsafe { dm_net_close(reuse) }, 0);
        assert_eq!(unsafe { dm_net_socket(2, 1, 0) }, reuse);
    }
    if count == 0 {
        return 0;
    }
    assert!(!fds.is_null());
    fixture(|s| {
        let mut ready = 0;
        for item in unsafe { slice::from_raw_parts_mut(fds, count as usize) } {
            if item.fd < 0 {
                continue;
            }
            let id = s.root(item.fd);
            println!("watch {id} {}", item.events);
            assert_eq!(item.events & (2 | 0x80), 0); // no POLLPRI or POLLRDBAND
            item.revents = if s.timeout { 0 } else { item.events };
            if s.fds[id].kind == PAIR && s.fds[id].bytes == 0 {
                item.revents &= !1;
            }
            ready += i32::from(item.revents != 0);
        }
        ready
    })
}

extern "C" fn start() {
    fixture(|s| s.starts += 1);
}
extern "C" fn peer_interface(addr: u32) -> u32 {
    if !fixture(|s| s.offline) && (PEER..=PEER + 5).contains(&u32::from_be(addr)) {
        4
    } else {
        0
    }
}
unsafe extern "C" fn peers(output: *mut u32, cap: usize) -> usize {
    let n = cap.min(2);
    for i in 0..n {
        // The caller provides cap writable addresses, including zero.
        unsafe { output.add(i).write((PEER + i as u32).to_be()) };
    }
    n
}
unsafe extern "C" fn room(output: *mut u32, cap: usize) -> usize {
    assert_eq!(cap, PEER_CAP);
    let entries = [0, PEER, PEER + 2, FAR].map(u32::to_be);
    unsafe { output.cast::<[u32; 4]>().write(entries) };
    entries.len()
}
unsafe extern "C" fn wifi(ip: *mut u32, mask: *mut u32) -> i32 {
    if fixture(|s| s.trial) & 2 != 0 {
        return -1;
    }
    if !ip.is_null() {
        unsafe { ip.write(LOCAL.to_be()) };
    }
    if !mask.is_null() {
        unsafe { mask.write(0xffffff00u32.to_be()) };
    }
    0
}

static HOOKS: Hooks = Hooks {
    start,
    interface: peer_interface,
    addresses: peers,
    wifi,
};

fn configuration(mode: i32, trial: i32) {
    // SAFETY: Hooks live for the process and all output buffers cover their
    // declared capacity. Only the test thread invokes the backend.
    unsafe {
        dm_net_set_lan_hooks(if trial & 1 != 0 { arg(&HOOKS) } else { null() });
        dm_net_set_ldn_peers(Some(room));
        trace!(dm_net_mode());
        trace!(dm_net_enabled());
        assert_eq!(
            fixture(|s| s.starts),
            usize::from(mode == LAN && trial & 1 != 0)
        );
        let (mut ip, mut mask) = (0, 0);
        for j in 0..3 {
            fixture(|s| s.ticks += j * 500);
            trace!(dm_net_ipconfig(&mut ip, &mut mask));
            println!("ip {ip} {mask}");
        }
        let mut list = [0u32; 4];
        trace!(dm_net_lan_peer_addresses(
            list.as_mut_ptr(),
            trial as usize % 5
        ));
        dump_value(&list);
        for address in [
            0, LOCAL, PEER, FAR, 0x7f000001, 0xc0000200, 0xc00002ff, 0xe0000001, 0xffffffff,
        ] {
            trace!(dm_net_lan_peer_interface(address.to_be()));
        }
    }
}

fn options(fd: i32, trial: i32) {
    const CHOICES: &[(i32, i32, u32)] = &[
        (SOL_SOCKET, 1, 4),
        (SOL_SOCKET, 2, 4),
        (SOL_SOCKET, 4, 4),
        (SOL_SOCKET, 8, 4),
        (SOL_SOCKET, 16, 4),
        (SOL_SOCKET, 32, 4),
        (SOL_SOCKET, 128, 8),
        (SOL_SOCKET, 256, 4),
        (SOL_SOCKET, 512, 4),
        (SOL_SOCKET, 0x800, 4),
        (SOL_SOCKET, 0x1001, 4),
        (SOL_SOCKET, SO_ERROR, 4),
        (SOL_SOCKET, SO_TYPE, 4),
        (SOL_SOCKET, 0x4000, 4),
        (SOL_SOCKET, 0x8000, 4),
        (0, 3, 4),
        (0, 4, 4),
        (0, 9, 4),
        (0, 10, 1),
        (0, 11, 1),
        (0, 12, 8),
        (0, 13, 8),
        (6, 1, 4),
        (6, 2, 4),
        (6, 3, 4),
        (0, 99, 4),
        (42, 1, 4),
    ];
    // SAFETY: Each option buffer is initialized and large enough for both
    // directions. Truncated timeout inputs exercise the guest ABI.
    unsafe {
        for j in trial..trial + 4 {
            let (level, option, mut n) = CHOICES[j as usize % CHOICES.len()];
            let mut data = j as u64;
            fixture(|s| s.so_error = trial % 107);
            trace!(dm_net_sockopt(fd, level, option, out(&mut data), &mut n, 1));
            data = u64::MAX;
            n = 8;
            trace!(dm_net_sockopt(fd, level, option, out(&mut data), &mut n, 0));
            println!("option {n} {data}");
        }
        fixture(|s| s.so_error = 0);
        for option in 0x1005..=0x1006 {
            let seconds = if trial & 2 != 0 { 0 } else { 1 + trial };
            let mut time = [i64::from(seconds), i64::from(1 + trial * 2023)];
            let mut n = if trial & 1 != 0 { 4 } else { 16 };
            if trial % 11 == 0 {
                time[1] = -1;
            }
            if trial % 17 == 0 {
                n = 3;
            }
            trace!(dm_net_sockopt(
                fd,
                SOL_SOCKET,
                option,
                out(&mut time),
                &mut n,
                1
            ));
            n = if trial & 4 != 0 { 16 } else { 4 };
            trace!(dm_net_sockopt(
                fd,
                SOL_SOCKET,
                option,
                out(&mut time),
                &mut n,
                0
            ));
            println!("time {n} {} {}", time[0], time[1]);
        }
    }
}

fn transfers(udp: i32, tcp: i32, mode: i32, trial: i32) {
    let mut local = Address::endpoint(LOCAL, trial);
    let mut remote = Address::endpoint(PEER, trial);
    let far = Address::endpoint(FAR, trial);
    let broad = Address::endpoint(
        if trial & 16 != 0 {
            u32::MAX
        } else {
            0xc00002ff
        },
        trial,
    );
    remote.len = trial as u8;
    let mut n = 4;
    let mut on = 1i32;
    let mut buf = [0u8; 32];
    let mut address = Address::filled(0xaa);
    // SAFETY: Null and oversized arguments are rejected by the guest API
    // before payload access. The other requests fit their backing buffers.
    unsafe {
        if trial & 2 != 0 {
            trace!(dm_net_bind(udp, arg(&local), 16));
        }
        trace!(dm_net_bind(udp, arg(&far), 16));
        trace!(dm_net_bind(udp, null(), 16));
        trace!(dm_net_connect(udp, arg(&remote), 15));
        local.family = 1;
        trace!(dm_net_connect(udp, arg(&local), 16));
        fixture(|s| s.fail_option = if trial % 9 == 0 { 13 } else { 0 }); // EACCES
        trace!(dm_net_sockopt(udp, SOL_SOCKET, 32, out(&mut on), &mut n, 1));
        fixture(|s| s.fail_option = 0);
        trace!(dm_net_send(udp, null(), 1, 0, null(), 0));
        trace!(dm_net_send(udp, arg(&buf), usize::MAX, 0, null(), 0));
        trace!(dm_net_recv(
            udp,
            out(&mut buf),
            usize::MAX,
            0,
            null_mut(),
            null_mut()
        ));
        trace!(dm_net_recv(
            udp,
            out(&mut buf),
            buf.len(),
            0,
            out(&mut local),
            null_mut()
        ));
        trace!(dm_net_send(udp, arg(&buf), 65508, 0, null(), 0));
        trace!(dm_net_send(udp, arg(&buf), 5, 0, arg(&far), 16));
        trace!(dm_net_send(udp, arg(&buf), 5, 0, arg(&remote), 16));
        trace!(dm_net_send(udp, arg(&buf), 5, 0, arg(&broad), 16));
        trace!(dm_net_connect(udp, arg(&broad), 16));
        fixture(|s| s.fail_send = i32::from(trial & 8 != 0)); // EPERM
        trace!(dm_net_send(udp, arg(&buf), 5, 4, null(), 0));
        fixture(|s| s.fail_send = 0);
        trace!(dm_net_connect(udp, arg(&remote), 16));
        trace!(dm_net_connect(udp, arg(&remote), 16));
        trace!(dm_net_send(udp, arg(&buf), 5, 0, arg(&remote), 16));
        trace!(dm_net_send(udp, arg(&buf), 5, 0x20000, null(), 0));
        n = trial as u32 % 19;
        trace!(dm_net_name(udp, out(&mut address), &mut n, 1));
        dump_value(&address);
        n = 16;
        trace!(dm_net_name(udp, out(&mut address), &mut n, 0));
        dump_value(&address);
        fixture(|s| {
            s.drop_count = if mode == LAN { trial % 20 } else { 0 };
            s.eof = trial % 19 == 1;
        });
        n = trial as u32 % 19;
        trace!(dm_net_recv(
            udp,
            out(&mut buf),
            buf.len(),
            trial & 2,
            out(&mut address),
            &mut n
        ));
        dump_value(&address);
        println!("length {n}");

        let connect_error = match trial % 4 {
            1 => EINPROGRESS,
            2 => ECONNREFUSED,
            _ => 0,
        };
        fixture(|s| {
            s.drop_count = 0;
            s.eof = false;
            s.fail_connect = connect_error;
            s.so_error = if trial & 8 != 0 { 60 } else { 0 }; // ETIMEDOUT
            s.interrupt = trial % 3 == 1;
        });
        if mode == LAN && connect_error == EINPROGRESS && dm_net_fcntl(tcp, 3, 0) == 2 {
            fixture(|s| {
                if trial & 16 != 0 {
                    s.consume_error = tcp;
                    s.so_error = ECONNREFUSED;
                } else if trial & 32 != 0 {
                    s.lose_peer = true;
                }
            });
        }
        trace!(dm_net_connect(tcp, arg(&remote), 16));
        fixture(|s| {
            s.fail_connect = 0;
            s.so_error = 0;
            s.offline = false;
            assert!(!s.lose_peer && s.consume_error == 0);
        });
        trace!(dm_net_connect(tcp, arg(&remote), 16));
        fixture(|s| s.fail_send = EAGAIN);
        trace!(dm_net_send(
            tcp,
            arg(&buf),
            trial as usize % 29,
            trial & 4,
            null(),
            0
        ));
        fixture(|s| s.fail_send = 0);
        trace!(dm_net_send(tcp, arg(&buf), 1, trial, null(), 0));
        fixture(|s| {
            s.fail_receive = if trial & 1 != 0 { EAGAIN } else { 0 };
            s.packet = 0;
        });
        n = 16;
        trace!(dm_net_recv(
            tcp,
            out(&mut buf),
            17,
            0x40,
            out(&mut address),
            &mut n
        )); // MSG_WAITALL
        println!("length {n}");
        dump(&buf);
        trace!(dm_net_recv(
            tcp,
            out(&mut buf),
            buf.len(),
            trial,
            null_mut(),
            null_mut()
        ));
        fixture(|s| s.fail_receive = 0);
        trace!(dm_net_shutdown(tcp, trial % 5 - 1));
    }
}

fn readiness(tcp: i32, udp: i32, trial: i32) {
    // SAFETY: The two invalid poll counts are rejected before dereference.
    // The remaining calls use initialized buffers of the declared size.
    unsafe {
        let event = dm_net_eventfd(1 + trial as u64 % 7, trial & 7);
        assert!(event >= FD_BASE);
        let mut value = u64::MAX;
        trace!(dm_net_is_event(event));
        trace!(dm_net_is_open(event));
        trace!(dm_net_listen(event, 1));
        trace!(dm_net_eventfd_read(event, &mut value));
        println!("value {value}");
        trace!(dm_net_eventfd_write(event, trial as u64));
        trace!(dm_net_eventfd_write(event, u64::MAX));
        trace!(dm_net_eventfd_read(udp, &mut value));
        let mut items = [
            (63, 1, 7),
            (event, 5, 0),
            (udp, 0x183, 0),
            (tcp, 0x182, 0),
            (FD_END - 1, 0, 9),
        ]
        .map(|(fd, events, revents)| PollFd {
            fd,
            events,
            revents,
        });
        fixture(|s| s.interrupt = trial & 1 != 0);
        trace!(dm_net_poll(out(&mut items), 5, 350));
        dump_value(&items);
        fixture(|s| s.fail_dup = EMFILE);
        trace!(dm_net_poll(out(&mut items), 4, 350));
        dump_value(&items);
        fixture(|s| {
            s.fail_dup = 0;
            s.timeout = true;
        });
        trace!(dm_net_poll(null_mut(), 0, trial + 2));
        fixture(|s| s.timeout = false);
        trace!(dm_net_poll(null_mut(), 1, 1));
        trace!(dm_net_poll(out(&mut items), 1025, 0));
        fixture(|s| s.reuse = tcp);
        trace!(dm_net_poll(out(&mut items), 4, 1));
        dump_value(&items);
        trace!(dm_net_close(event));

        let event = dm_net_eventfd(0, 0);
        fixture(|s| s.reuse = event);
        trace!(dm_net_eventfd_read(event, &mut value));
        trace!(dm_net_close(event));
        let event = dm_net_eventfd(u64::MAX - 1, trial & 2);
        if trial & 2 == 0 {
            fixture(|s| s.reuse = event);
        }
        trace!(dm_net_eventfd_write(event, 1));
        trace!(dm_net_close(event));
    }
}

fn session(mode: i32, trial: i32) {
    println!("session {mode} {trial}");
    fixture(|s| {
        s.reset_table();
        s.mode = mode;
        s.trial = trial;
        s.error = 600;
        s.starts = 0;
        s.polls = 0;
        s.interrupt = false;
        s.received = 0;
        s.packet = 0;
        s.ticks = 5000 + trial as u64;
    });
    configuration(mode, trial);
    // SAFETY: Each guest descriptor is local to this test. A duplicated
    // native descriptor is closed by the fixture, never by libc.
    unsafe {
        let kind = if trial & 4 != 0 { 2 | 0x20000000 } else { 2 };
        let udp = dm_net_socket(2, kind, 17);
        let tcp = dm_net_socket(2, 1, 6);
        assert_eq!((udp, tcp), (FD_BASE, FD_BASE + 1));
        trace!(dm_net_socket(1, 2, 0));
        trace!(dm_net_socket(2, 3, 0));
        trace!(dm_net_socket(2, 1, 17));
        trace!(dm_net_socket(2, -1, 0));
        trace!(dm_net_fcntl(tcp, 4, if trial & 8 != 0 { 0x802 } else { 2 }));
        trace!(dm_net_fcntl(tcp, trial % 6, trial));
        trace!(dm_net_fcntl(tcp, 3, 0));
        options(udp, trial);
        transfers(udp, tcp, mode, trial);
        let server = dm_net_socket(2, 1, 0);
        trace!(dm_net_listen(server, trial));
        let mut peer = Address::filled(0x55);
        let mut len = trial as u32 % 17;
        fixture(|s| s.refuse_first = trial & 2);
        trace!(dm_net_accept(server, out(&mut peer), &mut len));
        dump_value(&peer);

        let mut generation = 0;
        let duplicate = dm_net_dup_native(tcp, &mut generation);
        assert!(duplicate >= 0);
        fixture_close(duplicate);
        trace!(dm_net_close_generation(tcp, generation + 1));
        readiness(tcp, udp, trial);
        trace!(dm_net_close_generation(tcp, generation));
        let duplicate = dm_net_dup_native(tcp, &mut generation);
        assert!(duplicate >= 0);
        fixture_close(duplicate);
        trace!(dm_net_close_generation(tcp, generation));
        trace!(dm_net_close(tcp));
        fixture(|s| s.fail_dup = EMFILE);
        trace!(dm_net_is_open(udp));
        trace!(dm_net_fcntl(udp, 3, 0));
        fixture(|s| {
            s.fail_dup = 0;
            s.fail_option = 55;
        }); // ENOBUFS
        trace!(dm_net_eventfd(0, 2));
        trace!(dm_net_socket(2, 2, 0));
        fixture(|s| s.fail_option = 0);
        dm_net_backend_teardown();
    }
    fixture(|s| s.drained());
}

fn main() {
    for trial in 0..256 {
        session(LAN, trial);
        session(ONLINE, trial);
    }
    // Off and invalid mode, every Darwin errno in the original sweep,
    // then every descriptor slot plus two allocations after exhaustion.
    unsafe {
        for mode in [0, 3] {
            fixture(|s| {
                s.trial = 256;
                s.mode = mode;
            });
            assert_eq!(dm_net_enabled(), 0);
            trace!(dm_net_ipconfig(null_mut(), null_mut()));
            dm_net_backend_teardown();
        }
        fixture(|s| {
            s.reset_table();
            s.mode = 0;
        });
        for error in 1..=120 {
            fixture(|s| s.fail_open = error);
            trace!(dm_net_socket(2, 1, 0));
        }
        fixture(|s| {
            s.fail_open = 0;
            s.mode = ONLINE;
        });
        for fd in FD_BASE..FD_END {
            assert_eq!(dm_net_socket(2, STREAM, 0), fd);
        }
        trace!(dm_net_socket(2, DGRAM, 0));
        trace!(dm_net_eventfd(0, 0));
        dm_net_backend_teardown();
    }
    fixture(|s| s.drained());
}
