// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Guest nn::ssl dispatch. The Apple backend owns the object registry and all
//! TLS operations. Context calls are local even when connections are disabled.
use crate::force::{Entry, service};
use core::ffi::{CStr, c_char, c_void};

type Ptr = *mut c_void;
type Arg = *const c_void;
type Text = *const c_char;
const FAIL: u32 = 0x2a2;
const ONLINE: i32 = 2; // net_socket.h
const IO_MODE: i32 = 0;
const VERIFY_OPTIONS: i32 = 1;
const SESSION_CACHE: i32 = 2;
const IO_TIMEOUT: i32 = 3;

// ssl_backend.h. Only opaque guest addresses cross the registry boundary.
unsafe extern "C" {
    fn dm_net_mode() -> i32;
    fn dm_ssl_context_create(object: Ptr, version: u32) -> u32;
    fn dm_ssl_context_destroy(object: Ptr) -> u32;
    fn dm_ssl_context_id(object: Ptr, out: *mut u64) -> u32;
    fn dm_ssl_import_server(object: Ptr, id: *mut u64, bytes: Arg, size: u32, format: i32) -> u32;
    fn dm_ssl_import_client(
        object: Ptr,
        id: *mut u64,
        bytes: Arg,
        size: u32,
        password: Text,
        password_size: u32,
    ) -> u32;
    fn dm_ssl_remove_pki(object: Ptr, id: u64) -> u32;

    fn dm_ssl_connection_create(object: Ptr, context: Ptr) -> u32;
    fn dm_ssl_connection_destroy(object: Ptr) -> u32;
    fn dm_ssl_connection_id(object: Ptr, out: *mut u64, context: bool) -> u32;
    fn dm_ssl_set_socket(object: Ptr, fd: i32) -> u32;
    fn dm_ssl_get_socket(object: Ptr, out: *mut i32) -> u32;
    fn dm_ssl_set_hostname(object: Ptr, name: Text, size: u32) -> u32;
    fn dm_ssl_get_hostname(object: Ptr, out: *mut c_char, size: *mut u32, capacity: u32) -> u32;
    fn dm_ssl_set_value(object: Ptr, property: i32, value: u32) -> u32;
    fn dm_ssl_get_value(object: Ptr, property: i32, out: *mut u32) -> u32;
    fn dm_ssl_set_option(object: Ptr, option: i32, value: u32) -> u32;
    fn dm_ssl_get_option(object: Ptr, out: Ptr, option: i32) -> u32;
    fn dm_ssl_handshake(object: Ptr) -> u32;
    fn dm_ssl_handshake_certs(
        object: Ptr,
        size: *mut u32,
        count: *mut u32,
        buffer: Ptr,
        capacity: u32,
        registered: bool,
    ) -> u32;
    fn dm_ssl_set_cert_buffer(object: Ptr, buffer: Ptr, capacity: u32) -> u32;
    fn dm_ssl_needed_cert_size(object: Ptr, out: *mut u32) -> u32;
    fn dm_ssl_cert_detail(out: Ptr, buffer: Arg, index: u32) -> u32;
    fn dm_ssl_read(object: Ptr, buffer: Ptr, out: *mut i32, size: u32, peek: bool) -> u32;
    fn dm_ssl_write(object: Ptr, buffer: Arg, out: *mut i32, size: u32) -> u32;
    fn dm_ssl_pending(object: Ptr, out: *mut i32) -> u32;
    fn dm_ssl_poll(object: Ptr, out: *mut u32, events: *const u32, timeout: u32) -> u32;
    fn dm_ssl_last_error(object: Ptr, out: *mut u32, verify: bool) -> u32;
    fn dm_ssl_cipher_info(object: Ptr, out: Ptr) -> u32;
    fn dm_ssl_set_alpn(object: Ptr, data: *const u8, size: u32) -> u32;
    fn dm_ssl_get_alpn(
        object: Ptr,
        state: *mut u32,
        buffer: *mut u8,
        size: *mut u32,
        capacity: u32,
    ) -> u32;
}

fn online() -> bool {
    unsafe { dm_net_mode() == ONLINE }
}

unsafe extern "C" fn drop_context(object: Ptr) {
    unsafe { dm_ssl_context_destroy(object) };
}

unsafe extern "C" fn drop_connection(object: Ptr) {
    if online() {
        unsafe { dm_ssl_connection_destroy(object) };
    }
}

// Guest ABI places both pointers before the two lengths.
unsafe extern "C" fn import_client(
    object: Ptr,
    id: *mut u64,
    bytes: Arg,
    password: Text,
    size: u32,
    password_size: u32,
) -> u32 {
    unsafe { dm_ssl_import_client(object, id, bytes, size, password, password_size) }
}

// Most Connection methods simply fail offline, leaving every output intact.
// SAFETY: The caller supplies the same pointers and lengths as ssl_backend.h.
macro_rules! connection {
    ($name:ident($($arg:ident: $ty:ty),*) => $call:expr) => {
        unsafe extern "C" fn $name($($arg: $ty),*) -> u32 {
            if online() {
                unsafe { $call }
            } else {
                FAIL
            }
        }
    };
}

connection!(create(obj: Ptr, ctx: Ptr) => dm_ssl_connection_create(obj, ctx));
connection!(destroy(obj: Ptr) => dm_ssl_connection_destroy(obj));
connection!(set_socket(obj: Ptr, fd: i32) => dm_ssl_set_socket(obj, fd));
connection!(get_socket(obj: Ptr, fd: *mut i32) => dm_ssl_get_socket(obj, fd));
connection!(set_host(obj: Ptr, host: Text, size: u32) => dm_ssl_set_hostname(obj, host, size));
connection!(get_host(obj: Ptr, host: *mut c_char, size: *mut u32, cap: u32) => dm_ssl_get_hostname(obj, host, size, cap));
connection!(set_io(obj: Ptr, mode: u32) => dm_ssl_set_value(obj, IO_MODE, mode));
connection!(get_io(obj: Ptr, out: *mut u32) => dm_ssl_get_value(obj, IO_MODE, out));
connection!(set_verify(obj: Ptr, value: u32) => dm_ssl_set_value(obj, VERIFY_OPTIONS, value));
connection!(get_verify(obj: Ptr, out: *mut u32) => dm_ssl_get_value(obj, VERIFY_OPTIONS, out));
connection!(set_cache(obj: Ptr, mode: u32) => dm_ssl_set_value(obj, SESSION_CACHE, mode));
connection!(get_cache(obj: Ptr, out: *mut u32) => dm_ssl_get_value(obj, SESSION_CACHE, out));
connection!(set_timeout(obj: Ptr, ms: u32) => dm_ssl_set_value(obj, IO_TIMEOUT, ms));
connection!(get_timeout(obj: Ptr, out: *mut u32) => dm_ssl_get_value(obj, IO_TIMEOUT, out));
connection!(set_option(obj: Ptr, option: i32, value: u32) => dm_ssl_set_option(obj, option, value));
connection!(get_option(obj: Ptr, out: Ptr, option: i32) => dm_ssl_get_option(obj, out, option));
connection!(handshake(obj: Ptr) => dm_ssl_handshake(obj));
connection!(handshake_registered(obj: Ptr, size: *mut u32, count: *mut u32) =>
    dm_ssl_handshake_certs(obj, size, count, core::ptr::null_mut(), 0, true));
connection!(handshake_buffer(obj: Ptr, size: *mut u32, count: *mut u32, buf: Ptr, cap: u32) =>
    dm_ssl_handshake_certs(obj, size, count, buf, cap, false));
connection!(cert_buffer(obj: Ptr, buf: Ptr, cap: u32) => dm_ssl_set_cert_buffer(obj, buf, cap));
connection!(cert_size(obj: Ptr, out: *mut u32) => dm_ssl_needed_cert_size(obj, out));
connection!(cert_detail(_obj: Ptr, out: Ptr, buf: Arg, index: u32) => dm_ssl_cert_detail(out, buf, index));
connection!(read(obj: Ptr, buf: Ptr, out: *mut i32, size: u32) => dm_ssl_read(obj, buf, out, size, false));
connection!(write(obj: Ptr, buf: Arg, out: *mut i32, size: u32) => dm_ssl_write(obj, buf, out, size));
connection!(pending(obj: Ptr, out: *mut i32) => dm_ssl_pending(obj, out));
connection!(poll(obj: Ptr, out: *mut u32, events: *const u32, ms: u32) => dm_ssl_poll(obj, out, events, ms));
connection!(cipher(obj: Ptr, out: Ptr) => dm_ssl_cipher_info(obj, out));
connection!(set_alpn(obj: Ptr, data: *const u8, size: u32) => dm_ssl_set_alpn(obj, data, size));
connection!(get_alpn(obj: Ptr, state: *mut u32, buf: *mut u8, size: *mut u32, cap: u32) =>
    dm_ssl_get_alpn(obj, state, buf, size, cap));

// The integer overloads return the byte count directly or -1 on any failure.
fn count(call: impl FnOnce(*mut i32) -> u32) -> i32 {
    let mut n = 0;
    if call(&raw mut n) == 0 { n } else { -1 }
}

unsafe extern "C" fn read_count(obj: Ptr, buf: Ptr, size: u32) -> i32 {
    count(|out| unsafe { read(obj, buf, out, size) })
}

unsafe extern "C" fn write_count(obj: Ptr, buf: Arg, size: u32) -> i32 {
    count(|out| unsafe { write(obj, buf, out, size) })
}

unsafe extern "C" fn pending_count(obj: Ptr) -> i32 {
    count(|out| unsafe { pending(obj, out) })
}

// These C++ overloads have explicit offline replies. Nullable guest outputs
// have only their ABI width available and need not be naturally aligned.
unsafe fn reply<T>(out: *mut T, value: T, result: u32) -> u32 {
    if !out.is_null() {
        unsafe { out.write_unaligned(value) };
    }
    result
}

unsafe extern "C" fn peek(obj: Ptr, buf: Ptr, out: *mut i32, size: u32) -> u32 {
    if online() {
        unsafe { dm_ssl_read(obj, buf, out, size, true) }
    } else {
        unsafe { reply(out, 0, FAIL) }
    }
}

unsafe extern "C" fn error<const VERIFY: bool>(obj: Ptr, out: *mut u32) -> u32 {
    if online() {
        unsafe { dm_ssl_last_error(obj, out, VERIFY) }
    } else {
        unsafe { reply(out, FAIL, FAIL) }
    }
}

unsafe extern "C" fn id<const CONTEXT: bool>(obj: Ptr, out: *mut u64) -> u32 {
    if online() {
        unsafe { dm_ssl_connection_id(obj, out, CONTEXT) }
    } else {
        unsafe { reply(out, 0, 0) }
    }
}

unsafe extern "C" fn last_error(obj: Ptr, out: *mut u32) -> u32 {
    unsafe { error::<false>(obj, out) }
}
unsafe extern "C" fn verify_error(obj: Ptr, out: *mut u32) -> u32 {
    unsafe { error::<true>(obj, out) }
}
unsafe extern "C" fn connection_id(obj: Ptr, out: *mut u64) -> u32 {
    unsafe { id::<false>(obj, out) }
}
unsafe extern "C" fn context_id(obj: Ptr, out: *mut u64) -> u32 {
    unsafe { id::<true>(obj, out) }
}

const CONNECTION: &CStr = c"nn::ssl: TLS in online mode; offline/LAN fails (cut)";
const INTEGER: &CStr = c"nn::ssl: TLS in online mode; offline/LAN -1 (cut)";
const IDENTIFIER: &CStr = c"nn::ssl: TLS in online mode; offline/LAN ID 0 (cut)";
const C_CONTEXT: &CStr = c"nn::ssl C interface, as the C++ member";
const C_CONNECTION: &CStr = c"nn::ssl C interface, as the C++ member; offline/LAN fails (cut)";

// The C interface checks mode before invoking the member, even for peek,
// error and ID queries. Leave their outputs untouched offline and on LAN.
macro_rules! c_connection {
    ($name:literal, $member:ident($($arg:ident: $ty:ty),*)) => {{
        unsafe extern "C" fn forward($($arg: $ty),*) -> u32 {
            if online() {
                unsafe { $member($($arg),*) }
            } else {
                FAIL
            }
        }
        service!($name, C_CONNECTION, forward($($ty),*) -> u32)
    }};
}

#[rustfmt::skip]
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_ssl_services: [Entry; 79] = [
    service!(c"_ZN2nn3ssl7ContextD1Ev", c"nn::ssl: drop the backend's context at this address", drop_context(Ptr)),
    service!(c"_ZN2nn3ssl7ContextD2Ev", c"nn::ssl: as Context's D1", drop_context(Ptr)),
    service!(c"_ZN2nn3ssl10ConnectionD1Ev", c"nn::ssl: online mode drops the backend's connection at this address; offline/LAN nothing to end (cut)", drop_connection(Ptr)),
    service!(c"_ZN2nn3ssl10ConnectionD2Ev", c"nn::ssl: as Connection's D1 (cut)", drop_connection(Ptr)),
    service!(c"_ZN2nn3ssl7Context6CreateENS1_10SslVersionE", c"nn::ssl: create a TLS context", dm_ssl_context_create(Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl14ContextPrivate6CreateENS1_10SslVersionE", c"nn::ssl: as Context::Create", dm_ssl_context_create(Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl7Context7DestroyEv", c"nn::ssl: destroy a TLS context", dm_ssl_context_destroy(Ptr) -> u32),
    service!(c"_ZN2nn3ssl7Context12GetContextIdEPm", c"nn::ssl: return the context's ID, or 0 outside its lifetime", dm_ssl_context_id(Ptr, *mut u64) -> u32),
    service!(c"_ZN2nn3ssl7Context15ImportServerPkiEPmPKcjNS0_17CertificateFormatE", c"nn::ssl: parse and register certificates in the context", dm_ssl_import_server(Ptr, *mut u64, Arg, u32, i32) -> u32),
    service!(c"_ZN2nn3ssl7Context15ImportClientPkiEPmPKcS4_jj", c"nn::ssl: register an in-memory client identity for offline context setup", import_client(Ptr, *mut u64, Arg, Text, u32, u32) -> u32),
    service!(c"_ZN2nn3ssl7Context9RemovePkiEm", c"nn::ssl: remove a certificate registration from the context", dm_ssl_remove_pki(Ptr, u64) -> u32),

    service!(c"_ZN2nn3ssl10Connection6CreateEPNS0_7ContextE", CONNECTION, create(Ptr, Ptr) -> u32),
    service!(c"_ZN2nn3ssl10Connection7DestroyEv", CONNECTION, destroy(Ptr) -> u32),
    service!(c"_ZN2nn3ssl10Connection19SetSocketDescriptorEi", CONNECTION, set_socket(Ptr, i32) -> u32),
    service!(c"_ZN2nn3ssl10Connection19GetSocketDescriptorEPi", CONNECTION, get_socket(Ptr, *mut i32) -> u32),
    service!(c"_ZN2nn3ssl10Connection11SetHostNameEPKcj", CONNECTION, set_host(Ptr, Text, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection11GetHostNameEPcPjj", CONNECTION, get_host(Ptr, *mut c_char, *mut u32, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection9SetIoModeENS1_6IoModeE", CONNECTION, set_io(Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection9GetIoModeEPNS1_6IoModeE", CONNECTION, get_io(Ptr, *mut u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection15SetVerifyOptionENS1_12VerifyOptionE", CONNECTION, set_verify(Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection15GetVerifyOptionEPNS1_12VerifyOptionE", CONNECTION, get_verify(Ptr, *mut u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection19SetSessionCacheModeENS1_16SessionCacheModeE", CONNECTION, set_cache(Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection19GetSessionCacheModeEPNS1_16SessionCacheModeE", CONNECTION, get_cache(Ptr, *mut u32) -> u32),
    service!(c"_ZN2nn3ssl17ConnectionPrivate12SetIoTimeoutEj", CONNECTION, set_timeout(Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl17ConnectionPrivate12GetIoTimeoutEPj", CONNECTION, get_timeout(Ptr, *mut u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection9SetOptionENS1_10OptionTypeEb", CONNECTION, set_option(Ptr, i32, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection9GetOptionEPbNS1_10OptionTypeE", CONNECTION, get_option(Ptr, Ptr, i32) -> u32),
    service!(c"_ZN2nn3ssl10Connection11DoHandshakeEv", CONNECTION, handshake(Ptr) -> u32),
    service!(c"_ZN2nn3ssl10Connection11DoHandshakeEPjS2_", CONNECTION, handshake_registered(Ptr, *mut u32, *mut u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection11DoHandshakeEPjS2_Pcj", CONNECTION, handshake_buffer(Ptr, *mut u32, *mut u32, Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection19SetServerCertBufferEPcj", CONNECTION, cert_buffer(Ptr, Ptr, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection29GetNeededServerCertBufferSizeEPj", CONNECTION, cert_size(Ptr, *mut u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection19GetServerCertDetailEPNS1_16ServerCertDetailEPKcj", CONNECTION, cert_detail(Ptr, Ptr, Arg, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection4ReadEPcPij", CONNECTION, read(Ptr, Ptr, *mut i32, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection4ReadEPcj", INTEGER, read_count(Ptr, Ptr, u32) -> i32),
    service!(c"_ZN2nn3ssl10Connection5WriteEPKcPij", CONNECTION, write(Ptr, Arg, *mut i32, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection5WriteEPKcj", INTEGER, write_count(Ptr, Arg, u32) -> i32),
    service!(c"_ZN2nn3ssl10Connection4PeekEPcPij", CONNECTION, peek(Ptr, Ptr, *mut i32, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection7PendingEPi", CONNECTION, pending(Ptr, *mut i32) -> u32),
    service!(c"_ZN2nn3ssl10Connection7PendingEv", INTEGER, pending_count(Ptr) -> i32),
    service!(c"_ZN2nn3ssl10Connection4PollEPNS1_9PollEventES3_j", CONNECTION, poll(Ptr, *mut u32, *const u32, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection12GetLastErrorEPNS_6ResultE", CONNECTION, last_error(Ptr, *mut u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection18GetVerifyCertErrorEPNS_6ResultE", CONNECTION, verify_error(Ptr, *mut u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection15GetConnectionIdEPm", IDENTIFIER, connection_id(Ptr, *mut u64) -> u32),
    service!(c"_ZN2nn3ssl10Connection12GetContextIdEPm", IDENTIFIER, context_id(Ptr, *mut u64) -> u32),
    service!(c"_ZN2nn3ssl10Connection13GetCipherInfoEPNS1_10CipherInfoE", CONNECTION, cipher(Ptr, Ptr) -> u32),
    service!(c"_ZN2nn3ssl10Connection16SetNextAlpnProtoEPKhj", CONNECTION, set_alpn(Ptr, *const u8, u32) -> u32),
    service!(c"_ZN2nn3ssl10Connection16GetNextAlpnProtoEPNS1_14AlpnProtoStateEPhPjj", CONNECTION, get_alpn(Ptr, *mut u32, *mut u8, *mut u32, u32) -> u32),

    service!(c"nnsslContextCreate", C_CONTEXT, dm_ssl_context_create(Ptr, u32) -> u32),
    service!(c"nnsslContextDestroy", C_CONTEXT, dm_ssl_context_destroy(Ptr) -> u32),
    service!(c"nnsslContextGetContextId", C_CONTEXT, dm_ssl_context_id(Ptr, *mut u64) -> u32),
    c_connection!(c"nnsslConnectionCreate", create(obj: Ptr, ctx: Ptr)),
    c_connection!(c"nnsslConnectionDestroy", destroy(obj: Ptr)),
    c_connection!(c"nnsslConnectionSetSocketDescriptor", set_socket(obj: Ptr, fd: i32)),
    c_connection!(c"nnsslConnectionGetSocketDescriptor", get_socket(obj: Ptr, out: *mut i32)),
    c_connection!(c"nnsslConnectionSetHostName", set_host(obj: Ptr, host: Text, size: u32)),
    c_connection!(c"nnsslConnectionGetHostName", get_host(obj: Ptr, host: *mut c_char, size: *mut u32, capacity: u32)),
    c_connection!(c"nnsslConnectionSetIoMode", set_io(obj: Ptr, mode: u32)),
    c_connection!(c"nnsslConnectionGetIoMode", get_io(obj: Ptr, out: *mut u32)),
    c_connection!(c"nnsslConnectionSetVerifyOption", set_verify(obj: Ptr, value: u32)),
    c_connection!(c"nnsslConnectionGetVerifyOption", get_verify(obj: Ptr, out: *mut u32)),
    c_connection!(c"nnsslConnectionSetSessionCacheMode", set_cache(obj: Ptr, mode: u32)),
    c_connection!(c"nnsslConnectionSetOption", set_option(obj: Ptr, option: i32, value: u32)),
    c_connection!(c"nnsslConnectionGetOption", get_option(obj: Ptr, out: Ptr, option: i32)),
    c_connection!(c"nnsslConnectionDoHandshake", handshake(obj: Ptr)),
    c_connection!(c"nnsslConnectionDoHandshakeWithCertBuffer", handshake_registered(obj: Ptr, size: *mut u32, count: *mut u32)),
    c_connection!(c"nnsslConnectionDoHandshakeWithBuffer", handshake_buffer(obj: Ptr, size: *mut u32, count: *mut u32, buffer: Ptr, capacity: u32)),
    c_connection!(c"nnsslConnectionSetServerCertBuffer", cert_buffer(obj: Ptr, buffer: Ptr, capacity: u32)),
    c_connection!(c"nnsslConnectionGetServerCertDetail", cert_detail(obj: Ptr, out: Ptr, buffer: Arg, index: u32)),
    c_connection!(c"nnsslConnectionRead", read(obj: Ptr, buffer: Ptr, out: *mut i32, size: u32)),
    c_connection!(c"nnsslConnectionWrite", write(obj: Ptr, buffer: Arg, out: *mut i32, size: u32)),
    c_connection!(c"nnsslConnectionPeek", peek(obj: Ptr, buffer: Ptr, out: *mut i32, size: u32)),
    c_connection!(c"nnsslConnectionPending", pending(obj: Ptr, out: *mut i32)),
    c_connection!(c"nnsslConnectionPoll", poll(obj: Ptr, out: *mut u32, events: *const u32, ms: u32)),
    c_connection!(c"nnsslConnectionGetVerifyCertError", verify_error(obj: Ptr, r: *mut u32)),
    c_connection!(c"nnsslConnectionGetConnectionId", connection_id(obj: Ptr, out: *mut u64)),
    c_connection!(c"nnsslConnectionGetContextId", context_id(obj: Ptr, out: *mut u64)),
    c_connection!(c"nnsslConnectionSetNextAlpnProto", set_alpn(obj: Ptr, protocols: *const u8, size: u32)),
    c_connection!(c"nnsslConnectionGetNextAlpnProto", get_alpn(obj: Ptr, state: *mut u32, buffer: *mut u8, size: *mut u32, capacity: u32)),
];
