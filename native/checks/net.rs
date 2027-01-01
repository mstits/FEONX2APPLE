//! Compare the pinned service and Rust implementation with identical
//! synthetic inputs. All guest and transport callbacks are local mocks.
mod net_mock;
mod net_services;

use net_mock::*;
use net_services::{COUNT, Services};
use std::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr::{null, null_mut},
    sync::Barrier,
    thread,
};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;
const ROUNDS: i32 = 256;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

impl PollFd {
    fn new(fd: i32, events: i16, revents: i16) -> Self {
        Self {
            fd,
            events,
            revents,
        }
    }

    fn record(&self) {
        bytes(&self.fd.to_ne_bytes());
        bytes(&self.events.to_ne_bytes());
        bytes(&self.revents.to_ne_bytes());
    }
}

#[repr(C)]
struct IoVec {
    base: Ptr,
    len: u64,
}

#[repr(C)]
struct Message {
    name: Ptr,
    namelen: u32,
    pad0: u32,
    iov: *mut IoVec,
    iovlen: i32,
    pad1: i32,
    control: Ptr,
    controllen: u32,
    flags: i32,
}

const _: () = {
    assert!(size_of::<PollFd>() == 8);
    assert!(size_of::<IoVec>() == 16);
    assert!(size_of::<Message>() == 48);
    assert!(offset_of!(Message, iov) == 16);
    assert!(offset_of!(Message, controllen) == 40);
    assert!(offset_of!(Message, flags) == 44);
};

// These host exports also run on the worker thread and from the simulated
// condition wait. The pinned symbols are prefixed when compiling hle_net.c.
macro_rules! direct {
    ($($name:ident ($($arg:ident:$ty:ty),*) -> $ret:ty;)+) => {
        $(unsafe fn $name($($arg: $ty),*) -> $ret {
            unsafe extern "C" {
                #[link_name = concat!("ref_", stringify!($name))]
                fn reference($(_: $ty),*) -> $ret;
                #[link_name = stringify!($name)]
                fn production($(_: $ty),*) -> $ret;
            }
            let call = if NATIVE.get() { production } else { reference };
            unsafe { call($($arg),*) }
        })+
    }
}

direct! {
    dm_sk_errno() -> i32;
    dm_sk_socket(family: i32, kind: i32, protocol: i32) -> i32;
    dm_sk_close(fd: i32) -> i32;
    dm_nifm_set_local_mode(on: i32) -> ();
    dm_nifm_submit_wait() -> ();
    dm_nifm_config(
        ip: *mut u32, mask: *mut u32, gateway: *mut u32, dns0: *mut u32, dns1: *mut u32
    ) -> u32;
    dm_net_teardown() -> ();
    dm_net_wake_teardown() -> ();
    dm_sk_poll(fds: Ptr, count: u64, ms: i32) -> i32;
    dm_sk_recvfrom(fd: i32, data: Ptr, n: usize, flags: i32, addr: Ptr, len: *mut u32) -> isize;
    dm_sk_sendto(fd: i32, data: Arg, n: usize, flags: i32, addr: Arg, len: u32) -> isize;
    dm_sk_setopt(fd: i32, level: i32, option: i32, value: Arg, n: u32) -> i32;
    dm_sk_read(fd: i32, data: Ptr, n: usize) -> isize;
    dm_sk_write(fd: i32, data: Arg, n: usize) -> isize;
}

macro_rules! test {
    ($expression:expr) => {{
        record(($expression) as i64);
        record(dm_sk_errno());
    }};
}

fn nifm(s: &Services, r: i32) {
    // SAFETY: All output arguments point into the live config buffer or
    // the result slot. Host lookups return the mock's static input pointer.
    unsafe {
        test!(s.initialize(null()));
        test!(s.internal(r));
        test!(s.nifm_init());
        test!(s.set_alloc(null_mut()));
        for mode in 0..=2 {
            MODE.set(mode);
            dm_nifm_set_local_mode(r & 1);
            s.submit();
            test!(s.available());
            s.submit();
            if r & 4 != 0 {
                test!(s.on_hold());
            }
            test!(s.available());
            test!(s.handle_error());
            s.cancel_request();
            test!(s.available());
            dm_nifm_submit_wait();
            test!(s.on_hold());
            test!(s.available());

            let mut config = [1u32, 2, 3, 4, 5];
            let p = config.as_mut_ptr();
            test!(dm_nifm_config(p, p.add(1), p.add(2), p.add(3), p.add(4)));
            for word in config {
                bytes(&word.to_ne_bytes());
            }
            test!(s.get_ip(if r & 8 != 0 { null_mut() } else { p }));
            test!(s.get_proxy(p.cast()));

            test!(s.ssl_fini());
            test!(s.ssl_init());
            test!(s.ssl_init_cpp());
            test!(s.ssl_limit(r as u32));
            test!(s.ssl_limit_cpp(r as u32));
            test!(s.ssl_fini_cpp());
            test!(s.ssl_fini());
            test!(s.ssl_fini());
            test!(s.ssl_fini());
            test!(s.register_pki(null_mut(), null_mut(), 0));
            test!(s.cert_size(p, null_mut(), 0));
            record(config[0]);
            test!(s.certs(null_mut(), null_mut(), 0, null_mut(), 0));

            let name = c"synthetic.invalid".as_ptr();
            let same = name.cast_mut().cast();
            let mut ptr = p.cast();
            test!(s.get_info(name, null(), null(), &mut ptr));
            record(!ptr.is_null());
            s.free_info(ptr);
            test!(s.host21(name) == same);
            test!(s.host_opts(name, null(), 0) == same);
            test!(s.host(name) == same);
            test!(s.host_cancel(name, r as u32) == same);
            test!(s.n_host_opts(name, null(), 0) == same);
            test!(s.n_host_cancel(name, r as u32) == same);
            test!(s.request_cancel());
            test!(s.n_request_cancel());
            test!(s.cancel(r as u32));
            test!(s.n_cancel(r as u32));
            test!(s.resolver_get(null_mut(), 0));
            test!(s.resolver_set(null()));
            test!(s.n_resolver_get(null_mut(), 0));
            test!(s.n_resolver_set(null()));
            test!(s.n_errno());
            test!(s.last_error());
            dm_net_teardown();
        }
    }
}

fn options(s: &Services, fd: i32, r: i32) {
    const OPTS: [i32; 24] = [
        4, 8, 0x20, 0x80, 0x200, 0x800, 0x1001, 0x1002, 0x1005, 0x1006, 0x1007, 0x1008, 0x1016,
        0x4000, 0x8000, 0xffff, 2, 3, 4, 10, 11, 12, 1, 2,
    ];
    const SIZES: [u32; 8] = [0, 1, 2, 4, 8, 15, 16, 18];
    for (i, opt) in OPTS.into_iter().enumerate() {
        let level = match i {
            0..17 => 0xffff,
            17..22 => 0,
            _ => 6,
        };
        let mut n = SIZES[(r as usize + i) % 8];
        let mut value = [
            if r % 7 == 0 { -1 } else { i64::from(r) },
            i64::from(r) * 5000,
            0,
        ];
        // SAFETY: All requested lengths fit in the aligned value array.
        unsafe {
            test!(s.set_opt(fd, level, opt, value.as_ptr().cast(), n));
            value.fill(i64::from_ne_bytes([0xab; 8]));
            test!(s.get_opt(fd, level, opt, value.as_mut_ptr().cast(), &mut n));
        }
        record(n);
        for word in value {
            bytes(&word.to_ne_bytes());
        }
    }
}

fn descriptors(s: &Services, r: i32) {
    MODE.set(0);
    let mut addr = [0u8; 16];
    addr[..8].copy_from_slice(&[0, 2, 17, r as u8, 127, 0, 0, 1]);
    let mut out = [0u8; 32];
    let data = [r as u8; 64];
    let data = data.as_ptr().cast();
    let mut n = r as u32 % 20;
    // SAFETY: Local descriptors copy at most one 16-byte address.
    // The invalid-fd/count calls must reject before touching null buffers.
    unsafe {
        let a = s.socket(2, 0x20000002, 17);
        let b = s.n_socket(2, 0x30000002, 0);
        test!(s.bind_socket(a, addr.as_ptr().cast(), 16));
        test!(s.n_bind(b, addr.as_ptr().cast(), 16));
        test!(s.n_connect(b, addr.as_ptr().cast(), 16));
        test!(s.n_peer(b, out.as_mut_ptr().cast(), &mut n));
        record(n);
        bytes(&out[..16]);
        test!(s.n_name(b, out.as_mut_ptr().cast(), &mut n));
        bytes(&out[..16]);
        test!(s.n_send(b, data, r as usize % 64, 0));
        test!(s.recv_from(
            a,
            out.as_mut_ptr().cast(),
            16,
            2,
            addr.as_mut_ptr().cast(),
            &mut n
        ));
        bytes(&out[..16]);
        test!(s.n_recv_from(
            a,
            out.as_mut_ptr().cast(),
            16,
            0,
            addr.as_mut_ptr().cast(),
            &mut n
        ));
        bytes(&addr);
        test!(s.n_send_to(b, data, 7, 0, null(), 0));
        test!(s.recv(a, out.as_mut_ptr().cast(), 5, 0));
        test!(s.n_recv(a, out.as_mut_ptr().cast(), 5, 0x40));
        test!(s.n_fcntl(b, 1, 0));
        test!(s.fcntl(b, 3, 0));
        options(s, a, r);
        test!(s.close(a));
        test!(s.n_close(b));

        let listener = s.socket(2, 0x20000001, 6);
        let client = s.socket(2, 0x20000001, 0);
        addr[3] = r as u8;
        addr[2] = 42;
        test!(s.bind_socket(listener, addr.as_ptr().cast(), 16));
        test!(s.listen(listener, r % 22));
        let cap = 1 + r % 32;
        test!(s.n_set_opt(listener, 0xffff, 0x1002, (&raw const cap).cast(), 4));
        test!(s.connect(client, addr.as_ptr().cast(), 16));
        test!(s.connect(client, addr.as_ptr().cast(), 16));
        test!(s.send(client, data, 32, 0));
        let server = s.accept(listener, out.as_mut_ptr().cast(), &mut n);
        record(server);
        bytes(&out[..16]);
        test!(s.accept(listener, null_mut(), null_mut()));
        test!(s.peer(server, out.as_mut_ptr().cast(), &mut n));
        bytes(&out[..16]);
        test!(s.peer21(server, out.as_mut_ptr().cast(), &mut n));
        test!(s.name(server, out.as_mut_ptr().cast(), &mut n));
        bytes(&out[..16]);
        test!(s.n_get_opt(server, 0xffff, 0x1002, out.as_mut_ptr().cast(), &mut n));
        bytes(&out[..16]);
        test!(s.send(client, data, 7, 0));
        test!(s.recv(server, out.as_mut_ptr().cast(), r as usize % 17, 2));
        test!(s.read(server, out.as_mut_ptr().cast(), r as usize % 17));
        test!(s.write(client, data, 17));
        test!(s.recv(server, out.as_mut_ptr().cast(), 32, 0x40));
        bytes(&out);
        test!(s.shutdown(client, r % 4));
        test!(s.n_write(server, data, 16));
        test!(s.n_read(client, out.as_mut_ptr().cast(), 16));
        options(s, server, r);
        test!(s.close(client));
        let mut polls = [
            PollFd::new(server, 0x7f, -1),
            PollFd::new(server, 0, -1),
            PollFd::new(client, 1, -1),
            PollFd::new(-1, 3, -1),
        ];
        test!(s.poll(polls.as_mut_ptr().cast(), 4, 0));
        for p in polls {
            p.record();
        }
        test!(s.close(server));
        test!(s.close(listener));
        test!(s.socket(r % 5, r, r % 7));
        test!(dm_sk_poll(null_mut(), 1025, 0));
        test!(dm_sk_recvfrom(-1, null_mut(), 1, 0, null_mut(), null_mut()));
        test!(dm_sk_sendto(-1, null(), 0, 1, null(), 0));
        dm_net_teardown();
    }
}

fn event_tests(s: &Services, r: i32) {
    // SAFETY: The event and descriptor operations use an eight-byte word,
    // three 1024-bit sets and live poll arrays sized for both tested paths.
    unsafe {
        let fd = s.event(r as usize + 1, 2 | (r & 1));
        let tag = fd | 0x03030000;
        let mut value = 1u64;
        test!(s.event_write(fd, r as usize));
        test!(s.event_read(fd, &mut value));
        record(value as i64);
        test!(s.libc_fcntl(tag, 3, 0));
        test!(s.libc_write(tag, (&raw const value).cast(), 8));
        test!(s.libc_read(tag, (&raw mut value).cast(), 8));
        record(value as i64);
        test!(s.libc_read(tag, (&raw mut value).cast(), 7));
        test!(s.libc_write(tag, (&raw const value).cast(), 7));
        test!(s.libc_read(1, (&raw mut value).cast(), 8));
        test!(s.libc_write(1, (&raw const value).cast(), 8));
        test!(s.libc_fcntl(1, 4, 0x123456abcdef));
        test!(s.libc_close(1));

        let mut polls = [PollFd::default(); 70];
        polls[0] = PollFd::new(tag, 0x7f, 7);
        polls[1] = PollFd::new(fd, 4, 1);
        test!(s.libc_poll(
            polls.as_mut_ptr().cast(),
            if r & 4 != 0 { 70 } else { 2 },
            -1
        ));
        polls[0].record();
        polls[1].record();

        let mut sets = [[0u64; 16]; 3];
        for set in &mut sets {
            set[fd as usize >> 6] = u64::MAX;
        }
        let [read, write, except] = &mut sets;
        let mut tv = [0i64, i64::from(r) * 3321];
        test!(s.select(
            fd + 1,
            read.as_mut_ptr().cast(),
            write.as_mut_ptr().cast(),
            except.as_mut_ptr().cast(),
            tv.as_mut_ptr().cast()
        ));
        for word in sets.iter().flatten() {
            bytes(&word.to_ne_bytes());
        }
        test!(s.libc_close(tag));

        if MODE.get() == 0 {
            let fd = s.event(0, 0);
            PARKING.set(true);
            test!(s.event_read(fd, &mut value));
            let mut wait = PollFd::new(fd, 1, 0);
            test!(s.n_poll((&raw mut wait).cast(), 1, 10));
            PARKING.set(false);
            REUSE.set(fd);
            test!(s.n_poll((&raw mut wait).cast(), 1, 10));
            record(wait.revents);
            tv[1] = 1234;
            test!(dm_sk_setopt(fd, 0xffff, 0x1006, tv.as_ptr().cast(), 16));
            test!(dm_sk_read(fd, (&raw mut value).cast(), 8));
            REUSE.set(fd);
            test!(dm_sk_read(fd, (&raw mut value).cast(), 8));
            test!(dm_sk_close(fd));
        }
        dm_net_wake_teardown();
        dm_net_teardown();
    }
}

fn messages(s: &Services, r: i32) {
    let mut a = [0x96u8; 20];
    let mut b = [0x53u8; 32];
    let mut address = [0u8; 16];
    let mut vectors = [
        IoVec {
            base: a.as_mut_ptr().cast(),
            len: r as u64 % 20,
        },
        IoVec {
            base: null_mut(),
            len: 0,
        },
        IoVec {
            base: b.as_mut_ptr().cast(),
            len: r as u64 % 32,
        },
    ];
    let mut msg = Message {
        name: if r & 8 != 0 {
            null_mut()
        } else {
            address.as_mut_ptr().cast()
        },
        namelen: 14,
        pad0: 0,
        iov: vectors.as_mut_ptr(),
        iovlen: 3,
        pad1: 0,
        control: if r & 2 != 0 {
            null_mut()
        } else {
            vectors[2].base
        },
        controllen: 5,
        flags: -1,
    };
    // SAFETY: The valid vectors stay within a and b. Invalid counts and
    // nonempty null vectors must fail in validation, before copying bytes.
    unsafe {
        test!(s.send_msg(128, &msg, r));
        test!(s.recv_msg(128, &mut msg, r));
        bytes(&a);
        bytes(&b);
        record(msg.namelen);
        record(msg.controllen);
        record(msg.flags);
        msg.iovlen = if r & 1 != 0 { -1 } else { 1025 };
        test!(s.recv_msg(128, &mut msg, 0));
        msg.iovlen = 3;
        vectors[1].len = 1;
        msg.iov = vectors.as_mut_ptr();
        test!(s.send_msg(128, &msg, 0));
        if r & 1 != 0 {
            // The mock reports datagram type in odd rounds. Oversize
            // datagrams are rejected without reading the claimed length.
            vectors[1] = IoVec {
                base: vectors[0].base,
                len: u64::MAX,
            };
            msg.iov = vectors.as_mut_ptr();
            test!(s.send_msg(128, &msg, 0));
        }
        test!(s.recv_msg(128, null_mut(), 0));
    }
}

fn trial(s: &Services, r: i32, output: &mut Vec<i64>) {
    reset(s.native, r);
    unsafe {
        s.set_errno(r);
    }
    nifm(s, r);
    descriptors(s, r);
    for mode in 0..=2 {
        MODE.set(mode);
        event_tests(s, r);
        messages(s, r);
        if mode != 0 {
            // SAFETY: The synthetic transport never expands this buffer.
            unsafe {
                let fd = s.socket(2, r, 0);
                let mut n = 16;
                let mut data = [0u8; 16];
                let p = data.as_mut_ptr().cast();
                test!(s.bind_socket(fd, p, n));
                test!(s.connect(fd, p, n));
                test!(s.listen(fd, r));
                test!(s.accept(fd, p, &mut n));
                test!(s.name(fd, p, &mut n));
                test!(s.shutdown(fd, r));
                assert!(n <= 16);
                test!(s.libc_read(fd, p, n as usize));
                test!(s.libc_write(fd, p, n as usize));
                test!(s.close(fd));
            }
        }
    }
    // Preserve the final loop index observed at teardown by the old fixture.
    MODE.set(3);
    unsafe {
        dm_net_teardown();
    }
    TRACE.with_borrow_mut(|log| std::mem::swap(log, output));
}

fn increment(native: bool, fd: i32, ready: &Barrier) {
    NATIVE.set(native);
    let one = 1u64;
    with_host_work(|| {
        ready.wait();
        for _ in 0..4096 {
            assert_eq!(unsafe { dm_sk_write(fd, (&raw const one).cast(), 8) }, 8);
        }
    });
}

// Each caller has nested host work. Both must restore its original level
// and the shared event counter must receive every increment exactly once.
fn contention(s: &Services) {
    reset(s.native, 0);
    let fd = unsafe { s.event(0, 2) };
    assert_eq!(fd, 64);
    let ready = Barrier::new(2);
    let native = s.native;
    thread::scope(|scope| {
        scope.spawn(|| increment(native, fd, &ready));
        increment(native, fd, &ready);
    });
    let mut count = 0u64;
    assert_eq!(unsafe { dm_sk_read(fd, (&raw mut count).cast(), 8) }, 8);
    assert_eq!(count, 8192);
    assert_eq!(unsafe { dm_sk_close(fd) }, 0);
}

fn main() {
    let [reference, native] = Services::pair();
    contention(&reference);
    contention(&native);
    let mut expected = Vec::new();
    let mut actual = Vec::new();
    for r in 0..ROUNDS {
        trial(&reference, r, &mut expected);
        trial(&native, r, &mut actual);
        if expected != actual {
            let i = actual
                .iter()
                .zip(&expected)
                .take_while(|(a, b)| a == b)
                .count();
            panic!(
                "Network dispatch mismatch, round {r} item {i} ({:?} vs {:?}, counts {}/{})",
                actual.get(i),
                expected.get(i),
                actual.len(),
                expected.len()
            );
        }
        reference.verify_coverage(r);
        native.verify_coverage(r);
    }
    println!(
        "Network services matched {COUNT} registrations over {ROUNDS} synthetic rounds (mock transport)"
    );
}
