// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Host HIPC sessions. A handle has its own domain flag, while duplicates,
//! active requests and the stop pass all keep the same service context alive.
use crate::{
    force::{Entry, service},
    service::{Answer, Buffer, Request, Service, dm_log, hle_new_event},
};
use std::{
    cmp::Reverse,
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    sync::{
        Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicI8, Ordering::Relaxed},
    },
};

const FIRST: u32 = 0xd0000;
const LIMIT: usize = 64;
const FAIL: u32 = 0x2a2;
const INVALID_HANDLE: u32 = 0xe401;
const CLOSED: u32 = 0xf601;
const NOT_REGISTERED: u32 = 0xe15;
const SFCI: u32 = u32::from_le_bytes(*b"SFCI");
const SFCO: u32 = u32::from_le_bytes(*b"SFCO");
type Text = *const c_char;
type Context = *mut c_void;
type Action = unsafe extern "C" fn(Context);

unsafe extern "C" {
    static __dso_handle: u8;
    static mut g_is_arm32: i32;
    static mut g_guest32_base: *mut u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const u8;
    fn strncmp(a: Text, b: Text, count: usize) -> i32;
    fn strlcpy(dst: *mut c_char, src: Text, capacity: usize) -> usize;
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn dm_sdk_major() -> i32;
    fn dm_guest_as_contains(address: usize) -> i32;
    fn dm_guest_as_resolve_36(address: u64, size: u64) -> u64;
    fn module_of(p: *const c_void) -> *mut c_void;
    fn pthread_self() -> *mut c_void;
    fn pthread_get_stackaddr_np(thread: *mut c_void) -> *mut c_void;
    fn pthread_get_stacksize_np(thread: *mut c_void) -> usize;
}

#[derive(Clone, Copy)]
struct Session {
    name: [c_char; 16],
    answer: Option<Answer>,
    ctx: Context,
    close: Option<Action>,
    stop: Option<Action>,
    teardown: Option<Action>,
}

struct Owner {
    created: u64,
    session: Session,
    refs: usize,
    seen: u32,
}
// SAFETY: The table lock protects bookkeeping. The host's service contract
// permits concurrent answers and stop, with final disposal after last use.
unsafe impl Send for Owner {}

#[derive(Clone, Copy)]
struct Slot {
    id: usize,
    domain: bool,
}

// An owner may outlive its last handle while a request is in flight. Keep
// those owners discoverable for stop and post-park teardown, even if their
// old slot has already been reused. Index owners directly on the hot path.
// Only shutdown sorts by creation time to visit the newest services first.
struct Table {
    slots: [Option<Slot>; LIMIT],
    owners: Vec<Option<Owner>>,
    serial: u64,
}

fn table() -> MutexGuard<'static, Table> {
    static TABLE: Mutex<Table> = Mutex::new(Table {
        slots: [None; LIMIT],
        owners: Vec::new(),
        serial: 0,
    });
    TABLE.lock().unwrap()
}

impl Table {
    fn slot(&self, handle: u32) -> Option<Slot> {
        *self.slots.get(handle.wrapping_sub(FIRST) as usize)?
    }

    fn allocate(&mut self, slot: Slot) -> u32 {
        let Some(index) = self.slots.iter().position(Option::is_none) else {
            unsafe {
                dm_log(
                    c"[dm] FATAL sf: more than %d host service sessions".as_ptr(),
                    LIMIT as i32,
                )
            };
            std::process::abort();
        };
        self.slots[index] = Some(slot);
        FIRST + index as u32
    }

    fn release(&mut self, id: usize) -> Option<Session> {
        let owner = self.owners.get_mut(id)?.as_mut()?;
        owner.refs -= 1;
        if owner.refs == 0 {
            return self.owners[id].take().map(|o| o.session);
        }
        None
    }
}

fn finish(last: Option<Session>) {
    if let Some(session) = last
        && let Some(close) = session.close
    {
        // SAFETY: The last reference was removed under the table lock.
        // The close callback may need to join a thread, so run it unlocked.
        unsafe { close(session.ctx) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sf_session_lifecycle(
    name: Text,
    answer: Option<Answer>,
    ctx: Context,
    close: Option<Action>,
    stop: Option<Action>,
    teardown: Option<Action>,
) -> u32 {
    let mut stored = [0; 16];
    unsafe { strlcpy(stored.as_mut_ptr(), name, stored.len()) };
    let session = Session {
        name: stored,
        answer,
        ctx,
        close,
        stop,
        teardown,
    };
    let mut t = table();
    let owner = Owner {
        created: t.serial,
        session,
        refs: 1,
        seen: 0,
    };
    t.serial += 1;
    let id = if let Some(id) = t.owners.iter().position(Option::is_none) {
        t.owners[id] = Some(owner);
        id
    } else {
        t.owners.push(Some(owner));
        t.owners.len() - 1
    };
    t.allocate(Slot { id, domain: false })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sf_session(
    name: Text,
    answer: Option<Answer>,
    ctx: Context,
    close: Option<Action>,
) -> u32 {
    unsafe { sf_session_lifecycle(name, answer, ctx, close, None, None) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sf_stop_all() {
    // Pin *every* stop target before the first callback. A stop can trigger
    // a close on a different session or wake an otherwise slotless request.
    let mut stopped: Vec<_> = table()
        .owners
        .iter_mut()
        .enumerate()
        .filter_map(|(id, entry)| {
            let owner = entry.as_mut()?;
            owner.session.stop?;
            owner.refs += 1;
            Some((owner.created, id, owner.session))
        })
        .collect();
    if stopped.is_empty() {
        return;
    }
    stopped.sort_unstable_by_key(|s| Reverse(s.0));
    for &(_, _, session) in &stopped {
        unsafe { session.stop.unwrap()(session.ctx) };
    }
    let mut t = table();
    stopped.retain(|&(_, id, _)| t.release(id).is_some());
    drop(t);
    for (_, _, session) in stopped {
        finish(Some(session));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sf_teardown() {
    // Called after guest threads are parked. References on abandoned guest
    // stacks will never be dropped. Use the service's post-park cleanup
    // instead of close, which may try to join a parked thread.
    let mut owners = {
        let mut t = table();
        t.slots.fill(None);
        std::mem::take(&mut t.owners)
    };
    owners.sort_unstable_by_key(|o| Reverse(o.as_ref().map(|owner| owner.created)));
    for owner in owners.into_iter().flatten() {
        if let Some(teardown) = owner.session.teardown {
            unsafe { teardown(owner.session.ctx) };
        }
    }
    TRACE.store(-1, Relaxed);
}

fn registered() -> &'static [Service] {
    static SERVICES: OnceLock<&[Service]> = OnceLock::new();
    SERVICES.get_or_init(|| {
        let mut bytes = 0;
        // SAFETY: Every __DATA,swsf producer emits one natural-alignment
        // Service record. The installer checks the linked section for gaps.
        unsafe {
            let base = getsectiondata(
                &raw const __dso_handle,
                c"__DATA".as_ptr(),
                c"swsf".as_ptr(),
                &mut bytes,
            )
            .cast::<Service>();
            if base.is_null() {
                &[]
            } else {
                std::slice::from_raw_parts(base, bytes / size_of::<Service>())
            }
        }
    })
}

unsafe extern "C" fn connect(out: *mut u32, name: Text) -> u32 {
    // These services return zeroed data. For example, no registered alarms
    // and no cloud backup settings. Mission events are discarded locally.
    const ZERO: [&CStr; 9] = [
        c"olsc:u",
        c"caps:su",
        c"caps:u",
        c"caps:a",
        c"caps:c",
        c"caps:sc",
        c"caps:ss",
        c"notif:a",
        c"mnpp:app",
    ];
    // SAFETY: Guest service names can occupy all eight bytes without a
    // terminator. Compare at most eight, store only the host's C string.
    unsafe {
        for service in ZERO {
            if strncmp(name, service.as_ptr(), 8) == 0 {
                let handle = sf_session(service.as_ptr(), None, null_mut(), None);
                out.write_unaligned(handle);
                dm_log(
                    c"[dm] sf: %s → host session %#x (every request succeeds with zeroed output)"
                        .as_ptr(),
                    service.as_ptr(),
                    handle,
                );
                return 0;
            }
        }
        for service in registered() {
            if strncmp(name, service.name, 8) == 0 {
                let handle = sf_session(service.name, Some(service.answer), null_mut(), None);
                out.write_unaligned(handle);
                dm_log(
                    c"[dm] sf: %s → host session %#x".as_ptr(),
                    service.name,
                    handle,
                );
                return 0;
            }
        }
        dm_log(c"[dm] [RED] sf: the game connects to service %.8s itself, which the host does not serve".as_ptr(), name);
    }
    NOT_REGISTERED
}

fn invalid(action: &CStr, handle: u32) -> u32 {
    unsafe {
        dm_log(
            c"[dm] [RED] sf: %s on %#x, not a host session".as_ptr(),
            action.as_ptr(),
            handle,
        )
    };
    FAIL
}

unsafe extern "C" fn close(handle: u32) {
    let mut t = table();
    let Some(slot) = t.slot(handle) else {
        drop(t);
        invalid(c"CloseClientSessionHandle", handle);
        return;
    };
    t.slots[(handle - FIRST) as usize] = None;
    let last = t.release(slot.id);
    drop(t);
    finish(last);
}

unsafe extern "C" fn pointer_buffer_size(out: *mut u16, handle: u32) -> u32 {
    if table().slot(handle).is_none() {
        return invalid(c"QueryPointerBufferSize", handle);
    }
    unsafe { out.write_unaligned(0) };
    0
}

unsafe extern "C" fn to_domain(out: *mut u32, handle: u32) -> u32 {
    let mut t = table();
    let Some(Some(slot)) = t.slots.get_mut(handle.wrapping_sub(FIRST) as usize) else {
        drop(t);
        return invalid(c"ConvertSessionToDomain", handle);
    };
    slot.domain = true;
    drop(t);
    unsafe { out.write_unaligned(1) };
    0
}

unsafe extern "C" fn duplicate(out: *mut u32, handle: u32) -> u32 {
    let mut t = table();
    let Some(slot) = t.slot(handle) else {
        drop(t);
        return invalid(c"DuplicateSession", handle);
    };
    t.owners[slot.id].as_mut().unwrap().refs += 1;
    let new = t.allocate(slot);
    drop(t);
    unsafe { out.write_unaligned(new) };
    0
}

unsafe extern "C" fn duplicate_ex(out: *mut u32, handle: u32, _tag: u32) -> u32 {
    unsafe { duplicate(out, handle) }
}

unsafe extern "C" fn camera_answer(req: *mut Request) -> u32 {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    let cmd = unsafe { (*req).cmd };
    match cmd {
        3 | 4 => 0, // Camera context supported, even without a device.
        21 => {
            unsafe { (*req).out_copy = hle_new_event(null_mut()) };
            0
        }
        _ => {
            if cmd != 29 && !LOGGED.swap(true, Relaxed) {
                unsafe {
                    dm_log(
                        c"[dm] sf: camera command %u answered 0x7c4 (no camera device)".as_ptr(),
                        cmd,
                    )
                };
            }
            0x7c4
        }
    }
}

unsafe extern "C" fn camera_context(out: *mut u32) -> u32 {
    unsafe {
        let h = sf_session(c"camera".as_ptr(), Some(camera_answer), null_mut(), None);
        out.write_unaligned(h);
        dm_log(
            c"[dm] sf: camera context → host session %#x (no camera)".as_ptr(),
            h,
        );
    }
    0
}

fn address(lo: u32, mid: u32, hi: u32, size: u64) -> *mut u8 {
    let addr = lo as usize | (mid as usize) << 32 | (hi as usize) << 36;
    // SAFETY: The guest mode and its address window are set before guest
    // execution, and stay valid until all guest threads have been parked.
    unsafe {
        if g_is_arm32 != 0 {
            return if lo == 0 || g_guest32_base.is_null() {
                null_mut()
            } else {
                g_guest32_base.wrapping_add(lo as usize)
            };
        }
        // The oldest SDK serializes only 36 address bits. Never translate
        // an existing guest mapping, loaded module or the calling stack.
        if addr != 0
            && hi == 0
            && dm_sdk_major() == 0
            && dm_guest_as_contains(addr) == 0
            && module_of(addr as *const c_void).is_null()
        {
            let thread = pthread_self();
            let top = pthread_get_stackaddr_np(thread) as usize;
            let stack = pthread_get_stacksize_np(thread);
            if top < stack || addr < top - stack || addr >= top {
                return dm_guest_as_resolve_36(addr as u64, size) as *mut u8;
            }
        }
    }
    addr as *mut u8
}

static TRACE: AtomicI8 = AtomicI8::new(-1);

fn tracing() -> bool {
    let enabled = TRACE.load(Relaxed);
    if enabled >= 0 {
        return enabled != 0;
    }
    let flag = unsafe { getenv(c"DM_SF_TRACE".as_ptr()) };
    let enabled = !flag.is_null() && unsafe { atoi(flag) } != 0;
    TRACE.store(enabled as i8, Relaxed);
    enabled
}

unsafe fn trace_request(name: Text, msg: *const u8, size: usize) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = [0u8; 3 * 128 + 1];
    for k in 0..size.min(128) {
        let byte = unsafe { *msg.add(k) } as usize;
        text[3 * k] = HEX[byte >> 4];
        text[3 * k + 1] = HEX[byte & 15];
        text[3 * k + 2] = b' ';
    }
    unsafe { dm_log(c"[dm] sf: %s request: %s".as_ptr(), name, text.as_ptr()) };
}

// HIPC header and optional process ID / handles precede X pointer records
// (two words) and A/B/W buffer records (three words). The domain and CMIF
// headers start on a 16-byte boundary relative to the caller's buffer.
unsafe fn dispatch(
    mut t: MutexGuard<'_, Table>,
    slot: Slot,
    session: &Session,
    msg: *mut u32,
    size: usize,
) -> u32 {
    let base = msg.cast::<u8>();
    let name = session.name.as_ptr();
    // SAFETY: Caller guarantees 64 or more bytes. Only the first three
    // words are read until all variable-length fields have been bounded.
    let word = |i: usize| unsafe { msg.add(i).read_unaligned() };
    let header = word(0);
    let kind = header & 0xffff;
    let domain = slot.domain && matches!(kind, 4 | 6);
    let nx = (header >> 16 & 15) as usize;
    let na = (header >> 20 & 15) as usize;
    let nb = (header >> 24 & 15) as usize;
    let nw = (header >> 28) as usize;
    let flags = word(1);
    let ndw = flags & 0x3ff;
    let special = flags >> 31;
    let handles = if special != 0 { word(2) } else { 0 };
    let copies = (handles >> 1 & 15) as usize;
    let moves = (handles >> 5 & 15) as usize;
    let mut p = 2 + special as usize + 2 * (handles & 1) as usize;
    let data = p + copies + moves + 2 * nx + 3 * (na + nb + nw);
    let cm = data.next_multiple_of(4);
    let hin = cm + if domain { 4 } else { 0 };
    let end = data + ndw as usize;
    if hin + 4 > size / 4 || end > size / 4 {
        drop(t);
        unsafe {
            dm_log(
                c"[dm] [RED] sf: %s: request of %u data words does not fit %llu bytes".as_ptr(),
                name,
                ndw,
                size as u64,
            );
        }
        return INVALID_HANDLE;
    }

    // Record the command under the existing handle lock. Drop the lock
    // before descriptor translation, tracing or invoking any host code.
    let closing = domain && unsafe { *base.add(4 * cm) } == 2;
    let request = !closing && matches!(kind, 4 | 6);
    let magic = if request { word(hin) } else { 0 };
    let cmd = if magic == SFCI { word(hin + 2) } else { 0 };
    let object = if domain && magic == SFCI {
        word(cm + 1)
    } else {
        0
    };
    let first = if magic == SFCI {
        let owner = t.owners[slot.id].as_mut().unwrap();
        let key = (object & 0xff) << 16 | (cmd & 0xffff);
        std::mem::replace(&mut owner.seen, key) != key
    } else {
        false
    };
    drop(t);

    // SAFETY: Request is the shared C record of scalar fields, byte arrays
    // and nullable raw pointers. Services expect zeroed unused slots.
    let mut q: Request = unsafe { std::mem::zeroed() };
    q.ncopy = copies.min(4) as u32;
    q.nmove = moves.min(4) as u32;
    for i in 0..q.ncopy as usize {
        q.copy[i] = word(p + i);
    }
    p += copies;
    for i in 0..q.nmove as usize {
        q.moved[i] = word(p + i);
    }
    p += moves;
    q.nx = nx.min(4) as u32;
    for i in 0..q.nx as usize {
        let descriptor = word(p + i * 2);
        let size = (descriptor >> 16) as u64;
        let ptr = address(
            word(p + i * 2 + 1),
            descriptor >> 12 & 15,
            descriptor >> 6 & 63,
            size,
        );
        q.x[i] = Buffer { p: ptr, size };
    }
    p += 2 * nx;
    q.na = na.min(4) as u32;
    q.nb = nb.min(4) as u32;
    for i in 0..na + nb + nw {
        let hi = word(p + 2);
        let size = word(p) as u64 | ((hi >> 24 & 15) as u64) << 32;
        let ptr = address(word(p + 1), hi >> 28, hi >> 2 & 0x3fffff, size);
        if i < na.min(4) {
            q.a[i] = Buffer { p: ptr, size };
        } else if i >= na && i - na < nb.min(4) {
            q.b[i - na] = Buffer { p: ptr, size };
        }
        p += 3;
    }

    let trace = tracing();
    if trace {
        unsafe { trace_request(name, base, size) };
    }
    if kind == 2 {
        return CLOSED;
    }
    if !matches!(kind, 4 | 6) {
        unsafe {
            dm_log(
                c"[dm] [RED] sf: %s: HIPC message type %u not served".as_ptr(),
                name,
                kind,
            )
        };
        return INVALID_HANDLE;
    }
    if closing {
        // A domain object closed. No CMIF reply is expected.
        unsafe { base.write_bytes(0, 16) };
        return 0;
    }
    if magic != SFCI {
        unsafe {
            dm_log(
                c"[dm] [RED] sf: %s: request without SFCI (%#x)".as_ptr(),
                name,
                magic,
            )
        };
        return INVALID_HANDLE;
    }
    let version = word(hin + 1);
    q.cmd = cmd & 0xffff;
    q.object = object;
    q.input = unsafe { msg.add(hin + 4).cast() };
    q.in_len = end.saturating_sub(hin + 4) * 4;
    q.ctx = session.ctx;
    // No table lock may span a service call. A service can itself create
    // sessions or close a handle while the original request is active.
    let mut result = session.answer.map_or(0, |answer| unsafe { answer(&mut q) });
    if domain && q.out_move != 0 {
        unsafe {
            dm_log(c"[dm] [RED] sf: %s: command %u returns an object in a domain, which the host does not serve".as_ptr(), name, q.cmd);
        }
        q.out_move = 0;
        result = INVALID_HANDLE;
    }
    if first || trace {
        let status = if result != 0 {
            c"fails"
        } else if session.answer.is_some() {
            c"success"
        } else {
            c"success, zeroed output"
        };
        let copy = if q.out_copy != 0 {
            c", a copied handle"
        } else {
            c""
        };
        let moved = if q.out_move != 0 {
            c", a moved session"
        } else {
            c""
        };
        unsafe {
            dm_log(
                c"[dm] sf: %s object %u command %u (%u data words in): %s%s%s".as_ptr(),
                name,
                object,
                cmd,
                ndw,
                status.as_ptr(),
                copy.as_ptr(),
                moved.as_ptr(),
            );
        }
    }
    unsafe { reply(msg, size, domain, version, result, &q) };
    0
}

unsafe fn reply(msg: *mut u32, size: usize, domain: bool, version: u32, result: u32, q: &Request) {
    let copy = u32::from(q.out_copy != 0);
    let moved = u32::from(q.out_move != 0);
    let special = copy + moved > 0;
    let words = if special {
        3 + (copy + moved) as usize
    } else {
        2
    };
    let out = words.next_multiple_of(4) + if domain { 4 } else { 0 };
    let end = size.min(0x1000);
    // SAFETY: At most 16 header words fit the minimum 64-byte buffer.
    // Never write past the first page, even with a larger caller buffer.
    let put = |i: usize, value: u32| unsafe { msg.add(i).write_unaligned(value) };
    unsafe { msg.cast::<u8>().write_bytes(0, end) };
    put(
        1,
        (end / 4 - words).min(0x3ff) as u32 | (special as u32) << 31,
    );
    if special {
        put(2, (copy << 1) | (moved << 5));
        if copy != 0 {
            put(3, q.out_copy);
        }
        if moved != 0 {
            put(3 + copy as usize, q.out_move);
        }
    }
    put(out, SFCO);
    put(out + 1, version);
    put(out + 2, result);
    let start = (out + 4) * 4;
    if result == 0 && q.out_len <= q.out.len() && start + q.out_len <= end {
        unsafe {
            msg.cast::<u8>()
                .add(start)
                .copy_from_nonoverlapping(q.out.as_ptr(), q.out_len)
        };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sf_send_sync_request(handle: u32, msg: *mut u32, size: u64) -> u32 {
    let mut t = table();
    let Some(slot) = t.slot(handle).filter(|_| size >= 64 && !msg.is_null()) else {
        drop(t);
        unsafe {
            dm_log(
                c"[dm] [RED] sf: SendSyncRequest on %#x (%llu bytes), not a host session".as_ptr(),
                handle,
                size,
            )
        };
        return INVALID_HANDLE;
    };
    let owner = t.owners[slot.id].as_mut().unwrap();
    owner.refs += 1;
    let session = owner.session;
    let result = unsafe { dispatch(t, slot, &session, msg, size as usize) };
    let last = table().release(slot.id);
    finish(last);
    result
}

unsafe extern "C" fn success() -> u32 {
    0
}
unsafe extern "C" fn finalize() {}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_sf_services: [Entry; 13] = [
    service!(c"_ZN2nn6camera3sdk20DestroyCameraContextEv", c"camera context destroyed: nothing to release on the host", success() -> u32),
    service!(c"_ZN2nn6applet24BeginUsingCameraResourceEv", c"applet camera resource: always available to this game", success() -> u32),
    service!(c"_ZN2nn6applet22EndUsingCameraResourceEv", c"applet camera resource released", success() -> u32),
    service!(c"_ZN2nn6camera3sdk19CreateCameraContextEPNS_5gsdrv18UniqueNativeHandleE", c"camera context (a camera service session through gsv) → a host session with no camera", camera_context(*mut u32) -> u32),
    service!(c"_ZN2nn2sf4hipc31InitializeHipcServiceResolutionEv", c"service name resolution (connects to sm); the host resolves the names it serves itself", success() -> u32),
    service!(c"_ZN2nn2sf4hipc29FinalizeHipcServiceResolutionEv", c"service name resolution (sm)", finalize()),
    service!(c"_ZN2nn2sf4hipc20ConnectToHipcServiceEPNS_3svc6HandleEPKc", c"connect to a service through sm → a host session for the services the host serves", connect(*mut u32, Text) -> u32),
    service!(c"_ZN2nn2sf4hipc24CloseClientSessionHandleENS_3svc6HandleE", c"close a session (kernel handle) → the host session", close(u32)),
    service!(c"_ZN2nn2sf4hipc6client22QueryPointerBufferSizeEPtNS_3svc6HandleE", c"control request: pointer buffer size of a session → 0 for a host session", pointer_buffer_size(*mut u16, u32) -> u32),
    service!(c"_ZN2nn2sf4hipc6client22ConvertSessionToDomainEPNS0_4cmif18CmifDomainObjectIdENS_3svc6HandleE", c"control request: convert a session to a domain → the host session's object 1", to_domain(*mut u32, u32) -> u32),
    service!(c"_ZN2nn2sf4hipc6client16DuplicateSessionEPNS_3svc6HandleES4_", c"control request: clone a session → a new host session to the same service", duplicate(*mut u32, u32) -> u32),
    service!(c"_ZN2nn2sf4hipc6client18DuplicateSessionExEPNS_3svc6HandleES4_j", c"control request: clone a session (with a tag) → a new host session to the same service", duplicate_ex(*mut u32, u32, u32) -> u32),
    service!(c"_ZN2nn2sf4hipc15SendSyncRequestENS_3svc6HandleEPvm", c"send a request on a session (svcSendSyncRequest) → answered by the host for its sessions", sf_send_sync_request(u32, *mut u32, u64) -> u32),
];
