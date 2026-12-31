// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! IPv4 resolution for the guest socket ABI. Only online names enter the
//! serial DNSService queue. Literal addresses are parsed locally in every mode.
use core::{
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    mem::{offset_of, size_of},
    ptr::{self, null_mut},
    sync::atomic::{
        AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Relaxed},
    },
};
use std::sync::{Condvar, Mutex, OnceLock};

type Ptr = *mut c_void;
type Text = *const c_char;
type Reply = unsafe extern "C" fn(Ptr, u32, u32, i32, Text, *const c_void, u32, Ptr);
const MAX_HOST: usize = 1025;
const LIMIT: usize = 64;
const ONLINE: i32 = 2;
const IPV4: i32 = 2;

// Horizon's AiErrno values and Linux socket errno values are different.
const EAI_AGAIN: i32 = 2;
const EAI_BADFLAGS: i32 = 3;
const EAI_FAIL: i32 = 4;
const EAI_FAMILY: i32 = 5;
const EAI_MEMORY: i32 = 6;
const EAI_NONAME: i32 = 8;
const EAI_SERVICE: i32 = 9;
const EAI_SOCKTYPE: i32 = 10;
const EAI_SYSTEM: i32 = 11;
const EAI_PROTOCOL: i32 = 13;

const NO_ADDRESS: i32 = -1;
const EIO: i32 = 5;
const EAGAIN: i32 = 11;
const ENOMEM: i32 = 12;
const EACCES: i32 = 13;
const EFAULT: i32 = 14;
const EINVAL: i32 = 22;
const EOVERFLOW: i32 = 75;
const EOPNOTSUPP: i32 = 95;
const ENETDOWN: i32 = 100;
const ETIMEDOUT: i32 = 110;
const ECANCELED: i32 = 125;

const PASSIVE: i32 = 1;
const CANONNAME: i32 = 2;
const NUMERICHOST: i32 = 4;
const NUMERICSERV: i32 = 8;
const ADDRCONFIG: i32 = 0x400;

#[repr(C)]
struct Service {
    name: Text,
    aliases: *const Text,
    port: i32,
    protocol: Text,
}

// Darwin sockaddr_in and the guest's IPv4 address have the same byte layout.
#[repr(C)]
struct Address {
    len: u8,
    family: u8,
    port: u16,
    address: u32,
    zero: [u8; 8],
}

unsafe extern "C" {
    fn dm_net_mode() -> i32;
    fn dm_net_enabled() -> i32;
    fn dm_sk_set_errno(error: i32);
    fn dm_thread_native_wait(entering: i32);
    fn guest_sym(name: Text) -> Ptr;
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn free(p: Ptr);
    fn strnlen(s: Text, max: usize) -> usize;
    fn inet_pton(family: i32, src: Text, dest: *mut u32) -> i32;
    fn getservbyname(name: Text, protocol: Text) -> *const Service;
    fn dispatch_queue_create(label: Text, attr: Ptr) -> Ptr;
    fn dispatch_async_f(queue: Ptr, context: Ptr, work: unsafe extern "C" fn(Ptr));
    fn DNSServiceGetAddrInfo(
        service: *mut Ptr,
        flags: u32,
        interface: u32,
        protocol: u32,
        name: Text,
        callback: Reply,
        context: Ptr,
    ) -> i32;
    fn DNSServiceSetDispatchQueue(service: Ptr, queue: Ptr) -> i32;
    fn DNSServiceRefDeallocate(service: Ptr);
}

fn queue() -> Option<Ptr> {
    static QUEUE: OnceLock<usize> = OnceLock::new();
    let q = *QUEUE.get_or_init(|| unsafe {
        dispatch_queue_create(c"org.nxnative.resolver".as_ptr(), null_mut()) as usize
    });
    (q != 0).then_some(q as Ptr)
}

fn dns_error(error: i32) -> i32 {
    match error {
        -65554 | -65538 => NO_ADDRESS, // NoSuchRecord, NoSuchName
        -65539 => ENOMEM,
        -65540 | -65543 => EINVAL, // BadParam, BadFlags
        -65544 => EOPNOTSUPP,
        -65563 => ENETDOWN,
        -65568 => ETIMEDOUT,
        -65570 | -65571 => EACCES, // PolicyDenied, NotPermitted
        _ => EIO,
    }
}

#[derive(Clone, Copy)]
struct Addresses {
    values: [u32; LIMIT],
    len: usize,
}

impl Addresses {
    const EMPTY: Self = Self {
        values: [0; LIMIT],
        len: 0,
    };

    fn one(address: u32) -> Self {
        let mut result = Self::EMPTY;
        result.values[0] = address;
        result.len = 1;
        result
    }

    fn update(&mut self, flags: u32, value: u32) -> Option<i32> {
        const MORE_COMING: u32 = 1;
        const ADD: u32 = 2;
        let index = self.values[..self.len].iter().position(|&a| a == value);
        match (flags & ADD != 0, index) {
            (true, None) => {
                if self.len == LIMIT {
                    return Some(EOVERFLOW);
                }
                self.values[self.len] = value;
                self.len += 1;
            }
            (false, Some(i)) => {
                self.len -= 1;
                self.values[i] = self.values[self.len];
            }
            _ => {}
        }
        (flags & MORE_COMING == 0).then_some(if self.len == 0 { NO_ADDRESS } else { 0 })
    }
}

struct State {
    service: Ptr,
    addresses: Addresses,
    done: Option<i32>,
}

// Only the serial dispatch queue accesses the DNSServiceRef. All other
// fields, including the result read by the waiting guest, are mutex-protected.
unsafe impl Send for State {}

struct Job {
    refs: AtomicUsize,
    id: u32,
    name: [u8; MAX_HOST],
    state: Mutex<State>,
    changed: Condvar,
}

// Stable Arc::new aborts on allocation failure. The resolver must instead
// return ENOMEM, including when the host cannot allocate the job itself.
// Each holder owns one reference. An enqueued dispatch owns one until its
// callback recovers it with from_context.
struct JobRef(ptr::NonNull<Job>);

// Job fields are immutable or synchronized. The last holder releases the
// allocation only after all other holders have finished using it.
unsafe impl Send for JobRef {}

impl JobRef {
    fn new(job: Job) -> Result<Self, i32> {
        let p = ptr::NonNull::new(unsafe { calloc(1, size_of::<Job>()) }.cast::<Job>())
            .ok_or(ENOMEM)?;
        unsafe { p.as_ptr().write(job) };
        Ok(Self(p))
    }

    unsafe fn from_context(context: Ptr) -> Self {
        Self(unsafe { ptr::NonNull::new_unchecked(context.cast()) })
    }
}

impl core::ops::Deref for JobRef {
    type Target = Job;
    fn deref(&self) -> &Job {
        unsafe { self.0.as_ref() }
    }
}

impl Clone for JobRef {
    fn clone(&self) -> Self {
        self.refs.fetch_add(1, Relaxed);
        Self(self.0)
    }
}

impl Drop for JobRef {
    fn drop(&mut self) {
        if self.refs.fetch_sub(1, AcqRel) == 1 {
            unsafe {
                ptr::drop_in_place(self.0.as_ptr());
                free(self.0.as_ptr().cast());
            }
        }
    }
}

static JOBS: Mutex<[Option<JobRef>; 64]> = Mutex::new([const { None }; 64]);

impl Job {
    // Called on the serial queue. Take down the service and retire the slot
    // before allowing the waiting thread to read the answers.
    fn finish(&self, error: i32) {
        let mut state = self.state.lock().unwrap();
        if state.done.is_some() {
            return;
        }
        if !state.service.is_null() {
            unsafe { DNSServiceRefDeallocate(state.service) };
            state.service = null_mut();
        }
        let mut jobs = JOBS.lock().unwrap();
        if let Some(slot) = jobs
            .iter_mut()
            .find(|slot| slot.as_deref().is_some_and(|job| ptr::eq(job, self)))
        {
            *slot = None;
        }
        drop(jobs);
        state.done = Some(error);
        self.changed.notify_one();
    }

    fn wait(&self) -> Result<Addresses, i32> {
        let mut state = self.state.lock().unwrap();
        if state.done.is_none() {
            unsafe { dm_thread_native_wait(1) };
            state = self
                .changed
                .wait_while(state, |s| s.done.is_none())
                .unwrap();
            unsafe { dm_thread_native_wait(0) };
        }
        match state.done.unwrap() {
            0 => Ok(state.addresses),
            error => Err(error),
        }
    }
}

// The first dispatch and each cancel own an independent strong reference.
// DNS callbacks borrow the active registry entry until deallocation on this
// queue, then use their own reference to finish safely as the caller wakes.
unsafe extern "C" fn reply(
    _: Ptr,
    flags: u32,
    _: u32,
    error: i32,
    _: Text,
    address: *const c_void,
    _: u32,
    context: Ptr,
) {
    let address = address.cast::<Address>();
    let job =
        unsafe { JobRef::clone(&core::mem::ManuallyDrop::new(JobRef::from_context(context))) };
    let status = if error != 0 {
        Some(dns_error(error))
    } else if address.is_null()
        || unsafe {
            (*address).family != IPV4 as u8 || usize::from((*address).len) < size_of::<Address>()
        }
    {
        Some(EINVAL)
    } else {
        let value = unsafe { (*address).address };
        job.state.lock().unwrap().addresses.update(flags, value)
    };
    if let Some(error) = status {
        job.finish(error);
    }
}

unsafe extern "C" fn start(context: Ptr) {
    const TIMEOUT: u32 = 0x10000;
    const DNS_IPV4: u32 = 1;
    let job = unsafe { JobRef::from_context(context) };
    let mut service = null_mut();
    let error = unsafe {
        DNSServiceGetAddrInfo(
            &mut service,
            TIMEOUT,
            0,
            DNS_IPV4,
            job.name.as_ptr().cast(),
            reply,
            context,
        )
    };
    if error != 0 {
        // On failure even a non-null output does not belong to us.
        job.finish(dns_error(error));
    } else if service.is_null() {
        job.finish(EINVAL);
    } else {
        job.state.lock().unwrap().service = service;
        let error = unsafe { DNSServiceSetDispatchQueue(service, queue().unwrap()) };
        if error != 0 {
            job.finish(dns_error(error));
        }
    }
}

unsafe extern "C" fn cancel(context: Ptr) {
    let job = unsafe { JobRef::from_context(context) };
    job.finish(ECANCELED);
}

fn submit(queue: Ptr, job: &JobRef, work: unsafe extern "C" fn(Ptr)) {
    let owned = core::mem::ManuallyDrop::new(job.clone());
    let context = owned.0.as_ptr().cast();
    unsafe { dispatch_async_f(queue, context, work) };
}

fn query(name: &CStr, id: u32) -> Result<Addresses, i32> {
    if unsafe { dm_net_mode() } != ONLINE {
        return Err(ENETDOWN);
    }
    let queue = queue().ok_or(ENOMEM)?;
    let mut copy = [0; MAX_HOST];
    copy[..name.count_bytes()].copy_from_slice(name.to_bytes());
    let job = JobRef::new(Job {
        refs: AtomicUsize::new(1),
        id,
        name: copy,
        state: Mutex::new(State {
            service: null_mut(),
            addresses: Addresses::EMPTY,
            done: None,
        }),
        changed: Condvar::new(),
    })?;
    {
        // Enqueue the start before any Cancel can see this job.
        let mut jobs = JOBS.lock().unwrap();
        let slot = jobs.iter_mut().find(|s| s.is_none()).ok_or(EAGAIN)?;
        *slot = Some(job.clone());
        submit(queue, &job, start);
    }
    job.wait()
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_request_cancel_handle() -> u32 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if unsafe { dm_net_mode() } != ONLINE {
        unsafe { dm_sk_set_errno(ENETDOWN) };
    } else if let Ok(id) = NEXT.try_update(Relaxed, Relaxed, |n| {
        (n <= u64::from(u32::MAX)).then_some(n + 1)
    }) {
        return id as u32;
    } else {
        unsafe { dm_sk_set_errno(EAGAIN) };
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_cancel(id: u32) -> i32 {
    if unsafe { dm_net_mode() } != ONLINE {
        unsafe { dm_sk_set_errno(ENETDOWN) };
        return -1;
    }
    if id == 0 {
        unsafe { dm_sk_set_errno(EINVAL) };
        return 0;
    }
    let Some(queue) = queue() else {
        unsafe { dm_sk_set_errno(ENOMEM) };
        return -1;
    };
    for job in JOBS
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .filter(|job| job.id == id)
    {
        submit(queue, job, cancel);
    }
    0
}

unsafe fn bounded_host<'a>(name: Text) -> Option<&'a CStr> {
    if name.is_null() || unsafe { strnlen(name, MAX_HOST) } == MAX_HOST {
        return None;
    }
    Some(unsafe { CStr::from_ptr(name) })
}

fn literal(name: &CStr) -> Option<Addresses> {
    let mut address = 0;
    (unsafe { inet_pton(IPV4, name.as_ptr(), &mut address) } == 1).then(|| Addresses::one(address))
}

#[repr(C)]
struct HostEntry {
    name: Text,
    aliases: *mut Ptr,
    family: i32,
    length: i32,
    addresses: *mut Ptr,
}

#[repr(C)]
struct HostStorage {
    entry: HostEntry,
    name: [u8; MAX_HOST],
    aliases: [Ptr; 1],
    addresses: [Ptr; LIMIT + 1],
    data: [u32; LIMIT],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_gethostbyname(name: Text, id: u32) -> Ptr {
    let Some(name) = (unsafe { bounded_host(name) }) else {
        unsafe { dm_sk_set_errno(EINVAL) };
        return null_mut();
    };
    let addresses = match literal(name).map_or_else(|| query(name, id), Ok) {
        Ok(addresses) => addresses,
        Err(error) => {
            if error != NO_ADDRESS {
                unsafe { dm_sk_set_errno(error) };
            }
            return null_mut();
        }
    };
    // A successful lookup replaces this thread's previous entry. Keep a
    // local copy first in case the caller passed the previous name back.
    let mut copy = [0; MAX_HOST];
    copy[..name.count_bytes()].copy_from_slice(name.to_bytes());
    thread_local! {
        static HOST: UnsafeCell<HostStorage> = const { UnsafeCell::new(unsafe { core::mem::zeroed() }) };
    }
    HOST.with(|host| unsafe {
        let p = host.get();
        p.write_bytes(0, 1);
        (*p).name = copy;
        let data = (&raw mut (*p).data).cast::<u32>();
        for (i, &address) in addresses.values[..addresses.len].iter().enumerate() {
            data.add(i).write(address);
            (*p).addresses[i] = data.add(i).cast();
        }
        (*p).entry = HostEntry {
            name: (&raw const (*p).name).cast(),
            aliases: (&raw mut (*p).aliases).cast(),
            family: IPV4,
            length: 4,
            addresses: (&raw mut (*p).addresses).cast(),
        };
        p.cast()
    })
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Hints {
    flags: i32,
    family: i32,
    kind: i32,
    protocol: i32,
}

impl Hints {
    fn validate(self, host: Text, service: Text) -> Result<(), i32> {
        if !matches!(self.family, 0 | IPV4) {
            return Err(EAI_FAMILY);
        }
        if !matches!(self.kind, 0..=2) {
            return Err(EAI_SOCKTYPE);
        }
        if !matches!(self.protocol, 0 | 6 | 17) {
            return Err(EAI_PROTOCOL);
        }
        if matches!((self.kind, self.protocol), (1, 17) | (2, 6)) {
            return Err(EAI_SOCKTYPE);
        }
        if self.flags & !(PASSIVE | CANONNAME | NUMERICHOST | NUMERICSERV | ADDRCONFIG) != 0 {
            return Err(EAI_BADFLAGS);
        }
        if host.is_null() {
            if service.is_null() {
                return Err(EAI_NONAME);
            }
            if self.flags & CANONNAME != 0 {
                return Err(EAI_BADFLAGS);
            }
        }
        Ok(())
    }

    unsafe fn port(self, service: Text) -> Result<u16, i32> {
        if service.is_null() || unsafe { *service } == 0 {
            return Ok(0);
        }
        let bytes = unsafe { CStr::from_ptr(service) }.to_bytes();
        if bytes[0].is_ascii_digit()
            && let Ok(text) = core::str::from_utf8(bytes)
            && let Ok(port) = text.parse::<u16>()
        {
            return Ok(port.to_be());
        }
        if self.flags & NUMERICSERV != 0 {
            return Err(EAI_NONAME);
        }
        let protocol = if self.kind == 2 { c"udp" } else { c"tcp" };
        let entry = unsafe { getservbyname(service, protocol.as_ptr()) };
        if entry.is_null() {
            Err(EAI_SERVICE)
        } else {
            Ok(unsafe { (*entry).port } as u16)
        }
    }

    fn addresses(self, name: Option<&CStr>) -> Result<Addresses, i32> {
        let Some(name) = name else {
            let address = if self.flags & PASSIVE != 0 {
                0
            } else {
                0x7f00_0001_u32
            };
            return Ok(Addresses::one(address.to_be()));
        };
        if let Some(addresses) = literal(name) {
            return Ok(addresses);
        }
        if self.flags & NUMERICHOST != 0 {
            return Err(EAI_NONAME);
        }
        if unsafe { dm_net_mode() } != ONLINE {
            return Err(EAI_FAIL);
        }
        query(name, 0).map_err(|error| match error {
            NO_ADDRESS => EAI_NONAME,
            ETIMEDOUT | EAGAIN => EAI_AGAIN,
            ENOMEM => EAI_MEMORY,
            _ => {
                unsafe { dm_sk_set_errno(error) };
                EAI_SYSTEM
            }
        })
    }
}

#[repr(C)]
struct Node {
    hints: Hints,
    len: u32,
    pad: u32,
    // Horizon puts the address first. SDK 4 puts the canonical name first.
    fields: [Ptr; 2],
    next: *mut Node,
}

const _: () = {
    assert!(size_of::<Address>() == 16 && size_of::<Hints>() == 16);
    assert!(
        size_of::<Node>() == 48 && offset_of!(Node, fields) == 24 && offset_of!(Node, next) == 40
    );
    assert!(size_of::<HostEntry>() == 32 && offset_of!(HostEntry, addresses) == 24);
};

fn sdk4(layout: i32) -> Result<bool, i32> {
    if layout != 2 {
        return Ok(layout == 1);
    }
    // The C entry uses plain addrinfo whenever that overload is imported.
    let plain = unsafe { guest_sym(c"_ZN2nn6socket11GetAddrInfoEPKcS2_PK8addrinfoPPS3_".as_ptr()) };
    let modern =
        unsafe { guest_sym(c"_ZN2nn6socket11GetAddrInfoEPKcS2_PKNS0_8AddrInfoEPPS3_".as_ptr()) };
    if plain.is_null() && modern.is_null() {
        Err(EAI_FAIL)
    } else {
        Ok(!plain.is_null())
    }
}

// A private prefix links the live allocations so frees of unfamiliar
// pointers and repeated frees never dereference a caller-supplied pointer.
#[repr(C)]
struct Answer {
    next: *mut Answer,
}

struct Answers(*mut Answer);
// Only the list lock gives access to the private prefix.
unsafe impl Send for Answers {}
static ANSWERS: Mutex<Answers> = Mutex::new(Answers(null_mut()));

fn answer(
    hints: Hints,
    port: u16,
    addresses: Addresses,
    name: Option<&CStr>,
    sdk4: bool,
) -> Result<Ptr, i32> {
    let per = if hints.kind == 0 { 2 } else { 1 };
    let count = addresses.len * per;
    let canonical = name
        .filter(|_| hints.flags & CANONNAME != 0)
        .map(CStr::to_bytes_with_nul);
    // Bounded by 128 nodes and MAX_HOST bytes for the name. Node and
    // Address arrays follow an aligned header in one guest-visible block.
    let bytes = size_of::<Answer>()
        + count * (size_of::<Node>() + size_of::<Address>())
        + canonical.map_or(0, <[u8]>::len);
    let header = unsafe { calloc(1, bytes) }.cast::<Answer>();
    if header.is_null() {
        return Err(EAI_MEMORY);
    }
    unsafe {
        let nodes = header.add(1).cast::<Node>();
        let addrs = nodes.add(count).cast::<Address>();
        let mut canon = null_mut();
        if let Some(bytes) = canonical {
            let dest = addrs.add(count).cast::<u8>();
            ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
            canon = dest.cast();
        }
        for i in 0..count {
            let kind = if hints.kind == 0 {
                1 + (i % 2) as i32
            } else {
                hints.kind
            };
            let protocol = match (hints.protocol, kind) {
                (0, 1) => 6,
                (0, _) => 17,
                (p, _) => p,
            };
            let addr = addrs.add(i);
            addr.write(Address {
                len: 16,
                family: IPV4 as u8,
                port,
                address: addresses.values[i / per],
                zero: [0; 8],
            });
            nodes.add(i).write(Node {
                hints: Hints {
                    family: IPV4,
                    kind,
                    protocol,
                    ..hints
                },
                len: 16,
                pad: 0,
                fields: if sdk4 {
                    [canon, addr.cast()]
                } else {
                    [addr.cast(), canon]
                },
                next: if i + 1 < count {
                    nodes.add(i + 1)
                } else {
                    null_mut()
                },
            });
            canon = null_mut();
        }
        let mut answers = ANSWERS.lock().unwrap();
        header.write(Answer { next: answers.0 });
        answers.0 = header;
        Ok(nodes.cast())
    }
}

unsafe fn resolve(
    host: Text,
    service: Text,
    hints: *const c_void,
    layout: i32,
) -> Result<Ptr, i32> {
    if unsafe { dm_net_enabled() } == 0 {
        return Err(EAI_FAIL);
    }
    let sdk4 = sdk4(layout)?;
    let hints = if hints.is_null() {
        Hints::default()
    } else {
        unsafe { hints.cast::<Hints>().read_unaligned() }
    };
    hints.validate(host, service)?;
    let port = unsafe { hints.port(service) }?;
    let name = if host.is_null() {
        None
    } else {
        Some(unsafe { bounded_host(host) }.ok_or(EAI_NONAME)?)
    };
    answer(hints, port, hints.addresses(name)?, name, sdk4)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_net_getaddrinfo(
    host: Text,
    service: Text,
    hints: *const c_void,
    result: *mut Ptr,
    layout: i32,
) -> i32 {
    if result.is_null() {
        unsafe { dm_sk_set_errno(EFAULT) };
        return EAI_SYSTEM;
    }
    unsafe { result.write_unaligned(null_mut()) };
    match unsafe { resolve(host, service, hints, layout) } {
        Ok(root) => {
            unsafe { result.write_unaligned(root) };
            0
        }
        Err(code) => code,
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_freeaddrinfo(result: Ptr) {
    if result.is_null() {
        return;
    }
    let mut answers = ANSWERS.lock().unwrap();
    let mut link = &mut answers.0;
    while !link.is_null() {
        let header = *link;
        unsafe {
            if header.add(1).cast::<c_void>() == result {
                *link = (*header).next;
                drop(answers);
                free(header.cast());
                return;
            }
            link = &mut (*header).next;
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_net_gai_strerror(code: i32) -> Text {
    match code {
        0 => c"Success",
        EAI_AGAIN => c"Temporary failure in name resolution",
        EAI_BADFLAGS => c"Invalid value for ai_flags",
        EAI_FAIL => c"Non-recoverable failure in name resolution",
        EAI_FAMILY => c"ai_family not supported",
        EAI_MEMORY => c"Memory allocation failure",
        EAI_NONAME => c"hostname nor servname provided, or not known",
        EAI_SERVICE => c"servname not supported for ai_socktype",
        EAI_SOCKTYPE => c"ai_socktype not supported",
        EAI_SYSTEM => c"System error returned in errno",
        EAI_PROTOCOL => c"Resolved protocol is unknown",
        _ => c"Unknown error",
    }
    .as_ptr()
}
