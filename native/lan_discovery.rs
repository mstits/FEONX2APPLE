// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Wi-Fi discovery and explicit LAN peers, derived from dm/host/lan_discovery.m.
//! Network and DNS-SD deliver events on one serial queue. The transport reads
//! the route snapshot and Wi-Fi configuration without entering that queue.
use crate::{
    control_path::control_path,
    metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string},
    profile::Game,
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs::File,
    io::Write,
    net::Ipv4Addr,
    os::unix::fs::FileExt,
    ptr::{self, null_mut},
    sync::{
        LazyLock, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

type Text = *const c_char;
type Cf = *const c_void;
type Callback = unsafe extern "C" fn(Id);
type Resolve = unsafe extern "C" fn(Id, u32, u32, i32, Text, Text, u16, u16, *const u8, Id);
type AddressReply = unsafe extern "C" fn(Id, u32, u32, i32, Text, *const c_void, u32, Id);
const NIL: Id = null_mut();
const CAP: usize = 16;
const SERVICES: usize = 2 * CAP;
const OUTGOING: usize = 4;
const INCOMING: usize = 8;
const REQUEST: usize = 2048;
const RESPONSE: usize = 4096;
const IO: i64 = 3000;
const RETRY: i64 = 5000;
const RECHECK: i64 = 15000;
const SERVICE: &CStr = c"_http._tcp";
const LOCAL: &CStr = c"local.";
const NO_AUTH: i32 = -65555;
const POLICY_DENIED: i32 = -65570;
const NOT_PERMITTED: i32 = -65571;
const FORCE_MULTICAST: u32 = 0x400;
const WAITING: i32 = 1;
const READY: i32 = 3;
const FAILED: i32 = 4;

#[repr(C)]
#[derive(Clone, Copy)]
struct Address {
    len: u8,
    family: u8,
    port: u16,
    address: u32,
    zero: [u8; 8],
}
#[repr(C)]
struct IfAddrs {
    next: *mut Self,
    name: Text,
    flags: u32,
    addr: *const Address,
    mask: *const Address,
    dst: Id,
    data: Id,
}
#[repr(C)]
#[derive(Default)]
struct Timespec {
    sec: i64,
    nanos: i64,
}

unsafe extern "C" {
    fn dm_game_cur() -> *const Game;
    fn dm_game_app_title_id() -> Text;
    fn getenv(name: Text) -> *mut c_char;
    fn setenv(name: Text, val: Text, overwrite: i32) -> i32;
    fn arc4random() -> u32;
    fn clock_gettime(clock: u32, time: *mut Timespec) -> i32;
    fn getifaddrs(out: *mut Id) -> i32;
    fn freeifaddrs(list: Id);
    fn if_nametoindex(name: Text) -> u32;
    fn inet_pton(family: i32, src: Text, dest: *mut u32) -> i32;

    fn CFBundleGetMainBundle() -> Cf;
    fn CFBundleGetIdentifier(bundle: Cf) -> Cf;
    fn CFPreferencesAppSynchronize(domain: Cf) -> u8;
    fn CFPreferencesCopyAppValue(key: Cf, domain: Cf) -> Cf;
    fn CFGetTypeID(obj: Cf) -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetCString(value: Cf, out: *mut c_char, len: isize, encoding: u32) -> u8;
    fn CFRelease(obj: Cf);
    fn objc_retain(obj: Id) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    static _NSConcreteStackBlock: [Id; 32];

    fn dispatch_queue_create(label: Text, attr: Id) -> Id;
    fn dispatch_queue_set_specific(q: Id, key: Id, value: Id, drop: Option<Callback>);
    fn dispatch_get_specific(key: Id) -> Id;
    fn dispatch_sync_f(q: Id, context: Id, run: Callback);
    static _dispatch_source_type_timer: u8;
    fn dispatch_source_create(kind: *const u8, handle: usize, mask: usize, queue: Id) -> Id;
    fn dispatch_source_set_event_handler(source: Id, handler: *const Block);
    fn dispatch_source_set_timer(source: Id, start: u64, interval: u64, leeway: u64);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_resume(source: Id);
    fn dispatch_source_cancel(source: Id);
    fn dispatch_data_create(bytes: *const u8, len: usize, queue: Id, destructor: Id) -> Id;
    fn dispatch_data_create_map(data: Id, bytes: *mut *const u8, len: *mut usize) -> Id;

    fn DNSServiceResolve(
        out: *mut Id,
        flags: u32,
        index: u32,
        name: Text,
        kind: Text,
        domain: Text,
        cb: Resolve,
        ctx: Id,
    ) -> i32;
    fn DNSServiceGetAddrInfo(
        out: *mut Id,
        flags: u32,
        index: u32,
        protocol: u32,
        name: Text,
        cb: AddressReply,
        ctx: Id,
    ) -> i32;
    fn DNSServiceSetDispatchQueue(service: Id, queue: Id) -> i32;
    fn DNSServiceRefDeallocate(service: Id);
    fn DNSServiceReconfirmRecord(
        flags: u32,
        index: u32,
        fullname: Text,
        kind: u16,
        class: u16,
        len: u16,
        data: Cf,
    ) -> i32;
}

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    static _nw_parameters_configure_protocol_disable: Id;
    static _nw_parameters_configure_protocol_default_configuration: Id;
    static _nw_content_context_default_message: Id;
    static _nw_content_context_final_send: Id;
    fn nw_path_monitor_create() -> Id;
    fn nw_path_monitor_set_queue(m: Id, q: Id);
    fn nw_path_monitor_set_update_handler(m: Id, callback: *const Block);
    fn nw_path_monitor_start(m: Id);
    fn nw_path_monitor_cancel(m: Id);
    fn nw_path_enumerate_interfaces(path: Id, callback: *const Block);
    fn nw_path_get_unsatisfied_reason(path: Id) -> i32;
    fn nw_interface_get_type(iface: Id) -> i32;
    fn nw_interface_get_index(iface: Id) -> u32;
    fn nw_parameters_create_secure_tcp(tls: Id, tcp: Id) -> Id;
    fn nw_parameters_create_secure_udp(dtls: Id, udp: Id) -> Id;
    fn nw_parameters_require_interface(params: Id, iface: Id);
    fn nw_parameters_set_include_peer_to_peer(params: Id, include: bool);
    fn nw_parameters_copy_default_protocol_stack(params: Id) -> Id;
    fn nw_protocol_stack_copy_internet_protocol(stack: Id) -> Id;
    fn nw_ip_options_set_version(ip: Id, version: i32);
    fn nw_error_get_error_domain(error: Id) -> i32;
    fn nw_error_get_error_code(error: Id) -> i32;
    fn nw_endpoint_create_address(addr: *const Address) -> Id;
    fn nw_endpoint_get_type(endpoint: Id) -> i32;
    fn nw_endpoint_get_address(endpoint: Id) -> *const Address;
    fn nw_endpoint_get_bonjour_service_name(endpoint: Id) -> Text;
    fn nw_endpoint_get_bonjour_service_type(endpoint: Id) -> Text;
    fn nw_endpoint_get_bonjour_service_domain(endpoint: Id) -> Text;
    fn nw_connection_create(ep: Id, params: Id) -> Id;
    fn nw_connection_copy_endpoint(c: Id) -> Id;
    fn nw_connection_copy_current_path(c: Id) -> Id;
    fn nw_connection_set_queue(c: Id, q: Id);
    fn nw_connection_set_state_changed_handler(c: Id, callback: *const Block);
    fn nw_connection_start(c: Id);
    fn nw_connection_cancel(c: Id);
    fn nw_connection_send(c: Id, data: Id, context: Id, complete: bool, callback: *const Block);
    fn nw_connection_receive(c: Id, min: u32, max: u32, callback: *const Block);
    fn nw_listener_create(params: Id) -> Id;
    fn nw_listener_set_advertise_descriptor(listener: Id, ad: Id);
    fn nw_listener_set_queue(listener: Id, q: Id);
    fn nw_listener_set_new_connection_handler(listener: Id, callback: *const Block);
    fn nw_listener_set_state_changed_handler(listener: Id, callback: *const Block);
    fn nw_listener_start(listener: Id);
    fn nw_listener_cancel(listener: Id);
    fn nw_advertise_descriptor_create_bonjour_service(name: Text, kind: Text, domain: Text) -> Id;
    fn nw_advertise_descriptor_set_txt_record_object(ad: Id, txt: Id);
    fn nw_browse_descriptor_create_bonjour_service(kind: Text, domain: Text) -> Id;
    fn nw_browse_descriptor_set_include_txt_record(desc: Id, include: bool);
    fn nw_browser_create(desc: Id, params: Id) -> Id;
    fn nw_browser_set_queue(browser: Id, q: Id);
    fn nw_browser_set_browse_results_changed_handler(browser: Id, callback: *const Block);
    fn nw_browser_set_state_changed_handler(browser: Id, callback: *const Block);
    fn nw_browser_start(browser: Id);
    fn nw_browser_cancel(browser: Id);
    fn nw_browse_result_copy_endpoint(result: Id) -> Id;
    fn nw_browse_result_enumerate_interfaces(result: Id, callback: *const Block);
    fn nw_browse_result_copy_txt_record_object(result: Id) -> Id;
    fn nw_txt_record_create_dictionary() -> Id;
    fn nw_txt_record_create_with_bytes(bytes: *const u8, len: usize) -> Id;
    fn nw_txt_record_access_key(txt: Id, key: Text, callback: *const Block) -> bool;
    fn nw_txt_record_set_key(txt: Id, key: Text, value: *const u8, len: usize) -> bool;
}

// Darwin block ABI. Escaping handlers capture only a generation number.
// The two synchronous enumerators can instead borrow a stack context.
// Neither case needs retain/dispose helpers when the block is copied.
#[repr(C)]
struct Block {
    isa: *const [Id; 32],
    flags: u32,
    reserved: u32,
    invoke: *const (),
    descriptor: &'static [usize; 2],
    context: usize,
}
impl Block {
    fn new(invoke: *const (), context: usize) -> Self {
        Self {
            isa: &raw const _NSConcreteStackBlock,
            flags: 0,
            reserved: 0,
            invoke,
            descriptor: &[0, size_of::<Self>()],
            context,
        }
    }
}
static QUEUE: OnceLock<usize> = OnceLock::new();
fn queue() -> Id {
    *QUEUE.get_or_init(|| unsafe {
        let q = dispatch_queue_create(c"dm.lan".as_ptr(), NIL);
        dispatch_queue_set_specific(q, q, q, None);
        q as usize
    }) as Id
}
fn sync(f: impl FnOnce(&mut Session)) {
    unsafe extern "C" fn run<F: FnOnce(&mut Session)>(arg: Id) {
        let f = unsafe { arg.cast::<F>().read() };
        f(&mut session());
    }
    fn submit<F: FnOnce(&mut Session)>(f: F) {
        let mut job = std::mem::ManuallyDrop::new(f);
        // The queue runs job exactly once before returning.
        unsafe { dispatch_sync_f(queue(), (&mut *job as *mut F).cast(), run::<F>) }
    }
    if unsafe { dispatch_get_specific(queue()) }.is_null() {
        submit(f)
    } else {
        f(&mut session())
    }
}
fn session() -> MutexGuard<'static, Session> {
    // A synchronous request can execute on a small guest stack. Allocate the
    // service table directly on the heap and keep it across stop/start.
    static STATE: LazyLock<Mutex<Session>> = LazyLock::new(|| {
        Mutex::new(Session {
            services: (0..SERVICES).map(|_| Service::default()).collect(),
            ..Session::default()
        })
    });
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}
fn now() -> i64 {
    let mut t = Timespec::default();
    unsafe { clock_gettime(6, &mut t) };
    t.sec * 1000 + t.nanos / 1_000_000
}
fn wanted() -> bool {
    let value = unsafe { getenv(c"DM_NETWORK".as_ptr()) };
    !value.is_null() && unsafe { CStr::from_ptr(value) } == c"lan"
}
fn ip(addr: u32) -> Ipv4Addr {
    Ipv4Addr::from(addr.to_ne_bytes())
}
macro_rules! log {
    ($($arg:tt)*) => {{ let _=writeln!(std::io::stderr(), $($arg)*); }};
}

// Network.framework create/copy returns +1. The Darwin objects are ARC
// objects, including dispatch sources and dispatch data. Cancel exactly
// once before releasing an active object. Generation checks also cover a
// late callback after the allocator has reused an object's address.
struct Active {
    obj: Owned,
    token: usize,
    cancel: Callback,
}
impl Active {
    fn new(obj: Owned, cancel: Callback) -> Self {
        static TOKEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        Self {
            obj,
            token: TOKEN.fetch_add(1, Ordering::Relaxed),
            cancel,
        }
    }
    fn handler(&self, invoke: *const ()) -> Block {
        Block::new(invoke, self.token)
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        unsafe { (self.cancel)(self.obj.0) }
    }
}
fn current(active: &Option<Active>, token: usize) -> bool {
    active.as_ref().is_some_and(|a| a.token == token)
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Route {
    index: u32,
    addr: u32,
    mask: u32,
    wifi: bool,
}
#[derive(Clone, Default)]
struct Routes {
    local: Vec<u32>,
    links: Vec<Route>,
    wifi: u32,
}
static ROUTES: Mutex<Routes> = Mutex::new(Routes {
    local: Vec::new(),
    links: Vec::new(),
    wifi: 0,
});
static WIFI: AtomicU64 = AtomicU64::new(0);

impl Routes {
    fn lookup(&self, addr: u32) -> u32 {
        if matches!(addr.to_ne_bytes()[0], 0 | 127 | 224..) || self.local.contains(&addr) {
            return 0;
        }
        let mut best: Option<Route> = None;
        for &r in &self.links {
            let net = r.addr & r.mask;
            if addr & r.mask != net {
                continue;
            }
            if u32::from_be(!r.mask) > 1 && (addr == net || addr == (net | !r.mask)) {
                return 0;
            }
            if best.is_none_or(|b| {
                (r.wifi && !b.wifi)
                    || (r.wifi == b.wifi
                        && b.index != self.wifi
                        && r.mask.count_ones() > b.mask.count_ones())
            }) {
                best = Some(r)
            }
        }
        best.map_or(0, |r| r.index)
    }

    fn collect(eligible: &[(u32, bool)]) -> (Self, Route, String) {
        let mut list = null_mut();
        let mut routes = Self::default();
        let mut wifi = Route::default();
        let mut name = String::new();
        let mut priority = eligible.len();
        // getifaddrs owns every node and its sockaddr/name until freeifaddrs.
        unsafe {
            if getifaddrs(&mut list) != 0 {
                return (routes, wifi, name);
            }
            let mut p = list.cast::<IfAddrs>();
            while let Some(it) = p.as_ref() {
                p = it.next;
                if it.addr.is_null() || (*it.addr).family != 2 {
                    continue;
                }
                if routes.local.len() == 32 {
                    routes = Self::default();
                    wifi = Route::default();
                    name.clear();
                    break;
                }
                let addr = (*it.addr).address;
                routes.local.push(addr);
                if addr == 0
                    || it.name.is_null()
                    || it.mask.is_null()
                    || it.flags & (1 | 8 | 16) != 1
                {
                    continue;
                }
                let index = if_nametoindex(it.name);
                let Some(i) = eligible.iter().position(|r| r.0 == index) else {
                    continue;
                };
                let mask = (*it.mask).address;
                if index == 0 || mask == 0 {
                    continue;
                }
                let route = Route {
                    index,
                    addr,
                    mask,
                    wifi: eligible[i].1,
                };
                if routes.links.len() < 8 {
                    routes.links.push(route)
                }
                if route.wifi && i < priority {
                    priority = i;
                    wifi = route;
                    name = CStr::from_ptr(it.name).to_string_lossy().into_owned()
                }
            }
            freeifaddrs(list);
        }
        // A path's preferred Wi-Fi must be first even when aliases filled
        // the snapshot before the preferred address appeared.
        if wifi.index != 0 {
            let i = routes
                .links
                .iter()
                .position(|r| r.index == wifi.index && r.addr == wifi.addr)
                .unwrap_or(7);
            routes.links.swap(i, 0);
            routes.links[0] = wifi;
            routes.wifi = wifi.index;
        }
        (routes, wifi, name)
    }
}

fn interfaces(object: Id, result: bool, mut visit: impl FnMut(Id) -> bool) {
    unsafe extern "C" fn each(block: &Block, iface: Id) -> bool {
        let visit = unsafe { &mut *(block.context as *mut &mut dyn FnMut(Id) -> bool) };
        visit(iface)
    }
    let mut visitor: &mut dyn FnMut(Id) -> bool = &mut visit;
    let b = Block::new(each as *const (), ptr::from_mut(&mut visitor) as usize);
    unsafe {
        if result {
            nw_browse_result_enumerate_interfaces(object, &b)
        } else {
            nw_path_enumerate_interfaces(object, &b)
        }
    }
}
fn interface(path: Id, index: u32) -> Owned {
    let mut found = Owned(NIL);
    interfaces(path, false, |it| unsafe {
        if nw_interface_get_index(it) == index {
            found = Owned(objc_retain(it));
            false
        } else {
            true
        }
    });
    found
}

#[derive(Default, PartialEq, Eq)]
struct Identity {
    id: String,
    title: String,
}
struct Instance {
    local: Identity,
    name: CString,
    lcids: Vec<String>,
}
impl Instance {
    fn get() -> &'static Self {
        static INSTANCE: OnceLock<Instance> = OnceLock::new();
        INSTANCE.get_or_init(|| {
            let id = unsafe { format!("{:08x}{:08x}", arc4random(), arc4random()) };
            let title = unsafe { dm_game_app_title_id() };
            let title = if title.is_null() {
                &[][..]
            } else {
                unsafe { CStr::from_ptr(title) }.to_bytes()
            };
            let title = if title.len() == 16 && title.iter().all(u8::is_ascii_hexdigit) {
                String::from_utf8_lossy(title).to_ascii_uppercase()
            } else {
                String::new()
            };
            let mut bytes = [0u8; 64];
            if File::open(control_path())
                .and_then(|f| f.read_at(&mut bytes, 0x30b0))
                .ok()
                != Some(64)
            {
                bytes.fill(0)
            }
            let mut lcids = Vec::new();
            for (i, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
                let mut v = u64::from_le_bytes(*chunk);
                if i == 0 && v == 0 {
                    v = unsafe { (*dm_game_cur()).program_id }
                }
                if !matches!(v, 0 | u64::MAX) {
                    let text = format!("{v:016X}");
                    if !lcids.contains(&text) {
                        lcids.push(text)
                    }
                }
            }
            let name = CString::new(format!("nxnative-{id}")).unwrap();
            Self {
                local: Identity { id, title },
                name,
                lcids,
            }
        })
    }

    fn advert(&self) -> Owned {
        let txt = Owned(unsafe { nw_txt_record_create_dictionary() });
        if !txt.0.is_null() {
            for (key, value) in [
                (c"txtvers", "1"),
                (c"nxproto", "nxnative-lan"),
                (c"nxver", "1"),
                (c"nxid", &self.local.id),
                (c"nxtitle", &self.local.title),
                (c"path", "/nxnative/lan"),
                (c"nxlcid", &self.lcids.join(",")),
            ] {
                if !value.is_empty() {
                    unsafe {
                        nw_txt_record_set_key(txt.0, key.as_ptr(), value.as_ptr(), value.len())
                    };
                }
            }
        }
        txt
    }
    fn shares(&self, txt: Id) -> bool {
        let Some(list) = txt_value(txt, c"nxlcid", 136) else {
            return false;
        };
        let mut shared = false;
        for id in list.split(',') {
            if !valid_hex(id, true) {
                return false;
            }
            shared |= self.lcids.iter().any(|v| v == id);
        }
        shared
    }
    fn matches(&self, name: &str, txt: Id) -> Option<Identity> {
        if self.local.title.is_empty()
            || txt_value(txt, c"nxproto", 32)? != "nxnative-lan"
            || txt_value(txt, c"nxver", 8)? != "1"
        {
            return None;
        }
        let id = txt_value(txt, c"nxid", 17)?;
        let title = txt_value(txt, c"nxtitle", 24)?;
        if !valid_hex(&id, false)
            || id == self.local.id
            || !valid_hex(&title, true)
            || (title != self.local.title && !self.shares(txt))
            || txt_value(txt, c"path", 64)? != "/nxnative/lan"
        {
            return None;
        }
        let suffix = name.strip_prefix("nxnative-")?.strip_prefix(&id)?;
        if !suffix.is_empty() {
            let number = suffix.strip_prefix(" (")?.strip_suffix(')')?;
            if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        Some(Identity { id, title })
    }
}
fn valid_hex(text: &str, upper: bool) -> bool {
    text.len() == 16
        && text.bytes().all(|c| {
            c.is_ascii_hexdigit() && (c.is_ascii_digit() || c.is_ascii_uppercase() == upper)
        })
}
fn txt_value(txt: Id, key: &CStr, limit: usize) -> Option<String> {
    if txt.is_null() {
        return None;
    }
    struct Value {
        limit: usize,
        text: Option<String>,
    }
    unsafe extern "C" fn read(b: &Block, _: Text, kind: i32, data: *const u8, len: usize) -> bool {
        // nw_txt_record_access_key calls the block synchronously.
        let output = unsafe { &mut *(b.context as *mut Value) };
        if kind == 4 && !data.is_null() && len < output.limit {
            let bytes = unsafe { std::slice::from_raw_parts(data, len) };
            if !bytes.contains(&0) {
                output.text = String::from_utf8(bytes.to_vec()).ok()
            }
        }
        true
    }
    let mut v = Value { limit, text: None };
    unsafe {
        nw_txt_record_access_key(
            txt,
            key.as_ptr(),
            &Block::new(read as *const (), ptr::from_mut(&mut v) as usize),
        )
    };
    v.text
}

fn head_end(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|s| s == b"\r\n\r\n")
}
fn reply(head: &[u8]) -> String {
    let end = head
        .windows(2)
        .position(|s| s == b"\r\n")
        .unwrap_or(head.len());
    let parts = head[..end].split(|&b| b == b' ').collect::<Vec<_>>();
    let (status, body) = match parts.as_slice() {
        [b"GET", b"/nxnative/lan", version] if version.starts_with(b"HTTP/1.") => {
            let peer = &Instance::get().local;
            // All substituted values are fixed-width hex. Keep the sorted
            // keys and escaped slash emitted by NSJSONSerialization.
            (
                "200 OK",
                format!(
                    r#"{{"capabilities":["udp-roster\/1"],"instance":"{}","platform":"macOS","proto":"nxnative-lan","title":"{}","version":1}}"#,
                    peer.id, peer.title
                ),
            )
        }
        [_, _, _] => ("404 Not Found", "{}".to_owned()),
        _ => ("400 Bad Request", "{}".to_owned()),
    };
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
enum Response<'a> {
    More,
    Invalid,
    Body(&'a [u8]),
}
fn parse_response(data: &[u8], closed: bool) -> Response<'_> {
    let pending = if closed {
        Response::Invalid
    } else {
        Response::More
    };
    let Some(end) = head_end(data) else {
        return pending;
    };
    let head = data[..end]
        .iter()
        .copied()
        .map(char::from)
        .collect::<String>();
    let mut lines = head.split("\r\n");
    let line = lines.next().unwrap_or_default();
    if !(line.starts_with("HTTP/1.1 200 ") || line.starts_with("HTTP/1.0 200 ")) {
        return Response::Invalid;
    }
    let mut length = None;
    for line in lines {
        let Some((key, value)) = line.split_once(':') else {
            return Response::Invalid;
        };
        if key.eq_ignore_ascii_case("Transfer-Encoding") {
            return Response::Invalid;
        }
        if key.eq_ignore_ascii_case("Content-Length") {
            let Ok(n) = value.trim().parse::<i64>() else {
                return Response::Invalid;
            };
            if n < 0 || length.replace(n as usize).is_some() {
                return Response::Invalid;
            }
        }
    }
    let body = &data[end + 4..];
    match length {
        Some(n) if n <= body.len() => Response::Body(&body[..n]),
        None if closed => Response::Body(body),
        _ => pending,
    }
}
fn answer(body: &[u8], peer: &Identity) -> bool {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let data = send!(objc_getClass(c"NSData".as_ptr()),c"dataWithBytes:length:", *const u8=>body.as_ptr(), usize=>body.len();Id);
        let obj = send!(objc_getClass(c"NSJSONSerialization".as_ptr()),c"JSONObjectWithData:options:error:",Id=>data,usize=>0,Id=>NIL;Id);
        let kind = |obj: Id, name: &CStr| send!(obj,c"isKindOfClass:", Id=>objc_getClass(name.as_ptr());bool);
        let get = |key: &CStr| send!(obj,c"objectForKey:", Id=>string(key);Id);
        let matches = |key: &CStr, text: &str| {
            let v = get(key);
            let expected = CString::new(text).unwrap();
            kind(v, c"NSString") && send!(v,c"isEqualToString:",Id=>string(&expected);bool)
        };
        let result = kind(obj, c"NSDictionary")
            && matches(c"proto", "nxnative-lan")
            && matches(c"instance", &peer.id)
            && matches(c"title", &peer.title)
            && {
                let version = get(c"version");
                let one = send!(objc_getClass(c"NSNumber".as_ptr()),c"numberWithInt:",i32=>1;Id);
                kind(version, c"NSNumber")
                    && CFGetTypeID(version) != CFBooleanGetTypeID()
                    && send!(version,c"isEqualToNumber:",Id=>one;bool)
            };
        objc_autoreleasePoolPop(pool);
        result
    }
}

fn parameters(iface: Id, udp: bool) -> Owned {
    unsafe {
        let create = if udp {
            nw_parameters_create_secure_udp
        } else {
            nw_parameters_create_secure_tcp
        };
        let params = Owned(create(
            _nw_parameters_configure_protocol_disable,
            _nw_parameters_configure_protocol_default_configuration,
        ));
        if !params.0.is_null() {
            nw_parameters_require_interface(params.0, iface);
            nw_parameters_set_include_peer_to_peer(params.0, false);
            if !udp {
                let stack = Owned(nw_parameters_copy_default_protocol_stack(params.0));
                if !stack.0.is_null() {
                    let ip = Owned(nw_protocol_stack_copy_internet_protocol(stack.0));
                    if !ip.0.is_null() {
                        nw_ip_options_set_version(ip.0, 4)
                    }
                }
            }
        }
        params
    }
}
fn open_connection(iface: Id, udp: bool, sa: Address) -> Option<Active> {
    if iface.is_null() {
        return None;
    }
    unsafe {
        let params = parameters(iface, udp);
        if params.0.is_null() {
            return None;
        }
        let ep = Owned(nw_endpoint_create_address(&sa));
        if ep.0.is_null() {
            return None;
        }
        let obj = Owned(nw_connection_create(ep.0, params.0));
        if obj.0.is_null() {
            return None;
        }
        Some(Active::new(obj, nw_connection_cancel))
    }
}
fn denied(c: &Active) -> bool {
    unsafe {
        let path = Owned(nw_connection_copy_current_path(c.obj.0));
        !path.0.is_null() && nw_path_get_unsatisfied_reason(path.0) == 3
    }
}
impl Active {
    fn start(&self, handler: unsafe extern "C" fn(&Block, i32, Id)) {
        unsafe {
            nw_connection_set_queue(self.obj.0, queue());
            nw_connection_set_state_changed_handler(
                self.obj.0,
                &self.handler(handler as *const ()),
            );
            nw_connection_start(self.obj.0)
        }
    }
    fn send(&self, data: &[u8], final_send: bool) {
        unsafe {
            let bytes = Owned(dispatch_data_create(
                data.as_ptr(),
                data.len(),
                queue(),
                NIL,
            ));
            let context = if final_send {
                _nw_content_context_final_send
            } else {
                _nw_content_context_default_message
            };
            nw_connection_send(
                self.obj.0,
                bytes.0,
                context,
                true,
                &self.handler(sent as *const ()),
            );
        }
    }
    fn read(&self, remaining: usize) {
        unsafe {
            nw_connection_receive(
                self.obj.0,
                1,
                remaining as u32,
                &self.handler(received as *const ()),
            )
        }
    }
}
struct Query(Id);
impl Drop for Query {
    fn drop(&mut self) {
        unsafe { DNSServiceRefDeallocate(self.0) }
    }
}
impl Query {
    fn attach(raw: Id, err: i32) -> Result<Self, i32> {
        if raw.is_null() {
            return Err(err);
        }
        let query = Self(raw);
        if err != 0 {
            return Err(err);
        }
        if unsafe { DNSServiceSetDispatchQueue(raw, queue()) } != 0 {
            return Err(-65537);
        }
        Ok(query)
    }
}
#[derive(Default)]
struct Service {
    name: String,
    identity: Identity,
    addr: u32,
    port: u16,
    target: u32,
    fails: i64,
    reconfirmed: bool,
    due: i64,
    resolve: Option<Query>,
    conn: Option<Active>,
    data: Vec<u8>,
}
impl Service {
    fn busy(&self) -> bool {
        self.resolve.is_some() || self.conn.is_some()
    }
    fn reconfirm(&mut self, index: u32) {
        if self.reconfirmed {
            return;
        }
        self.reconfirmed = true;
        let mut record = vec![self.name.len() as u8];
        record.extend_from_slice(self.name.as_bytes());
        record.extend_from_slice(b"\x05_http\x04_tcp\x05local\0");
        unsafe {
            DNSServiceReconfirmRecord(
                0,
                index,
                c"_http._tcp.local.".as_ptr(),
                12,
                1,
                record.len() as u16,
                record.as_ptr().cast(),
            )
        };
    }
}
struct Inbound {
    conn: Active,
    due: i64,
    data: Vec<u8>,
}
#[derive(Default)]
struct Logs {
    peer: bool,
    explicit: Option<String>,
    title: bool,
    wifi: bool,
    full: bool,
    wait: bool,
    http_wait: bool,
    noauth: bool,
    failures: usize,
}
#[derive(Default)]
struct Session {
    monitor: Option<Active>,
    advertise: bool,
    path: Option<Owned>,
    routes: Routes,
    wifi: Option<Owned>,
    route: Route,
    wifi_name: String,
    explicit: Vec<u32>,
    cached: Vec<u32>,
    probe: Option<Active>,
    probe_route: Route,
    probe_denied: bool,
    probe_fails: i64,
    probe_due: i64,
    grant_epoch: u32,
    http_epoch: u32,
    refused: bool,
    access_wait: bool,
    listener: Option<Active>,
    browser: Option<Active>,
    refill: Option<Active>,
    timer: Option<Active>,
    overflow: bool,
    http_due: i64,
    refill_due: i64,
    refill_after: i64,
    services: Box<[Service]>,
    incoming: [Option<Inbound>; INCOMING],
    logs: Logs,
}
// SAFETY: dispatch serializes all callbacks, cancellation and synchronous
// session access. Network/dispatch objects can move between queue workers.
// No references to session state escape a callback.
unsafe impl Send for Session {}
impl Session {
    fn on_wifi(&self, addr: u32) -> bool {
        self.wifi.is_some()
            && addr & self.route.mask == self.route.addr & self.route.mask
            && self.routes.lookup(addr) == self.route.index
    }
    fn republish(&mut self) {
        self.cached.clear();
        for addr in self
            .explicit
            .iter()
            .copied()
            .chain(self.services.iter().map(|s| s.addr))
        {
            if addr != 0 && !self.cached.contains(&addr) {
                self.cached.push(addr)
            }
            if self.cached.len() == CAP {
                break;
            }
        }
    }
    fn parse_explicit(&mut self) {
        self.explicit.clear();
        let value = unsafe { getenv(c"DM_LAN_PEERS".as_ptr()) };
        if !value.is_null() {
            let bytes = unsafe { CStr::from_ptr(value) }.to_bytes();
            for token in bytes[..bytes.len().min(255)]
                .split(|b| b",; \t".contains(b))
                .filter(|b| !b.is_empty())
            {
                let text = CString::new(token).unwrap();
                let mut addr = 0;
                if unsafe { inet_pton(2, text.as_ptr(), &mut addr) } != 1
                    || self.routes.lookup(addr) == 0
                {
                    if !self.logs.peer {
                        log!(
                            "lan: {} is not an address on this Wi-Fi or Ethernet",
                            text.to_string_lossy()
                        );
                        self.logs.peer = true
                    }
                } else if !self.explicit.contains(&addr) {
                    self.explicit.push(addr);
                    if self.explicit.len() == CAP {
                        break;
                    }
                }
            }
        }
        let mut line = self.explicit.len().to_string();
        for (i, &a) in self.explicit.iter().enumerate() {
            line.push_str(if i == 0 { ": " } else { " " });
            line.push_str(&ip(a).to_string())
        }
        line.truncate(255);
        if self.logs.explicit.as_ref() != Some(&line) {
            log!("lan: explicit peers {line}");
            self.logs.explicit = Some(line)
        }
        self.republish()
    }
    fn publish(&mut self, i: usize, addr: u32, reason: &str) {
        let s = &mut self.services[i];
        if s.addr == addr {
            return;
        }
        if addr != 0 {
            log!(
                "lan: http peer {} instance={} title={} iface={}{}",
                ip(addr),
                s.identity.id,
                s.identity.title,
                self.wifi_name,
                if s.addr != 0 {
                    " (address changed)"
                } else {
                    ""
                }
            );
        } else if !reason.is_empty() {
            log!("lan: http removed {} reason={reason}", ip(s.addr))
        }
        s.addr = addr;
        self.republish()
    }
    fn clear(&mut self, i: usize, reason: &str) {
        self.publish(i, 0, reason);
        self.services[i] = Service::default()
    }
    fn done(&mut self, i: usize, addr: u32, reason: &str) {
        let s = &mut self.services[i];
        s.resolve = None;
        s.conn = None;
        s.data.clear();
        let time = now();
        if addr != 0 {
            s.fails = 0;
            s.due = time + RECHECK;
            self.publish(i, addr, "");
            return;
        }
        if s.fails == 0 && s.addr == 0 && self.logs.failures < SERVICES {
            self.logs.failures += 1;
            log!(
                "lan: found {} on {} but HTTP validation failed ({reason})",
                s.name,
                self.wifi_name
            );
        }
        s.fails = (s.fails + 1).min(6);
        s.due = time + RETRY * s.fails;
        if s.fails >= 2 {
            self.publish(i, 0, reason);
            self.services[i].reconfirm(self.route.index)
        }
    }
    fn dns_error(&mut self, i: usize, err: i32) {
        let reason = if matches!(err, POLICY_DENIED | NOT_PERMITTED) {
            self.wait();
            "access"
        } else {
            "resolve"
        };
        self.done(i, 0, reason);
    }
    fn exchange(&mut self, i: usize, time: i64) {
        self.services[i].due = time + IO;
        let name = CString::new(self.services[i].name.as_str()).unwrap();
        let mut raw = NIL;
        let err = unsafe {
            DNSServiceResolve(
                &mut raw,
                FORCE_MULTICAST,
                self.route.index,
                name.as_ptr(),
                SERVICE.as_ptr(),
                LOCAL.as_ptr(),
                resolved,
                i as Id,
            )
        };
        match Query::attach(raw, err) {
            Ok(q) => self.services[i].resolve = Some(q),
            Err(e) => self.dns_error(i, e),
        }
    }
    fn connect(&mut self, i: usize, mut sa: Address) {
        let s = &mut self.services[i];
        sa.port = s.port;
        s.target = sa.address;
        let Some(conn) = open_connection(self.wifi.as_ref().unwrap().0, false, sa) else {
            self.done(i, 0, "unreachable");
            self.kick();
            return;
        };
        conn.start(client_state);
        s.conn = Some(conn);
    }
    // A replay may evict a failed, idle service. Keep the first slot on ties.
    fn room(&self) -> Option<usize> {
        let mut victim = None;
        let mut latest = i64::MIN;
        for (i, s) in self.services.iter().enumerate() {
            if s.name.is_empty() {
                return Some(i);
            }
            if s.addr == 0 && !s.busy() && s.fails > 0 && s.due > latest {
                latest = s.due;
                victim = Some(i)
            }
        }
        victim
    }
    fn outgoing(&self) -> usize {
        self.services.iter().filter(|s| s.busy()).count()
    }
    fn kick(&mut self) {
        let time = now();
        let mut out = self.outgoing();
        for i in 0..SERVICES {
            if out >= OUTGOING {
                break;
            }
            let s = &self.services[i];
            if !s.name.is_empty() && !s.busy() && s.due <= time {
                self.exchange(i, time);
                out += usize::from(self.services[i].busy());
            }
        }
        if self.overflow
            && self.refill.is_none()
            && time >= self.refill_after
            && self.room().is_some()
        {
            self.refill_after = time + RECHECK;
            self.refill = self.browse();
            if self.refill.is_some() {
                self.overflow = false;
                self.refill_due = time + IO
            }
        }
        self.schedule()
    }
    fn update(&mut self, old: Id, new: Id) {
        let ep =
            Owned(unsafe { nw_browse_result_copy_endpoint(if new.is_null() { old } else { new }) });
        if ep.0.is_null() || unsafe { nw_endpoint_get_type(ep.0) } != 3 {
            return;
        }
        let (name, kind, domain) = unsafe {
            (
                nw_endpoint_get_bonjour_service_name(ep.0),
                nw_endpoint_get_bonjour_service_type(ep.0),
                nw_endpoint_get_bonjour_service_domain(ep.0),
            )
        };
        if name.is_null() || kind.is_null() || domain.is_null() {
            return;
        }
        let field = |raw: Text, expected: &[u8]| {
            let b = unsafe { CStr::from_ptr(raw) }.to_bytes();
            b.strip_suffix(b".")
                .unwrap_or(b)
                .eq_ignore_ascii_case(expected)
        };
        let Ok(name) = unsafe { CStr::from_ptr(name) }.to_str() else {
            return;
        };
        if name.len() >= 64 || !field(kind, SERVICE.to_bytes()) || !field(domain, b"local") {
            return;
        }
        let mut wifi = false;
        if !new.is_null() {
            interfaces(new, true, |iface| {
                wifi = unsafe { nw_interface_get_index(iface) } == self.route.index;
                !wifi
            })
        }
        let txt = Owned(if wifi {
            unsafe { nw_browse_result_copy_txt_record_object(new) }
        } else {
            NIL
        });
        let identity = Instance::get().matches(name, txt.0);
        if let Some(i) = self.services.iter().position(|s| s.name == name) {
            if identity.is_none() {
                self.clear(
                    i,
                    if txt_value(txt.0, c"nxproto", 32).is_some() {
                        "txt"
                    } else {
                        "gone"
                    },
                )
            }
            return;
        }
        let Some(identity) = identity else { return };
        let room = self.room();
        if room.is_none_or(|i| !self.services[i].name.is_empty()) {
            if !self.logs.full {
                log!(
                    "lan: http peer table full ({SERVICES}); services that do not fit wait for a replay of the browse"
                );
                self.logs.full = true
            }
            self.overflow = true;
        }
        if let Some(i) = room {
            self.services[i] = Service {
                name: name.to_owned(),
                identity,
                ..Service::default()
            };
        }
    }

    fn wait(&mut self) {
        if !self.logs.http_wait {
            log!("lan: http discovery is waiting for local network access");
            self.logs.http_wait = true
        }
        self.access_wait = true;
    }
    fn granted(&mut self) {
        if !self.access_wait {
            return;
        }
        self.access_wait = false;
        if self.http_due != 0 {
            self.http_due = 0;
            self.http_start()
        }
        for s in &mut self.services {
            if s.addr == 0 && !s.busy() && s.fails != 0 {
                s.due = 0
            }
        }
        self.kick()
    }
    fn http_error(&mut self, error: Id, failed: bool) {
        let code = unsafe {
            if !error.is_null() && nw_error_get_error_domain(error) == 2 {
                nw_error_get_error_code(error)
            } else {
                0
            }
        };
        let refusal = matches!(code, NO_AUTH | POLICY_DENIED | NOT_PERMITTED);
        if code == NO_AUTH {
            if !self.logs.noauth {
                log!(
                    "lan: http discovery refused (not authorized): local network access is off, or the app's NSBonjourServices lacks _http._tcp. Discovery starts again when access is allowed or Wi-Fi changes; typed addresses still work."
                );
                self.logs.noauth = true;
            }
        } else if refusal {
            self.wait()
        }
        if !failed {
            return;
        }
        self.http_stop("");
        if !refusal {
            self.http_due = now() + RETRY;
            self.schedule()
        } else if self.http_epoch != self.grant_epoch {
            self.http_start()
        } else {
            self.refused = true;
            if self.probe.is_none() && self.probe_due == 0 && self.path.is_some() {
                self.probe_route = Route::default();
                self.probe_start()
            }
        }
    }
    fn browse(&self) -> Option<Active> {
        unsafe {
            let desc = Owned(nw_browse_descriptor_create_bonjour_service(
                SERVICE.as_ptr(),
                LOCAL.as_ptr(),
            ));
            let params = parameters(self.wifi.as_ref()?.0, false);
            if desc.0.is_null() || params.0.is_null() {
                return None;
            }
            nw_browse_descriptor_set_include_txt_record(desc.0, true);
            let obj = Owned(nw_browser_create(desc.0, params.0));
            if obj.0.is_null() {
                return None;
            }
            let browser = Active::new(obj, nw_browser_cancel);
            nw_browser_set_queue(browser.obj.0, queue());
            nw_browser_set_browse_results_changed_handler(
                browser.obj.0,
                &browser.handler(browse_change as *const ()),
            );
            nw_browser_set_state_changed_handler(
                browser.obj.0,
                &browser.handler(browser_state as *const ()),
            );
            nw_browser_start(browser.obj.0);
            Some(browser)
        }
    }
    fn http_start(&mut self) {
        if self.monitor.is_none()
            || !self.advertise
            || self.wifi.is_none()
            || self.refused
            || self.listener.is_some()
            || self.http_due != 0
        {
            return;
        }
        let identity = Instance::get();
        if identity.local.title.is_empty() {
            if !self.logs.title {
                log!("lan: http discovery disabled (missing game title ID)");
                self.logs.title = true
            }
            return;
        }
        self.http_epoch = self.grant_epoch;
        unsafe {
            let params = parameters(self.wifi.as_ref().unwrap().0, false);
            let obj = Owned(if params.0.is_null() {
                NIL
            } else {
                nw_listener_create(params.0)
            });
            let ad = Owned(nw_advertise_descriptor_create_bonjour_service(
                identity.name.as_ptr(),
                SERVICE.as_ptr(),
                LOCAL.as_ptr(),
            ));
            let txt = identity.advert();
            if obj.0.is_null() || ad.0.is_null() || txt.0.is_null() {
                self.http_error(NIL, true);
                return;
            }
            let listener = Active::new(obj, nw_listener_cancel);
            let l = listener.obj.0;
            nw_advertise_descriptor_set_txt_record_object(ad.0, txt.0);
            nw_listener_set_advertise_descriptor(l, ad.0);
            nw_listener_set_queue(l, queue());
            nw_listener_set_new_connection_handler(l, &listener.handler(accept as *const ()));
            nw_listener_set_state_changed_handler(
                l,
                &listener.handler(listener_state as *const ()),
            );
            self.listener = Some(listener);
            nw_listener_start(l)
        }
        self.browser = self.browse();
        if self.browser.is_none() {
            self.http_error(NIL, true)
        }
    }
    fn http_stop(&mut self, why: &str) {
        self.refill = None;
        self.browser = None;
        self.listener = None;
        for i in 0..SERVICES {
            self.clear(i, why)
        }
        for c in &mut self.incoming {
            *c = None
        }
        self.overflow = false;
        self.http_due = 0;
        self.refill_due = 0;
        self.refill_after = 0;
        self.schedule()
    }

    // One reschedulable timer for every deadline. Idle sessions have no
    // periodic wakeup. A full set of pending queries waits for completion.
    fn schedule(&mut self) {
        let mut due = i64::MAX;
        for d in [self.http_due, self.probe_due, self.refill_due] {
            if d != 0 {
                due = due.min(d)
            }
        }
        for c in self.incoming.iter().flatten() {
            due = due.min(c.due)
        }
        let room = self.outgoing() < OUTGOING;
        for s in &self.services {
            if !s.name.is_empty() && (s.busy() || room) {
                due = due.min(s.due)
            }
        }
        if self.overflow && self.refill.is_none() && self.room().is_some() {
            due = due.min(self.refill_after)
        }
        if due == i64::MAX {
            self.timer = None;
            return;
        }
        unsafe {
            if self.timer.is_none() {
                let obj = Owned(dispatch_source_create(
                    &raw const _dispatch_source_type_timer,
                    0,
                    0,
                    queue(),
                ));
                if obj.0.is_null() {
                    return;
                }
                let timer = Active::new(obj, dispatch_source_cancel);
                dispatch_source_set_event_handler(timer.obj.0, &timer.handler(tick as *const ()));
                dispatch_resume(timer.obj.0);
                self.timer = Some(timer)
            }
            let start = dispatch_time(0, (due - now()).max(0) * 1_000_000);
            dispatch_source_set_timer(
                self.timer.as_ref().unwrap().obj.0,
                start,
                u64::MAX,
                100_000_000,
            )
        }
    }
    fn probe_failed(&mut self) {
        if self.refused || self.probe_denied {
            self.probe_fails = (self.probe_fails + 1).min(6);
            self.probe_due = now() + RETRY * self.probe_fails;
            self.schedule()
        } else {
            self.probe_route = Route::default()
        }
    }
    fn probe_open(&mut self) {
        let route = self.probe_route;
        let Some(path) = &self.path else { return };
        if route.index == 0 || self.probe.is_some() {
            return;
        }
        let addr = u32::from_be(route.addr);
        let mask = u32::from_be(route.mask);
        let net = addr & mask;
        let mut dest = net.wrapping_add(1);
        if dest == addr {
            dest = dest.wrapping_add(1)
        }
        if dest >= net | !mask {
            return;
        }
        let iface = interface(path.0, route.index);
        let sa = Address {
            len: 16,
            family: 2,
            port: 9u16.to_be(),
            address: dest.to_be(),
            zero: [0; 8],
        };
        if let Some(probe) = open_connection(iface.0, true, sa) {
            probe.start(probe_state);
            self.probe = Some(probe)
        } else {
            self.probe_failed()
        }
    }
    fn probe_start(&mut self) {
        let route = self.routes.links.first().copied().unwrap_or_default();
        let old = self.probe_route;
        if (route.index, route.addr, route.mask) == (old.index, old.addr, old.mask) {
            return;
        }
        self.probe = None;
        self.probe_route = route;
        self.probe_fails = 0;
        if self.probe_due != 0 {
            self.probe_due = 0;
            self.schedule()
        }
        self.probe_open()
    }
    fn log_interface(&self) {
        log!(
            "lan: on-link {} {}/{} wifi",
            self.wifi_name,
            ip(self.route.addr),
            self.route.mask.count_ones()
        )
    }
    fn apply(&mut self, path: Id) {
        self.path = Some(Owned(unsafe { objc_retain(path) }));
        let mut eligible = Vec::with_capacity(8);
        interfaces(path, false, |it| unsafe {
            let kind = nw_interface_get_type(it);
            if matches!(kind, 1 | 3) && eligible.len() < 8 {
                eligible.push((nw_interface_get_index(it), kind == 1))
            }
            true
        });
        let (routes, route, name) = Routes::collect(&eligible);
        *ROUTES.lock().unwrap_or_else(|p| p.into_inner()) = routes.clone();
        self.routes = routes;
        if self.route != route {
            if self.wifi.is_some() {
                self.http_stop("interface")
            }
            self.refused = false;
            self.logs.noauth = false;
            self.wifi = (route.index != 0)
                .then(|| interface(path, route.index))
                .filter(|o| !o.0.is_null());
            self.route = if self.wifi.is_some() {
                route
            } else {
                Route::default()
            };
            WIFI.store(
                (u64::from(self.route.addr) << 32) | u64::from(self.route.mask),
                Ordering::Release,
            );
            if self.wifi.is_some() {
                self.wifi_name = name;
                if self.advertise {
                    self.log_interface()
                }
                self.logs.wifi = false
            } else {
                self.wifi_name.clear();
                if self.advertise && !self.logs.wifi {
                    log!("lan: on-link none (no Wi-Fi IPv4 address); http discovery waits for one");
                    self.logs.wifi = true
                }
            }
        }
        for i in 0..SERVICES {
            let addr = self.services[i].addr;
            if addr != 0 && !self.on_wifi(addr) {
                self.publish(i, 0, "interface")
            }
        }
        self.parse_explicit();
        self.http_start();
        self.probe_start()
    }
    fn begin(&mut self, advertise: bool) {
        if !wanted() {
            return;
        }
        if self.monitor.is_some() {
            if advertise && !self.advertise {
                self.advertise = true;
                log!("lan: discovery http");
                if self.wifi.is_some() {
                    self.log_interface()
                }
                self.http_start()
            }
            return;
        }
        unsafe {
            let obj = Owned(nw_path_monitor_create());
            if obj.0.is_null() {
                return;
            }
            let mon = Active::new(obj, nw_path_monitor_cancel);
            self.advertise = advertise;
            if advertise {
                log!("lan: discovery http")
            }
            let raw = mon.obj.0;
            nw_path_monitor_set_queue(raw, queue());
            nw_path_monitor_set_update_handler(raw, &mon.handler(path_update as *const ()));
            self.monitor = Some(mon);
            nw_path_monitor_start(raw)
        }
    }
    fn stop(&mut self) {
        if self.monitor.is_none() {
            return;
        }
        self.probe_due = 0;
        self.http_stop("");
        WIFI.store(0, Ordering::Release);
        self.probe = None;
        self.monitor = None;
        *self = Self {
            services: std::mem::take(&mut self.services),
            ..Self::default()
        };
        *ROUTES.lock().unwrap_or_else(|p| p.into_inner()) = Routes::default();
    }
}

unsafe extern "C" fn path_update(b: &Block, path: Id) {
    let mut st = session();
    if current(&st.monitor, b.context) {
        st.apply(path)
    }
}
unsafe extern "C" fn probe_state(b: &Block, state: i32, _: Id) {
    let mut st = session();
    let Some(probe) = st.probe.as_ref().filter(|p| p.token == b.context) else {
        return;
    };
    if matches!(state, WAITING | FAILED) && denied(probe) {
        if !st.logs.wait {
            log!("lan: waiting for local network access");
            st.logs.wait = true
        }
        st.access_wait = true;
        st.probe_denied = true;
    }
    if state == FAILED {
        st.probe = None;
        st.probe_failed()
    }
    if state != READY {
        return;
    }
    st.probe_fails = 0;
    if st.probe_denied {
        st.probe_denied = false;
        st.grant_epoch = st.grant_epoch.wrapping_add(1);
        st.logs.wait = false;
        st.logs.http_wait = false;
        st.logs.noauth = false;
        log!("lan: local network access allowed");
        if st.refused {
            st.refused = false;
            st.http_start()
        }
    }
    st.granted();
    st.probe.as_ref().unwrap().send(b".", false)
}
unsafe extern "C" fn tick(b: &Block) {
    let mut st = session();
    if !current(&st.timer, b.context) {
        return;
    }
    let time = now();
    if st.http_due != 0 && st.http_due <= time {
        st.http_due = 0;
        st.http_start()
    }
    if st.probe_due != 0 && st.probe_due <= time {
        st.probe_due = 0;
        st.probe_open()
    }
    if st.refill_due != 0 && st.refill_due <= time {
        st.refill = None;
        st.refill_due = 0
    }
    for i in 0..INCOMING {
        if st.incoming[i].as_ref().is_some_and(|c| c.due <= time) {
            st.incoming[i] = None;
            st.schedule();
        }
    }
    for i in 0..SERVICES {
        let svc = &st.services[i];
        if svc.busy() && svc.due <= time {
            st.done(i, 0, "timeout")
        }
    }
    st.kick()
}
unsafe extern "C" fn listener_state(b: &Block, state: i32, error: Id) {
    let mut st = session();
    if !current(&st.listener, b.context) {
        return;
    }
    match state {
        2 => st.granted(),
        1 | 3 => st.http_error(error, state == 3),
        _ => (),
    }
}
unsafe extern "C" fn browser_state(b: &Block, state: i32, error: Id) {
    let mut st = session();
    if current(&st.refill, b.context) {
        if state == 2 {
            st.refill = None;
            st.refill_due = 0;
            st.overflow = true;
            st.schedule()
        }
    } else if current(&st.browser, b.context) {
        match state {
            1 => st.granted(),
            2 | 4 => st.http_error(error, state == 2),
            _ => (),
        }
    }
}
unsafe extern "C" fn browse_change(b: &Block, old: Id, new: Id, complete: bool) {
    let mut st = session();
    if !current(&st.browser, b.context) && !current(&st.refill, b.context) {
        return;
    }
    st.update(old, new);
    if complete {
        st.kick()
    }
}

unsafe extern "C" fn resolved(
    raw: Id,
    _: u32,
    index: u32,
    error: i32,
    _: Text,
    host: Text,
    port: u16,
    len: u16,
    bytes: *const u8,
    ctx: Id,
) {
    let mut st = session();
    let i = ctx as usize;
    let s = &st.services[i];
    if s.resolve.as_ref().is_none_or(|q| q.0 != raw) {
        return;
    }
    let valid = error == 0
        && index == st.route.index
        && !host.is_null()
        && port != 0
        && len != 0
        && !bytes.is_null()
        && {
            let name = unsafe { CStr::from_ptr(host) }.to_bytes();
            let txt = Owned(unsafe { nw_txt_record_create_with_bytes(bytes, len as usize) });
            name.len() > 7
                && name[name.len() - 7..].eq_ignore_ascii_case(b".local.")
                && Instance::get().matches(&s.name, txt.0).as_ref() == Some(&s.identity)
        };
    if !valid {
        st.dns_error(i, error);
        st.kick();
        return;
    }
    st.services[i].port = port;
    let mut query = NIL;
    let err = unsafe {
        DNSServiceGetAddrInfo(
            &mut query,
            FORCE_MULTICAST,
            index,
            1,
            host,
            address_reply,
            ctx,
        )
    };
    let result = Query::attach(query, err);
    st.services[i].resolve = None;
    match result {
        Ok(query) => st.services[i].resolve = Some(query),
        Err(e) => {
            st.dns_error(i, e);
            st.kick()
        }
    }
}
unsafe extern "C" fn address_reply(
    raw: Id,
    flags: u32,
    index: u32,
    error: i32,
    _: Text,
    addr: *const c_void,
    _: u32,
    ctx: Id,
) {
    let addr = addr.cast::<Address>();
    let mut st = session();
    let i = ctx as usize;
    if st.services[i].resolve.as_ref().is_none_or(|q| q.0 != raw) || (error == 0 && flags & 2 == 0)
    {
        return;
    }
    if error == 0
        && index == st.route.index
        && !addr.is_null()
        && unsafe { (*addr).family == 2 && st.on_wifi((*addr).address) }
    {
        let sa = unsafe { *addr };
        st.services[i].resolve = None;
        st.connect(i, sa)
    } else if error != 0 || flags & 1 == 0 {
        if error != 0 {
            st.dns_error(i, error)
        } else {
            st.done(i, 0, "off-subnet")
        }
        st.kick()
    }
}
unsafe extern "C" fn client_state(b: &Block, state: i32, _: Id) {
    let mut st = session();
    let Some(i) = st.services.iter().position(|s| current(&s.conn, b.context)) else {
        return;
    };
    let svc = &st.services[i];
    let conn = svc.conn.as_ref().unwrap();
    if matches!(state, WAITING | FAILED) {
        let reason = if denied(conn) {
            st.wait();
            "access"
        } else {
            "unreachable"
        };
        st.done(i, 0, reason);
        st.kick()
    } else if state == READY {
        let request = format!(
            "GET /nxnative/lan HTTP/1.1\r\nHost: {}:{}\r\nAccept: application/json\r\nUser-Agent: nxnative-lan/1\r\nConnection: close\r\n\r\n",
            ip(svc.target),
            u16::from_be(svc.port)
        );
        conn.send(request.as_bytes(), false);
        conn.read(RESPONSE + 1)
    }
}
unsafe extern "C" fn accept(b: &Block, raw: Id) {
    let mut st = session();
    let conn = Active::new(Owned(unsafe { objc_retain(raw) }), nw_connection_cancel);
    if !current(&st.listener, b.context) {
        return;
    }
    let Some(slot) = st.incoming.iter_mut().find(|v| v.is_none()) else {
        return;
    };
    conn.start(server_state);
    *slot = Some(Inbound {
        conn,
        due: now() + IO,
        data: Vec::new(),
    });
    st.schedule()
}
fn inbound(st: &Session, token: usize) -> Option<usize> {
    st.incoming
        .iter()
        .position(|v| v.as_ref().is_some_and(|c| c.conn.token == token))
}
unsafe extern "C" fn server_state(b: &Block, state: i32, _: Id) {
    let mut st = session();
    let Some(i) = inbound(&st, b.context) else {
        return;
    };
    if state == READY {
        let conn = &st.incoming[i].as_ref().unwrap().conn;
        unsafe {
            let ep = Owned(nw_connection_copy_endpoint(conn.obj.0));
            if !ep.0.is_null() && nw_endpoint_get_type(ep.0) == 1 {
                let addr = nw_endpoint_get_address(ep.0);
                if !addr.is_null() && (*addr).family == 2 && st.on_wifi((*addr).address) {
                    conn.read(REQUEST);
                    return;
                }
            }
        }
    } else if state != FAILED {
        return;
    }
    st.incoming[i] = None;
    st.schedule()
}
unsafe extern "C" fn sent(b: &Block, error: Id) {
    let mut st = session();
    if current(&st.probe, b.context) {
        st.probe = None
    } else if let Some(i) = inbound(&st, b.context) {
        st.incoming[i] = None;
        st.schedule()
    } else if !error.is_null()
        && let Some(i) = st.services.iter().position(|s| current(&s.conn, b.context))
    {
        st.done(i, 0, "unreachable");
        st.kick()
    }
}
fn append(data: &mut Vec<u8>, content: Id) {
    if content.is_null() {
        return;
    }
    let mut bytes = ptr::null();
    let mut len = 0;
    unsafe {
        let map = Owned(dispatch_data_create_map(content, &mut bytes, &mut len));
        if !map.0.is_null() && len != 0 {
            data.extend_from_slice(std::slice::from_raw_parts(bytes, len))
        }
    }
}
unsafe extern "C" fn received(b: &Block, content: Id, _: Id, complete: bool, error: Id) {
    let mut st = session();
    if let Some(i) = inbound(&st, b.context) {
        let c = st.incoming[i].as_mut().unwrap();
        append(&mut c.data, content);
        if let Some(end) = head_end(&c.data) {
            c.conn.send(reply(&c.data[..end]).as_bytes(), true)
        } else if !error.is_null() || complete || c.data.len() >= REQUEST {
            st.incoming[i] = None;
            st.schedule()
        } else {
            c.conn.read(REQUEST - c.data.len())
        }
    } else if let Some(i) = st.services.iter().position(|s| current(&s.conn, b.context)) {
        append(&mut st.services[i].data, content);
        let s = &st.services[i];
        let (addr, reason) = if s.data.len() > RESPONSE {
            (0, "oversized")
        } else {
            match parse_response(&s.data, complete && error.is_null()) {
                Response::More if error.is_null() && !complete => {
                    s.conn.as_ref().unwrap().read(RESPONSE + 1 - s.data.len());
                    return;
                }
                Response::More => (0, "unreachable"),
                Response::Body(body) if answer(body, &s.identity) && st.on_wifi(s.target) => {
                    (s.target, "")
                }
                _ => (0, "invalid"),
            }
        };
        st.done(i, addr, reason);
        st.kick()
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_lan_discovery_start() {
    if wanted() {
        sync(|s| s.begin(true))
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_lan_request_access() {
    if wanted() {
        sync(|s| s.begin(false))
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_lan_discovery_stop() {
    if QUEUE.get().is_some() {
        sync(Session::stop)
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_lan_peer_interface(addr: u32) -> u32 {
    if !wanted() {
        return 0;
    }
    ROUTES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .lookup(addr)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_lan_wifi_ipconfig(addr: *mut u32, mask: *mut u32) -> i32 {
    let cfg = WIFI.load(Ordering::Acquire);
    if cfg == 0 {
        return -1;
    }
    unsafe {
        if !addr.is_null() {
            addr.write((cfg >> 32) as u32)
        }
        if !mask.is_null() {
            mask.write(cfg as u32)
        }
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_lan_peer_addresses(out: *mut u32, capacity: usize) -> usize {
    if (capacity != 0 && out.is_null()) || !wanted() || QUEUE.get().is_none() {
        return 0;
    }
    let mut n = 0;
    sync(|s| {
        if s.monitor.is_some() {
            n = s.cached.len();
            if capacity != 0 {
                n = n.min(capacity);
                unsafe { ptr::copy_nonoverlapping(s.cached.as_ptr(), out, n) }
            }
        }
    });
    n
}
#[unsafe(no_mangle)]
extern "C" fn dm_lan_apply_saved_peers() {
    if !wanted() {
        return;
    }
    unsafe {
        let key = c"DM_LAN_PEERS".as_ptr();
        if getenv(key).is_null() {
            let ignore = getenv(c"DM_SAVED_CHOICES".as_ptr());
            let bundle = CFBundleGetMainBundle();
            let domain = if bundle.is_null() {
                ptr::null()
            } else {
                CFBundleGetIdentifier(bundle)
            };
            if (ignore.is_null() || CStr::from_ptr(ignore) != c"0") && !domain.is_null() {
                CFPreferencesAppSynchronize(domain);
                let pool = objc_autoreleasePoolPush();
                let value = CFPreferencesCopyAppValue(string(c"launcher.DM_LAN_PEERS"), domain);
                if !value.is_null() {
                    let mut buf = [0; 256];
                    if CFGetTypeID(value) == CFStringGetTypeID()
                        && CFStringGetCString(value, buf.as_mut_ptr(), 256, 0x08000100) != 0
                        && buf[0] != 0
                    {
                        setenv(key, buf.as_ptr(), 0);
                    }
                    CFRelease(value)
                }
                objc_autoreleasePoolPop(pool)
            }
        }
    }
    if QUEUE.get().is_some() {
        sync(|s| {
            if s.monitor.is_some() {
                s.parse_explicit()
            }
        })
    }
}
#[repr(C)]
struct Hooks {
    start: extern "C" fn(),
    interface: extern "C" fn(u32) -> u32,
    addresses: unsafe extern "C" fn(*mut u32, usize) -> usize,
    wifi: unsafe extern "C" fn(*mut u32, *mut u32) -> i32,
}
#[unsafe(no_mangle)]
extern "C" fn dm_lan_hooks() -> Cf {
    static HOOKS: Hooks = Hooks {
        start: dm_lan_discovery_start,
        interface: dm_lan_peer_interface,
        addresses: dm_lan_peer_addresses,
        wifi: dm_lan_wifi_ipconfig,
    };
    ptr::from_ref(&HOOKS).cast()
}
