// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! macOS nn::ssl service. SecureTransport adopts the guest's connected stream
//! through I/O callbacks. Apple SecTrust validates the peer on every handshake,
//! including session resumption. The registry never dereferences guest keys.
use crate::metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send};
use std::{
    collections::BTreeMap,
    ffi::{CString, c_char, c_void},
    ptr::{self, null, null_mut},
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, AtomicI16, AtomicI32, AtomicU32, AtomicU64, Ordering::SeqCst},
    },
};

type Ref = *const c_void;
type Text = *const c_char;
const FAIL: u32 = 0x2a2;
const BAD_POINTER: u32 = 0xe27b;
const NO_SOCKET: u32 = 0xce7b;
const BAD_SOCKET: u32 = 0xd47b;
const WOULD_BLOCK: u32 = 0x1987b;
const TIMEOUT: u32 = 0x19a7b;
const MAX_IMPORT: u32 = 4 * 1024 * 1024;
const RECORD: usize = 16384;
const CHAIN: u64 = u64::from_le_bytes(*b"CertChMN");

// SecureTransport.h, SecBase.h, SecProtocolTypes.h (arm64 macOS).
const SSL_BLOCKED: i32 = -9803;
const SSL_GRACEFUL: i32 = -9805;
const SSL_ABORT: i32 = -9806;
const SSL_INVALID_CHAIN: i32 = -9807;
const SSL_AUTH_COMPLETED: i32 = -9841;
const TLS10: i32 = 4;
const TLS11: i32 = 7;
const TLS12: i32 = 8;
const BREAK_ON_SERVER_AUTH: i32 = 0;
const SEND_ONE_BYTE_RECORD: i32 = 4;
const SESSION_TICKETS: i32 = 9;

const POLLIN: i16 = 1;
const POLLOUT: i16 = 4;
const POLLERR: i16 = 8;
const POLLHUP: i16 = 16;
const POLLNVAL: i16 = 32;
const EINTR: i32 = 4;
const EAGAIN: i32 = 35;
#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn dm_net_mode() -> i32;
    fn dm_net_dup_native(guest: i32, generation: *mut u64) -> i32;
    fn dm_net_close_generation(guest: i32, generation: u64) -> i32;
    fn dm_guest_write_prepare(dest: Id, len: usize);
    fn dm_thread_native_wait(entering: i32);
    fn __error() -> *mut i32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn inet_pton(family: i32, name: Text, address: *mut u32) -> i32;
    fn getsockopt(fd: i32, level: i32, name: i32, data: Id, size: *mut u32) -> i32;
    fn getpeername(fd: i32, address: Id, size: *mut u32) -> i32;
    fn close(fd: i32) -> i32;
    fn recv(fd: i32, data: Id, len: usize, flags: i32) -> isize;
    fn send(fd: i32, data: Ref, len: usize, flags: i32) -> isize;
    fn poll(fds: *mut PollFd, count: u32, timeout: i32) -> i32;

    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn CFRelease(value: Ref);
    fn CFRetain(value: Ref) -> Ref;
    fn CFDataCreate(alloc: Ref, bytes: *const u8, len: isize) -> Ref;
    fn CFDataGetLength(data: Ref) -> isize;
    fn CFDataGetBytePtr(data: Ref) -> *const u8;
    fn CFArrayCreateMutable(alloc: Ref, cap: isize, callbacks: Ref) -> Ref;
    fn CFArrayAppendValue(array: Ref, value: Ref);
    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
    fn CFDictionaryCreate(
        alloc: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: Ref,
        value_callbacks: Ref,
    ) -> Ref;
    static kCFTypeArrayCallBacks: u8;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    static kCFBooleanTrue: Ref;

    static kSecImportExportPassphrase: Ref;
    static kSecImportToMemoryOnly: Ref;
    static kSecImportItemIdentity: Ref;
    fn SecPKCS12Import(data: Ref, options: Ref, items: *mut Ref) -> i32;
    fn SecCertificateCreateWithData(alloc: Ref, data: Ref) -> Ref;
    fn SecCertificateCopyData(cert: Ref) -> Ref;
    fn SecPolicyCreateSSL(server: u8, host: Ref) -> Ref;
    fn SecTrustSetPolicies(trust: Ref, policy: Ref) -> i32;
    fn SecTrustSetNetworkFetchAllowed(trust: Ref, allowed: u8) -> i32;
    fn SecTrustSetAnchorCertificates(trust: Ref, anchors: Ref) -> i32;
    fn SecTrustSetAnchorCertificatesOnly(trust: Ref, only: u8) -> i32;
    fn SecTrustEvaluateWithError(trust: Ref, error: *mut Ref) -> bool;
    fn SecTrustGetCertificateCount(trust: Ref) -> isize;
    fn SecTrustGetCertificateAtIndex(trust: Ref, index: isize) -> Ref;

    fn SSLCreateContext(allocator: Ref, side: i32, kind: i32) -> Ref;
    fn SSLSetProtocolVersionMin(tls: Ref, version: i32) -> i32;
    fn SSLSetProtocolVersionMax(tls: Ref, version: i32) -> i32;
    fn SSLSetSessionOption(tls: Ref, option: i32, enabled: u8) -> i32;
    fn SSLSetIOFuncs(
        tls: Ref,
        read: unsafe extern "C" fn(Ref, Id, *mut usize) -> i32,
        write: unsafe extern "C" fn(Ref, Ref, *mut usize) -> i32,
    ) -> i32;
    fn SSLSetConnection(tls: Ref, connection: Ref) -> i32;
    fn SSLSetPeerDomainName(tls: Ref, name: Text, len: usize) -> i32;
    fn SSLSetPeerID(tls: Ref, peer: Ref, len: usize) -> i32;
    fn SSLSetALPNProtocols(tls: Ref, protocols: Ref) -> i32;
    fn SSLCopyALPNProtocols(tls: Ref, protocols: *mut Ref) -> i32;
    fn SSLCopyPeerTrust(tls: Ref, trust: *mut Ref) -> i32;
    fn SSLHandshake(tls: Ref) -> i32;
    fn SSLSetError(tls: Ref, error: i32) -> i32;
    fn SSLGetNegotiatedCipher(tls: Ref, cipher: *mut u16) -> i32;
    fn SSLGetNegotiatedProtocolVersion(tls: Ref, version: *mut i32) -> i32;
    fn SSLGetBufferedReadSize(tls: Ref, size: *mut usize) -> i32;
    fn SSLRead(tls: Ref, buf: Id, capacity: usize, count: *mut usize) -> i32;
    fn SSLWrite(tls: Ref, buf: Ref, size: usize, count: *mut usize) -> i32;
    fn SSLClose(tls: Ref) -> i32;
}

struct Pool(Id);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

#[derive(Default)]
struct Cf(Ref);
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}
// SAFETY: +1 references are immutable or used under the owning context or
// connection mutex. Mutable arrays are populated before publication.
unsafe impl Send for Cf {}

fn array() -> Cf {
    Cf(unsafe { CFArrayCreateMutable(null(), 0, (&raw const kCFTypeArrayCallBacks).cast()) })
}

const ASCII: usize = 1;
const LATIN1: usize = 5;
fn string(bytes: &[u8], encoding: usize) -> Owned {
    unsafe {
        let obj = send!(objc_getClass(c"NSString".as_ptr()), c"alloc"; Id);
        Owned(
            send!(obj, c"initWithBytes:length:encoding:", *const u8 => bytes.as_ptr(), usize => bytes.len(), usize => encoding; Id),
        )
    }
}

// Match dm_host_mutex_lock. The scheduler observes the same per-thread
// dm_host_work counter while a contended lock blocks its guest core.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(err)) => err.into_inner(),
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
            let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
            (*work).fetch_sub(1, SeqCst);
            guard
        },
    }
}

#[derive(Default)]
struct Imports {
    anchors: BTreeMap<u64, Vec<Cf>>,
    identity: Option<(u64, Cf)>,
}
struct Context {
    id: u64,
    version: u32,
    imports: Mutex<Imports>,
}
struct Registry {
    next: u64,
    contexts: BTreeMap<usize, Arc<Context>>,
    connections: BTreeMap<usize, Arc<Connection>>,
}
static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    next: 0,
    contexts: BTreeMap::new(),
    connections: BTreeMap::new(),
});
impl Registry {
    fn allocate(&mut self) -> u64 {
        self.next = self.next.wrapping_add(1);
        self.next
    }
}

fn context(key: Id) -> Option<Arc<Context>> {
    lock(&REGISTRY).contexts.get(&key.addr()).cloned()
}
fn connection(key: Id) -> Option<Arc<Connection>> {
    lock(&REGISTRY).connections.get(&key.addr()).cloned()
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_context_create(object: Id, version: u32) -> u32 {
    if object.is_null() {
        return BAD_POINTER;
    }
    // Ignore the upper SDK tag. SecureTransport has no TLS 1.3-only mode.
    let version = version & 0xffff;
    if version & !(1 | 8 | 16 | 32 | 64) != 0 || version & (1 | 8 | 16 | 32) == 0 {
        return FAIL;
    }
    let mut registry = lock(&REGISTRY);
    if registry.contexts.len() >= 64 || registry.contexts.contains_key(&object.addr()) {
        return FAIL;
    }
    let id = registry.allocate();
    registry.contexts.insert(
        object.addr(),
        Arc::new(Context {
            id,
            version,
            imports: Mutex::default(),
        }),
    );
    0
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_context_destroy(object: Id) -> u32 {
    if object.is_null() {
        return BAD_POINTER;
    }
    let _pool = Pool::new();
    let mut registry = lock(&REGISTRY);
    let Some(ctx) = registry.contexts.get(&object.addr()) else {
        return FAIL;
    };
    if registry
        .connections
        .values()
        .any(|c| Arc::ptr_eq(&c.context, ctx))
    {
        return FAIL;
    }
    registry.contexts.remove(&object.addr());
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_context_id(object: Id, out: *mut u64) -> u32 {
    if object.is_null() || out.is_null() {
        return BAD_POINTER;
    }
    unsafe { out.write_unaligned(context(object).map_or(0, |c| c.id)) };
    0
}

fn certificates(bytes: &[u8], format: i32) -> Option<Vec<Cf>> {
    const START: &[u8] = b"-----BEGIN CERTIFICATE-----";
    const END: &[u8] = b"-----END CERTIFICATE-----";
    let mut list = Vec::new();
    unsafe {
        if format == 2 {
            let data = Cf(CFDataCreate(null(), bytes.as_ptr(), bytes.len() as isize));
            if data.0.is_null() {
                return None;
            }
            let cert = Cf(SecCertificateCreateWithData(null(), data.0));
            return (!cert.0.is_null()).then(|| vec![cert]);
        }
        // A byte search keeps the original Latin-1 offsets even when
        // non-ASCII comments occur outside the PEM blocks.
        let mut rest = bytes;
        while let Some(start) = rest.windows(START.len()).position(|w| w == START) {
            rest = &rest[start + START.len()..];
            let end = rest.windows(END.len()).position(|w| w == END)?;
            let payload = string(&rest[..end], LATIN1);
            if payload.0.is_null() {
                return None;
            }
            let obj = send!(objc_getClass(c"NSData".as_ptr()), c"alloc"; Id);
            let data = Owned(
                send!(obj, c"initWithBase64EncodedString:options:", Id => payload.0, usize => 1; Id),
            );
            if data.0.is_null() {
                return None;
            }
            let cert = Cf(SecCertificateCreateWithData(null(), data.0));
            if cert.0.is_null() {
                return None;
            }
            list.push(cert);
            rest = &rest[end + END.len()..];
        }
    }
    (!list.is_empty()).then_some(list)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_import_server(
    object: Id,
    out: *mut u64,
    bytes: Ref,
    size: u32,
    format: i32,
) -> u32 {
    if object.is_null() || out.is_null() || bytes.is_null() {
        return BAD_POINTER;
    }
    unsafe { out.write_unaligned(0) };
    if !(1..=MAX_IMPORT).contains(&size) || !matches!(format, 1 | 2) {
        return FAIL;
    }
    let _pool = Pool::new();
    let Some(ctx) = context(object) else {
        return FAIL;
    };
    let data = unsafe { std::slice::from_raw_parts(bytes.cast(), size as usize) };
    let Some(list) = certificates(data, format) else {
        return FAIL;
    };
    let id = lock(&REGISTRY).allocate();
    let mut imports = lock(&ctx.imports);
    if imports.anchors.len() >= 71 {
        return FAIL;
    }
    imports.anchors.insert(id, list);
    unsafe { out.write_unaligned(id) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_import_client(
    object: Id,
    out: *mut u64,
    bytes: Ref,
    size: u32,
    password: Text,
    pass_len: u32,
) -> u32 {
    if !out.is_null() {
        unsafe { out.write_unaligned(0) };
    }
    if object.is_null() || bytes.is_null() || (password.is_null() && pass_len != 0) {
        return BAD_POINTER;
    }
    // Offline setup only. Apple imports the identity in memory, never into a
    // keychain. No client identity is installed on the online transport.
    if unsafe { dm_net_mode() } == 2 || !(1..=MAX_IMPORT).contains(&size) || pass_len > 4096 {
        return FAIL;
    }
    let _pool = Pool::new();
    let Some(ctx) = context(object) else {
        return FAIL;
    };
    unsafe {
        let pass = string(
            if pass_len == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(password.cast(), pass_len as usize)
            },
            ASCII,
        );
        let data = Cf(CFDataCreate(null(), bytes.cast(), size as isize));
        if pass.0.is_null() || data.0.is_null() {
            return FAIL;
        }
        let opts = Cf(CFDictionaryCreate(
            null(),
            [kSecImportExportPassphrase, kSecImportToMemoryOnly].as_ptr(),
            [pass.0.cast_const(), kCFBooleanTrue].as_ptr(),
            2,
            (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
            (&raw const kCFTypeDictionaryValueCallBacks).cast(),
        ));
        let mut items = Cf::default();
        if opts.0.is_null()
            || SecPKCS12Import(data.0, opts.0, &mut items.0) != 0
            || items.0.is_null()
        {
            return FAIL;
        }
        for i in 0..CFArrayGetCount(items.0) {
            let identity =
                CFDictionaryGetValue(CFArrayGetValueAtIndex(items.0, i), kSecImportItemIdentity);
            if !identity.is_null() {
                let id = lock(&REGISTRY).allocate();
                let mut imports = lock(&ctx.imports);
                if imports.identity.is_some() {
                    return FAIL;
                }
                imports.identity = Some((id, Cf(CFRetain(identity))));
                if !out.is_null() {
                    out.write_unaligned(id);
                }
                return 0;
            }
        }
    }
    FAIL
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_remove_pki(object: Id, id: u64) -> u32 {
    if object.is_null() {
        return BAD_POINTER;
    }
    let _pool = Pool::new();
    let Some(ctx) = context(object) else {
        return FAIL;
    };
    let mut imports = lock(&ctx.imports);
    if imports.identity.as_ref().is_some_and(|(key, _)| *key == id) {
        imports.identity = None;
    } else if imports.anchors.remove(&id).is_none() {
        return FAIL;
    }
    0
}

// Keep callback state in its own allocation. A deferred close in Connection::drop
// can call back into the transport while Drop holds exclusive access to the
// Connection containing its handle. The callback address
// remains live through the last SSLClose and CFRelease, including when
// Destroy races a blocked read or write.
struct Transport {
    fd: AtomicI32,
    guest: AtomicI32,
    generation: AtomicU64,
    preserve: AtomicBool,
    closed: AtomicBool,
    wanted: AtomicI16,
}
struct Connection {
    id: u64,
    context: Arc<Context>,
    io: Arc<Transport>,
    session: Mutex<Session>,
    last: AtomicU32,
    verify_error: AtomicU32,
}

#[derive(Default)]
struct Session {
    tls: Cf,
    host: CString,
    mode: u32,
    verify_options: u32,
    cache: u32,
    timeout: u32,
    chain: bool,
    enable_alpn: bool,
    protocols: Cf,
    established: bool,
    verified: bool,
    rejected: bool,
    close_sent: bool,
    lookahead: Vec<u8>,
    pending: Vec<u8>,
    cert_buffer: Id,
    capacity: u32,
}
// SAFETY: the registered address is an opaque guest pointer. Only the
// caller's handshake writes it while holding the session lock.
unsafe impl Send for Session {}

fn clock_ms() -> u64 {
    unsafe { clock_gettime_nsec_np(6) / 1_000_000 }
}

impl Transport {
    fn descriptor(&self) -> i32 {
        self.fd.load(SeqCst)
    }
    fn is_closed(&self) -> bool {
        self.closed.load(SeqCst)
    }
    fn poll_once(&self, events: i16, timeout: i32) -> Result<(i32, i16), i32> {
        let mut p = PollFd {
            fd: self.descriptor(),
            events,
            revents: 0,
        };
        unsafe {
            dm_thread_native_wait(1);
            let n = poll(&mut p, 1, timeout);
            let err = *__error();
            dm_thread_native_wait(0);
            if n < 0 { Err(err) } else { Ok((n, p.revents)) }
        }
    }

    fn wait(&self, deadline: u64) -> u32 {
        loop {
            if self.is_closed() {
                return BAD_SOCKET;
            }
            let remaining = deadline.saturating_sub(clock_ms());
            if remaining == 0 {
                return TIMEOUT;
            }
            match self.poll_once(self.wanted.load(SeqCst), remaining.min(100) as i32) {
                Err(EINTR) => continue,
                Err(_) => return BAD_SOCKET,
                Ok(_) if self.is_closed() => return BAD_SOCKET,
                Ok((0, _)) => continue,
                Ok(_) => return 0,
            }
        }
    }
}

unsafe fn transport_io(reference: Ref, bytes: Id, size: *mut usize, reading: bool) -> i32 {
    unsafe {
        let io = &*reference.cast::<Transport>();
        let requested = *size;
        *size = 0;
        while *size < requested {
            if io.is_closed() {
                return SSL_ABORT;
            }
            let data = bytes.byte_add(*size);
            let n = if reading {
                recv(io.descriptor(), data, requested - *size, 0)
            } else {
                send(io.descriptor(), data, requested - *size, 0)
            };
            if n > 0 {
                *size += n as usize;
            } else if n < 0 && *__error() == EINTR {
                continue;
            } else if n < 0 && *__error() == EAGAIN {
                io.wanted
                    .store(if reading { POLLIN } else { POLLOUT }, SeqCst);
                return SSL_BLOCKED;
            } else {
                // Only a TLS close_notify is an orderly EOF.
                return SSL_ABORT;
            }
        }
    }
    0
}
unsafe extern "C" fn transport_read(ctx: Ref, buf: Id, size: *mut usize) -> i32 {
    unsafe { transport_io(ctx, buf, size, true) }
}
unsafe extern "C" fn transport_write(ctx: Ref, buf: Ref, size: *mut usize) -> i32 {
    unsafe { transport_io(ctx, buf.cast_mut(), size, false) }
}

fn result(status: i32) -> u32 {
    match status {
        0 => 0,
        SSL_BLOCKED => WOULD_BLOCK,
        _ => FAIL,
    }
}

impl Connection {
    fn record(&self, value: u32) -> u32 {
        self.last.store(value, SeqCst);
        value
    }
    fn shutdown(&self) {
        if let Ok(mut s) = self.session.try_lock() {
            if self.io.descriptor() >= 0 {
                s.notify_close();
            }
            self.io.closed.store(true, SeqCst);
        } else {
            self.io.closed.store(true, SeqCst);
        }
        if self.io.descriptor() >= 0 && !self.io.preserve.load(SeqCst) {
            let guest = self.io.guest.load(SeqCst);
            if guest >= 0 {
                unsafe { dm_net_close_generation(guest, self.io.generation.load(SeqCst)) };
            }
        }
    }
}
impl Session {
    fn notify_close(&mut self) {
        if !self.tls.0.is_null() && self.established && !self.rejected && !self.close_sent {
            unsafe { SSLClose(self.tls.0) };
            self.close_sent = true;
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let fd = self.io.descriptor();
        let s = self.session.get_mut().unwrap_or_else(|e| e.into_inner());
        // The last in-flight operation owns deferred close_notify for a
        // socket that must stay open on the guest side.
        if self.io.preserve.load(SeqCst) && fd >= 0 {
            self.io.closed.store(false, SeqCst);
            s.notify_close();
        }
        s.tls = Cf::default();
        if fd >= 0 {
            unsafe { close(fd) };
        }
    }
}

fn clear(reset_ids: bool) {
    let _pool = Pool::new();
    let connections = {
        let mut registry = lock(&REGISTRY);
        if reset_ids {
            registry.next = 0;
        }
        registry.contexts.clear();
        std::mem::take(&mut registry.connections)
    };
    for c in connections.values() {
        c.shutdown();
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_finalize() -> u32 {
    clear(false);
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_ssl_apple_teardown() {
    clear(true);
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_connection_create(object: Id, parent: Id) -> u32 {
    if object.is_null() || parent.is_null() {
        return BAD_POINTER;
    }
    if unsafe { dm_net_mode() } != 2 {
        return FAIL;
    }
    let mut registry = lock(&REGISTRY);
    let Some(context) = registry.contexts.get(&parent.addr()).cloned() else {
        return FAIL;
    };
    if registry.connections.contains_key(&object.addr())
        || registry.connections.len() >= 512
        || registry
            .connections
            .values()
            .filter(|c| Arc::ptr_eq(&c.context, &context))
            .count()
            >= 8
    {
        return FAIL;
    }
    let id = registry.allocate();
    registry.connections.insert(
        object.addr(),
        Arc::new(Connection {
            id,
            context,
            io: Arc::new(Transport {
                fd: AtomicI32::new(-1),
                guest: AtomicI32::new(-1),
                generation: AtomicU64::new(0),
                preserve: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                wanted: AtomicI16::new(0),
            }),
            session: Mutex::new(Session {
                mode: 1,
                verify_options: 3,
                timeout: 300_000,
                ..Session::default()
            }),
            last: AtomicU32::new(0),
            verify_error: AtomicU32::new(0),
        }),
    );
    0
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_connection_destroy(object: Id) -> u32 {
    if object.is_null() {
        return BAD_POINTER;
    }
    let _pool = Pool::new();
    let removed = lock(&REGISTRY).connections.remove(&object.addr());
    let Some(c) = removed else {
        return FAIL;
    };
    c.shutdown();
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_connection_id(object: Id, out: *mut u64, parent: bool) -> u32 {
    if object.is_null() || out.is_null() {
        return BAD_POINTER;
    }
    let _pool = Pool::new();
    unsafe {
        out.write_unaligned(
            connection(object).map_or(0, |c| if parent { c.context.id } else { c.id }),
        )
    };
    0
}

fn with_session(object: Id, op: impl FnOnce(&Connection, &mut Session) -> u32) -> u32 {
    if object.is_null() {
        return BAD_POINTER;
    }
    let _pool = Pool::new();
    let Some(c) = connection(object) else {
        return FAIL;
    };
    op(&c, &mut lock(&c.session))
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_set_socket(object: Id, guest: i32) -> u32 {
    with_session(object, |c, _| {
        let io = &c.io;
        if io.is_closed() || io.descriptor() >= 0 {
            return c.record(FAIL);
        }
        let mut generation = 0;
        unsafe {
            let fd = dm_net_dup_native(guest, &mut generation);
            let mut address = [0u64; 16];
            let mut kind = 0i32;
            // Darwin SOL_SOCKET, SO_TYPE, SOCK_STREAM, sockaddr_storage.
            if fd < 0
                || getsockopt(fd, 0xffff, 0x1008, (&raw mut kind).cast(), &mut 4) != 0
                || kind != 1
                || getpeername(fd, address.as_mut_ptr().cast(), &mut 128) != 0
            {
                if fd >= 0 {
                    close(fd);
                }
                return c.record(BAD_SOCKET);
            }
            io.guest.store(guest, SeqCst);
            io.generation.store(generation, SeqCst);
            io.fd.store(fd, SeqCst);
            if io.is_closed() {
                if !io.preserve.load(SeqCst) {
                    dm_net_close_generation(guest, generation);
                }
                return c.record(BAD_SOCKET);
            }
        }
        0
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_get_socket(object: Id, out: *mut i32) -> u32 {
    if object.is_null() || out.is_null() {
        return BAD_POINTER;
    }
    let _pool = Pool::new();
    let Some(c) = connection(object) else {
        return FAIL;
    };
    if c.io.descriptor() < 0 {
        return c.record(NO_SOCKET);
    }
    unsafe { out.write_unaligned(c.io.guest.load(SeqCst)) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_set_hostname(object: Id, name: Text, size: u32) -> u32 {
    if object.is_null() || name.is_null() {
        return BAD_POINTER;
    }
    if !(1..=255).contains(&size) {
        return FAIL;
    }
    let bytes = unsafe { std::slice::from_raw_parts(name.cast::<u8>(), size as usize) };
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if bytes.is_empty() || !bytes.iter().all(|b| (0x20..0x7f).contains(b)) {
        return FAIL;
    }
    let Ok(host) = CString::new(bytes) else {
        return FAIL;
    };
    with_session(object, |c, s| {
        if !s.tls.0.is_null() {
            return c.record(FAIL);
        }
        s.host = host;
        0
    })
}

// The SDK supplies writable guest buffers with the declared capacities.
unsafe fn copy_out(out: Id, bytes: &[u8]) {
    if !bytes.is_empty() {
        unsafe {
            dm_guest_write_prepare(out, bytes.len());
            ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast(), bytes.len());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_get_hostname(
    object: Id,
    out: *mut c_char,
    size: *mut u32,
    cap: u32,
) -> u32 {
    if out.is_null() || size.is_null() {
        return BAD_POINTER;
    }
    with_session(object, |_, s| unsafe {
        let bytes = s.host.as_bytes_with_nul();
        size.write_unaligned((bytes.len() - 1) as u32);
        if (cap as usize) < bytes.len() {
            return FAIL;
        }
        copy_out(out.cast(), bytes);
        0
    })
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_set_value(object: Id, property: i32, value: u32) -> u32 {
    with_session(object, |c, s| {
        match property {
            0 if matches!(value, 1 | 2) => s.mode = value,
            1 if s.tls.0.is_null() && matches!(value, 3 | 7) => s.verify_options = value,
            2 if s.tls.0.is_null() && value <= 2 => s.cache = value,
            3 if value != 0 => s.timeout = value,
            _ => return c.record(FAIL),
        }
        0
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_get_value(object: Id, property: i32, out: *mut u32) -> u32 {
    if out.is_null() {
        return BAD_POINTER;
    }
    with_session(object, |_, s| {
        let value = match property {
            0 => s.mode,
            1 => s.verify_options,
            2 => s.cache,
            3 => s.timeout,
            _ => return FAIL,
        };
        unsafe { out.write_unaligned(value) };
        0
    })
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_set_option(object: Id, option: i32, value: u32) -> u32 {
    with_session(object, |c, s| {
        let enabled = value & 1 != 0;
        match option {
            0 if c.io.descriptor() < 0 => c.io.preserve.store(enabled, SeqCst),
            1 => s.chain = enabled,
            2 if !enabled => {} // Verification is mandatory.
            3 if s.tls.0.is_null() => s.enable_alpn = enabled,
            _ => return FAIL,
        }
        0
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_get_option(object: Id, out: Id, option: i32) -> u32 {
    if out.is_null() {
        return BAD_POINTER;
    }
    with_session(object, |c, s| {
        let bit = match option {
            0 => c.io.preserve.load(SeqCst),
            1 => s.chain,
            2 => false,
            3 => s.enable_alpn,
            _ => return FAIL,
        };
        unsafe { out.cast::<u8>().write(bit.into()) };
        0
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_last_error(object: Id, out: *mut u32, verify: bool) -> u32 {
    if object.is_null() || out.is_null() {
        return BAD_POINTER;
    }
    let _pool = Pool::new();
    let Some(c) = connection(object) else {
        return FAIL;
    };
    unsafe {
        out.write_unaligned(if verify {
            c.verify_error.swap(0, SeqCst)
        } else {
            c.last.load(SeqCst)
        })
    };
    0
}

fn check(status: i32) -> Result<(), u32> {
    if status == 0 {
        Ok(())
    } else {
        Err(result(status))
    }
}

impl Session {
    fn prepare(&mut self, c: &Connection) -> Result<(), u32> {
        if c.io.is_closed() {
            return Err(BAD_SOCKET);
        }
        if self.rejected {
            return Err(FAIL);
        }
        if c.io.descriptor() < 0 {
            return Err(NO_SOCKET);
        }
        if self.host.as_bytes().is_empty() {
            return Err(FAIL);
        }
        if !self.tls.0.is_null() {
            return Ok(());
        }
        let flags = c.context.version;
        // Auto defaults to TLS 1.2. Earlier protocols require explicit flags.
        let min = match flags {
            v if v & 1 != 0 => TLS12,
            v if v & 8 != 0 => TLS10,
            v if v & 16 != 0 => TLS11,
            _ => TLS12,
        };
        let max = if flags & (1 | 32 | 64) != 0 {
            TLS12
        } else if flags & 16 != 0 {
            TLS11
        } else {
            TLS10
        };
        unsafe {
            let tls = Cf(SSLCreateContext(null(), 1, 0));
            if tls.0.is_null() {
                return Err(FAIL);
            }
            check(SSLSetProtocolVersionMin(tls.0, min))?;
            check(SSLSetProtocolVersionMax(tls.0, max))?;
            if min == TLS10 {
                // Preserve the one-to-one relation between a queued write
                // and a single record for the flush path below.
                check(SSLSetSessionOption(tls.0, SEND_ONE_BYTE_RECORD, 0))?;
            }
            check(SSLSetIOFuncs(tls.0, transport_read, transport_write))?;
            check(SSLSetConnection(tls.0, Arc::as_ptr(&c.io).cast()))?;
            let name = self.host.as_ptr();
            let mut address = [0u32; 4];
            // IP literals omit SNI. The SSL policy checks every name.
            if inet_pton(2, name, address.as_mut_ptr()) != 1
                && inet_pton(30, name, address.as_mut_ptr()) != 1
            {
                check(SSLSetPeerDomainName(
                    tls.0,
                    name,
                    self.host.as_bytes().len(),
                ))?;
            }
            check(SSLSetSessionOption(tls.0, BREAK_ON_SERVER_AUTH, 1))?;
            check(SSLSetSessionOption(
                tls.0,
                SESSION_TICKETS,
                (self.cache == 2).into(),
            ))?;
            let peer = format!(
                "nxnative:{}:{}:{}",
                c.context.id,
                self.host.to_string_lossy(),
                if self.cache == 0 { c.id } else { 0 }
            );
            check(SSLSetPeerID(tls.0, peer.as_ptr().cast(), peer.len()))?;
            if self.enable_alpn && !self.protocols.0.is_null() {
                check(SSLSetALPNProtocols(tls.0, self.protocols.0))?;
            }
            self.tls = tls;
        }
        Ok(())
    }

    fn peer_trust(&self) -> Option<Cf> {
        let mut trust = Cf::default();
        if self.tls.0.is_null()
            || unsafe { SSLCopyPeerTrust(self.tls.0, &mut trust.0) } != 0
            || trust.0.is_null()
        {
            return None;
        }
        Some(trust)
    }

    fn verify_peer(&self, context: &Context) -> bool {
        let Some(trust) = self.peer_trust() else {
            return false;
        };
        let host = string(self.host.as_bytes(), ASCII);
        if host.0.is_null() {
            return false;
        }
        unsafe {
            let policy = Cf(SecPolicyCreateSSL(1, host.0));
            if policy.0.is_null()
                || SecTrustSetPolicies(trust.0, policy.0) != 0
                || SecTrustSetNetworkFetchAllowed(trust.0, 0) != 0
            {
                return false;
            }
            // The snapshot retains these certificates across removal from
            // the context. Imported anchors supplement the system roots.
            let anchors = array();
            if anchors.0.is_null() {
                return false;
            }
            {
                let imports = lock(&context.imports);
                for cert in imports.anchors.values().flatten() {
                    CFArrayAppendValue(anchors.0, cert.0);
                }
            }
            if CFArrayGetCount(anchors.0) != 0
                && (SecTrustSetAnchorCertificates(trust.0, anchors.0) != 0
                    || SecTrustSetAnchorCertificatesOnly(trust.0, 0) != 0)
            {
                return false;
            }
            let mut failure = Cf::default();
            dm_thread_native_wait(1);
            let valid = SecTrustEvaluateWithError(trust.0, &mut failure.0);
            dm_thread_native_wait(0);
            valid
        }
    }

    fn handshake(&mut self, c: &Connection) -> u32 {
        if self.established {
            return 0;
        }
        if let Err(err) = self.prepare(c) {
            return c.record(err);
        }
        let deadline = clock_ms() + u64::from(self.timeout);
        loop {
            if c.io.is_closed() {
                return c.record(BAD_SOCKET);
            }
            c.io.wanted.store(POLLIN, SeqCst);
            let status = unsafe { SSLHandshake(self.tls.0) };
            match status {
                SSL_AUTH_COMPLETED | 0 => {
                    // A resumed session may return success directly. Validate
                    // the cached peer against this context's current anchors.
                    if (status == SSL_AUTH_COMPLETED || !self.verified)
                        && !self.verify_peer(&c.context)
                    {
                        self.rejected = true;
                        c.verify_error.store(FAIL, SeqCst);
                        unsafe { SSLSetError(self.tls.0, SSL_INVALID_CHAIN) };
                        return c.record(FAIL);
                    }
                    self.verified = true;
                    if status == 0 {
                        self.established = true;
                        return c.record(0);
                    }
                }
                SSL_BLOCKED if self.mode != 2 => {
                    let error = c.io.wait(deadline);
                    if error != 0 {
                        return c.record(error);
                    }
                }
                _ => return c.record(result(status)),
            }
        }
    }

    unsafe fn copy_certificates(
        &self,
        size: *mut u32,
        count: *mut u32,
        out: Id,
        capacity: u32,
    ) -> u32 {
        let Some(trust) = self.peer_trust() else {
            return FAIL;
        };
        unsafe {
            let total = SecTrustGetCertificateCount(trust.0);
            let mut certificates = Vec::new();
            for i in 0..if self.chain { total } else { total.min(1) } {
                let cert = SecTrustGetCertificateAtIndex(trust.0, i);
                if !cert.is_null() {
                    let data = Cf(SecCertificateCopyData(cert));
                    if !data.0.is_null() {
                        certificates.push(data);
                    }
                }
            }
            if certificates.is_empty() {
                return FAIL;
            }
            let mut offset = if self.chain {
                16 + 8 * certificates.len()
            } else {
                0
            };
            let mut needed = offset;
            for data in &certificates {
                needed = needed.saturating_add(CFDataGetLength(data.0) as usize);
            }
            let Ok(needed) = u32::try_from(needed) else {
                return FAIL;
            };
            let total = certificates.len() as u32;
            size.write_unaligned(needed);
            count.write_unaligned(total);
            if out.is_null() || capacity < needed {
                return FAIL;
            }
            dm_guest_write_prepare(out, needed as usize);
            if self.chain {
                out.cast::<u64>().write_unaligned(CHAIN);
                out.byte_add(8).cast::<u64>().write_unaligned(total.into());
            }
            for (index, data) in certificates.iter().enumerate() {
                let len = CFDataGetLength(data.0) as usize;
                if self.chain {
                    out.byte_add(16 + 8 * index)
                        .cast::<[u32; 2]>()
                        .write_unaligned([len as u32, offset as u32]);
                }
                if len > 0 {
                    ptr::copy_nonoverlapping(
                        CFDataGetBytePtr(data.0),
                        out.byte_add(offset).cast(),
                        len,
                    );
                }
                offset += len;
            }
        }
        0
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_handshake(object: Id) -> u32 {
    with_session(object, |c, s| s.handshake(c))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_handshake_certs(
    object: Id,
    size: *mut u32,
    count: *mut u32,
    buffer: Id,
    capacity: u32,
    registered: bool,
) -> u32 {
    if object.is_null() {
        return BAD_POINTER;
    }
    let mut ignored_size = 0;
    let mut ignored_count = 0;
    let size = if size.is_null() {
        &raw mut ignored_size
    } else {
        size
    };
    let count = if count.is_null() {
        &raw mut ignored_count
    } else {
        count
    };
    unsafe {
        size.write_unaligned(0);
        count.write_unaligned(0);
    }
    with_session(object, |c, s| {
        let status = s.handshake(c);
        let (out, cap) = if registered {
            (s.cert_buffer, s.capacity)
        } else {
            (buffer, capacity)
        };
        if status == 0 && !out.is_null() && cap != 0 {
            c.record(unsafe { s.copy_certificates(size, count, out, cap) })
        } else {
            c.record(status)
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn dm_ssl_set_cert_buffer(object: Id, buffer: Id, capacity: u32) -> u32 {
    if buffer.is_null() && capacity != 0 {
        return BAD_POINTER;
    }
    with_session(object, |_, s| {
        s.cert_buffer = buffer;
        s.capacity = capacity;
        0
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_needed_cert_size(object: Id, out: *mut u32) -> u32 {
    if object.is_null() || out.is_null() {
        return BAD_POINTER;
    }
    unsafe { out.write_unaligned(0) };
    with_session(object, |_, s| unsafe {
        s.copy_certificates(out, &mut 0, null_mut(), 0);
        if out.read_unaligned() == 0 { FAIL } else { 0 }
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_cert_detail(out: Id, buffer: Ref, index: u32) -> u32 {
    if out.is_null() || buffer.is_null() {
        return BAD_POINTER;
    }
    unsafe {
        let magic = buffer.cast::<u64>().read_unaligned();
        let count = buffer.byte_add(8).cast::<u32>().read_unaligned();
        if magic != CHAIN || index >= count || count > 64 {
            return FAIL;
        }
        let [size, offset] = buffer
            .byte_add(16 + index as usize * 8)
            .cast::<[u32; 2]>()
            .read_unaligned();
        if offset < 16 + count * 8 || offset.checked_add(size).is_none() {
            return FAIL;
        }
        dm_guest_write_prepare(out, 16);
        out.cast::<u64>().write_unaligned(size.into());
        out.byte_add(8)
            .cast::<Ref>()
            .write_unaligned(buffer.wrapping_byte_add(offset as usize));
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_cipher_info(object: Id, out: Id) -> u32 {
    if out.is_null() {
        return BAD_POINTER;
    }
    with_session(object, |c, s| unsafe {
        if !s.established {
            return c.record(FAIL);
        }
        let mut cipher = 0u16;
        let mut version = 0;
        let mut status = SSLGetNegotiatedCipher(s.tls.0, &mut cipher);
        if status == 0 {
            status = SSLGetNegotiatedProtocolVersion(s.tls.0, &mut version);
        }
        if status == 0 {
            let mut info = [0u8; 72];
            info[..6].copy_from_slice(format!("0x{cipher:04x}").as_bytes());
            info[64..71].copy_from_slice(match version {
                TLS12 => b"TLSv1.2",
                TLS11 => b"TLSv1.1",
                _ => b"TLSv1.0",
            });
            copy_out(out, &info);
        }
        c.record(result(status))
    })
}

impl Session {
    unsafe fn read(
        &mut self,
        io: &Transport,
        buf: Id,
        out: *mut i32,
        cap: usize,
        peek: bool,
    ) -> u32 {
        if !self.established {
            return FAIL;
        }
        if cap == 0 {
            return 0;
        }
        if !self.lookahead.is_empty() {
            let n = self.lookahead.len().min(cap);
            unsafe {
                copy_out(buf, &self.lookahead[..n]);
                out.write_unaligned(n as i32);
            }
            if !peek {
                self.lookahead.drain(..n);
            }
            return 0;
        }
        // A peek buffers at most one record, independent of guest capacity.
        let request = if peek { cap.min(RECORD) } else { cap };
        let mut scratch = Vec::<u8>::new();
        let dest = if peek {
            scratch.resize(request, 0);
            scratch.as_mut_ptr().cast()
        } else {
            buf
        };
        let deadline = clock_ms() + u64::from(self.timeout);
        loop {
            if io.is_closed() {
                return BAD_SOCKET;
            }
            if !peek {
                unsafe { dm_guest_write_prepare(buf, request) };
            }
            io.wanted.store(POLLIN, SeqCst);
            let mut n = 0;
            let status = unsafe { SSLRead(self.tls.0, dest, request, &mut n) };
            if n > 0 || matches!(status, 0 | SSL_GRACEFUL) {
                unsafe { out.write_unaligned(n as i32) };
                if peek && n != 0 {
                    scratch.truncate(n);
                    unsafe { copy_out(buf, &scratch) };
                    self.lookahead = scratch;
                }
                return 0;
            }
            if status != SSL_BLOCKED || self.mode == 2 {
                return result(status);
            }
            let error = io.wait(deadline);
            if error != 0 {
                return error;
            }
        }
    }

    unsafe fn write(&mut self, io: &Transport, buf: Ref, out: *mut i32, size: usize) -> u32 {
        if !self.established {
            return FAIL;
        }
        let deadline = clock_ms() + u64::from(self.timeout);
        let input = if size == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), size.min(RECORD)) }
        };
        if !input.starts_with(&self.pending) {
            return FAIL;
        }
        if size == 0 {
            return 0;
        }
        loop {
            if io.is_closed() {
                return BAD_SOCKET;
            }
            // SecureTransport queues one bounded record. A retry flushes
            // that queue with NULL/0, including after timeout.
            let flushing = !self.pending.is_empty();
            let (data, len) = if flushing {
                (null(), 0)
            } else {
                (buf, input.len())
            };
            io.wanted.store(POLLOUT, SeqCst);
            let mut n = 0;
            let status = unsafe { SSLWrite(self.tls.0, data, len, &mut n) };
            if status == 0 {
                let written = if flushing { self.pending.len() } else { n };
                unsafe { out.write_unaligned(written as i32) };
                self.pending.clear();
                return 0;
            }
            if status != SSL_BLOCKED {
                self.pending.clear();
                return result(status);
            }
            if !flushing {
                self.pending.extend_from_slice(input);
            }
            if self.mode == 2 {
                return WOULD_BLOCK;
            }
            let error = io.wait(deadline);
            if error != 0 {
                return error;
            }
        }
    }

    fn buffered(&self) -> (i32, usize) {
        let mut n = 0;
        let status = if self.tls.0.is_null() {
            0
        } else {
            unsafe { SSLGetBufferedReadSize(self.tls.0, &mut n) }
        };
        (status, n.saturating_add(self.lookahead.len()))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_read(object: Id, buf: Id, out: *mut i32, cap: u32, peek: bool) -> u32 {
    if object.is_null() || out.is_null() || (buf.is_null() && cap != 0) {
        return BAD_POINTER;
    }
    unsafe { out.write_unaligned(0) };
    if cap > i32::MAX as u32 {
        return FAIL;
    }
    with_session(object, |c, s| {
        c.record(unsafe { s.read(&c.io, buf, out, cap as usize, peek) })
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_write(object: Id, buf: Ref, out: *mut i32, size: u32) -> u32 {
    if object.is_null() || out.is_null() || (buf.is_null() && size != 0) {
        return BAD_POINTER;
    }
    unsafe { out.write_unaligned(0) };
    if size > i32::MAX as u32 {
        return FAIL;
    }
    with_session(object, |c, s| {
        c.record(unsafe { s.write(&c.io, buf, out, size as usize) })
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_pending(object: Id, out: *mut i32) -> u32 {
    if object.is_null() || out.is_null() {
        return BAD_POINTER;
    }
    unsafe { out.write_unaligned(0) };
    with_session(object, |c, s| {
        let (status, n) = s.buffered();
        if status == 0 {
            unsafe { out.write_unaligned(n.min(i32::MAX as usize) as i32) };
        }
        c.record(result(status))
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_poll(
    object: Id,
    out: *mut u32,
    events: *const u32,
    timeout: u32,
) -> u32 {
    if object.is_null() || out.is_null() || events.is_null() {
        return BAD_POINTER;
    }
    unsafe { out.write_unaligned(0) };
    let requested = unsafe { events.read_unaligned() };
    if requested & !7 != 0 {
        return FAIL;
    }
    with_session(object, |c, s| {
        if c.io.descriptor() < 0 {
            return c.record(NO_SOCKET);
        }
        let (_, pending) = s.buffered();
        let mut ready = u32::from(requested & 1 != 0 && pending != 0);
        // Darwin POLLPRI would signal an exception on ordinary TCP EOF.
        let mask = (if requested & 1 != 0 { POLLIN } else { 0 })
            | (if requested & 2 != 0 { POLLOUT } else { 0 });
        let deadline = clock_ms() + u64::from(timeout);
        let status = loop {
            if c.io.is_closed() {
                break BAD_SOCKET;
            }
            let ms = if ready != 0 {
                0
            } else {
                deadline.saturating_sub(clock_ms()).min(100) as i32
            };
            let flags = match c.io.poll_once(mask, ms) {
                Err(EINTR) => continue,
                Err(_) => break BAD_SOCKET,
                Ok((_, flags)) => flags,
            };
            if flags & (POLLIN | POLLHUP) != 0 {
                ready |= requested & 1;
            }
            if flags & POLLOUT != 0 {
                ready |= requested & 2;
            }
            if flags & (POLLERR | POLLNVAL) != 0 {
                ready |= 4;
            }
            if ready != 0 || clock_ms() >= deadline {
                break 0;
            }
        };
        unsafe { out.write_unaligned(ready) };
        c.record(status)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_set_alpn(object: Id, data: *const u8, size: u32) -> u32 {
    if object.is_null() || data.is_null() {
        return BAD_POINTER;
    }
    if !(2..=4096).contains(&size) {
        return FAIL;
    }
    with_session(object, |c, s| {
        if !s.tls.0.is_null() || c.io.descriptor() < 0 {
            return FAIL;
        }
        let protocols = array();
        if protocols.0.is_null() {
            return FAIL;
        }
        let mut rest = unsafe { std::slice::from_raw_parts(data, size as usize) };
        while let Some((&n, tail)) = rest.split_first() {
            if n == 0 || n as usize > tail.len() {
                return FAIL;
            }
            let (bytes, next) = tail.split_at(n as usize);
            let protocol = string(bytes, ASCII);
            if protocol.0.is_null() {
                return FAIL;
            }
            unsafe { CFArrayAppendValue(protocols.0, protocol.0) };
            rest = next;
        }
        s.protocols = protocols;
        0
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ssl_get_alpn(
    object: Id,
    state: *mut u32,
    buffer: *mut u8,
    size: *mut u32,
    capacity: u32,
) -> u32 {
    if object.is_null() || state.is_null() || size.is_null() || (buffer.is_null() && capacity != 0)
    {
        return BAD_POINTER;
    }
    unsafe {
        state.write_unaligned(0);
        size.write_unaligned(0);
    }
    with_session(object, |c, s| unsafe {
        let mut protocols = Cf::default();
        if s.tls.0.is_null() {
            return c.record(0);
        }
        let status = SSLCopyALPNProtocols(s.tls.0, &mut protocols.0);
        if status == 0 && !protocols.0.is_null() && CFArrayGetCount(protocols.0) != 0 {
            let selected = CFArrayGetValueAtIndex(protocols.0, 0).cast_mut();
            let data = send!(selected, c"dataUsingEncoding:", usize => ASCII; Id);
            let len = send!(data,c"length"; usize);
            size.write_unaligned(len as u32);
            state.write_unaligned(1);
            if len > capacity as usize {
                return c.record(FAIL);
            }
            if len != 0 {
                let bytes = send!(data,c"bytes"; *const u8);
                copy_out(buffer.cast(), std::slice::from_raw_parts(bytes, len));
            }
        }
        c.record(result(status))
    })
}
