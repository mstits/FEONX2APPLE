// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Submission boundaries and host read synchronization. Pending writes are
//! queried only by the encoder owner. Other threads wait on the more
//! conservative active submission watermark.
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    sync::atomic::{
        AtomicI32, AtomicU64,
        Ordering::{Acquire, Relaxed, SeqCst},
    },
};

type Ptr = *const c_void;
type RangeTest = unsafe extern "C" fn(u64, u64) -> i32;
type TextureTest = unsafe extern "C" fn(Ptr) -> i32;
type Step = unsafe extern "C" fn();
type Query = unsafe extern "C" fn() -> i32;

const FINISH: i32 = 4;
const DIAG: i32 = 10;
const UPLOAD: i32 = 13;
const PENDING: u64 = u64::MAX;

// Read only storage identity and extent. The guest may leave the layout
// flags and the padding of copied object descriptors uninitialized.
#[repr(C)]
struct Texture {
    prefix: [MaybeUninit<u8>; 48],
    size: u64,
    layout: [MaybeUninit<u8>; 32],
    mem: Ptr,
    pool: Ptr,
    tail: [MaybeUninit<u8>; 24],
}

#[repr(C)]
struct Reads {
    submitted: *const AtomicU64,
    done: *const AtomicU64,
    on_thread: Query,
    has_cb: Query,
    generation: *const u64,
    copies_generation: *const u64,
    copies_hi: *const u64,
    overflow: *const i32,
    error: *const AtomicI32,
    copy_hits: RangeTest,
    drain_valid: Query,
    drain_hits: RangeTest,
    pending_hits: RangeTest,
    storage_hits: RangeTest,
    since: unsafe extern "C" fn(u64, u64, u64) -> u64,
    live: RangeTest,
    read_wait: unsafe extern "C" fn(i32) -> i32,
    publish: Step,
    upload_wait: unsafe extern "C" fn(*const AtomicI32, i32),
    upload_pending: *const AtomicI32,
}

#[repr(C)]
struct Commit {
    lazy: *const i32,
    mirrors: *const i32,
    flushing: *const i32,
    deferred: *const i32,
    conflicts: *mut u64,
    land_range: unsafe extern "C" fn(u64, u64),
    land_texture: unsafe extern "C" fn(Ptr),
    mirror_range: RangeTest,
    mirror_texture: TextureTest,
    mirror_alias: TextureTest,
    mirror_drain: Step,
    overlaps: RangeTest,
    end_pass: unsafe extern "C" fn(*const c_char, i32),
    land_updates: Step,
    has_copy: *const i32,
    batch: *const i32,
    transform: Step,
    side: Step,
    close_blit: Step,
    flush_batch: Step,
    flush_upload: Step,
    patch: Step,
    land_clears: Step,
    flush_pass: unsafe extern "C" fn(*const c_char, i32),
    timestamp: *mut i32,
    cut_copy: *mut i32,
    view_commit: Step,
    check_residency: Step,
    preserve_targets: Step,
    preserve_program: Step,
    probe: unsafe extern "C" fn(u64),
    slots: *const i32,
    post_visibility: unsafe extern "C" fn(u32, u64),
    writes: unsafe extern "C" fn(u64),
    reports: unsafe extern "C" fn(u64),
    ring_index: *const i32,
    ring: *mut Visibility,
    coalesce: Step,
}

#[repr(C)]
struct Visibility {
    buffer: Ptr,
    fence: u64,
}

const _: () = {
    assert!(size_of::<Reads>() == 20 * 8 && size_of::<Commit>() == 38 * 8);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, mem) == 88);
    assert!(size_of::<Visibility>() == 16);
};

unsafe extern "C" {
    static feo_m1_reads: Reads;
    static feo_m1_commit: Commit;
    fn dm_log(fmt: *const c_char, ...);
    fn mtl_completed_fence() -> u64;
    fn mtl_active_fence() -> u64;
    fn feo_m1_wait_at(fence: u64, timeout: u64, site: i32) -> i32;
    fn nvn_sparse_pool(pool: Ptr) -> i32;
    fn nvn_sparse_backing_hits(pool: Ptr, a: u64, n: u64, hits: RangeTest) -> i32;
    fn treg_ghost_touch_sub();
    fn own_ghost_trim();
    fn treg_finish_submission();
    fn dlss_retire_drain();
}

const CLEAR: u32 = 1;
const MIRROR: u32 = 2;
const UPDATE: u32 = 4;
const TARGET: u32 = 16;
const ALIAS: u32 = 32;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_hazard_range(lo: u64, hi: u64, flags: u32, line: i32) {
    unsafe {
        let c = &feo_m1_commit;
        // Landing a lazy clear may enqueue a new mirror. Check each stage
        // after the previous callback has finished, never as one snapshot.
        if flags & CLEAR != 0 && *c.lazy != 0 {
            (c.land_range)(lo, hi);
        }
        if flags & MIRROR != 0
            && *c.mirrors != 0
            && *c.flushing == 0
            && (c.mirror_range)(lo, hi) != 0
        {
            (c.mirror_drain)();
        }
        if flags & UPDATE != 0 && *c.deferred != 0 && (c.overlaps)(lo, hi) != 0 {
            *c.conflicts = (*c.conflicts).wrapping_add(1);
            (c.end_pass)(c"sub_haz_range_".as_ptr(), line);
            (c.land_updates)();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_hazard_tex(texture: Ptr, flags: u32) {
    unsafe {
        let c = &feo_m1_commit;
        if flags & CLEAR != 0 && *c.lazy != 0 {
            (c.land_texture)(texture);
        }
        if flags & (TARGET | ALIAS) != 0
            && *c.mirrors != 0
            && *c.flushing == 0
            && ((flags & TARGET != 0 && (c.mirror_texture)(texture) != 0)
                || (flags & ALIAS != 0 && (c.mirror_alias)(texture) != 0))
        {
            (c.mirror_drain)();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sub_quiesce_encoders(all: i32) {
    unsafe {
        let c = &feo_m1_commit;
        (c.transform)();
        (c.side)();
        if *c.mirrors != 0 {
            (c.mirror_drain)();
        }
        if *(if all != 0 { c.deferred } else { c.has_copy }) != 0 {
            (c.land_updates)();
        }
        (c.close_blit)();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sub_flush_passes_at(name: *const c_char, line: i32) {
    unsafe {
        let c = &feo_m1_commit;
        (c.transform)();
        (c.land_clears)();
        (c.flush_pass)(name, line);
        (c.land_updates)();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cb_seal() {
    unsafe {
        let c = &feo_m1_commit;
        sub_quiesce_encoders(0);
        if *c.batch != 0 {
            (c.flush_batch)();
        }
        (c.flush_upload)();
        (c.patch)();
    }
}

// Seal before advancing the fence so every write generated by closing an
// encoder belongs to this submission. cb_commit may safely seal a second time.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_prepare_commit(line: i32) -> u64 {
    unsafe {
        let c = &feo_m1_commit;
        sub_flush_passes_at(c"mtl_sub_commit".as_ptr(), line);
        *c.timestamp = -1;
        cb_seal();
        *c.cut_copy = 0;
        treg_ghost_touch_sub();
        own_ghost_trim();
        (c.view_commit)();
        (c.check_residency)();
        treg_finish_submission();
        dlss_retire_drain();
        (c.preserve_targets)();
        (c.preserve_program)();
        let id = (*feo_m1_reads.submitted)
            .fetch_add(1, SeqCst)
            .wrapping_add(1);
        (c.probe)(id);
        if *c.slots != 0 {
            (c.post_visibility)(1, 0);
        }
        (c.writes)(id);
        (c.reports)(id);
        let index = *c.ring_index;
        if index >= 0 {
            (*c.ring.add(index as usize)).fence = id;
        }
        (c.coalesce)();
        id
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cb_write_pending(lo: u64, len: u64) -> i32 {
    unsafe {
        let r = &feo_m1_reads;
        if len == 0 || (r.has_cb)() == 0 {
            return 0;
        }
        if *r.copies_generation == *r.generation && *r.copies_hi != 0 && (r.copy_hits)(lo, len) != 0
        {
            return 1;
        }
        if (r.drain_valid)() != 0 {
            return (r.drain_hits)(lo, len);
        }
        i32::from(
            (r.pending_hits)(lo, len) != 0
                || *r.overflow != 0
                || (r.storage_hits)(lo, lo.saturating_add(len)) != 0,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_write_fence_since(lo: u64, len: u64, since: u64) -> u64 {
    unsafe {
        if len == 0 {
            return 0;
        }
        if cb_write_pending(lo, len) != 0 {
            return PENDING;
        }
        (feo_m1_reads.since)(lo, lo.saturating_add(len), since)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_write_pending_range(lo: u64, len: u64) -> i32 {
    unsafe {
        let r = &feo_m1_reads;
        if len == 0 {
            return 0;
        }
        if (r.on_thread)() == 0 {
            return (mtl_completed_fence() < mtl_active_fence()).into();
        }
        (mtl_gpu_write_fence_since(lo, len, (*r.done).load(Acquire)) != 0).into()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_last_commit_error() -> i32 {
    unsafe { (*feo_m1_reads.error).load(SeqCst) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_finish_gpu_at(site: i32) {
    unsafe {
        let r = &feo_m1_reads;
        if (*r.submitted).load(SeqCst) != 0 {
            feo_m1_wait_at((*r.submitted).load(SeqCst), u64::MAX, site);
        }
        if (r.on_thread)() != 0 {
            (r.publish)();
        }
        (r.upload_wait)(r.upload_pending, site);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_finish() {
    unsafe { mtl_finish_gpu_at(FINISH) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_write_wait_fence(id: u64) {
    unsafe {
        let r = &feo_m1_reads;
        if id == 0 {
            return;
        }
        if id == PENDING {
            if (r.has_cb)() != 0 && (r.read_wait)(UPLOAD) == 0 {
                dm_log(c"[dm] [nvn-mtl] FATAL GPU write wait: the GPU did not finish its storage writes within 10 s".as_ptr());
                std::process::abort();
            }
        } else if feo_m1_wait_at(id, u64::MAX, UPLOAD) == 0 {
            dm_log(
                c"[dm] [nvn-mtl] FATAL GPU write wait: the GPU did not finish fence %llu".as_ptr(),
                id,
            );
            std::process::abort();
        }
    }
}

unsafe extern "C" fn backing_live(lo: u64, n: u64) -> i32 {
    if n == 0 {
        return 0;
    }
    unsafe { (feo_m1_reads.live)(lo, lo.saturating_add(n)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_gpu_write_fence(tex: *const Texture) -> u64 {
    unsafe {
        let r = &feo_m1_reads;
        if tex.is_null() || (*tex).mem.is_null() || (*tex).size == 0 {
            return 0;
        }
        let lo = (*tex).mem as u64;
        let size = (*tex).size;
        let pool = (*tex).pool;
        if !pool.is_null() && nvn_sparse_pool(pool) != 0 {
            if nvn_sparse_backing_hits(pool, lo, size, cb_write_pending) != 0 {
                return PENDING;
            }
            if nvn_sparse_backing_hits(pool, lo, size, backing_live) != 0 {
                return (*r.submitted).load(Relaxed);
            }
            return 0;
        }
        mtl_gpu_write_fence_since(lo, size, (*r.done).load(Acquire))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_gpu_write_wait_tex(tex: *const Texture) {
    unsafe {
        if tex.is_null() || (*tex).mem.is_null() || (*tex).size == 0 {
            return;
        }
        if (feo_m1_reads.on_thread)() == 0 {
            if mtl_completed_fence() < mtl_active_fence() {
                mtl_finish_gpu_at(UPLOAD);
            }
            return;
        }
        // A readback can first drain uncommitted storage and then need to
        // wait for an already committed write to a physical alias.
        for _ in 0..2 {
            let id = tex_gpu_write_fence(tex);
            if id == 0 {
                break;
            }
            mtl_gpu_write_wait_fence(id);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_suspend_finish() {
    unsafe {
        loop {
            mtl_finish_gpu_at(DIAG);
            if mtl_completed_fence() >= (*feo_m1_reads.submitted).load(SeqCst) {
                break;
            }
        }
    }
}
