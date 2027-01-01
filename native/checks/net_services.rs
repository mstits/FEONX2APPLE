//! Compare the two actual Mach-O registration sections, and check the
//! typed Rust call sites against the pinned guest declarations before use.
use super::{Arg, Message, Ptr, Text};
use std::{cell::Cell, collections::BTreeMap, ffi::CStr, mem};

pub(super) const COUNT: usize = 85;

#[repr(C)]
struct Entry {
    name: Text,
    handler: Arg,
    reason: Text,
    alias: Text,
}

unsafe extern "C" {
    static __dso_handle: u8;
    static feo_net_services: [Entry; COUNT];
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const Entry;
}

fn section(name: &CStr) -> &'static [Entry] {
    let mut size = 0;
    // SAFETY: Both sections consist solely of immutable hle_force_ent rows.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            name.as_ptr(),
            &mut size,
        );
        assert!(!p.is_null() && p.is_aligned());
        assert_eq!(size, size_of::<[Entry; COUNT]>());
        let entries = std::slice::from_raw_parts(p, COUNT);
        for e in entries {
            assert!(!e.name.is_null() && !e.reason.is_null());
            assert!(!e.handler.is_null() && e.alias.is_null());
        }
        entries
    }
}

struct Binding<'a> {
    symbol: &'a str,
    result: &'static str,
    args: Vec<&'static str>,
    reference: Arg,
    native: Arg,
}

fn abi(ty: &str) -> &'static str {
    match ty {
        "void" => "()",
        "Result" | "uint32_t" | "unsigned" => "u32",
        "int" => "i32",
        "unsigned long" => "usize",
        "intptr_t" | "long" => "isize",
        "const char *" => "Text",
        "const void *" => "Arg",
        "void *" => "Ptr",
        "void **" => "Out",
        "uint32_t *" | "unsigned *" => "Len",
        "uint64_t *" | "unsigned long *" => "Word",
        "uint8_t *" => "Bytes",
        "const sk_msghdr *" => "SendMsg",
        "sk_msghdr *" => "RecvMsg",
        _ => panic!("unrecognized guest type {ty}"),
    }
}

fn bindings(pinned: &str) -> Vec<Binding<'_>> {
    let rust = section(c"swforce");
    assert_eq!(rust.as_ptr(), (&raw const feo_net_services).cast());
    let mut reference = BTreeMap::new();
    for e in section(c"swref") {
        let name = unsafe { CStr::from_ptr(e.name) }.to_str().unwrap();
        assert!(
            reference.insert(name, e).is_none(),
            "duplicate reference {name}"
        );
    }
    let mut result = Vec::with_capacity(COUNT);
    for line in pinned.lines() {
        let Some((kind, declaration)) = line.split_once("(\"") else {
            continue;
        };
        if !matches!(kind, "HLE_FORCE" | "SKF" | "SSF") {
            continue;
        }
        let (name, tail) = declaration.split_once("\", ").unwrap();
        let (ret, signature) = match kind {
            "SKF" => ("int", tail),
            "SSF" => ("Result", tail),
            _ => tail
                .strip_prefix('"')
                .unwrap()
                .split_once("\", ")
                .unwrap()
                .1
                .split_once(", ")
                .unwrap(),
        };
        let (symbol, params) = signature.split_once(", ").unwrap();
        let args = params
            .split_once(')')
            .unwrap()
            .0
            .split(',')
            .map(str::trim)
            .filter(|&p| p != "void")
            .map(|p| {
                let ty = p.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
                abi(ty.trim_end())
            })
            .collect();
        let c = reference
            .remove(name)
            .unwrap_or_else(|| panic!("missing reference {name}"));
        let r = &rust[result.len()];
        // The Rust table must retain the original source order, even if
        // the linker has rearranged the individual reference globals.
        unsafe {
            assert_eq!(CStr::from_ptr(r.name), CStr::from_ptr(c.name), "{symbol}");
            assert_eq!(
                CStr::from_ptr(r.reason),
                CStr::from_ptr(c.reason),
                "{symbol}"
            );
        }
        result.push(Binding {
            symbol,
            result: abi(ret),
            args,
            reference: c.handler,
            native: r.handler,
        });
    }
    assert!(reference.is_empty());
    assert_eq!(result.len(), COUNT);
    result
}

type Len = *mut u32;
type Word = *mut u64;
type Bytes = *mut u8;
type Out = *mut Ptr;
type SendMsg = *const Message;
type RecvMsg = *mut Message;

struct Slot<F> {
    call: F,
    seen: Cell<bool>,
}

// Bind each big-stack trampoline only after checking its source signature.
// Track coverage independently for the pinned and Rust handlers.
macro_rules! services {
    ($($method:ident = $symbol:ident ($($arg:ident:$ty:ty),*) -> $ret:ty;)+) => {
        pub(super) struct Services {
            pub(super) native: bool,
            $($method: Slot<unsafe extern "C" fn($($ty),*) -> $ret>,)+
        }
        impl Services {
            fn bind(entries: &[Binding<'_>], native: bool) -> Self {
                let mut entries = entries.iter();
                let api = Self {
                    native,
                    $($method: {
                        let item = entries.next().unwrap();
                        let args: &[&str] = &[$(stringify!($ty)),*];
                        assert_eq!(item.symbol, stringify!($symbol));
                        assert_eq!(item.result, stringify!($ret), "{}", item.symbol);
                        assert_eq!(item.args, args, "{}", item.symbol);
                        let address = if native { item.native } else { item.reference };
                        // SAFETY: Verified above against the pinned ABI.
                        let call = unsafe {
                            mem::transmute::<Arg, unsafe extern "C" fn($($ty),*) -> $ret>(address)
                        };
                        Slot { call, seen: Cell::new(false) }
                    },)+
                };
                assert!(entries.next().is_none());
                api
            }

            pub(super) fn pair() -> [Self; 2] {
                let pinned = std::fs::read_to_string("engine/dm/host/hle_net.c")
                    .expect("read pinned network service declarations");
                let entries = bindings(&pinned);
                [Self::bind(&entries, false), Self::bind(&entries, true)]
            }

            pub(super) fn verify_coverage(&self, round: i32) {
                let side = if self.native { "Rust" } else { "reference" };
                $( assert!(
                    self.$method.seen.replace(false),
                    "{side} missed {} in round {round}", stringify!($symbol)
                ); )+
            }

            $(pub(super) unsafe fn $method(&self, $($arg: $ty),*) -> $ret {
                self.$method.seen.set(true);
                unsafe { (self.$method.call)($($arg),*) }
            })+
        }
    }
}

services! {
    initialize = h_socket_Initialize(config: Arg) -> u32;
    internal = h_socket_InitializeInternal(n: i32) -> u32;
    nifm_init = h_nifm_Initialize() -> u32;
    submit = h_nifm_Submit() -> ();
    cancel_request = h_nifm_Cancel() -> ();
    on_hold = h_nifm_OnHold() -> i32;
    available = h_nifm_Available() -> i32;
    handle_error = h_nifm_HandleErr() -> u32;
    get_ip = h_nifm_GetIp(ip: Len) -> u32;
    get_proxy = h_nifm_GetProxy(proxy: Ptr) -> u32;
    ssl_init = h_ssl_Initialize() -> u32;
    ssl_limit = h_ssl_InitializeLimit(n: u32) -> u32;
    ssl_fini = h_ssl_Finalize() -> u32;

    socket = h_sk_Socket(domain: i32, kind: i32, protocol: i32) -> i32;
    bind_socket = h_sk_Bind(fd: i32, addr: Arg, n: u32) -> i32;
    connect = h_sk_Connect(fd: i32, addr: Arg, n: u32) -> i32;
    listen = h_sk_Listen(fd: i32, n: i32) -> i32;
    accept = h_sk_Accept(fd: i32, addr: Ptr, n: Len) -> i32;
    close = h_sk_Close(fd: i32) -> i32;
    peer = h_sk_GetPeerName(fd: i32, addr: Ptr, n: Len) -> i32;
    name = h_sk_GetSockName(fd: i32, addr: Ptr, n: Len) -> i32;
    get_opt = h_sk_GetSockOpt(fd: i32, level: i32, opt: i32, value: Ptr, n: Len) -> i32;
    set_opt = h_sk_SetSockOpt(fd: i32, level: i32, opt: i32, value: Arg, n: u32) -> i32;
    fcntl = h_sk_Fcntl(fd: i32, cmd: i32, v: i32) -> i32;
    peer21 = h_sk_GetPeerName21(fd: i32, addr: Ptr, n: Len) -> i32;
    shutdown = h_sk_Shutdown21(fd: i32, how: i32) -> i32;
    read = h_sk_Read(fd: i32, buf: Ptr, n: usize) -> isize;
    write = h_sk_Write(fd: i32, buf: Arg, n: usize) -> isize;
    host21 = h_sk_GetHostEnt21(name: Text) -> Ptr;
    set_alloc = h_sk_SetAlloc(allocator: Ptr) -> u32;
    poll = h_sk_Poll(fds: Ptr, n: usize, ms: i32) -> i32;
    libc_poll = h_libc_Poll(fds: Ptr, n: usize, ms: i32) -> i32;
    libc_close = h_libc_Close(fd: i32) -> i32;
    libc_fcntl = h_libc_Fcntl(fd: i32, cmd: i32, arg: isize) -> i32;
    libc_read = h_libc_Read(fd: i32, buf: Ptr, n: usize) -> isize;
    libc_write = h_libc_Write(fd: i32, buf: Arg, n: usize) -> isize;
    select = h_sk_Select(n: i32, read: Ptr, write: Ptr, except: Ptr, tv: Ptr) -> i32;
    event = h_sk_EventFd(initial: usize, flags: i32) -> i32;
    event_read = h_sk_EventFdRead(fd: i32, value: Word) -> i32;
    event_write = h_sk_EventFdWrite(fd: i32, value: usize) -> i32;
    resolver_get = h_sk_ResGet(out: Ptr, key: i32) -> i32;
    resolver_set = h_sk_ResSet(opts: Arg) -> i32;
    recv = h_sk_Recv(fd: i32, buf: Ptr, n: usize, flags: i32) -> isize;
    recv_from = h_sk_RecvFrom(
        fd: i32, buf: Ptr, n: usize, flags: i32, addr: Ptr, len: Len
    ) -> isize;
    send = h_sk_Send(fd: i32, buf: Arg, n: usize, flags: i32) -> isize;
    get_info = h_sk_GetAddrInfo(host: Text, service: Text, hints: Arg, result: Out) -> i32;
    free_info = h_sk_FreeAddrInfo(info: Ptr) -> ();
    host_opts = h_sk_GetHostEnt(name: Text, opts: Arg, n: usize) -> Ptr;
    host = h_sk_GetHostByName(name: Text) -> Ptr;
    host_cancel = h_sk_GetHostCancel(name: Text, id: u32) -> Ptr;
    request_cancel = h_sk_RequestCancel() -> u32;
    cancel = h_sk_Cancel(id: u32) -> i32;
    last_error = h_sk_GetLastError() -> i32;

    n_socket = h_nsk_Socket(domain: i32, kind: i32, protocol: i32) -> i32;
    n_bind = h_nsk_Bind(fd: i32, addr: Arg, n: u32) -> i32;
    n_connect = h_nsk_Connect(fd: i32, addr: Arg, n: u32) -> i32;
    n_close = h_nsk_Close(fd: i32) -> i32;
    n_peer = h_nsk_GetPeerName(fd: i32, addr: Ptr, n: Len) -> i32;
    n_name = h_nsk_GetSockName(fd: i32, addr: Ptr, n: Len) -> i32;
    n_get_opt = h_nsk_GetSockOpt(fd: i32, level: i32, opt: i32, value: Ptr, n: Len) -> i32;
    n_set_opt = h_nsk_SetSockOpt(fd: i32, level: i32, opt: i32, value: Arg, n: u32) -> i32;
    n_fcntl = h_nsk_Fcntl(fd: i32, cmd: i32, v: i32) -> i32;
    n_poll = h_nsk_Poll(fds: Ptr, n: usize, ms: i32) -> i32;
    n_resolver_get = h_nsk_ResGet(out: Ptr, key: i32) -> i32;
    n_resolver_set = h_nsk_ResSet(opts: Arg) -> i32;
    n_recv = h_nsk_Recv(fd: i32, buf: Ptr, n: usize, flags: i32) -> isize;
    n_send = h_nsk_Send(fd: i32, buf: Arg, n: usize, flags: i32) -> isize;
    n_send_to = h_nsk_SendTo(fd: i32, buf: Arg, n: usize, flags: i32, addr: Arg, len: u32) -> isize;
    n_recv_from = h_nsk_RecvFrom(
        fd: i32, buf: Ptr, n: usize, flags: i32, addr: Ptr, len: Len
    ) -> isize;
    recv_msg = h_nsk_RecvMsg(fd: i32, msg: RecvMsg, flags: i32) -> isize;
    send_msg = h_nsk_SendMsg(fd: i32, msg: SendMsg, flags: i32) -> isize;
    n_read = h_nsk_Read(fd: i32, buf: Ptr, n: usize) -> isize;
    n_write = h_nsk_Write(fd: i32, buf: Arg, n: usize) -> isize;
    n_host_opts = h_nsk_GetHost(name: Text, opts: Arg, n: usize) -> Ptr;
    n_host_cancel = h_nsk_GetHostCancel(name: Text, id: u32) -> Ptr;
    n_request_cancel = h_nsk_RequestCancel() -> u32;
    n_cancel = h_nsk_Cancel(id: u32) -> i32;
    n_errno = h_nsk_GetErrno() -> i32;
    set_errno = h_nsk_SetErrno(error: i32) -> ();

    ssl_init_cpp = h_ssl_InitCpp() -> u32;
    ssl_limit_cpp = h_ssl_InitLimitCpp(n: u32) -> u32;
    ssl_fini_cpp = h_ssl_FinCpp() -> u32;
    register_pki = h_ssl_CtxRegPki(context: Ptr, id: Word, pki: i32) -> u32;
    cert_size = h_ssl_BiBufSize(out: Len, ids: Ptr, n: u32) -> u32;
    certs = h_ssl_BiCerts(out: Out, buffer: Bytes, size: u32, ids: Ptr, n: u32) -> u32;
}
