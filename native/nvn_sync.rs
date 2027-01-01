// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN sync objects and command lists. The replay queue owns fence receipts
//! and the segment allocator owns overflow storage. Never keep references to
//! guest objects over an allocation or a guest callback, which may reenter.

use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{Relaxed, SeqCst},
    },
};
use std::sync::OnceLock;

type Ptr = *mut c_void;
type Arg = *const c_void;
type Cmd = *mut Command;

unsafe extern "C" {
    fn now_ns() -> u64;
    fn dm_thread_native_wait(entering: i32);
    fn dm_log(format: *const c_char, ...);
    fn malloc(size: usize) -> Ptr;
    fn abort() -> !;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn dm_gl_sync_publish(serial: u64, from_nvn: i32) -> Ptr;
    fn dm_gl_sync_serial(sync: Arg, serial: *mut u64, from_nvn: *mut i32) -> i32;
    fn dm_gl_wait_serial(serial: u64, timeout: u64) -> i32;
    fn mtl_wait(fence: u64, timeout: u64) -> i32;
    fn mtl_wait_acq(fence: u64, timeout: u64) -> i32;
    fn nvn_sync_record(sync: *mut Sync);
    fn nvn_sync_release(sync: *mut Sync);
    fn nvn_sync_wait(sync: *const Sync, timeout: u64) -> i32;
    fn nvn_sync_ref_acq(sync: *const Sync) -> u64;
    fn nvn_queue_fence(queue: Ptr, sync: *mut Sync);
    fn nvn_queue_wait_sync(queue: Ptr, sync: *const Sync);

    fn feo_nvn_sync_gpu_point(sync: *const Sync, serial: *mut u64, from_nvn: *mut i32) -> i32;
    fn feo_nvn_sync_acquire(wait: Ptr, timeout: u64, waited: *mut i32) -> i32;
    fn feo_nvn_sync_ns() -> *const AtomicU64;
    fn feo_nvn_sync_written(c: *const Command, start: *const u8, len: u64);
    fn feo_nvn_sync_segment(c: Cmd, start: *mut u8, len: usize, empty_pool: i32);
    fn feo_nvn_sync_copy_alloc(c: Cmd, op: u32, size: u32) -> *mut u8;
    fn feo_nvn_sync_next(iter: *mut ControlIter, entry: *mut u64) -> i32;
    fn feo_nvn_sync_record(
        list: Arg,
        entry: u64,
        start: *const u8,
        end: *const u8,
        header: *mut Header,
    ) -> i32;
    fn feo_nvn_commands_alloc(c: Ptr, op: u32, size: u32) -> *mut u8;
    fn feo_nvn_vpool_taken(pool: Arg);
}

const SYNC: u32 = u32::from_le_bytes(*b"SYNC");
const GL: u32 = 5;
const RECORDED: u32 = 6;
const ALREADY_SIGNALED: u32 = 0;
const SATISFIED: u32 = 1;
const EXPIRED: u32 = 2;
const FAILED: u32 = 3;

#[repr(C, packed)]
struct Sync {
    magic: u32,
    fenced: u32,
    fence: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSyncInitialize(s: *mut Sync, _: Ptr) -> u8 {
    unsafe {
        s.write(Sync {
            magic: SYNC,
            fenced: 0,
            fence: 0,
        })
    };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSyncFinalize(s: *mut Sync) {
    unsafe {
        nvn_sync_release(s);
        (*s).magic = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSyncSetDebugLabel(_: *mut Sync, _: *const c_char) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueFenceSync(q: Ptr, s: *mut Sync, _: u32, _: i32) {
    unsafe { nvn_queue_fence(q, s) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnQueueWaitSync(q: Ptr, s: *const Sync) -> u8 {
    unsafe { nvn_queue_wait_sync(q, s) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSyncCreateGLSync(s: *const Sync, out: *mut Ptr) -> i32 {
    if out.is_null() {
        return 4;
    }
    let (mut serial, mut origin) = (0, 0);
    unsafe {
        let handle = if feo_nvn_sync_gpu_point(s, &mut serial, &mut origin) != 0 {
            dm_gl_sync_publish(serial, origin)
        } else {
            ptr::null_mut()
        };
        out.write_unaligned(handle);
        if handle.is_null() { 4 } else { 0 }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSyncInitializeFromFencedGLSync(
    s: *mut Sync,
    _: Ptr,
    gl: Arg,
    status: *mut i32,
) -> u8 {
    let (mut serial, mut origin) = (0, 0);
    unsafe {
        let valid = dm_gl_sync_serial(gl, &mut serial, &mut origin) != 0;
        if !status.is_null() {
            status.write_unaligned(if valid { 0 } else { 4 });
        }
        if valid {
            s.write(Sync {
                magic: SYNC,
                fenced: if origin != 0 { 1 } else { GL },
                fence: serial,
            });
        }
        u8::from(valid)
    }
}

#[cold]
unsafe fn expired(s: *const Sync, timeout: u64, waited: u64) -> u32 {
    static WARNINGS: AtomicI32 = AtomicI32::new(0);
    if timeout >= 1_000_000_000 && WARNINGS.fetch_add(1, SeqCst) < 8 {
        unsafe {
            let reason = match (*s).fenced {
                0 => c"never fenced since its Initialize",
                3 => c"its queue receipt not published",
                4 => c"its acquire wait not satisfied",
                _ => c"its fence not reached",
            };
            dm_log(c"[dm] [RED] nvnSyncWait: a %.1f s wait on sync %p expired after %.1f s (%s, fence %#llx)".as_ptr(),
                timeout as f64 / 1e9, s, waited as f64 / 1e9, reason.as_ptr(), (*s).fence);
        }
    }
    EXPIRED
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSyncWait(s: *const Sync, timeout: u64) -> u32 {
    unsafe {
        let kind = (*s).fenced;
        match kind {
            // A recorded but unsubmitted fence must keep guarded resources busy.
            RECORDED => return FAILED,
            0 => return ALREADY_SIGNALED,
            4 => {
                let handle = nvn_sync_ref_acq(s);
                if handle == 0 {
                    return ALREADY_SIGNALED;
                }
                // The deferred acquire performs its own pacing and drops the reference.
                let start = now_ns();
                let mut waited = 0;
                if feo_nvn_sync_acquire(handle as Ptr, timeout, &mut waited) == 0 {
                    return expired(s, timeout, now_ns().wrapping_sub(start));
                }
                return if waited != 0 {
                    SATISFIED
                } else {
                    ALREADY_SIGNALED
                };
            }
            _ => {}
        }
        let wait = |ns| match kind {
            GL => dm_gl_wait_serial((*s).fence, ns),
            3 => nvn_sync_wait(s, ns),
            2 => mtl_wait_acq((*s).fence, ns),
            _ => mtl_wait((*s).fence, ns),
        };
        if wait(0) != 0 {
            return ALREADY_SIGNALED;
        }
        if timeout == 0 {
            return EXPIRED;
        }
        let start = now_ns();
        dm_thread_native_wait(1);
        let ok = wait(timeout);
        dm_thread_native_wait(0);
        let elapsed = now_ns().wrapping_sub(start);
        (*feo_nvn_sync_ns()).fetch_add(elapsed, SeqCst);
        if ok != 0 {
            SATISFIED
        } else {
            expired(s, timeout, now_ns().wrapping_sub(start))
        }
    }
}

// The host stores no ZCull state and applies stencil tests during replay.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSaveZCullData(_: Cmd, _: u64, _: usize) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferRestoreZCullData(_: Cmd, _: u64, _: usize) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetStencilCullCriteria(_: Cmd, _: i32, _: i32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetDebugLabel(_: Cmd, _: *const c_char) {}

type Callback = unsafe extern "C" fn(Cmd, u32, usize, Ptr);

#[repr(C, packed)]
struct Command {
    magic: u32,
    recording: u32,
    cursor: *mut u8,
    guest_flag: u64,
    end: *mut u8,
    begin: *mut u8,
    callback: Option<Callback>,
    user: Ptr,
    device: Ptr,
    used: u64,
    copy_row: i64,
    copy_image: i64,
    cmd_size: usize,
    ctl_mem: *mut u8,
    ctl_size: u32,
    ctl_used: u32,
    pending: [u64; 2],
    list: *mut u8,
    chunk: *mut u8,
    rec_id: u32,
    own_back: u32,
}

#[repr(C)]
struct ControlIter {
    cursor: *const u8,
    done: i32,
}

#[repr(C)]
struct Header {
    op: u32,
    size: u32,
}

const _: () = {
    assert!(size_of::<Command>() == 152);
    assert!(offset_of!(Command, guest_flag) == 16);
    assert!(offset_of!(Command, cmd_size) == 88);
    assert!(offset_of!(Command, pending) == 112);
    assert!(offset_of!(Command, rec_id) == 144);
    assert!(size_of::<Sync>() == 16);
    assert!(size_of::<ControlIter>() == 16);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferInitialize(c: Cmd, device: Ptr) -> u8 {
    unsafe {
        c.write_bytes(0, 1);
        (*c).magic = u32::from_le_bytes(*b"CMDB");
        (*c).device = device;
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferFinalize(c: Cmd) {
    unsafe { (*c).magic = 0 };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetMemoryCallback(c: Cmd, cb: Option<Callback>) {
    unsafe { (*c).callback = cb };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetMemoryCallbackData(c: Cmd, data: Ptr) {
    unsafe { (*c).user = data };
}

// A grant changes the size observed by concurrent sorters. Overflow into a
// host segment leaves it unchanged. Only this naturally aligned word is atomic.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferAddCommandMemory(
    c: Cmd,
    pool: Arg,
    offset: isize,
    len: usize,
) {
    unsafe {
        if !pool.is_null() {
            AtomicUsize::from_ptr(&raw mut (*c).cmd_size).store(len, Relaxed);
        }
        if pool.is_null() || len < size_of::<Header>() {
            feo_nvn_sync_segment(c, ptr::null_mut(), len, i32::from(pool.is_null()));
            return;
        }
        // pool_t starts with magic and flags, then the pointer to CPU storage.
        let storage = pool.byte_add(8).cast::<*mut u8>();
        if storage.read_unaligned().is_null() {
            dm_log(c"[dm] [RED] AddCommandMemory: pool has no CPU storage".as_ptr());
            return;
        }
        feo_nvn_vpool_taken(pool);
        static CBLOG: OnceLock<bool> = OnceLock::new();
        static GRANTS: AtomicU64 = AtomicU64::new(0);
        if *CBLOG.get_or_init(|| !getenv(c"DM_NVN_CBLOG".as_ptr()).is_null()) {
            let n = GRANTS.fetch_add(1, Relaxed).wrapping_add(1);
            if n <= 60 || n.is_multiple_of(500) {
                dm_log(c"[dm] [nvn] AddCommandMemory #%llu cmd=%p pool %p +%#lx length %#zx (recording %d)".as_ptr(),
                    n, c, pool, offset, len, (*c).recording);
            }
        }
        feo_nvn_sync_segment(c, storage.read_unaligned().wrapping_offset(offset), len, 0);
        (*c).used = 0;
    }
}

// Control entries store a 2-bit kind, LAST, length / 8 and address / 8.
// The last pending entry is held back until the next entry or EndRecording.
const CHUNK: u64 = 1 << 62;
const SYNC_ENTRY: u64 = 2 << 62;
const LINK: u64 = 3 << 62;
const KIND_MASK: u64 = 3 << 62;
const LAST: u64 = 1 << 61;
const WAIT: u64 = 1 << 44;
const LENGTH: u64 = ((1 << 17) - 1) << 44;
const ADDRESS: u64 = (1 << 44) - 1;

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferAddControlMemory(c: Cmd, memory: *mut u8, size: usize) {
    let pad = memory.addr().wrapping_neg() & 7;
    let start = memory.wrapping_add(pad);
    let capacity = if memory.is_null() {
        0
    } else {
        (size.saturating_sub(pad) & !7).min(0xfffffff8)
    };
    unsafe {
        if !(*c).list.is_null() && !(*c).ctl_mem.is_null() {
            if capacity < 8 {
                return;
            }
            let link = LINK | (start as u64 >> 3);
            (*c).ctl_mem
                .add((*c).ctl_used as usize)
                .cast::<u64>()
                .write_unaligned(link);
        }
        (*c).ctl_mem = start;
        (*c).ctl_size = capacity as u32;
        (*c).ctl_used = 0;
    }
}

#[cold]
unsafe fn lend_control(c: Cmd) {
    // Handles can be replayed indefinitely. There is no guest release signal
    // for these blocks, so retain the original host-wide allocation limit.
    const BLOCK: usize = 64 << 10;
    static BYTES: AtomicUsize = AtomicUsize::new(0);
    let total = BYTES.fetch_add(BLOCK, Relaxed) + BLOCK;
    unsafe {
        if total > 256 << 20 {
            dm_log(c"[dm] FATAL NVN control memory: the game gives none and host-lent control memory reached 256 MB".as_ptr());
            abort();
        }
        let memory = malloc(BLOCK);
        if memory.is_null() {
            dm_log(c"[dm] FATAL NVN control memory: cannot lend a block".as_ptr());
            abort();
        }
        if total == BLOCK || total.is_multiple_of(16 << 20) {
            dm_log(c"[dm] [nvn] the game gave no control memory when asked, the host lends a block (%llu KB so far)".as_ptr(), (total >> 10) as u64);
        }
        h_nvnCommandBufferAddControlMemory(c, memory.cast(), BLOCK);
    }
}

unsafe fn put(c: Cmd, entry: u64) {
    // Reserve space for a LINK after each non-final entry.
    let need = if entry & LAST != 0 { 8 } else { 16 };
    unsafe {
        let mut tries = 0;
        while (*c).ctl_mem.is_null() || (*c).ctl_size.wrapping_sub((*c).ctl_used) < need {
            if tries < 2
                && let Some(callback) = (*c).callback
            {
                callback(c, 1, need as usize, (*c).user);
                tries += 1;
            } else {
                lend_control(c);
                break;
            }
        }
        let p = (*c).ctl_mem.add((*c).ctl_used as usize);
        p.cast::<u64>().write_unaligned(entry);
        (*c).ctl_used = (*c).ctl_used.wrapping_add(8);
        if (*c).list.is_null() {
            (*c).list = p;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_ctl_flush(c: Cmd) {
    unsafe {
        if (*c).pending[1] != 0 {
            put(c, (*c).pending[0]);
            (*c).pending = [(*c).pending[1], 0];
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_ctl_push(c: Cmd, entry: u64) {
    unsafe {
        feo_nvn_ctl_flush(c);
        let slot = usize::from((*c).pending[0] != 0);
        (*c).pending[slot] = entry;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_ctl_chunk_close(c: Cmd) {
    unsafe {
        let chunk = (*c).chunk;
        if !chunk.is_null() && (*c).cursor > chunk {
            let bytes = ((*c).cursor.addr() - chunk.addr()) as u64;
            feo_nvn_sync_written(c, chunk, bytes);
            feo_nvn_ctl_push(c, CHUNK | ((bytes >> 3) << 44) | (chunk as u64 >> 3));
        }
        (*c).chunk = ptr::null_mut();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBeginRecording(c: Cmd) {
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    unsafe {
        if (*c).recording != 0 {
            dm_log(c"[dm] [RED] BeginRecording re-entered".as_ptr());
        }
        // State 2 defers the recording's first address until its first record.
        (*c).recording = 2;
        (*c).rec_id = SERIAL.fetch_add(1, Relaxed).wrapping_add(1);
        (*c).chunk = ptr::null_mut();
        (*c).list = ptr::null_mut();
        (*c).pending = [0, 0];
        (*c).own_back = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferEndRecording(c: Cmd) -> u64 {
    unsafe {
        feo_nvn_ctl_chunk_close(c);
        if (*c).pending[0] == 0 {
            (*c).pending[0] = CHUNK;
        }
        feo_nvn_ctl_flush(c);
        put(c, (*c).pending[0] | LAST);
        (*c).pending[0] = 0;
        let handle = (*c).list;
        (*c).list = ptr::null_mut();
        (*c).recording = 0;
        handle as u64
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferIsRecording(c: *const Command) -> u8 {
    unsafe { u8::from((*c).recording != 0) }
}

// nvn_obj.h opcodes. The shared allocator installs the eight-byte header
// and returns the next byte. Event and uniform padding remains untouched.
const SIGNAL_EVENT: u32 = 4;
const REPORT_COUNTER: u32 = 5;
const COPY_BUFFER: u32 = 6;
const UPDATE_UNIFORM: u32 = 7;
const RESET_COUNTER: u32 = 37;
const FENCE_SYNC: u32 = 42;
const WAIT_EVENT: u32 = 56;
const WAIT_SYNC: u32 = 57;

unsafe fn emit_sync(c: Cmd, op: u32, s: *const Sync) {
    let addr = s as u64;
    unsafe {
        // A memory callback may fence before adding command memory. Use a
        // control token here to avoid recursively requesting the same memory.
        if (*c).recording != 0 && addr & 7 == 0 && addr >> 47 == 0 {
            feo_nvn_ctl_chunk_close(c);
            let flag = if op == WAIT_SYNC { WAIT } else { 0 };
            feo_nvn_ctl_push(c, SYNC_ENTRY | flag | (addr >> 3));
            feo_nvn_ctl_flush(c);
        } else {
            let p = feo_nvn_commands_alloc(c.cast(), op, 16);
            p.cast::<*const Sync>().write_unaligned(s);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferWaitSync(c: Cmd, s: *const Sync) {
    unsafe { emit_sync(c, WAIT_SYNC, s) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferFenceSync(c: Cmd, s: *mut Sync, _: u32, _: i32) {
    unsafe {
        nvn_sync_record(s);
        emit_sync(c, FENCE_SYNC, s);
    }
}

fn valid_handle(handle: u64) -> bool {
    if handle != 0 && handle & 7 == 0 && handle >> 47 == 0 {
        return true;
    }
    unsafe {
        dm_log(
            c"[dm] [RED] CallCommands / CopyCommands: handle %#llx is no command list".as_ptr(),
            handle,
        )
    };
    false
}

unsafe fn append(c: Cmd, entry: u64) {
    unsafe {
        if entry & KIND_MASK == SYNC_ENTRY || entry & LENGTH != 0 {
            feo_nvn_ctl_push(c, entry);
            feo_nvn_ctl_flush(c);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferCallCommands(c: Cmd, count: i32, handles: *const u64) {
    unsafe {
        if (*c).recording == 0 {
            dm_log(c"[dm] [RED] CallCommands outside a recording".as_ptr());
            return;
        }
        if count <= 0 {
            return;
        }
        feo_nvn_ctl_chunk_close(c);
        for i in 0..count as usize {
            let handle = handles.add(i).read_unaligned();
            if !valid_handle(handle) {
                continue;
            }
            let cursor = handle as *const u8;
            let first = cursor.cast::<u64>().read_unaligned();
            // Most calls reference a single complete piece. Transfer that
            // entry directly so the callee can reuse its own control memory.
            if first & (LAST | KIND_MASK) == (LAST | CHUNK) {
                append(c, first & !LAST);
                continue;
            }
            let mut iter = ControlIter { cursor, done: 0 };
            let mut entry = 0;
            while feo_nvn_sync_next(&mut iter, &mut entry) != 0 {
                append(c, entry);
            }
        }
    }
}

unsafe fn copy_piece(c: Cmd, list: Arg, entry: u64) {
    let mut p = ((entry & ADDRESS) << 3) as *const u8;
    let len = entry & LENGTH;
    unsafe {
        if entry & KIND_MASK == SYNC_ENTRY {
            let op = if len == WAIT { WAIT_SYNC } else { FENCE_SYNC };
            emit_sync(c, op, p.cast());
            return;
        }
        // CTL_ONE represents one oversized record whose length is in its header.
        let size = if len == LENGTH {
            p.cast::<Header>().read_unaligned().size as usize
        } else {
            ((len >> 44) << 3) as usize
        };
        let end = p.wrapping_add(size);
        let mut h = Header { op: 0, size: 0 };
        // Replay and copy share the piece validator. The guest may already
        // have overwritten this piece with a different-sized recording.
        while feo_nvn_sync_record(list, entry, p, end, &mut h) != 0 {
            let dest = feo_nvn_sync_copy_alloc(c, h.op, h.size);
            let bytes = h.size as usize;
            ptr::copy_nonoverlapping(p, dest, bytes);
            p = p.add(bytes);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferCopyCommands(c: Cmd, count: i32, handles: *const u64) {
    unsafe {
        if (*c).recording == 0 {
            dm_log(c"[dm] [RED] CopyCommands outside a recording".as_ptr());
            return;
        }
        for i in 0..count {
            let handle = handles.add(i as usize).read_unaligned();
            if !valid_handle(handle) {
                continue;
            }
            let mut iter = ControlIter {
                cursor: handle as *const u8,
                done: 0,
            };
            let mut entry = 0;
            while feo_nvn_sync_next(&mut iter, &mut entry) != 0 {
                copy_piece(c, handle as Arg, entry);
            }
        }
    }
}

unsafe fn event(c: Cmd, op: u32, e: Arg, mode: u32, value: u32) {
    unsafe {
        let p = feo_nvn_commands_alloc(c.cast(), op, 24);
        // ev_t.val follows the magic and alignment gap. Read it only once
        // the allocator has completed all callbacks.
        let word = e.byte_add(8).cast::<*mut u32>().read_unaligned();
        p.cast::<*mut u32>().write_unaligned(word);
        p.add(8).cast::<u32>().write_unaligned(mode);
        p.add(12).cast::<u32>().write_unaligned(value);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferWaitEvent(c: Cmd, e: Arg, mode: u32, value: u32) {
    unsafe { event(c, WAIT_EVENT, e, mode, value) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSignalEvent(
    c: Cmd,
    e: Arg,
    mode: u32,
    _: u32,
    _: i32,
    value: u32,
) {
    unsafe { event(c, SIGNAL_EVENT, e, mode, value) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferResetCounter(c: Cmd, kind: u32) {
    unsafe {
        feo_nvn_commands_alloc(c.cast(), RESET_COUNTER, 16)
            .cast::<u64>()
            .write_unaligned(kind.into())
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferReportCounter(c: Cmd, kind: u32, address: u64) {
    unsafe {
        feo_nvn_commands_alloc(c.cast(), REPORT_COUNTER, 24)
            .cast::<[u64; 2]>()
            .write_unaligned([kind.into(), address])
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferCopyBufferToBuffer(
    c: Cmd,
    src: u64,
    dst: u64,
    len: usize,
    _: i32,
) {
    unsafe {
        feo_nvn_commands_alloc(c.cast(), COPY_BUFFER, 32)
            .cast::<[u64; 3]>()
            .write_unaligned([src, dst, len as u64])
    };
}

// cmd_alloc takes a 32-bit aligned length including the header. Bound a
// single request by HOSTSEG_CAP before adding the header or rounding up.
// The allocator still enforces its aggregate cap across all borrowed blocks.
const UNIFORM_LIMIT: usize = (1 << 30) - 24;

fn uniform_chunk(remaining: usize, available: usize, callback: bool) -> usize {
    let chunk = remaining.min(UNIFORM_LIMIT);
    // With a callback, finish the current block or request a record that
    // fits the minimum 512-byte grant even after alignment.
    let room = (available & !7).saturating_sub(24);
    if callback && chunk > 480 && chunk > room {
        if available >= 512 { room } else { 480 }
    } else {
        chunk
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferUpdateUniformBuffer(
    c: Cmd,
    buffer: u64,
    _: usize,
    offset: isize,
    mut len: usize,
    mut src: *const u8,
) {
    let mut dst = buffer.wrapping_add_signed(offset as i64);
    loop {
        unsafe {
            let available = h_nvnCommandBufferGetCommandMemoryFree(c);
            let callback = (*c).callback;
            let chunk = uniform_chunk(len, available, callback.is_some());
            let size = (chunk + 31) & !7;
            let p = feo_nvn_commands_alloc(c.cast(), UPDATE_UNIFORM, size as u32);
            p.cast::<[u64; 2]>().write_unaligned([dst, chunk as u64]);
            if chunk != 0 {
                ptr::copy_nonoverlapping(src, p.add(16), chunk);
            }
            if chunk == len {
                break;
            }
            dst = dst.wrapping_add(chunk as u64);
            src = src.add(chunk);
            len -= chunk;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferGetCommandMemorySize(c: *const Command) -> usize {
    unsafe { AtomicUsize::from_ptr((&raw const (*c).cmd_size).cast_mut()).load(Relaxed) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferGetCommandMemoryUsed(c: *const Command) -> usize {
    unsafe {
        if (*c).begin.is_null() {
            0
        } else {
            (*c).used as usize
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferGetCommandMemoryFree(c: *const Command) -> usize {
    unsafe {
        let cursor = (*c).cursor;
        if cursor.is_null() {
            0
        } else {
            (*c).end.addr().saturating_sub(cursor.addr())
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferGetControlMemorySize(c: *const Command) -> usize {
    unsafe { (*c).ctl_size as usize }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferGetControlMemoryUsed(c: *const Command) -> usize {
    unsafe {
        let pending = usize::from((*c).pending[0] != 0) + usize::from((*c).pending[1] != 0);
        ((*c).ctl_used as usize + pending * 8).min((*c).ctl_size as usize)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferGetControlMemoryFree(c: *const Command) -> usize {
    unsafe { (*c).ctl_size as usize - h_nvnCommandBufferGetControlMemoryUsed(c) }
}

// Both callbacks stay available on the host because its records may outgrow
// a grant sized for the device, even with the SDK callback hints disabled.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetCommandMemoryCallbackEnabled(_: Cmd, _: u32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetControlMemoryCallbackEnabled(_: Cmd, _: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_records_fit_even_for_wide_guest_sizes() {
        let sizes = [
            0,
            1,
            479,
            480,
            481,
            488,
            489,
            511,
            512,
            513,
            4096,
            UNIFORM_LIMIT,
            UNIFORM_LIMIT + 1,
            u32::MAX as usize,
            1_usize << 32,
            usize::MAX,
        ];
        for remaining in sizes {
            for available in sizes {
                for callback in [false, true] {
                    let n = uniform_chunk(remaining, available, callback);
                    assert!(n <= remaining && n <= UNIFORM_LIMIT);
                    assert_eq!(n == 0, remaining == 0);
                    let bytes = (n + 24).next_multiple_of(8);
                    assert!(bytes <= 1 << 30);
                    if !callback {
                        assert_eq!(n, remaining.min(UNIFORM_LIMIT));
                    } else if bytes > available {
                        assert_eq!(n, remaining.min(480));
                    } else if n < remaining && n < UNIFORM_LIMIT {
                        assert!(available - bytes < 8);
                    }
                }
            }
        }
    }
}
