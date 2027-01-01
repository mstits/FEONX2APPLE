// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The Metal 4 compiler gate, period capture, recovery ledger and archive
//! startup. The host owns the cells shared with teardown and the warm workers.
//! Arguments and ordinary object returns are +0. Keep +1 results in Owned
//! through the call, transferring only when installing a strong reference.

use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use core::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, null_mut},
    slice,
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicU64,
        Ordering::{AcqRel, Acquire, Relaxed, SeqCst},
    },
};

type Text = *const c_char;
type Slot = *mut Id;
type Lock = *mut u32;
type Counter = *const AtomicI32;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn unlink(path: Text) -> i32;
    fn atexit(f: extern "C" fn()) -> i32;
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn pthread_cond_broadcast(cv: Id) -> i32;
    fn pthread_cond_wait(cv: Id, m: Id) -> i32;
    fn pthread_cond_timedwait(cv: Id, m: Id, until: *const Timespec) -> i32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn os_unfair_lock_lock(lock: Lock);
    fn os_unfair_lock_unlock(lock: Lock);
    fn dispatch_group_create() -> Id;
    fn dispatch_group_enter(group: Id);
    fn dispatch_group_leave(group: Id);
    fn objc_retain(obj: Id) -> Id;
    fn objc_autorelease(obj: Id) -> Id;
    fn objc_storeStrong(slot: Slot, value: Id);
    fn objc_storeWeak(slot: Slot, value: Id) -> Id;
    fn objc_loadWeakRetained(slot: Slot) -> Id;
    fn objc_getAssociatedObject(obj: Id, key: *const c_void) -> Id;
    fn objc_setAssociatedObject(obj: Id, key: *const c_void, value: Id, policy: usize);
    static dm_present_ns: AtomicU64;
    #[link_name = "feo_m4_gate"]
    static GATE: Gate;
    #[link_name = "feo_m4_capture"]
    static CAPTURE: Capture;
    #[link_name = "feo_m4_storage"]
    static STORAGE: Storage;
}

macro_rules! mlog {
    ($msg:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $msg, "\0").as_ptr().cast() $(, $arg)*)
    };
}

// New compiles wait as soon as an archive writer arrives. A serialization
// that overlaps compilation can invalidate an in-use Metal binary (#2513).
// Hold the writer gate through timeout: an unresolved plain compile might
// still report service death, in which case the period must be discarded.
#[repr(C)]
struct Gate {
    mutex: Id,
    condition: Id,
    compiles: *mut i32,
    plain: *mut i32,
    writers: *mut i32,
    held_ns: *const AtomicU64,
    holds: *const AtomicU64,
    timeout: *const i32,
    tool_timeout: *const i32,
    tool: *const i32,
    functions: Id,
    released: Id,
    busy: *mut u64,
    nbusy: *mut i32,
    guard: *const i32,
    waits: Counter,
    gave_up: Counter,
    fn_timeout: *const i32,
    uptime: unsafe extern "C" fn() -> u64,
    now: unsafe extern "C" fn() -> u64,
}
const _: () = assert!(size_of::<Gate>() == 20 * 8);
const ETIMEDOUT: i32 = 60;

#[repr(C)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}

fn deadline(ms: i32) -> Timespec {
    let ns = unsafe { clock_gettime_nsec_np(0) } as i64 + i64::from(ms) * 1_000_000;
    Timespec {
        seconds: ns / 1_000_000_000,
        nanos: ns % 1_000_000_000,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_recent_present() -> i32 {
    unsafe {
        let last = dm_present_ns.load(Relaxed);
        i32::from(last != 0 && (GATE.now)().wrapping_sub(last) < 10_000_000_000)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_enter(plain: i32) {
    unsafe {
        let g = &GATE;
        pthread_mutex_lock(g.mutex);
        if *g.writers != 0 {
            let start = (g.uptime)();
            loop {
                pthread_cond_wait(g.condition, g.mutex);
                if *g.writers == 0 {
                    break;
                }
            }
            (*g.held_ns).fetch_add((g.uptime)().wrapping_sub(start), SeqCst);
            (*g.holds).fetch_add(1, SeqCst);
        }
        *g.compiles += 1;
        *g.plain += plain;
        pthread_mutex_unlock(g.mutex);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_leave(plain: i32) {
    unsafe {
        let g = &GATE;
        pthread_mutex_lock(g.mutex);
        *g.plain -= plain;
        *g.compiles -= 1;
        if *g.compiles == 0 && *g.writers != 0 {
            pthread_cond_broadcast(g.condition);
        }
        pthread_mutex_unlock(g.mutex);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ser_begin() -> i32 {
    static TOLD: AtomicBool = AtomicBool::new(false);
    unsafe {
        let g = &GATE;
        pthread_mutex_lock(g.mutex);
        *g.writers += 1;
        let wait = if *g.tool != 0 {
            *g.tool_timeout
        } else {
            *g.timeout
        };
        if *g.compiles != 0 {
            let until = deadline(wait);
            while *g.compiles != 0
                && pthread_cond_timedwait(g.condition, g.mutex, &until) != ETIMEDOUT
            {}
        }
        let (left, plain) = (*g.compiles, *g.plain);
        pthread_mutex_unlock(g.mutex);
        if left != 0 && !TOLD.swap(true, SeqCst) {
            let reason = if plain != 0 {
                c"the period is not written before those compiles report their errors"
            } else {
                c"the write goes ahead beside captures of other periods (Metal may crash on that, see ser_begin)"
            };
            mlog!(
                "pipeline archive: %d compiles still under way after %d ms (%d plain): %s",
                left,
                wait,
                plain,
                reason.as_ptr()
            );
        }
        plain
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ser_try_begin() -> i32 {
    unsafe {
        let g = &GATE;
        pthread_mutex_lock(g.mutex);
        let ready = *g.compiles == 0 && *g.writers == 0 && arch_recent_present() == 0;
        if ready {
            *g.writers += 1;
        }
        pthread_mutex_unlock(g.mutex);
        i32::from(ready)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ser_end() {
    unsafe {
        pthread_mutex_lock(GATE.mutex);
        *GATE.writers -= 1;
        pthread_cond_broadcast(GATE.condition);
        pthread_mutex_unlock(GATE.mutex);
    }
}

// Never capture the same vertex, mesh, object or compute function twice
// concurrently (#815). The worker retry lists share this mutex and condition.
// Keep the common uncontended case allocation-free and avoid asking the clock
// for a deadline when no wait is required.
const BUSY_MAX: usize = 256;
unsafe fn busy(keys: &[u64]) -> bool {
    unsafe {
        let claimed = slice::from_raw_parts(GATE.busy, *GATE.nbusy as usize);
        keys.iter().any(|key| claimed.contains(key))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fn_busy(keys: *const u64, count: i32) -> i32 {
    unsafe { i32::from(count > 0 && busy(slice::from_raw_parts(keys, count as usize))) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fn_claim(keys: *const u64, count: i32, wait: i32) -> i32 {
    unsafe {
        let g = &GATE;
        if count <= 0 || *g.guard == 0 {
            return 1;
        }
        let keys = slice::from_raw_parts(keys, count as usize);
        pthread_mutex_lock(g.functions);
        let conflict = busy(keys);
        if conflict {
            (*g.waits).fetch_add(1, SeqCst);
        }
        let mut blocked = conflict || keys.len() + *g.nbusy as usize > BUSY_MAX;
        if blocked && wait > 0 {
            let until = deadline(wait);
            loop {
                let result = pthread_cond_timedwait(g.released, g.functions, &until);
                blocked = busy(keys) || keys.len() + *g.nbusy as usize > BUSY_MAX;
                if !blocked || result == ETIMEDOUT {
                    break;
                }
            }
        }
        if !blocked {
            ptr::copy_nonoverlapping(keys.as_ptr(), g.busy.add(*g.nbusy as usize), keys.len());
            *g.nbusy += count;
        }
        pthread_mutex_unlock(g.functions);
        i32::from(!blocked)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fn_release(keys: *const u64, count: i32) {
    unsafe {
        let g = &GATE;
        if count <= 0 || *g.guard == 0 {
            return;
        }
        pthread_mutex_lock(g.functions);
        let claimed = slice::from_raw_parts_mut(g.busy, *g.nbusy as usize);
        let mut n = claimed.len();
        for key in slice::from_raw_parts(keys, count as usize) {
            if let Some(i) = claimed[..n].iter().position(|k| k == key) {
                n -= 1;
                claimed[i] = claimed[n];
            }
        }
        *g.nbusy = n as i32;
        pthread_cond_broadcast(g.released);
        pthread_mutex_unlock(g.functions);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fn_wait_ms() -> i32 {
    unsafe {
        if *GATE.tool != 0 {
            *GATE.tool_timeout
        } else {
            *GATE.fn_timeout
        }
    }
}

unsafe fn is_kind(object: Id, name: &CStr) -> bool {
    unsafe { send!(object, c"isKindOfClass:", Id => objc_getClass(name.as_ptr()); bool) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_function(mut fd: Id, tag_key: *const c_void) -> u64 {
    unsafe {
        while is_kind(fd, c"MTL4SpecializedFunctionDescriptor") {
            fd = send!(fd, c"functionDescriptor"; Id);
        }
        if !is_kind(fd, c"MTL4LibraryFunctionDescriptor") {
            return 0;
        }
        let lib = send!(fd, c"library"; Id);
        let name = send!(fd, c"name"; Id);
        if lib.is_null() || name.is_null() {
            return 0;
        }
        let tag = objc_getAssociatedObject(lib, tag_key);
        let id = if tag.is_null() {
            lib.addr() as u64
        } else {
            send!(tag, c"hash"; u64)
        };
        let key = id.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ send!(name, c"hash"; u64);
        key.max(1)
    }
}

// Public ivars are exported by Clang as 32-bit offsets on arm64. Use exactly
// those offsets to accommodate the Objective-C runtime's non-fragile layout.
// A field pointer is only used while the enclosing object has a live owner.
macro_rules! ivar {
    ($object:expr, $name:literal, $ty:ty) => {{
        unsafe extern "C" {
            #[link_name = concat!("OBJC_IVAR_$_", $name)]
            static OFFSET: u32;
        }
        $object.byte_add(OFFSET as usize).cast::<$ty>()
    }};
}
macro_rules! counter {
    ($object:expr, $name:literal) => {
        &*ivar!($object, $name, AtomicI32)
    };
}

unsafe fn new(class: &CStr) -> Owned {
    unsafe { Owned(send!(objc_getClass(class.as_ptr()), c"new"; Id)) }
}
unsafe fn autorelease(value: Owned) -> Id {
    unsafe { objc_autorelease(core::mem::ManuallyDrop::new(value).0) }
}
unsafe fn utf8(value: Id) -> Text {
    unsafe { send!(value, c"UTF8String"; Text) }
}
unsafe fn reason(error: Id) -> Id {
    unsafe { send!(error, c"localizedDescription"; Id) }
}
unsafe fn count(array: Id) -> usize {
    unsafe { send!(array, c"count"; usize) }
}
unsafe fn at(array: Id, i: usize) -> Id {
    unsafe { send!(array, c"objectAtIndexedSubscript:", usize => i; Id) }
}
unsafe fn add(array: Id, value: Id) {
    unsafe { send!(array, c"addObject:", Id => value; ()) }
}

#[repr(C)]
struct Capture {
    device: Slot,
    compiler: Slot,
    epoch: Slot,
    lock: Lock,
    deaths: *const AtomicU64,
    enabled: Counter,
    disabled: Counter,
    added: Counter,
    added_vd: Counter,
    limit: *const i32,
    pkg_lock: Lock,
    items: Slot,
    lost: Counter,
    packaging: unsafe extern "C" fn() -> i32,
    ids: unsafe extern "C" fn(Id, *mut u64) -> i32,
    key: unsafe extern "C" fn(Id) -> u64,
    flush: unsafe extern "C" fn(Id),
    full: unsafe extern "C" fn(Id),
    fallback: unsafe extern "C" fn(Id) -> Id,
    sparse: Id,
    sparse_lock: Lock,
    is_sparse: unsafe extern "C" fn(Id) -> i32,
    stage_id: unsafe extern "C" fn(Id) -> u64,
    summary: [*mut i32; 7],
}
const _: () = assert!(size_of::<Capture>() == 30 * 8);

#[unsafe(no_mangle)]
unsafe extern "C" fn ep_new() -> Id {
    unsafe {
        let device = *CAPTURE.device;
        let desc = new(c"MTL4PipelineDataSetSerializerDescriptor");
        send!(desc.0, c"setConfiguration:", usize => 2; ());
        let epoch = new(c"ArchEpoch");
        *ivar!(epoch.0, "ArchEpoch.deaths", u64) = (*CAPTURE.deaths).load(SeqCst);
        let writer =
            Owned(send!(device, c"newPipelineDataSetSerializerWithDescriptor:", Id => desc.0; Id));
        if writer.0.is_null() {
            return null_mut();
        }
        objc_storeStrong(ivar!(epoch.0, "ArchEpoch.ser", Id), writer.0);
        let compiler_desc = new(c"MTL4CompilerDescriptor");
        send!(compiler_desc.0, c"setPipelineDataSetSerializer:", Id => writer.0; ());
        let compiler = Owned(
            send!(device, c"newCompilerWithDescriptor:error:", Id => compiler_desc.0, Slot => null_mut(); Id),
        );
        if compiler.0.is_null() {
            return null_mut();
        }
        objc_storeStrong(ivar!(epoch.0, "ArchEpoch.comp", Id), compiler.0);
        // Transfer dispatch_group_create's +1 to the freshly allocated epoch.
        *ivar!(epoch.0, "ArchEpoch.busy", Id) = dispatch_group_create();
        autorelease(epoch)
    }
}

unsafe fn current_epoch(join: bool) -> Owned {
    unsafe {
        os_unfair_lock_lock(CAPTURE.lock);
        let ep = Owned(objc_retain(*CAPTURE.epoch));
        if join {
            counter!(ep.0, "ArchEpoch.active").fetch_add(1, SeqCst);
            dispatch_group_enter(*ivar!(ep.0, "ArchEpoch.busy", Id));
        }
        os_unfair_lock_unlock(CAPTURE.lock);
        ep
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ep_enter() -> Id {
    unsafe { autorelease(current_epoch(true)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ep_leave(ep: Id) {
    unsafe {
        counter!(ep, "ArchEpoch.active").fetch_sub(1, SeqCst);
        dispatch_group_leave(*ivar!(ep, "ArchEpoch.busy", Id));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_died(error: Id) -> i32 {
    unsafe {
        if error.is_null() {
            return 0;
        }
        let message = reason(error);
        i32::from(
            !message.is_null()
                && (send!(message, c"containsString:", Id => string(c"XPC_ERROR_CONNECTION_INTERRUPTED"); bool)
                    || send!(message, c"containsString:", Id => string(c"interrupted connection"); bool)),
        )
    }
}

// Compiler service death invalidates every outstanding period, even if the
// failing compile did not request capture. The current period is handed over
// immediately. Earlier periods also check the death count before writing.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_arch_died(error: Id) {
    unsafe {
        if error.is_null() || (*CAPTURE.enabled).load(SeqCst) == 0 || feo_m4_died(error) == 0 {
            return;
        }
        (*CAPTURE.deaths).fetch_add(1, SeqCst);
        let epoch = current_epoch(false);
        if !epoch.0.is_null() {
            if counter!(epoch.0, "ArchEpoch.crashed").swap(1, SeqCst) == 0 {
                mlog!(
                    "[RED] pipeline archive: the compiler service died under a compile (%d captured in the flush period so far): the period is not written, the captures go on in a new one",
                    counter!(epoch.0, "ArchEpoch.n").load(SeqCst)
                );
            }
            (CAPTURE.flush)(epoch.0);
        }
    }
}

unsafe fn refused(ep: Id, error: Id, what: &CStr) {
    unsafe {
        let why = if error.is_null() {
            c"no error given".as_ptr()
        } else {
            utf8(reason(error))
        };
        let n = counter!(ep, "ArchEpoch.n").load(SeqCst);
        if n == 0 {
            if (*CAPTURE.disabled).swap(1, SeqCst) == 0 {
                mlog!(
                    "[RED] pipeline archive: capturing a %s pipeline failed in a new flush period (%s): no more captures this run, pipelines are built without the archive",
                    what.as_ptr(),
                    why
                );
            }
        } else if counter!(ep, "ArchEpoch.failed").swap(1, SeqCst) == 0 {
            mlog!(
                "[RED] pipeline archive: capturing a %s pipeline failed after %d in its flush period (%s): built without the archive, the captures go on in a new period",
                what.as_ptr(),
                n,
                why
            );
            (CAPTURE.flush)(ep);
        }
    }
}

unsafe fn note_key(ep: Id, descriptor: Id, key: u64) {
    unsafe {
        if key == 0 {
            counter!(ep, "ArchEpoch.unkeyed").store(1, SeqCst);
            return;
        }
        let lock = ivar!(ep, "ArchEpoch.klock", u32);
        os_unfair_lock_lock(lock);
        let keys = ivar!(ep, "ArchEpoch.keys", Id);
        if (*keys).is_null() {
            objc_storeStrong(
                keys,
                send!(objc_getClass(c"NSMutableData".as_ptr()), c"data"; Id),
            );
            let probe = Owned(send!(descriptor, c"copy"; Id));
            objc_storeStrong(ivar!(ep, "ArchEpoch.probe", Id), probe.0);
        }
        send!(*keys, c"appendBytes:length:", *const u64 => &key, usize => size_of::<u64>(); ());
        os_unfair_lock_unlock(lock);
    }
}

const PENDING: i32 = 0;
const WRITTEN: i32 = 1;
const BUILDABLE: i32 = 2;
const UNCONFIRMED: i32 = 3;
const REJECTED: i32 = 4;

unsafe fn number(key: u64) -> Id {
    unsafe {
        send!(objc_getClass(c"NSNumber".as_ptr()), c"numberWithUnsignedLongLong:", u64 => key; Id)
    }
}

unsafe fn package(desc: Id, key: u64, pipeline: Pipeline, state: i32, why: Id) {
    unsafe {
        if key == 0 {
            if state != PENDING && state != REJECTED {
                (*CAPTURE.lost).fetch_add(1, SeqCst);
            }
            return;
        }
        // Descriptor copying can enter Metal. Keep it outside the package lock.
        let copy = Owned(if state == REJECTED {
            null_mut()
        } else {
            send!(desc, c"copy"; Id)
        });
        let name = number(key);
        os_unfair_lock_lock(CAPTURE.pkg_lock);
        if (*CAPTURE.items).is_null() {
            let dict = send!(objc_getClass(c"NSMutableDictionary".as_ptr()), c"dictionary"; Id);
            objc_storeStrong(CAPTURE.items, dict);
        }
        let items = *CAPTURE.items;
        let mut item = send!(items, c"objectForKeyedSubscript:", Id => name; Id);
        if item.is_null() {
            let fresh = new(c"ArchPkgItem");
            item = fresh.0;
            *ivar!(item, "ArchPkgItem.key", u64) = key;
            send!(items, c"setObject:forKeyedSubscript:", Id => item, Id => name; ());
        }
        let current = ivar!(item, "ArchPkgItem.state", i32);
        if *current != WRITTEN {
            *current = state;
            *ivar!(item, "ArchPkgItem.vd", i32) = pipeline.vd;
            *ivar!(item, "ArchPkgItem.compute", i32) = i32::from(pipeline.compute);
            let descriptor = ivar!(item, "ArchPkgItem.desc", Id);
            if state == REJECTED || (*descriptor).is_null() {
                objc_storeStrong(descriptor, copy.0);
            }
            if !why.is_null() {
                objc_storeStrong(ivar!(item, "ArchPkgItem.reason", Id), why);
            }
        }
        os_unfair_lock_unlock(CAPTURE.pkg_lock);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_pkg_period_done(ep: Id, ok: i32) {
    unsafe {
        if (CAPTURE.packaging)() == 0 {
            return;
        }
        if ok == 0 && counter!(ep, "ArchEpoch.unkeyed").load(SeqCst) != 0 {
            (*CAPTURE.lost).fetch_add(1, SeqCst);
        }
        let keys = *ivar!(ep, "ArchEpoch.keys", Id);
        let n = send!(keys, c"length"; usize) / size_of::<u64>();
        if n == 0 {
            return;
        }
        let bytes = send!(keys, c"bytes"; *const u64);
        os_unfair_lock_lock(CAPTURE.pkg_lock);
        for i in 0..n {
            let key = number(bytes.add(i).read_unaligned());
            let item = send!(*CAPTURE.items, c"objectForKeyedSubscript:", Id => key; Id);
            if item.is_null() {
                continue;
            }
            let state = ivar!(item, "ArchPkgItem.state", i32);
            if *state != WRITTEN {
                if ok != 0 {
                    *state = WRITTEN;
                    objc_storeStrong(ivar!(item, "ArchPkgItem.desc", Id), null_mut());
                } else {
                    *state = BUILDABLE;
                }
            }
        }
        os_unfair_lock_unlock(CAPTURE.pkg_lock);
    }
}

// These wrappers share the manifest's sparse-stage records with the render
// and compute fallback paths outside period capture.
type StageId = unsafe extern "C" fn(Id) -> u64;
type StageMatch = unsafe extern "C" fn(Id) -> i32;
type Known = unsafe extern "C" fn(Id, Id, Id) -> i32;
type Mark = unsafe extern "C" fn(Id, Id, Id);

unsafe extern "C" {
    fn feo_manifest_sparse(
        map: Id,
        lock: Lock,
        stages: &[Id; 3],
        sparse: StageMatch,
        id: StageId,
        mark: i32,
    ) -> i32;
    fn feo_manifest_sparse_desc(desc: Id, mark: i32, known: Known, update: Mark) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sparse_stage_known_bad(a: Id, b: Id, c: Id) -> i32 {
    unsafe {
        feo_manifest_sparse(
            CAPTURE.sparse,
            CAPTURE.sparse_lock,
            &[a, b, c],
            CAPTURE.is_sparse,
            CAPTURE.stage_id,
            0,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sparse_stage_mark_bad(a: Id, b: Id, c: Id) {
    unsafe {
        feo_manifest_sparse(
            CAPTURE.sparse,
            CAPTURE.sparse_lock,
            &[a, b, c],
            CAPTURE.is_sparse,
            CAPTURE.stage_id,
            1,
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sparse_desc_known_bad(desc: Id) -> i32 {
    unsafe { feo_manifest_sparse_desc(desc, 0, sparse_stage_known_bad, sparse_stage_mark_bad) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sparse_desc_mark_bad(desc: Id) {
    unsafe {
        feo_manifest_sparse_desc(desc, 1, sparse_stage_known_bad, sparse_stage_mark_bad);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_pkg_reset() {
    unsafe {
        os_unfair_lock_lock(CAPTURE.pkg_lock);
        objc_storeStrong(CAPTURE.items, null_mut());
        os_unfair_lock_unlock(CAPTURE.pkg_lock);
        (*CAPTURE.lost).store(0, SeqCst);
        for field in CAPTURE.summary {
            *field = 0;
        }
    }
}

unsafe fn drop_superseded(desc: Id) {
    unsafe {
        if (CAPTURE.packaging)() == 0 {
            return;
        }
        let key = (CAPTURE.key)(desc);
        if key == 0 {
            return;
        }
        let name = number(key);
        os_unfair_lock_lock(CAPTURE.pkg_lock);
        let item = send!(*CAPTURE.items, c"objectForKeyedSubscript:", Id => name; Id);
        if !item.is_null() && *ivar!(item, "ArchPkgItem.state", i32) != WRITTEN {
            *ivar!(item, "ArchPkgItem.state", i32) = REJECTED;
            objc_storeStrong(ivar!(item, "ArchPkgItem.desc", Id), null_mut());
        }
        os_unfair_lock_unlock(CAPTURE.pkg_lock);
    }
}

// Share the entire lifetime and error path across render, mesh and compute.
// A compute capture increments cs, never vd, even though both select plain
// archive files. Keep specialization as its own Metal method.
#[derive(Clone, Copy)]
struct Pipeline {
    compute: bool,
    vd: i32,
}

struct Request {
    captured: *mut i32,
    wait: i32,
    busy: *mut i32,
}

impl Request {
    unsafe fn blocking(captured: *mut i32) -> Self {
        Self {
            captured,
            wait: unsafe { fn_wait_ms() },
            busy: null_mut(),
        }
    }
}

impl Pipeline {
    const COMPUTE: Self = Self {
        compute: true,
        vd: 0,
    };

    fn render(vd: i32) -> Self {
        Self { compute: false, vd }
    }

    fn label(self) -> &'static CStr {
        if self.compute { c"compute" } else { c"render" }
    }

    unsafe fn build(self, compiler: Id, desc: Id, error: Slot) -> Id {
        unsafe {
            if self.compute {
                send!(compiler, c"newComputePipelineStateWithDescriptor:compilerTaskOptions:error:", Id => desc, Id => null_mut(), Slot => error; Id)
            } else {
                send!(compiler, c"newRenderPipelineStateWithDescriptor:compilerTaskOptions:error:", Id => desc, Id => null_mut(), Slot => error; Id)
            }
        }
    }

    unsafe fn plain(self, desc: Id, out: Slot) -> Id {
        unsafe {
            feo_m4_enter(1);
            let mut error = null_mut();
            let result = self.build(*CAPTURE.compiler, desc, &mut error);
            finish_plain(result, error, out)
        }
    }

    unsafe fn fallback(self, desc: Id, out: Slot, ep: Id, capture_error: Id) -> Id {
        unsafe {
            let mut error = null_mut();
            let result = self.plain(desc, &mut error);
            if !out.is_null() && !error.is_null() {
                *out = error;
            }
            if !ep.is_null() {
                if !result.is_null() && counter!(ep, "ArchEpoch.crashed").load(SeqCst) == 0 {
                    refused(ep, capture_error, self.label());
                } else if result.is_null() && !out.is_null() && (*out).is_null() {
                    *out = capture_error;
                }
            }
            if (CAPTURE.packaging)() != 0 {
                let key = (CAPTURE.key)(desc);
                let state = if !result.is_null() {
                    BUILDABLE
                } else if feo_m4_died(error) != 0
                    || (error.is_null() && feo_m4_died(capture_error) != 0)
                {
                    UNCONFIRMED
                } else {
                    REJECTED
                };
                let why = reason(error);
                let why = if why.is_null() {
                    reason(capture_error)
                } else {
                    why
                };
                package(desc, key, self, state, why);
            }
            result
        }
    }

    // Publish the key while still joined to the period. The writer can already
    // be waiting on its dispatch group. Only one worker reaches the threshold.
    unsafe fn record(self, ep: Id, desc: Id) -> bool {
        unsafe {
            let key = (CAPTURE.key)(desc);
            note_key(ep, desc, key);
            if (CAPTURE.packaging)() != 0 {
                package(desc, key, self, PENDING, null_mut());
            }
            (*CAPTURE.added).fetch_add(1, SeqCst);
            if self.compute {
                counter!(ep, "ArchEpoch.cs").fetch_add(1, SeqCst);
            } else {
                if self.vd != 0 {
                    counter!(ep, "ArchEpoch.vd").fetch_add(1, SeqCst);
                    (*CAPTURE.added_vd).fetch_add(1, SeqCst);
                }
                if is_kind(desc, c"MTL4MeshRenderPipelineDescriptor") {
                    counter!(ep, "ArchEpoch.ms").fetch_add(1, SeqCst);
                }
            }
            counter!(ep, "ArchEpoch.n")
                .fetch_add(1, SeqCst)
                .wrapping_add(1)
                == *CAPTURE.limit
        }
    }

    unsafe fn capture(self, desc: Id, out: Slot, request: &Request) -> Id {
        unsafe {
            let Request {
                captured,
                wait,
                busy,
            } = *request;
            if !captured.is_null() {
                *captured = 0;
            }
            if !busy.is_null() {
                *busy = 0;
            }
            if (*CAPTURE.enabled).load(SeqCst) == 0 || (*CAPTURE.disabled).load(Relaxed) != 0 {
                return self.fallback(desc, out, null_mut(), null_mut());
            }
            let mut keys = [0_u64; 3];
            let n = (CAPTURE.ids)(desc, keys.as_mut_ptr());
            if fn_claim(keys.as_ptr(), n, wait) == 0 {
                if !busy.is_null() {
                    *busy = 1;
                    return null_mut();
                }
                if (*GATE.gave_up).fetch_add(1, SeqCst) == 0 {
                    mlog!(
                        "pipeline archive: a %s capture waited %d ms for another of the same shader function: built without the archive (Metal crashes on two at once, fn_claim); the prebuild tool's last line counts them",
                        self.label().as_ptr(),
                        fn_wait_ms()
                    );
                }
                return self.fallback(desc, out, null_mut(), null_mut());
            }
            feo_m4_enter(0);
            let epoch = current_epoch(true);
            let ep = epoch.0;
            let mut error = null_mut();
            let result = Owned(self.build(*ivar!(ep, "ArchEpoch.comp", Id), desc, &mut error));
            if result.0.is_null() && feo_m4_died(error) != 0 {
                counter!(ep, "ArchEpoch.crashed").store(1, SeqCst);
                feo_m4_arch_died(error);
            }
            fn_release(keys.as_ptr(), n);
            let full = !result.0.is_null() && self.record(ep, desc);
            ep_leave(ep);
            feo_m4_leave(0);
            if result.0.is_null() {
                return self.fallback(desc, out, ep, error);
            }
            if !captured.is_null() {
                *captured = 1;
            }
            if full {
                (CAPTURE.full)(ep);
            }
            autorelease(result)
        }
    }

    // Remember only successful recoveries. A busy result defers work and
    // must not count as a service failure or supersede an outstanding key.
    unsafe fn sparse(self, desc: Id, out: Slot, request: &Request, used: Slot) -> Id {
        unsafe {
            if !used.is_null() {
                *used = null_mut();
            }
            let fallback = (CAPTURE.fallback)(desc);
            if !fallback.is_null() && sparse_desc_known_bad(desc) != 0 {
                let result = self.capture(fallback, out, request);
                if !result.is_null() && !used.is_null() {
                    *used = fallback;
                }
                return result;
            }
            let mut first = null_mut();
            let result = self.capture(desc, &mut first, request);
            if result.is_null()
                && (request.busy.is_null() || *request.busy == 0)
                && !fallback.is_null()
                && feo_m4_died(first) != 0
            {
                drop_superseded(desc);
                let mut second = null_mut();
                let retry = self.capture(fallback, &mut second, request);
                if !retry.is_null() {
                    sparse_desc_mark_bad(desc);
                    if self.compute {
                        mlog!(
                            "compute pipeline compiled with dm_sparse_off=false after compiler crash"
                        );
                    } else {
                        mlog!("pipeline compiled with dm_sparse_off=false after compiler crash");
                    }
                    if !used.is_null() {
                        *used = fallback;
                    }
                } else if !out.is_null() {
                    *out = if second.is_null() { first } else { second };
                }
                return retry;
            }
            if !out.is_null() && !first.is_null() {
                *out = first;
            }
            result
        }
    }
}

unsafe fn finish_plain(result: Id, error: Id, out: Slot) -> Id {
    unsafe {
        if result.is_null() {
            feo_m4_arch_died(error);
            if !out.is_null() {
                *out = error;
            }
        }
        feo_m4_leave(1);
        objc_autorelease(result)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn plain_spec(desc: Id, base: Id, out: Slot) -> Id {
    unsafe {
        feo_m4_enter(1);
        let mut error = null_mut();
        let result = send!(*CAPTURE.compiler, c"newRenderPipelineStateBySpecializationWithDescriptor:pipeline:error:", Id => desc, Id => base, Slot => &mut error; Id);
        finish_plain(result, error, out)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn plain_cps(desc: Id, out: Slot) -> Id {
    unsafe { Pipeline::COMPUTE.plain(desc, out) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn plain_rps(desc: Id, out: Slot) -> Id {
    unsafe { Pipeline::render(0).plain(desc, out) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_capture_try(
    desc: Id,
    out: Slot,
    vd: i32,
    captured: *mut i32,
    wait: i32,
    busy: *mut i32,
) -> Id {
    unsafe {
        Pipeline::render(vd).capture(
            desc,
            out,
            &Request {
                captured,
                wait,
                busy,
            },
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_capture(desc: Id, out: Slot, vd: i32, captured: *mut i32) -> Id {
    unsafe { Pipeline::render(vd).capture(desc, out, &Request::blocking(captured)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_capture_cs_try(
    desc: Id,
    out: Slot,
    captured: *mut i32,
    wait: i32,
    busy: *mut i32,
) -> Id {
    unsafe {
        Pipeline::COMPUTE.capture(
            desc,
            out,
            &Request {
                captured,
                wait,
                busy,
            },
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_capture_cs(desc: Id, out: Slot, captured: *mut i32) -> Id {
    unsafe { Pipeline::COMPUTE.capture(desc, out, &Request::blocking(captured)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_capture_sparse_try(
    desc: Id,
    out: Slot,
    vd: i32,
    captured: *mut i32,
    wait: i32,
    busy: *mut i32,
    used: Slot,
) -> Id {
    unsafe {
        Pipeline::render(vd).sparse(
            desc,
            out,
            &Request {
                captured,
                wait,
                busy,
            },
            used,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_capture_sparse(desc: Id, out: Slot, vd: i32, captured: *mut i32) -> Id {
    unsafe { Pipeline::render(vd).sparse(desc, out, &Request::blocking(captured), null_mut()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_capture_cs_sparse_try(
    desc: Id,
    out: Slot,
    captured: *mut i32,
    wait: i32,
    busy: *mut i32,
    used: Slot,
) -> Id {
    unsafe {
        Pipeline::COMPUTE.sparse(
            desc,
            out,
            &Request {
                captured,
                wait,
                busy,
            },
            used,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_capture_cs_sparse(desc: Id, out: Slot, captured: *mut i32) -> Id {
    unsafe { Pipeline::COMPUTE.sparse(desc, out, &Request::blocking(captured), null_mut()) }
}

type Open = unsafe extern "C" fn(Id, Slot) -> Id;

#[repr(C)]
struct Storage {
    warm_compiler: Slot,
    stop: Counter,
    warm: Counter,
    pairs: Counter,
    started: *const AtomicU64,
    sweep_lock: Lock,
    directory: Slot,
    output: Slot,
    bundles: Slot,
    indexed: Slot,
    run: Slot,
    usage: Slot,
    prewarm: Slot,
    archives: Slot,
    pull: Slot,
    opened: Slot,
    use_tag: *const c_void,
    compat_tag: *const c_void,
    index: Id,
    seq: *mut i32,
    fast: unsafe extern "C" fn(Id) -> i32,
    end: unsafe extern "C" fn(Id, i32, i32),
    hi: Slot,
    background: Slot,
    gone: unsafe extern "C" fn(Id),
    retire: unsafe extern "C" fn(Id) -> i32,
    compact: *mut i32,
    selected: *mut *mut u8,
    files: Slot,
    allowed: unsafe extern "C" fn() -> i32,
    enabled: unsafe extern "C" fn() -> i32,
    plan: unsafe extern "C" fn(Id) -> Id,
    admit: unsafe extern "C" fn(Id, Id) -> i32,
    load: unsafe extern "C" fn(),
    install: unsafe extern "C" fn(),
    on_exit: extern "C" fn(),
    bundle: unsafe extern "C" fn(Id, Id),
    preload: unsafe extern "C" fn(Id, Id),
    open: Open,
    attach: unsafe extern "C" fn(Id, Id, u64, i32),
    init_lock: Lock,
    initialized: *mut i32,
    lock_fd: *mut i32,
    writer: Slot,
    pending: Slot,
    teardown: Counter,
    group: unsafe extern "C" fn() -> Id,
    clock: unsafe extern "C" fn(i32),
}
const _: () = assert!(size_of::<Storage>() == 48 * 8);

#[repr(C)]
struct Batch {
    archives: Id,
    indexes: Id,
    errors: Id,
}

unsafe extern "C" {
    fn pso_user_path() -> Id;
    fn arch_keys_path(path: Id) -> Id;
    fn arch_keys_old(path: Id) -> i32;
    fn feo_arch_batch(directory: Id, files: Id, mode: i32, open: Open) -> Batch;
    fn feo_arch_index(table: Id, keys: Id, archive: Id, replace: i32) -> usize;
}

unsafe fn supports(obj: Id, selector: &CStr) -> bool {
    unsafe { send!(obj, c"respondsToSelector:", Id => sel_registerName(selector.as_ptr()); bool) }
}

unsafe fn warm_compile(compiler: Id, desc: Id, options: Id) -> bool {
    unsafe {
        feo_m4_enter(1);
        let result = Owned(
            send!(compiler, c"newComputePipelineStateWithDescriptor:compilerTaskOptions:error:", Id => desc, Id => options, Slot => null_mut(); Id),
        );
        feo_m4_leave(1);
        !result.0.is_null()
    }
}

type Work = unsafe extern "C" fn(Id);
unsafe extern "C" {
    fn dispatch_async_f(queue: Id, context: Id, work: Work);
    fn dispatch_sync_f(queue: Id, context: Id, work: Work);
    fn dispatch_group_async_f(group: Id, queue: Id, context: Id, work: Work);
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_queue_create(label: Text, attributes: Id) -> Id;
    fn dispatch_queue_attr_make_with_qos_class(attr: Id, qos: u32, priority: i32) -> Id;
    fn dispatch_release(object: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

unsafe fn serial_queue(name: &CStr, qos: u32, slot: Slot) {
    unsafe {
        let attr = dispatch_queue_attr_make_with_qos_class(null_mut(), qos, 0);
        let queue = dispatch_queue_create(name.as_ptr(), attr);
        objc_storeStrong(slot, queue);
        dispatch_release(queue);
    }
}

// The renderer's descriptor lives for the session. Publish it exactly once,
// including a failed attempt, and retain it across worker autorelease pools.
unsafe fn warm_descriptor(compiler: Id) -> Id {
    static ONCE: std::sync::Once = std::sync::Once::new();
    static DESCRIPTOR: core::sync::atomic::AtomicPtr<c_void> =
        core::sync::atomic::AtomicPtr::new(null_mut());
    unsafe {
        ONCE.call_once(|| {
            DESCRIPTOR.store(objc_retain(build_warm_descriptor(compiler)), Relaxed);
        });
        DESCRIPTOR.load(Relaxed)
    }
}

// Both jobs retain their objects across enqueue and destroy them on the queue.
// All warm queues are serial, and shutdown drains each before dropping it.
struct Job(Owned, Owned);
impl Job {
    unsafe fn retain(a: Id, b: Id) -> Id {
        unsafe {
            Box::into_raw(Box::new(Self(Owned(objc_retain(a)), Owned(objc_retain(b))))).cast()
        }
    }
}

unsafe extern "C" fn warm_worker(context: Id) {
    unsafe {
        let job = Box::from_raw(context.cast::<Job>());
        let pool = objc_autoreleasePoolPush();
        arch_warm_one(job.0.0, job.1.0);
        objc_autoreleasePoolPop(pool);
    }
}

unsafe fn submit_warm(archive: Id, compat: Id, hi: i32) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    unsafe {
        ONCE.call_once(|| {
            serial_queue(c"dm.nvn.arch-warm-hi", 0x19, STORAGE.hi);
            serial_queue(c"dm.nvn.arch-warm-bg", 0x09, STORAGE.background);
        });
        let queue = if hi != 0 {
            *STORAGE.hi
        } else {
            *STORAGE.background
        };
        dispatch_async_f(queue, Job::retain(archive, compat), warm_worker);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_warm_drain() {
    unsafe extern "C" fn barrier(_: Id) {}
    unsafe {
        for queue in [*STORAGE.hi, *STORAGE.background] {
            if !queue.is_null() {
                dispatch_sync_f(queue, null_mut(), barrier);
            }
        }
    }
}

// Compile the one-instruction kernel once without a lookup list. Subsequent
// lookups then warm convertBinaryArchives without compiling the kernel again.
unsafe fn build_warm_descriptor(compiler: Id) -> Id {
    unsafe {
        let device = *CAPTURE.device;
        if device.is_null()
            || compiler.is_null()
            || !supports(device, c"newLibraryWithSource:options:error:")
        {
            return null_mut();
        }
        let options = new(c"MTLCompileOptions");
        send!(options.0, c"setLanguageVersion:", usize => 4 << 16; ());
        let source = string(c"#include <metal_stdlib>\nkernel void dm_arch_warm() {}\n");
        let lib = Owned(
            send!(device, c"newLibraryWithSource:options:error:", Id => source, Id => options.0, Slot => null_mut(); Id),
        );
        if lib.0.is_null() {
            return null_mut();
        }
        let function = new(c"MTL4LibraryFunctionDescriptor");
        send!(function.0, c"setLibrary:", Id => lib.0; ());
        send!(function.0, c"setName:", Id => string(c"dm_arch_warm"); ());
        let desc = new(c"MTL4ComputePipelineDescriptor");
        send!(desc.0, c"setComputeFunctionDescriptor:", Id => function.0; ());
        if warm_compile(compiler, desc.0, null_mut()) {
            autorelease(desc)
        } else {
            null_mut()
        }
    }
}

unsafe fn warm_compiler() -> Id {
    unsafe {
        let comp = *STORAGE.warm_compiler;
        if comp.is_null() {
            *CAPTURE.compiler
        } else {
            comp
        }
    }
}

unsafe fn needs_warm(archive: Id, compat: Id, compiler: Id) -> bool {
    unsafe {
        !archive.is_null()
            && !compat.is_null()
            && !compiler.is_null()
            && *ivar!(compat, "ArchCompat.no_fast", i32) == 0
            && (*STORAGE.stop).load(SeqCst) == 0
            && counter!(compat, "ArchCompat.opened").load(Acquire) == 0
            && counter!(compat, "ArchCompat.state").load(Acquire) == 1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_warm_one(archive: Id, compat: Id) {
    unsafe {
        let compiler = warm_compiler();
        if !needs_warm(archive, compat, compiler) {
            return;
        }
        // Only ARCH_FAST_LOCKED holds the file's path stable until end().
        let how = (STORAGE.fast)(compat);
        if how != 2 {
            return;
        }
        let descriptor = warm_descriptor(compiler);
        let mut ok = false;
        if !descriptor.is_null() && (*STORAGE.stop).load(SeqCst) == 0 {
            let options = new(c"MTL4CompilerTaskOptions");
            let lookup =
                send!(objc_getClass(c"NSArray".as_ptr()), c"arrayWithObject:", Id => archive; Id);
            send!(options.0, c"setLookupArchives:", Id => lookup; ());
            ok = warm_compile(compiler, descriptor, options.0);
        }
        (STORAGE.end)(compat, how, i32::from(ok));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_warm_kick(archive: Id, compat: Id, hi: i32) {
    unsafe {
        if *GATE.tool != 0 || !needs_warm(archive, compat, warm_compiler()) {
            return;
        }
        let bit = if hi != 0 { 2 } else { 1 };
        if counter!(compat, "ArchCompat.warming").fetch_or(bit, AcqRel) & bit == 0 {
            submit_warm(archive, compat, hi);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_warm_bg_all(bundles_only: i32) {
    unsafe {
        if *GATE.tool != 0 || warm_compiler().is_null() || (*STORAGE.stop).load(SeqCst) != 0 {
            return;
        }
        // Verified bundles run at user-initiated QoS. Prewarm and indexed
        // device files use background I/O on macOS.
        for (slot, high) in [
            (STORAGE.bundles, 1),
            (STORAGE.prewarm, 0),
            (STORAGE.indexed, 0),
        ] {
            if high == 0 && bundles_only != 0 {
                break;
            }
            let list = *slot;
            for i in 0..count(list) {
                let archive = at(list, i);
                let compat = objc_getAssociatedObject(archive, STORAGE.compat_tag);
                feo_m4_warm_kick(archive, compat, high);
            }
        }
    }
}

unsafe fn files() -> Id {
    unsafe { send!(objc_getClass(c"NSFileManager".as_ptr()), c"defaultManager"; Id) }
}
unsafe fn file_size(path: Id) -> u64 {
    unsafe {
        let attrs =
            send!(files(), c"attributesOfItemAtPath:error:", Id => path, Slot => null_mut(); Id);
        send!(attrs, c"fileSize"; u64)
    }
}
unsafe fn file_path(dir: Id, name: Id) -> Id {
    unsafe { send!(dir, c"stringByAppendingPathComponent:", Id => name; Id) }
}
unsafe fn unlink_file(dir: Id, name: Id) {
    unsafe {
        let file = file_path(dir, name);
        let path = send!(file, c"fileSystemRepresentation"; Text);
        if !path.is_null() {
            unlink(path);
        }
    }
}
unsafe fn array() -> Id {
    unsafe { send!(objc_getClass(c"NSMutableArray".as_ptr()), c"array"; Id) }
}

const MB: f64 = 1_048_576.0;

#[repr(C)]
struct Pick {
    top: i32,
    low: i32,
    state: *mut u8,
}

unsafe extern "C" {
    fn feo_arch_tier(path: Id, limit: i32) -> i32;
    fn feo_arch_lines(path: Id, header: Id) -> Id;
    fn feo_arch_save(path: Id, header: Id, names: Id);
    fn feo_arch_low_drop(path: Id, drop: Id);
    fn feo_arch_pick(
        paths: Id,
        manifest: Id,
        period: i32,
        tool: i32,
        allowed: unsafe extern "C" fn() -> i32,
    ) -> Pick;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_tier(path: Id) -> i32 {
    unsafe { feo_arch_tier(path, *CAPTURE.limit) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compact_low_path() -> Id {
    unsafe { file_path(*STORAGE.directory, string(c"compact_low.tsv")) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compact_low_load() -> Id {
    unsafe { feo_arch_lines(arch_compact_low_path(), null_mut()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compact_low_save(names: Id) {
    unsafe { feo_arch_save(arch_compact_low_path(), null_mut(), names) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compact_low_drop(names: Id) {
    unsafe { feo_arch_low_drop(arch_compact_low_path(), names) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arch_compact_pick(paths: Id) {
    unsafe {
        let pick = feo_arch_pick(
            paths,
            arch_compact_low_path(),
            *CAPTURE.limit,
            *GATE.tool,
            STORAGE.allowed,
        );
        if pick.state.is_null() {
            return;
        }
        *STORAGE.selected = pick.state;
        objc_storeStrong(STORAGE.files, paths);
        *STORAGE.compact = 1;
        if pick.low != 0 {
            let tier = if pick.top >= 0 {
                c" (with tier compaction)"
            } else {
                c""
            };
            mlog!(
                "pipeline archive: compacting %d low-use files on this start%s",
                pick.low,
                tier.as_ptr()
            );
        }
    }
}

// The immutable selection uses the order of the run archives. Legacy
// unindexed runs may supply only the original archive list.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m4_takes(archive: Id) -> i32 {
    unsafe {
        let enabled = *STORAGE.compact;
        let selected = *STORAGE.selected;
        if enabled == 0 || selected.is_null() {
            return enabled;
        }
        let run = *STORAGE.run;
        let list = if count(run) > 0 {
            run
        } else {
            *STORAGE.archives
        };
        let i = send!(list, c"indexOfObjectIdenticalTo:", Id => archive; usize);
        i32::from(i != isize::MAX as usize && *selected.add(i) != 0)
    }
}

// When pairs == 2 the current stamp covers prebuilt files. When pairs == 3
// they may be retired too, but their stamp must go with them. Mark paths gone
// before retiring so a concurrent lookup cannot reopen a removed file.
#[unsafe(no_mangle)]
unsafe extern "C" fn arch_sweep() {
    static TOLD: AtomicBool = AtomicBool::new(false);
    unsafe {
        let s = &STORAGE;
        let pairs = (*s.pairs).load(SeqCst);
        let usage = *s.usage;
        let n = count(usage);
        if n == 0
            || !(*s.output).is_null()
            || (*s.warm).load(SeqCst) == 0
            || pairs == 0
            || (*s.stop).load(SeqCst) != 0
        {
            return;
        }
        let eligible = |entry: Id| {
            *ivar!(entry, "ArchUse.gone", i32) == 0
                && (pairs != 2 || *ivar!(entry, "ArchUse.pf", i32) == 0)
        };
        let hits = |entry: Id| (*ivar!(entry, "ArchUse.hits", AtomicU64)).load(Relaxed);
        let (mut retired, mut prebuilt, mut bytes) = (0_i32, 0_i32, 0_u64);
        os_unfair_lock_lock(s.sweep_lock);
        for i in 0..n {
            let entry = at(usage, i);
            if !eligible(entry) || hits(entry) != 0 {
                continue;
            }
            let archive = Owned(objc_loadWeakRetained(ivar!(entry, "ArchUse.a", Id)));
            let path = *ivar!(entry, "ArchUse.path", Id);
            let size = file_size(path);
            (s.gone)(archive.0);
            if (s.retire)(path) != 0 {
                *ivar!(entry, "ArchUse.gone", i32) = 1;
                retired += 1;
                prebuilt += *ivar!(entry, "ArchUse.pf", i32);
                bytes = bytes.wrapping_add(size);
            }
        }
        if prebuilt != 0 && pairs == 3 && !(*s.directory).is_null() {
            unlink_file(*s.directory, string(c"prebuilt.tsv"));
        }

        // A compacted file keeps every live pipeline. Defer sparsely used
        // run files to next start, excluding this run's current selection.
        let (mut kept, mut low) = (0_i32, 0_i32);
        let (mut taken, mut named, mut low_bytes) = (0_u64, 0_u64, 0_u64);
        let pending = array();
        for i in 0..n {
            let entry = at(usage, i);
            let keys = *ivar!(entry, "ArchUse.keys", u64);
            if !eligible(entry) || keys == 0 {
                continue;
            }
            let used = hits(entry).min(keys);
            kept += 1;
            taken = taken.wrapping_add(used);
            named = named.wrapping_add(keys);
            if used.wrapping_mul(4) < keys {
                low += 1;
                let path = *ivar!(entry, "ArchUse.path", Id);
                low_bytes = low_bytes.wrapping_add(file_size(path));
                let archive = Owned(objc_loadWeakRetained(ivar!(entry, "ArchUse.a", Id)));
                if used > 0
                    && *ivar!(entry, "ArchUse.pf", i32) == 0
                    && (archive.0.is_null() || feo_m4_takes(archive.0) == 0)
                {
                    let name = send!(path, c"lastPathComponent"; Id);
                    if send!(name, c"length"; usize) != 0 {
                        add(pending, name);
                    }
                }
            }
        }
        send!(pending, c"sortUsingSelector:", Id => sel_registerName(c"compare:".as_ptr()); ());
        arch_compact_low_save(pending);
        let told = TOLD.swap(true, Relaxed);
        os_unfair_lock_unlock(s.sweep_lock);
        if retired != 0 {
            let obsolete = getenv(c"DM_OBSOLETE".as_ptr());
            let verb = if !obsolete.is_null() && *obsolete != 0 {
                c"moved to the obsolete folder"
            } else {
                c"removed"
            };
            mlog!(
                "pipeline archive: %d files no pipeline was taken from (%d of bases without a vertex layout), %.1f MB, %s",
                retired,
                prebuilt,
                bytes as f64 / MB,
                verb.as_ptr()
            );
        }
        if kept != 0 && !told {
            let n = count(pending);
            let note = if n != 0 {
                format!("; {n} scheduled for compaction at the next start\0")
            } else {
                String::from("\0")
            };
            mlog!(
                "pipeline archive: %d indexed files kept, %llu of their %llu pipelines taken; %d of them under a quarter used (%.1f MB%s)",
                kept,
                taken,
                named,
                low,
                low_bytes as f64 / MB,
                note.as_ptr().cast::<c_char>()
            );
        }
    }
}

unsafe fn directory() -> Id {
    unsafe {
        let path = getenv(c"DM_PSO_ARCHIVE".as_ptr());
        let user = pso_user_path();
        if !path.is_null() && *path != 0 {
            let path = CStr::from_ptr(path);
            if path == c"off" {
                null_mut()
            } else {
                string(path)
            }
        } else {
            let parent = send!(user, c"stringByDeletingLastPathComponent"; Id);
            file_path(parent, string(c"pso_archive"))
        }
    }
}

// Startup has exclusive access until the first writer is published. A failed
// rename can leave a temporary archive, an orphaned index, or both.
unsafe fn clear_incomplete(dir: Id) {
    unsafe {
        let fm = files();
        let list =
            || send!(fm, c"contentsOfDirectoryAtPath:error:", Id => dir, Slot => null_mut(); Id);
        let entries = list();
        let temporary = string(c".mtl4a.tmp");
        for i in 0..count(entries) {
            let name = at(entries, i);
            if send!(name, c"hasSuffix:", Id => temporary; bool) {
                send!(fm, c"removeItemAtPath:error:", Id => file_path(dir, name), Slot => null_mut(); bool);
                mlog!(
                    "pipeline archive: %s removed (a write a stopped run left)",
                    utf8(name)
                );
            }
        }
        let all = list();
        if all.is_null() {
            return;
        }
        let present = send!(objc_getClass(c"NSSet".as_ptr()), c"setWithArray:", Id => all; Id);
        let keys = string(c".keys");
        let extension = string(c".mtl4a");
        for i in 0..count(all) {
            let name = at(all, i);
            if send!(name, c"hasSuffix:", Id => keys; bool) {
                let base = send!(name, c"stringByDeletingPathExtension"; Id);
                let archive = send!(base, c"stringByAppendingString:", Id => extension; Id);
                if !send!(present, c"containsObject:", Id => archive; bool) {
                    unlink_file(dir, name);
                }
            }
        }
    }
}

// Superseded indexes keyed by library names never match the current lookup.
// Invalidate the prebuilt stamp with any discarded prebuilt archive.
unsafe fn current_names(dir: Id, names: Id) -> Id {
    unsafe {
        let keep = array();
        let (mut old, mut prebuilt) = (0_i32, 0_i32);
        let prefix = string(c"p");
        for i in 0..count(names) {
            let name = at(names, i);
            let path = file_path(dir, name);
            if arch_keys_old(arch_keys_path(path)) == 0 {
                add(keep, name);
            } else {
                (STORAGE.retire)(path);
                old += 1;
                prebuilt += i32::from(send!(name, c"hasPrefix:", Id => prefix; bool));
            }
        }
        if prebuilt != 0 {
            unlink_file(dir, string(c"prebuilt.tsv"));
        }
        if old != 0 {
            mlog!(
                "pipeline archive: %d files indexed by library file names moved out (%d of them the prebuild's): their bases are built again once",
                old,
                prebuilt
            );
        }
        keep
    }
}

unsafe fn register_usage(path: Id, archive: Id, prebuilt: bool, keys: Id, usage: Id) {
    unsafe {
        let entry = new(c"ArchUse");
        objc_storeStrong(ivar!(entry.0, "ArchUse.path", Id), path);
        objc_storeWeak(ivar!(entry.0, "ArchUse.a", Id), archive);
        *ivar!(entry.0, "ArchUse.pf", i32) = i32::from(prebuilt);
        objc_setAssociatedObject(archive, STORAGE.use_tag, entry.0, 1);
        add(usage, entry.0);
        *ivar!(entry.0, "ArchUse.keys", u64) = send!(keys, c"length"; u64) / 8;
    }
}

unsafe extern "C" {
    fn nvn_gpuarchiver_app_dir() -> Id;
    fn nvn_gpuarchiver_claim(dir: Id, fd: *mut i32) -> Id;
    fn nvn_gpuarchiver_remove(dir: Id, snapshot: Id) -> i32;
}

unsafe extern "C" fn remove_old(context: Id) {
    unsafe {
        let job = Box::from_raw(context.cast::<Job>());
        if (*STORAGE.teardown).load(SeqCst) != 0 {
            return;
        }
        let start = (GATE.uptime)();
        let n = nvn_gpuarchiver_remove(job.0.0, job.1.0);
        mlog!(
            "pipeline archive: %d of %lu of Metal's build folders left by earlier runs removed from %s in %.1f s",
            n,
            count(job.1.0),
            utf8(job.0.0),
            (GATE.uptime)().wrapping_sub(start) as f64 / 1e9
        );
    }
}

// Claim a snapshot before creating a serializer, while none of this run's
// folders can exist. Cleanup uses the renderer's tracked background group and
// checks teardown again inside the worker, matching the host bg_async helper.
unsafe fn prepare_archiver() {
    unsafe {
        let s = &STORAGE;
        serial_queue(c"dm.nvn.pso-archive", 0x11, s.writer);
        let pending = dispatch_group_create();
        objc_storeStrong(s.pending, pending);
        dispatch_release(pending);
        let dir = nvn_gpuarchiver_app_dir();
        if dir.is_null() {
            return;
        }
        let prior = nvn_gpuarchiver_claim(dir, s.lock_fd);
        if prior.is_null() {
            if *s.lock_fd < 0 {
                mlog!(
                    "[RED] pipeline archive: no lock beside %s: Metal's build folders there are left alone this run, and this run's may go with another copy's start",
                    utf8(dir)
                );
            } else {
                mlog!(
                    "pipeline archive: another copy of this app is running: Metal's build folders in %s are left alone",
                    utf8(dir)
                );
            }
        } else if count(prior) > 0 && (*s.teardown).load(SeqCst) == 0 {
            dispatch_group_async_f(
                (s.group)(),
                dispatch_get_global_queue(0x11, 0),
                Job::retain(dir, prior),
                remove_old,
            );
        }
    }
}

// Opening archives on external storage may take seconds. Suspend guest
// clock reads until startup finishes, except in the offline prebuild tool.
#[unsafe(no_mangle)]
unsafe extern "C" fn pso4_init() {
    unsafe {
        let s = &STORAGE;
        os_unfair_lock_lock(s.init_lock);
        if *s.initialized == 0 {
            *s.initialized = 1;
            let freeze = *GATE.tool == 0;
            if freeze {
                (s.clock)(1);
            }
            pso4_init_once();
            if freeze {
                (s.clock)(0);
            }
        }
        os_unfair_lock_unlock(s.init_lock);
    }
}

// Open in parallel via the existing archive reader. Publish serially in the
// plan's newest-first order so a duplicate key always keeps its newest owner.
unsafe fn open_run(dir: Id, plan: Id, archives: Id, pull: Id) {
    unsafe {
        let s = &STORAGE;
        prepare_archiver();
        let start = (GATE.uptime)();
        clear_incomplete(dir);
        let names = current_names(dir, *ivar!(plan, "ArchPlan.run", Id));
        let batch = feo_arch_batch(dir, names, 0, s.open);
        let (paths, run, indexed, usage) = (array(), array(), array(), array());
        let mut bytes = 0_u64;
        let mut nkeys = 0_usize;
        let (mut nopen, mut np, mut nidx) = (0_i32, 0_i32, 0_i32);
        let opened = send!(objc_getClass(c"NSMutableSet".as_ptr()), c"set"; Id);
        objc_storeStrong(s.opened, opened);
        let null = send!(objc_getClass(c"NSNull".as_ptr()), c"null"; Id);
        let prefix = string(c"p");
        for i in 0..count(names) {
            let name = at(names, i);
            let path = file_path(dir, name);
            let prebuilt = send!(name, c"hasPrefix:", Id => prefix; bool);
            let seq = send!(name, c"substringFromIndex:", usize => usize::from(prebuilt); Id);
            *s.seq = (*s.seq).max(send!(seq, c"intValue"; i32).wrapping_add(1));
            let archive = at(batch.archives, i);
            if archive == null {
                let error = at(batch.errors, i);
                let why = if error == null {
                    c"not a pipeline archive".as_ptr()
                } else {
                    utf8(error)
                };
                mlog!(
                    "[RED] pipeline archive file %s not usable (%s): moved out, its bases are built again",
                    utf8(path),
                    why
                );
                (s.retire)(path);
                if prebuilt {
                    unlink_file(dir, string(c"prebuilt.tsv"));
                }
                continue;
            }
            let ix = at(batch.indexes, i);
            let keys = if ix == null { null_mut() } else { at(ix, 0) };
            add(opened, path);
            register_usage(path, archive, prebuilt, keys, usage);
            let size = file_size(path);
            bytes = bytes.wrapping_add(size);
            nopen += 1;
            np += i32::from(prebuilt);
            if !prebuilt {
                add(paths, path);
                add(run, archive);
            }
            if ix != null {
                nidx += 1;
                (s.attach)(archive, name, size, 0);
                nkeys = nkeys.wrapping_add(feo_arch_index(s.index, keys, archive, 0));
                if send!(at(ix, 1), c"intValue"; i32) != 0 {
                    add(indexed, archive);
                    continue;
                }
            }
            // Archives with incomplete indexes may contain unnamed pipelines.
            add(if prebuilt { pull } else { archives }, archive);
        }
        objc_storeStrong(s.indexed, indexed);
        objc_storeStrong(s.run, run);
        objc_storeStrong(s.usage, usage);
        arch_compact_pick(paths);
        let elapsed = (GATE.uptime)().wrapping_sub(start);
        mlog!(
            "pipeline archive %s: %d files (%d of bases without a vertex layout, %d with an index of %lu pipelines), %.1f MB, opened in %.1f ms",
            utf8(dir),
            nopen,
            np,
            nidx,
            nkeys,
            bytes as f64 / MB,
            elapsed as f64 / 1e6
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso4_init_once() {
    unsafe {
        let s = &STORAGE;
        if (s.enabled)() == 0 {
            return;
        }
        let device = *CAPTURE.device;
        if !supports(device, c"newCompilerWithDescriptor:error:") {
            mlog!(
                "render pipelines through the MTLDevice: device does not support the Metal 4 compiler"
            );
            return;
        }
        let dir = directory();
        objc_storeStrong(s.directory, dir);
        let plan = (s.plan)(dir);
        if (s.admit)(plan, dir) == 0 {
            objc_storeStrong(s.directory, null_mut());
            return;
        }
        let (archives, pull) = (array(), array());
        (s.load)();
        (s.install)();
        (s.bundle)(pull, plan);
        (s.preload)(archives, plan);
        if !dir.is_null() {
            open_run(dir, plan, archives, pull);
        }
        objc_storeStrong(s.archives, archives);
        objc_storeStrong(s.pull, pull);
        let descriptor = new(c"MTL4CompilerDescriptor");
        let mut error = null_mut();
        let compiler = Owned(
            send!(device, c"newCompilerWithDescriptor:error:", Id => descriptor.0, Slot => &mut error; Id),
        );
        objc_storeStrong(CAPTURE.compiler, compiler.0);
        if compiler.0.is_null() {
            let why = utf8(reason(error));
            mlog!(
                "[RED] no Metal 4 compiler (%s): render pipelines are built through the MTLDevice",
                if why.is_null() {
                    c"no error reported".as_ptr()
                } else {
                    why
                }
            );
            return;
        }
        objc_storeStrong(s.warm_compiler, compiler.0);
        if !dir.is_null() {
            let epoch = ep_new();
            objc_storeStrong(CAPTURE.epoch, epoch);
            (*s.started).store((GATE.uptime)(), SeqCst);
            if !epoch.is_null() {
                atexit(s.on_exit);
                (*CAPTURE.enabled).store(1, SeqCst);
            } else {
                mlog!(
                    "[RED] pipeline archive: could not initialize capture into %s",
                    utf8(dir)
                );
            }
        }
        let capture = if (*CAPTURE.enabled).load(SeqCst) == 0 {
            c"disabled"
        } else {
            c"enabled"
        };
        mlog!(
            "Metal 4 render pipeline compiler selected (pipeline archive captures %s, Metal cannot capture GPU frames in this run)",
            capture.as_ptr()
        );
        if *GATE.tool == 0 {
            arch_warm_bg_all(1);
        }
    }
}
