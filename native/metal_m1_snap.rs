// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Submit-time snapshot queues, sparse deferred-write tracking and copy hazards.
//! The C descriptors below are immutable tables of addresses. Replay owns the
//! write indexes. Snapshot pool links are shared with submitters and teardown,
//! so every list mutation uses the original mutex. A worker owns its unsealed
//! table and can copy bytes into its slabs without holding that mutex.

use core::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

type Ptr = *mut c_void;
type Word = *mut u64;
type Int = *mut i32;
type Counter = *const AtomicU64;

unsafe extern "C" {
    fn pthread_mutex_lock(mu: Ptr) -> i32;
    fn pthread_mutex_unlock(mu: Ptr) -> i32;
    fn objc_autoreleasePoolPush() -> Ptr;
    fn objc_autoreleasePoolPop(token: Ptr);
    fn free(ptr: Ptr);
}

struct MutexGuard(Ptr);

impl MutexGuard {
    unsafe fn lock(mu: Ptr) -> Self {
        unsafe { pthread_mutex_lock(mu) };
        Self(mu)
    }
}

impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

struct AutoreleasePool(Ptr);

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

mod queues {
    use super::*;

    const UNIFORM: u32 = 0;
    const TEXTURE: u32 = 1;
    const STORAGE: u32 = 2;
    const STRIDES: usize = 192;

    unsafe extern "C" {
        fn objc_msgSend();
        fn objc_release(obj: Ptr);
        fn sel_registerName(name: *const core::ffi::c_char) -> Ptr;
        fn calloc(count: usize, size: usize) -> *mut u8;
    }

    struct Owned(Ptr);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe { objc_release(self.0) }
        }
    }

    // This is the slow path only, once per new slab. The newBuffer selector
    // returns a +1 reference which is transferred to the slab until removal.
    unsafe fn allocate_slab(want: usize, texture: bool) -> *mut Slab {
        unsafe {
            let _pool = AutoreleasePool(objc_autoreleasePoolPush());
            let device = feo_m1_slab_device();
            let create: unsafe extern "C-unwind" fn(Ptr, Ptr, usize, usize) -> Ptr =
                core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let buffer = Owned(create(
                device,
                sel_registerName(c"newBufferWithLength:options:".as_ptr()),
                want,
                0,
            ));
            if buffer.0.is_null() {
                return ptr::null_mut();
            }
            let slab = calloc(1, size_of::<Slab>()).cast::<Slab>();
            if slab.is_null() {
                return slab;
            }
            feo_m1_add_buffer(buffer.0);
            let contents: unsafe extern "C-unwind" fn(Ptr, Ptr) -> *mut u8 =
                core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let number: unsafe extern "C-unwind" fn(Ptr, Ptr) -> u64 =
                core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            (*slab).cpu = contents(buffer.0, sel_registerName(c"contents".as_ptr()));
            if !texture {
                (*slab).gpu = number(buffer.0, sel_registerName(c"gpuAddress".as_ptr()));
            }
            (*slab).len = number(buffer.0, sel_registerName(c"length".as_ptr())) as usize;
            (*slab).buffer = buffer.0;
            core::mem::forget(buffer);
            slab
        }
    }

    #[repr(C)]
    struct Generations {
        pool: u64,
        sparse: u64,
    }
    #[repr(C)]
    struct Span {
        lo: u64,
        hi: u64,
        flags: u32,
        sparse: u32,
    }
    #[repr(C)]
    struct Access {
        generations: unsafe extern "C" fn() -> Generations,
        lookup: unsafe extern "C" fn(u64, u64, u32, *mut Span) -> i32,
    }
    static ACCESS: Access = Access {
        generations,
        lookup,
    };

    unsafe extern "C" fn generations() -> Generations {
        unsafe {
            let q = &feo_m1_queues;
            Generations {
                pool: (q.pool_gen)(),
                sparse: (q.sparse_gen)(),
            }
        }
    }

    unsafe extern "C" fn lookup(addr: u64, end: u64, kind: u32, span: *mut Span) -> i32 {
        unsafe {
            let q = &feo_m1_queues;
            let flags = if kind == UNIFORM {
                ptr::null_mut()
            } else {
                &raw mut (*span).flags
            };
            if (q.span)(addr, &raw mut (*span).lo, &raw mut (*span).hi, flags) == 0
                || end > (*span).hi
            {
                return 0;
            }
            let alias = if kind == UNIFORM {
                q.read_alias
            } else {
                q.alias
            };
            (*span).sparse = (alias((*span).lo, (*span).hi) != 0) as u32;
            1
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn mtl_ubq_set(table: Ptr) {
        unsafe {
            let q = &feo_m1_queues;
            *q.current[UNIFORM as usize] = table;
            *q.reads = (*q.reads).wrapping_add(1);
            *q.handles = (*q.handles).wrapping_add(1);
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn mtl_sbq_set(table: Ptr) {
        unsafe {
            *feo_m1_queues.current[STORAGE as usize] = table;
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn mtl_b2tq_set(table: Ptr, base: *const u8) {
        unsafe {
            let q = &feo_m1_queues;
            *q.current[TEXTURE as usize] = table;
            *q.base = base;
            if !table.is_null() {
                table.byte_add(52).cast::<u32>().write(0);
            }
        }
    }

    #[repr(C)]
    struct Slab {
        next: *mut Slab,
        cpu: *mut u8,
        gpu: u64,
        fence: u64,
        buffer: Ptr,
        len: usize,
        used: usize,
        refs: u32,
    }

    #[repr(C)]
    struct Plan {
        pick: *mut Slab,
        retire: *mut Slab,
        want: usize,
        wait: u64,
    }

    #[repr(C)]
    struct Dims {
        width: i32,
        height: i32,
        depth: i32,
        bw: i32,
        bh: i32,
        bpb: i32,
        row: i64,
        image: i64,
    }

    #[repr(C)]
    struct Queues {
        mu: Ptr,
        pools: [Ptr; 3],
        done: Counter,
        fence: Counter,
        wait: unsafe extern "C-unwind" fn(u64, u64) -> i32,
        pool_gen: unsafe extern "C" fn() -> u64,
        sparse_gen: unsafe extern "C" fn() -> u64,
        span: unsafe extern "C" fn(u64, Word, Word, *mut u32) -> i32,
        read_alias: unsafe extern "C" fn(u64, u64) -> i32,
        alias: unsafe extern "C" fn(u64, u64) -> i32,
        current: [*mut Ptr; 3],
        base: *mut *const u8,
        reads: Word,
        handles: Word,
    }

    const _: () = {
        assert!(size_of::<Queues>() == 144);
        assert!(size_of::<Slab>() == 64 && size_of::<Plan>() == 32);
        assert!(size_of::<Dims>() == 40);
    };

    unsafe extern "C" {
        static feo_m1_queues: Queues;
        static g_nvn_fmt_lut: [[u8; 3]; 256];
        fn feo_snap_watermark(pools: Ptr, done: u64) -> u64;
        fn feo_snap_begin(pool: Ptr, kind: u32, done: Counter, access: *const Access) -> Ptr;
        fn feo_snap_seal(pool: Ptr, table: Ptr);
        fn feo_snap_release(pool: Ptr, table: Ptr, fence: u64) -> i32;
        fn feo_snap_destroy(table: Ptr);
        fn feo_snap_trim(
            pool: Ptr,
            kind: u32,
            done: u64,
            fence: u64,
            idle: u64,
            small: i32,
        ) -> *mut Slab;
        fn feo_snap_choose(
            pool: Ptr,
            kind: u32,
            need: usize,
            done: u64,
            small: i32,
            retry: i32,
        ) -> Plan;
        fn feo_snap_publish(pool: Ptr, slab: *mut Slab);
        fn feo_snap_attach(table: Ptr, slab: *mut Slab) -> i32;
        fn feo_snap_uniform(table: Ptr, addr: u64, len: usize) -> usize;
        fn feo_snap_storage(table: Ptr, addr: u64, len: usize) -> usize;
        fn feo_snap_texture(table: Ptr, addr: u64, index: u32, dims: *const Dims) -> usize;
    }

    unsafe extern "C-unwind" {
        fn feo_m1_small_set() -> i32;
        fn feo_m1_slab_device() -> Ptr;
        fn feo_m1_add_buffer(buffer: Ptr);
        fn feo_m1_remove_buffer(buffer: Ptr);
    }

    impl Queues {
        fn locked<T>(&self, call: impl FnOnce() -> T) -> T {
            let _guard = unsafe { MutexGuard::lock(self.mu) };
            call()
        }

        fn done(&self) -> u64 {
            unsafe { (*self.done).load(Ordering::Acquire) }
        }

        // Don't call Metal, run destructors or wait while holding the lock.
        #[cold]
        unsafe fn extend(&self, kind: u32, table: Ptr, need: usize) {
            unsafe {
                let pool = self.pools[kind as usize];
                let small = (kind != UNIFORM && feo_m1_small_set() != 0) as i32;
                let mut retry = 0;
                let plan = loop {
                    let plan = self
                        .locked(|| feo_snap_choose(pool, kind, need, self.done(), small, retry));
                    feo_m1_snap_drop(plan.retire, ptr::null_mut());
                    if plan.wait == 0 {
                        break plan;
                    }
                    (self.wait)(plan.wait, 5_000_000_000);
                    retry += 1;
                };
                let slab = if !plan.pick.is_null() {
                    plan.pick
                } else {
                    if plan.want == 0 {
                        return;
                    }
                    let slab = allocate_slab(plan.want, kind == TEXTURE);
                    if slab.is_null() {
                        return;
                    }
                    self.locked(|| feo_snap_publish(pool, slab));
                    slab
                };
                if feo_snap_attach(table, slab) == 0 {
                    self.locked(|| (*slab).refs -= 1);
                }
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m1_watermark() -> u64 {
        unsafe {
            let q = &feo_m1_queues;
            q.locked(|| feo_snap_watermark(q.pools[0], q.done()))
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn feo_m1_snap_drop(mut slab: *mut Slab, count: *mut u32) -> u64 {
        let mut bytes = 0u64;
        let mut n = 0u32;
        unsafe {
            if !slab.is_null() {
                let _pool = AutoreleasePool(objc_autoreleasePoolPush());
                while !slab.is_null() {
                    let next = (*slab).next;
                    feo_m1_remove_buffer((*slab).buffer);
                    bytes = bytes.wrapping_add((*slab).len as u64);
                    n = n.wrapping_add(1);
                    free(slab.cast());
                    slab = next;
                }
            }
            if !count.is_null() {
                count.write(n);
            }
        }
        bytes
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn feo_m1_snap_trim(kind: u32, idle: u64, count: *mut u32) -> u64 {
        unsafe {
            let q = &feo_m1_queues;
            let drop_list = q.locked(|| {
                let done = q.done();
                let fence = (*q.fence).load(Ordering::Relaxed);
                let small = idle != 0 && kind != UNIFORM && feo_m1_small_set() != 0;
                feo_snap_trim(
                    q.pools[kind as usize],
                    kind,
                    done,
                    fence,
                    idle,
                    small as i32,
                )
            });
            feo_m1_snap_drop(drop_list, count)
        }
    }

    macro_rules! queue {
        ($kind:expr, $begin:ident, $seal:ident, $release:ident) => {
            #[unsafe(no_mangle)]
            unsafe extern "C" fn $begin() -> Ptr {
                unsafe {
                    let q = &feo_m1_queues;
                    q.locked(|| feo_snap_begin(q.pools[$kind as usize], $kind, q.done, &ACCESS))
                }
            }
            #[unsafe(no_mangle)]
            unsafe extern "C" fn $seal(t: Ptr) {
                if !t.is_null() {
                    unsafe {
                        let q = &feo_m1_queues;
                        q.locked(|| feo_snap_seal(q.pools[$kind as usize], t));
                    }
                }
            }
            #[unsafe(no_mangle)]
            unsafe extern "C" fn $release(t: Ptr, fence: u64) {
                if !t.is_null() {
                    unsafe {
                        let q = &feo_m1_queues;
                        if q.locked(|| feo_snap_release(q.pools[$kind as usize], t, fence)) != 0 {
                            feo_snap_destroy(t);
                        }
                    }
                }
            }
        };
    }
    queue!(UNIFORM, mtl_ubq_begin, mtl_ubq_seal, mtl_ubq_release);
    queue!(TEXTURE, mtl_b2tq_begin, mtl_b2tq_seal, mtl_b2tq_release);
    queue!(STORAGE, mtl_sbq_begin, mtl_sbq_seal, mtl_sbq_release);

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn mtl_ubq_take(t: Ptr, addr: u64, size: u64) {
        unsafe {
            let need = feo_snap_uniform(t, addr, size as usize);
            if need != 0 {
                feo_m1_queues.extend(UNIFORM, t, need);
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn mtl_sbq_take(t: Ptr, addr: u64, size: u64) {
        unsafe {
            let need = feo_snap_storage(t, addr, size as usize);
            if need != 0 {
                feo_m1_queues.extend(STORAGE, t, need);
            }
        }
    }

    // p_copy_b2t records can be followed by a texture and explicit strides.
    // Read only the defined fields. The record size includes the 8-byte header.
    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn mtl_b2tq_take(t: Ptr, record: *const u8, size: u32, offset: u32) {
        if t.is_null() || record.is_null() {
            return;
        }
        unsafe {
            let src = record.cast::<u64>().read_unaligned();
            let texture = record.add(8).cast::<*const u8>().read_unaligned();
            if src == 0 || texture.is_null() {
                return;
            }
            let format = texture.add(8).cast::<u32>().read_unaligned();
            let Some(&[bpb, bw, bh]) = g_nvn_fmt_lut.get(format as usize) else {
                return;
            };
            let [width, height, depth] = record.add(48).cast::<[i32; 3]>().read_unaligned();
            if bpb == 0 || width <= 0 || height <= 0 || depth < 0 {
                return;
            }
            let [row, image] = if size as usize >= 8 + STRIDES + 16 {
                record.add(STRIDES).cast::<[i64; 2]>().read_unaligned()
            } else {
                [0, 0]
            };
            let dims = Dims {
                width,
                height,
                depth,
                bw: bw.into(),
                bh: bh.into(),
                bpb: bpb.into(),
                row,
                image,
            };
            let need = feo_snap_texture(t, src, offset, &dims);
            if need != 0 {
                feo_m1_queues.extend(TEXTURE, t, need);
            }
        }
    }
}

// Replay may add a single contiguous physical span directly to a deferred
// update or collect a bounded list of non-contiguous runs. A generation
// change or incomplete mapping makes physical overlap conservative.
mod deferred {

    unsafe extern "C" {
        fn feo_ubd_add(index: Ptr, lo: u64, hi: u64);
        fn feo_ubd_scan(index: Ptr, entries: Ptr, n: usize, lo: u64, hi: u64) -> i32;
        fn feo_ubd_covers(index: Ptr, entries: Ptr, n: usize, lo: u64, hi: u64) -> i32;
        fn feo_hz_deferred(entries: Ptr, n: i32, lo: u64, hi: u64, dst: Ptr) -> u64;
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_pf_add(lo: u64, hi: u64) {
        unsafe { feo_ubd_add(feo_m1_dirty.index, lo, hi) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_hits_scan(lo: u64, hi: u64) -> i32 {
        unsafe {
            let d = &feo_m1_dirty;
            feo_ubd_scan(d.index, d.entries, *d.count as usize, lo, hi)
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_hits(lo: u64, hi: u64) -> i32 {
        unsafe {
            let d = &feo_m1_dirty;
            let envelope = d.index.cast::<Span>().read();
            if hi <= envelope.lo || lo >= envelope.hi {
                return 0;
            }
            feo_ubd_hits(d.index, d.entries, *d.count as usize, lo, hi)
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_covers(lo: u64, hi: u64) -> i32 {
        unsafe {
            let d = &feo_m1_dirty;
            feo_ubd_covers(d.index, d.entries, *d.count as usize, lo, hi)
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_memo(lo: u64, hi: u64) -> *mut Memo {
        unsafe { feo_ubd_memo(feo_m1_dirty.index, lo, hi) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_shadow(lo: u64, hi: u64) -> u64 {
        unsafe {
            let d = &feo_m1_dirty;
            let memo = ubd_memo(lo, hi);
            if (*memo).shadow == 0 {
                (*memo).shadow = feo_hz_deferred(d.entries, *d.count, lo, hi, ptr::null_mut());
            }
            (*memo).shadow
        }
    }
    use super::*;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Span {
        lo: u64,
        hi: u64,
    }

    #[repr(C)]
    struct Memo {
        range: Span,
        version: u64,
        sparse: u64,
        shadow: u64,
        hits: i8,
        covers: i8,
        physical: i8,
        alias: i8,
    }

    type Probe = unsafe extern "C" fn(u64, u64) -> i32;

    #[repr(C)]
    struct Dirty {
        index: Ptr,
        entries: Ptr,
        count: Int,
        runs: *mut Span,
        nruns: Int,
        lo: Word,
        hi: Word,
        alias: Int,
        unknown: Int,
        generation: Word,
        alias_only: Int,
        hits: Word,
        read_alias: Probe,
        backing: unsafe extern "C" fn(u64, u64) -> u64,
        visit: unsafe extern "C" fn(u64, u64, Probe) -> i32,
    }

    const _: () = {
        assert!(size_of::<Memo>() == 48 && core::mem::offset_of!(Memo, physical) == 42);
        assert!(size_of::<Dirty>() == 120);
    };

    unsafe extern "C" {
        static feo_m1_dirty: Dirty;
        static g_nvn_vp_gen: AtomicU64;
        fn feo_ubd_reset(index: Ptr);
        fn feo_ubd_memo(index: Ptr, lo: u64, hi: u64) -> *mut Memo;
        fn feo_ubd_hits(index: Ptr, entries: Ptr, count: usize, lo: u64, hi: u64) -> i32;
        fn feo_ubd_physical(
            entries: Ptr,
            count: usize,
            runs: *const Span,
            nruns: usize,
            lo: u64,
            hi: u64,
            alias: i32,
            delta: u64,
        ) -> i32;
    }

    fn generation() -> u64 {
        unsafe { g_nvn_vp_gen.load(Ordering::Acquire) }
    }

    impl Dirty {
        unsafe fn include(&self, lo: u64, hi: u64) {
            unsafe {
                *self.lo = (*self.lo).min(lo);
                *self.hi = (*self.hi).max(hi);
            }
        }

        unsafe fn scan(&self, lo: u64, hi: u64, delta: Option<u64>) -> i32 {
            unsafe {
                if hi <= lo || hi <= *self.lo || lo >= *self.hi {
                    return 0;
                }
                feo_ubd_physical(
                    self.entries,
                    *self.count as usize,
                    self.runs,
                    *self.nruns as usize,
                    lo,
                    hi,
                    delta.is_some() as i32,
                    delta.unwrap_or_default(),
                )
            }
        }

        unsafe fn physical(&self, lo: u64, hi: u64, alias: bool) -> i32 {
            unsafe {
                let now = generation();
                if (*self.alias == 0 && *self.generation == now) || (self.read_alias)(lo, hi) == 0 {
                    return 0;
                }
                if *self.unknown != 0 || *self.generation != now {
                    return 1;
                }
                let size = hi - lo;
                let base = (self.backing)(lo, size);
                if base != 0
                    && let Some(end) = base.checked_add(size)
                {
                    // A same-mapping read can use the virtual shadow. Only a
                    // single physical run has a comparable virtual offset.
                    return self.scan(base, end, alias.then_some(base.wrapping_sub(lo)));
                }
                *self.alias_only = alias as i32;
                (self.visit)(lo, size, scan_run)
            }
        }

        unsafe fn overlaps(&self, lo: u64, hi: u64, alias: bool) -> i32 {
            unsafe {
                if *self.count == 0 || hi <= lo {
                    return 0;
                }
                let fast = *self.alias == 0 && *self.generation == generation();
                if !alias
                    && feo_ubd_hits(self.index, self.entries, *self.count as usize, lo, hi) != 0
                {
                    return 1;
                }
                if fast {
                    return 0;
                }
                let memo = feo_ubd_memo(self.index, lo, hi);
                let slot = if alias {
                    &raw mut (*memo).alias
                } else {
                    &raw mut (*memo).physical
                };
                if *slot < 0 {
                    *slot = self.physical(lo, hi, alias) as i8;
                }
                let hit = *slot != 0;
                *self.hits = (*self.hits).wrapping_add(hit as u64);
                hit as i32
            }
        }
    }

    unsafe extern "C" fn collect_run(lo: u64, len: u64) -> i32 {
        if len == 0 {
            return 0;
        }
        let Some(hi) = lo.checked_add(len) else {
            return 1;
        };
        unsafe {
            let d = &feo_m1_dirty;
            if *d.nruns >= 128 {
                return 1;
            }
            d.runs.add(*d.nruns as usize).write(Span { lo, hi });
            *d.nruns += 1;
            d.include(lo, hi);
            0
        }
    }

    unsafe extern "C" fn scan_run(lo: u64, len: u64) -> i32 {
        unsafe { feo_m1_dirty.scan(lo, lo.saturating_add(len), None) }
    }

    #[unsafe(no_mangle)]
    pub(super) unsafe extern "C" fn ubd_pf_reset() {
        unsafe {
            let d = &feo_m1_dirty;
            feo_ubd_reset(d.index);
            *d.alias = 0;
            *d.unknown = 0;
            *d.nruns = 0;
            *d.lo = u64::MAX;
            *d.hi = 0;
            *d.generation = generation();
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_note_phys(lo: u64, hi: u64, empty: i32, out_lo: Word, out_hi: Word) {
        unsafe {
            *out_lo = 0;
            *out_hi = 0;
            let d = &feo_m1_dirty;
            let now = generation();
            if now == 0 {
                return;
            }
            if empty != 0 {
                *d.generation = now;
            } else if *d.generation != now {
                *d.alias = 1;
                *d.unknown = 1;
                return;
            }
            if (d.read_alias)(lo, hi) == 0 {
                return;
            }
            *d.alias = 1;
            let size = hi.wrapping_sub(lo);
            let base = (d.backing)(lo, size);
            if base != 0
                && let Some(end) = base.checked_add(size)
            {
                *out_lo = base;
                *out_hi = end;
                d.include(base, end);
            } else if (d.visit)(lo, size, collect_run) != 0 {
                *d.unknown = 1;
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_alias_hits(lo: u64, hi: u64) -> i32 {
        unsafe { feo_m1_dirty.overlaps(lo, hi, true) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubd_overlaps_phys(lo: u64, hi: u64) -> i32 {
        unsafe { feo_m1_dirty.overlaps(lo, hi, false) }
    }
}

// Most writes cover a few pages. Wide writes stay in sorted interval sets,
// including a second (snapshot) index with a different eviction watermark.
mod writes {
    use super::*;

    const GPU_BITS: u32 = 15;
    const REPORT_BITS: u32 = 10;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Span {
        lo: u64,
        hi: u64,
    }

    impl Span {
        fn wide(self) -> bool {
            ((self.hi - 1) >> 12) - (self.lo >> 12) >= 64
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Interval {
        span: Span,
        fence: u64,
    }

    #[repr(C)]
    struct Intervals {
        data: *mut Interval,
        count: i32,
        capacity: i32,
        newest: u64,
    }

    type Watermark = unsafe extern "C" fn() -> u64;
    type Insert =
        unsafe extern "C" fn(*mut Intervals, *const u64, *const u64, usize, i32, u64) -> i32;

    #[repr(C)]
    struct Writes {
        done: Counter,
        gpu: Ptr,
        all: Word,
        evicted: Word,
        wide: *mut Intervals,
        lock: *mut u32,
        pages: *mut Ptr,
        capacity: Word,
        count: Word,
        snapshot_all: Word,
        snapshot_wide: *mut Intervals,
        insert: Insert,
        enabled: unsafe extern "C" fn() -> i32,
        watermark: Watermark,
    }

    const _: () = {
        assert!(size_of::<Span>() == 16 && size_of::<Interval>() == 24);
        assert!(size_of::<Intervals>() == 24 && size_of::<Writes>() == 112);
    };

    unsafe extern "C" {
        static feo_m1_writes: Writes;
        fn os_unfair_lock_lock(lock: *mut u32);
        fn os_unfair_lock_unlock(lock: *mut u32);
        fn feo_ubwp_mark(
            pages: *mut Ptr,
            cap: Word,
            len: Word,
            lo: u64,
            last: u64,
            fence: u64,
            wm: Watermark,
        ) -> i32;
        fn feo_ubwp_since(pages: Ptr, cap: u64, lo: u64, hi: u64, done: u64, exact: i32) -> i32;
        fn feo_ubwp_prune(set: *mut Intervals, done: u64);
        fn feo_gw_put_pages(
            table: Ptr,
            bits: u32,
            first: u64,
            last: u64,
            fence: u64,
            done: u64,
        ) -> u64;
        fn gw_set_live(table: Ptr, bits: u32, lo: u64, hi: u64, done: u64) -> i32;
        fn gw_set_fence(table: Ptr, bits: u32, lo: u64, hi: u64, since: u64) -> u64;
        fn gwi_first(set: *const core::ffi::c_void, lo: u64) -> i32;
        fn gwi_live(set: *const Intervals, lo: u64, hi: u64, done: u64) -> i32;
        fn gwi_fence(set: *const Intervals, lo: u64, hi: u64, since: u64) -> u64;
    }

    struct Lock(*mut u32);

    impl Lock {
        unsafe fn take(lock: *mut u32) -> Self {
            unsafe { os_unfair_lock_lock(lock) };
            Self(lock)
        }
    }

    impl Drop for Lock {
        fn drop(&mut self) {
            unsafe { os_unfair_lock_unlock(self.0) }
        }
    }

    unsafe fn raise(word: Word, value: u64) {
        unsafe {
            if value > *word {
                *word = value;
            }
        }
    }

    impl Writes {
        fn done(&self) -> u64 {
            unsafe { (*self.done).load(Ordering::SeqCst) }
        }

        // Replay is the sole writer. A diagnostic reader may sample the
        // whole-range list under its try-lock while a frame is being built.
        unsafe fn put_wide(&self, lo: *const u64, hi: *const u64, step: usize, n: i32, fence: u64) {
            let ok = unsafe {
                let _guard = Lock::take(self.lock);
                (self.insert)(self.wide, lo, hi, step, n, fence)
            };
            if ok == 0 {
                unsafe { raise(self.all, fence) };
            }
        }

        unsafe fn mark_pages(&self, lo: u64, last: u64, fence: u64) {
            unsafe {
                if feo_ubwp_mark(
                    self.pages,
                    self.capacity,
                    self.count,
                    lo,
                    last,
                    fence,
                    self.watermark,
                ) == 0
                {
                    raise(self.snapshot_all, fence);
                }
            }
        }

        unsafe fn snapshot_hit(&self, lo: u64, hi: u64, done: u64, exact: i32) -> i32 {
            if hi <= lo {
                return 0;
            }
            unsafe {
                if *self.all > done
                    || *self.snapshot_all > done
                    || gwi_live(self.snapshot_wide, lo, hi, done) != 0
                {
                    return 1;
                }
                (*self.count != 0
                    && feo_ubwp_since(*self.pages, *self.capacity, lo, hi, done, exact) != 0)
                    as i32
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn gww_prune(done: u64) {
        unsafe {
            let w = &feo_m1_writes;
            if (*w.wide).count == 0 {
                return;
            }
            let _guard = Lock::take(w.lock);
            let set = &mut *w.wide;
            let entries = core::slice::from_raw_parts_mut(set.data, set.count as usize);
            let mut n = 0;
            let mut newest = 0;
            let mut evicted = 0;
            for i in 0..entries.len() {
                let entry = entries[i];
                if entry.fence > done {
                    entries[n] = entry;
                    n += 1;
                    newest = newest.max(entry.fence);
                } else {
                    evicted = evicted.max(entry.fence);
                }
            }
            set.count = n as i32;
            set.newest = newest;
            raise(w.evicted, evicted);
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubwp_wide_prune() {
        unsafe {
            let w = &feo_m1_writes;
            if (*w.snapshot_wide).count != 0 {
                feo_ubwp_prune(w.snapshot_wide, (w.watermark)());
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubwp_mark(lo: u64, hi: u64, fence: u64) {
        unsafe {
            let w = &feo_m1_writes;
            if hi <= lo || (w.enabled)() == 0 {
                return;
            }
            if (Span { lo, hi }).wide() {
                if (w.insert)(w.snapshot_wide, &lo, &hi, 1, 1, fence) == 0 {
                    raise(w.snapshot_all, fence);
                }
            } else {
                w.mark_pages(lo, hi - 1, fence);
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubwp_since(lo: u64, hi: u64, done: u64) -> i32 {
        unsafe { feo_m1_writes.snapshot_hit(lo, hi, done, 0) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ubwp_since_exact(lo: u64, hi: u64, done: u64) -> i32 {
        unsafe { feo_m1_writes.snapshot_hit(lo, hi, done, 1) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn gw_put_in(table: Ptr, bits: u32, lo: u64, hi: u64, fence: u64, done: u64) {
        if hi <= lo {
            return;
        }
        unsafe {
            let w = &feo_m1_writes;
            ubwp_mark(lo, hi, fence);
            if (Span { lo, hi }).wide() {
                w.put_wide(&lo, &hi, 1, 1, fence);
            } else {
                raise(
                    w.evicted,
                    feo_gw_put_pages(table, bits, lo >> 12, (hi - 1) >> 12, fence, done),
                );
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn gw_put(lo: u64, hi: u64, fence: u64, done: u64) {
        unsafe { gw_put_in(feo_m1_writes.gpu, GPU_BITS, lo, hi, fence, done) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn gw_put_whole(data: *const u64, size: usize, n: i32, fence: u64) {
        unsafe {
            let w = &feo_m1_writes;
            let step = size / size_of::<u64>();
            w.put_wide(data, data.add(1), step, n, fence);
            if (w.enabled)() != 0
                && (w.insert)(w.snapshot_wide, data, data.add(1), step, n, fence) == 0
            {
                raise(w.snapshot_all, fence);
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn gw_live_in(table: Ptr, bits: u32, lo: u64, hi: u64) -> i32 {
        if hi <= lo {
            return 0;
        }
        unsafe {
            let w = &feo_m1_writes;
            let done = w.done();
            (*w.all > done
                || gwi_live(w.wide, lo, hi, done) != 0
                || gw_set_live(table, bits, lo, hi, done) != 0) as i32
        }
    }

    // Prefix of the pending index. The bucket and generation arrays follow it
    // and remain private to the pending-write implementation.
    #[repr(C)]
    struct Pending {
        lo: Word,
        hi: Word,
        kinds: *mut u8,
        updates: *mut u32,
        descriptors: *const [u64; 4],
        nodes: Ptr,
        indices: Int,
        bounds: Span,
        count: i32,
        capacity: i32,
        nodes_len: i32,
        nodes_cap: i32,
        over: i32,
    }

    #[repr(C)]
    struct Page {
        page: u64,
        generation: u32,
        src: u8,
        lo: u8,
        hi: u8,
    }

    #[repr(C)]
    struct Storage {
        pages: *const Page,
        list: *const u32,
        capacity: u32,
        shift: u32,
        count: u32,
        over: i32,
        wide: Intervals,
    }

    #[repr(C)]
    struct Report {
        addr: u64,
        fence: u64,
    }

    #[repr(C)]
    struct Replay {
        pending: *const Pending,
        storage: *mut Storage,
        source: unsafe extern "C-unwind" fn(*const [u64; 4]) -> *const u8,
        fence: Counter,
        updates: *mut Ptr,
        spans: *mut *mut Span,
        span_capacity: Int,
        reports: *mut Report,
        next: Word,
        sparse: Word,
        overflow: Word,
        report_pages: Ptr,
        addresses: *mut Word,
        count: Int,
        capacity: Int,
        lo: Word,
        hi: Word,
    }

    const _: () = {
        assert!(core::mem::offset_of!(Pending, over) == 88);
        assert!(size_of::<Page>() == 16 && size_of::<Storage>() == 56);
        assert!(size_of::<Report>() == 16 && size_of::<Replay>() == 136);
    };

    unsafe extern "C" {
        static feo_m1_replay: Replay;
        fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
        fn realloc(p: Ptr, n: usize) -> Ptr;
        fn feo_hz_sub_hits(records: *const u64, n: i32, lo: u64, hi: u64) -> i32;
        fn feo_hz_report_fence(ring: *const Report, end: u64, lo: u64, hi: u64, since: u64) -> u64;
        fn feo_hz_publish(
            ring: *mut Report,
            next: Word,
            over: Word,
            addresses: *const u64,
            n: i32,
            fence: u64,
            done: u64,
        ) -> u64;
        fn feo_hz_live(table: Ptr, lo: u64, hi: u64, done: u64, exact: i32) -> i32;
        fn feo_hz_um_fence(table: Ptr, lo: u64, hi: u64, since: u64) -> u64;
        fn feo_hz_put(
            table: *mut Ptr,
            lo: u64,
            hi: u64,
            src: *const u8,
            fence: u64,
            done: u64,
        ) -> u64;
        fn feo_gw_span_push(
            spans: *mut *mut Span,
            cap: Int,
            n: i32,
            sorted: Int,
            lo: u64,
            hi: u64,
        ) -> i32;
        fn feo_gw_merge(data: *mut Span, n: i32, sorted: i32) -> i32;
    }

    impl Replay {
        unsafe fn grow(&self) -> bool {
            unsafe {
                let Some(capacity) = (*self.capacity).checked_mul(2) else {
                    return false;
                };
                let capacity = capacity.max(256);
                let p = realloc(
                    (*self.addresses).cast(),
                    capacity as usize * size_of::<u64>(),
                );
                if p.is_null() {
                    return false;
                }
                *self.addresses = p.cast();
                *self.capacity = capacity;
                true
            }
        }

        // The page table is only a fast reject. Reports write exactly 16
        // bytes, so another word on that page can still be read by the CPU.
        unsafe fn report_fence(&self, lo: u64, hi: u64, since: u64) -> u64 {
            unsafe {
                let n = *self.next;
                if n == 0
                    || (*self.reports.add((n as usize - 1) & 4095)).fence <= since
                    || gw_set_live(self.report_pages, REPORT_BITS, lo, hi, since) == 0
                {
                    return 0;
                }
                feo_hz_report_fence(self.reports, n, lo, hi, since)
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hw_note(addr: u64) {
        unsafe {
            let r = &feo_m1_replay;
            let end = addr.wrapping_add(16);
            if nvn_sparse_alias(addr, end) != 0 {
                *r.sparse = (*r.fence).load(Ordering::SeqCst).wrapping_add(1);
            }
            let n = *r.count;
            if n == *r.capacity && !r.grow() {
                (*r.storage).over = 1;
                return;
            }
            *r.lo = if n == 0 { addr } else { (*r.lo).min(addr) };
            *r.hi = if n == 0 { end } else { (*r.hi).max(end) };
            (*r.addresses).add(n as usize).write(addr);
            *r.count = n + 1;
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hw_sub_hits(lo: u64, hi: u64) -> i32 {
        unsafe {
            let r = &feo_m1_replay;
            (*r.count != 0
                && hi > *r.lo
                && *r.hi > lo
                && feo_hz_sub_hits(*r.addresses, *r.count, lo, hi) != 0) as i32
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hw_live(lo: u64, hi: u64) -> i32 {
        unsafe { (feo_m1_replay.report_fence(lo, hi, feo_m1_writes.done()) != 0) as i32 }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn gw_live(lo: u64, hi: u64) -> i32 {
        unsafe {
            let w = &feo_m1_writes;
            let done = w.done();
            (gw_live_in(w.gpu, GPU_BITS, lo, hi) != 0
                || feo_hz_live(*feo_m1_replay.updates, lo, hi, done, 0) != 0
                || hw_live(lo, hi) != 0) as i32
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn gw_live_exact(lo: u64, hi: u64) -> i32 {
        unsafe {
            let w = &feo_m1_writes;
            let done = w.done();
            if hw_live(lo, hi) != 0 || feo_hz_live(*feo_m1_replay.updates, lo, hi, done, 1) != 0 {
                return 1;
            }
            (gw_live_in(w.gpu, GPU_BITS, lo, hi) != 0
                && ((w.enabled)() == 0 || ubwp_since_exact(lo, hi, done) != 0)) as i32
        }
    }

    // Called by metal_hazards when an overlay or report ring slot is busy.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_hz_write(lo: u64, hi: u64, fence: u64, done: u64, report: i32) {
        unsafe {
            if report != 0 {
                gw_put_in(feo_m1_replay.report_pages, REPORT_BITS, lo, hi, fence, done);
            } else {
                gw_put(lo, hi, fence, done);
            }
        }
    }

    struct Batch<'a> {
        replay: &'a Replay,
        fence: u64,
        done: u64,
        count: i32,
        sorted: i32,
    }

    impl Batch<'_> {
        unsafe fn push(&mut self, lo: u64, hi: u64) {
            unsafe {
                let r = self.replay;
                let n = feo_gw_span_push(
                    r.spans,
                    r.span_capacity,
                    self.count,
                    &mut self.sorted,
                    lo,
                    hi,
                );
                if n >= 0 {
                    self.count = n;
                } else {
                    // Failed growth must not lose a GPU writer.
                    gw_put(lo, hi, self.fence, self.done);
                }
            }
        }

        unsafe fn pending(&mut self) {
            unsafe {
                let r = self.replay;
                let p = &*r.pending;
                for i in 0..p.count as usize {
                    let lo = *p.lo.add(i);
                    let hi = *p.hi.add(i);
                    if *p.kinds.add(i) == 1 && *p.updates.add(i) != 0 {
                        let index = (*p.updates.add(i) - 1) as usize;
                        let entry = p.descriptors.add(index);
                        let start = entry.cast::<u64>().read();
                        let src = (r.source)(entry).add(lo.wrapping_sub(start) as usize);
                        ubwp_mark(lo, hi, self.fence);
                        let evicted = feo_hz_put(r.updates, lo, hi, src, self.fence, self.done);
                        raise(feo_m1_writes.evicted, evicted);
                    } else {
                        self.push(lo, hi);
                    }
                }
            }
        }

        unsafe fn storage(&mut self, storage: &Storage) {
            unsafe {
                for i in 0..storage.count as usize {
                    let p = &*storage.pages.add(*storage.list.add(i) as usize);
                    if p.src & 1 != 0 && p.lo <= p.hi {
                        let lo = (p.page << 12).wrapping_add(16 * u64::from(p.lo));
                        let len = 16 * (u64::from(p.hi - p.lo) + 1);
                        self.push(lo, lo.saturating_add(len));
                    }
                }
            }
        }

        unsafe fn publish(self, wide: &Intervals) {
            unsafe {
                let spans = *self.replay.spans;
                let count = if self.count > 1 {
                    feo_gw_merge(spans, self.count, self.sorted)
                } else {
                    self.count
                };
                let mut kept = 0;
                for i in 0..count as usize {
                    let span = spans.add(i).read();
                    let at = gwi_first(core::ptr::from_ref(wide).cast(), span.lo);
                    if at < wide.count {
                        let entry = (*wide.data.add(at as usize)).span;
                        if entry.lo <= span.lo && entry.hi >= span.hi {
                            continue;
                        }
                    }
                    if span.wide() {
                        spans.add(kept).write(span);
                        kept += 1;
                    } else {
                        gw_put(span.lo, span.hi, self.fence, self.done);
                    }
                }
                if kept != 0 {
                    gw_put_whole(spans.cast(), size_of::<Span>(), kept as i32, self.fence);
                }
                if wide.count != 0 {
                    gw_put_whole(
                        wide.data.cast(),
                        size_of::<Interval>(),
                        wide.count,
                        self.fence,
                    );
                }
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn gw_commit(fence: u64) {
        unsafe {
            let r = &feo_m1_replay;
            let w = &feo_m1_writes;
            let done = w.done();
            gww_prune(done);
            ubwp_wide_prune();
            if (*r.pending).over != 0 || (*r.storage).over != 0 {
                raise(w.all, fence);
            }
            let mut batch = Batch {
                replay: r,
                fence,
                done,
                count: 0,
                sorted: 1,
            };
            batch.pending();
            batch.storage(&*r.storage);
            batch.publish(&(*r.storage).wide);
            if *r.count != 0 {
                let evicted = feo_hz_publish(
                    r.reports,
                    r.next,
                    r.overflow,
                    *r.addresses,
                    *r.count,
                    fence,
                    done,
                );
                raise(w.evicted, evicted);
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn gw_fence_since(lo: u64, hi: u64, since: u64) -> u64 {
        unsafe {
            let w = &feo_m1_writes;
            let r = &feo_m1_replay;
            if hi <= lo || (*r.fence).load(Ordering::Relaxed) <= since {
                return 0;
            }
            let any = (*w.evicted).max(*w.all);
            let whole = gwi_fence(w.wide, lo, hi, since);
            let page = gw_set_fence(w.gpu, GPU_BITS, lo, hi, since);
            let updates = feo_hz_um_fence(*r.updates, lo, hi, since);
            let reports = r.report_fence(lo, hi, since);
            whole
                .max(page)
                .max(updates)
                .max(reports)
                .max(if any > since { any } else { 0 })
        }
    }
}

// Metal 4 does not order copies within one encoder. Guest addresses catch
// aliases across distinct Metal buffers. Sparse aliases need full ordering
// before and after the operation even when the virtual ranges are disjoint.
mod copies {
    use super::*;
    use core::arch::aarch64::*;

    const COPIES: usize = 64;
    const DRAINED: usize = 512;

    #[repr(C)]
    struct Ranges {
        lo: Word,
        hi: Word,
        len: Int,
    }

    impl Ranges {
        unsafe fn count(&self) -> usize {
            unsafe { *self.len as usize }
        }

        unsafe fn append(&self, lo: u64, hi: u64) {
            unsafe {
                let i = self.count();
                self.lo.add(i).write(lo);
                self.hi.add(i).write(hi);
                *self.len += 1;
            }
        }

        // All Apple silicon supports NEON. Long dispatch/drain lists are
        // mostly misses. Compare eight pairs at a time, reducing once for
        // the group. Short lists and the final partial group stay scalar.
        #[inline]
        unsafe fn hits(&self, lo: u64, hi: u64) -> bool {
            unsafe {
                let n = self.count();
                let mut i = 0;
                if n >= 8 {
                    let lower = vdupq_n_u64(lo);
                    let upper = vdupq_n_u64(hi);
                    let pair = |j| {
                        vandq_u64(
                            vcltq_u64(lower, vld1q_u64(self.hi.add(j))),
                            vcltq_u64(vld1q_u64(self.lo.add(j)), upper),
                        )
                    };
                    while i + 8 <= n {
                        let first = vorrq_u64(pair(i), pair(i + 2));
                        let second = vorrq_u64(pair(i + 4), pair(i + 6));
                        let either = vorrq_u64(first, second);
                        if vmaxvq_u32(vreinterpretq_u32_u64(either)) != 0 {
                            return true;
                        }
                        i += 8;
                    }
                }
                while i < n {
                    if lo < *self.hi.add(i) && *self.lo.add(i) < hi {
                        return true;
                    }
                    i += 1;
                }
                false
            }
        }
    }

    #[repr(C)]
    struct Copies {
        writes: Ranges,
        reads: Ranges,
        dispatch_writes: Ranges,
        dispatch_reads: Ranges,
        drained: Ranges,
        over: Int,
        serial: Word,
        sub: Word,
        other: Word,
        epoch: Word,
        tracked: Word,
        generation: Word,
        alias: Int,
        ops: Int,
        copies: *mut u32,
        note: unsafe extern "C-unwind" fn(u64, u64, i32),
        barrier: unsafe extern "C-unwind" fn(),
        dirty: unsafe extern "C-unwind" fn(),
    }

    const _: () = assert!(size_of::<Copies>() == 224);

    unsafe extern "C" {
        static feo_m1_blits: Copies;
        fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
        fn nvn_sparse_backing_address_hits(
            lo: u64,
            len: u64,
            test: unsafe extern "C" fn(u64, u64) -> i32,
        ) -> i32;
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m1_drw_note(lo: u64, len: u64) {
        unsafe {
            let c = &feo_m1_blits;
            if *c.sub != *c.serial || *c.over != 0 {
                return;
            }
            let hi = lo.wrapping_add(len);
            if hi <= lo || nvn_sparse_alias(lo, hi) != 0 {
                *c.over = 1;
                return;
            }
            let d = &c.drained;
            let n = d.count();
            for i in (n.saturating_sub(8)..n).rev() {
                let start = d.lo.add(i);
                let end = d.hi.add(i);
                if lo <= *end && *start <= hi {
                    *start = lo.min(*start);
                    *end = hi.max(*end);
                    return;
                }
            }
            if n == DRAINED {
                *c.over = 1;
            } else {
                d.append(lo, hi);
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn drw_drained() {
        unsafe {
            let c = &feo_m1_blits;
            *c.sub = *c.serial;
            *c.other = (*c.epoch).wrapping_sub(*c.tracked);
            *c.drained.len = 0;
            *c.over = 0;
            *c.generation = (*c.generation).wrapping_add(1);
            (c.dirty)();
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn drw_valid() -> i32 {
        unsafe {
            let c = &feo_m1_blits;
            (*c.sub == *c.serial && *c.over == 0 && (*c.epoch).wrapping_sub(*c.tracked) == *c.other)
                as i32
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn drw_hits(lo: u64, len: u64) -> i32 {
        unsafe { feo_m1_blits.drained.hits(lo, lo.wrapping_add(len)) as i32 }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn drw_hits_backing(lo: u64, len: u64) -> i32 {
        unsafe {
            (drw_hits(lo, len) != 0
                || (feo_m1_blits.drained.count() != 0
                    && nvn_sparse_backing_address_hits(lo, len, drw_hits) != 0)) as i32
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn bw_hit(lo: u64, hi: u64) -> i32 {
        unsafe { feo_m1_blits.writes.hits(lo, hi) as i32 }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn br_hit(lo: u64, hi: u64) -> i32 {
        unsafe { feo_m1_blits.reads.hits(lo, hi) as i32 }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn feo_m1_blit_write(lo: u64, hi: u64) {
        unsafe {
            let c = &feo_m1_blits;
            let tracked = lo != 0 && hi > lo;
            if tracked {
                (c.note)(lo, hi - lo, 1);
            }
            *c.epoch = (*c.epoch).wrapping_add(1);
            if tracked {
                feo_m1_drw_note(lo, hi - lo);
                *c.tracked = (*c.tracked).wrapping_add(1);
            }
            // Set before opening the encoder so its first barrier includes aliases.
            *c.alias = 1;
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn feo_m1_blit_order(rlo: u64, rhi: u64, mut lo: u64, mut hi: u64) {
        unsafe {
            let c = &feo_m1_blits;
            *c.alias = 1; // Opening the encoder can end a previous one.
            if nvn_sparse_alias(rlo, rhi) != 0 || nvn_sparse_alias(lo, hi) != 0 {
                lo = 0;
                hi = u64::MAX;
            }
            let reads = rhi > rlo;
            if *c.ops != 0
                && (c.writes.count() == COPIES
                    || c.reads.count() == COPIES
                    || (reads && (c.writes.hits(rlo, rhi) || c.dispatch_writes.hits(rlo, rhi)))
                    || c.writes.hits(lo, hi)
                    || c.reads.hits(lo, hi)
                    || c.dispatch_writes.hits(lo, hi)
                    || c.dispatch_reads.hits(lo, hi))
            {
                (c.barrier)();
            }
            c.writes.append(lo, hi);
            *c.ops += 1;
            *c.copies = (*c.copies).wrapping_add(1);
            if reads {
                c.reads.append(rlo, rhi);
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn feo_m1_blit_texture() {
        unsafe {
            let c = &feo_m1_blits;
            if *c.ops != 0 {
                (c.barrier)();
            }
            *c.writes.len = 0;
            c.writes.append(0, u64::MAX);
            *c.reads.len = 0;
            *c.ops = 1;
        }
    }
}

// A visibility slot or a list of slots is transferred to the submission's
// completion record. No extra retains are needed: the replay owner already
// acquired each buffer when it reserved the slot.
mod completion {
    use super::*;
    use core::ffi::c_char;

    const VISIBILITY: i32 = 3;
    const COPY: i32 = 4;
    const SHADOW: i32 = 5;

    #[repr(C)]
    #[derive(Default)]
    struct Post {
        kind: i32,
        value: *mut u32,
        mode: u32,
        data: u32,
        addr: u64,
        ty: u32,
        visibility: Ptr,
        segment: u32,
        end: u64,
    }

    #[repr(C)]
    struct Slot {
        buffer: Ptr,
        index: u32,
    }

    #[repr(C)]
    struct History {
        generation: u64,
        lo: u64,
        hi: u64,
    }

    #[repr(C)]
    struct Completion {
        records: *mut *mut Post,
        count: *mut usize,
        append: unsafe extern "C" fn(Post),
        slots: *mut *mut Slot,
        nslots: Int,
        current: Int,
        history: *mut History,
        generation: Word,
        lo: Word,
        hi: Word,
        len: Int,
        over: Int,
        backing: unsafe extern "C" fn(u64, u64),
        command: *const Ptr,
    }

    const _: () = {
        assert!(size_of::<Post>() == 64 && core::mem::offset_of!(Post, visibility) == 40);
        assert!(size_of::<Slot>() == 16 && size_of::<Completion>() == 112);
    };

    unsafe extern "C" {
        static feo_m1_completion: Completion;
        fn malloc(bytes: usize) -> Ptr;
        fn dm_log(format: *const c_char, ...);
        fn nvn_shadow_arm(addr: u64, size: u64) -> i32;
        fn feo_hz_extend(records: *mut Post, n: usize, kind: i32, addr: u64, end: u64) -> i32;
        fn feo_hz_coalesce(records: *mut Post, n: usize) -> usize;
        fn feo_hz_copy_note(
            history: *mut History,
            generation: u64,
            addr: u64,
            size: u64,
            lo: Word,
            hi: Word,
            len: Int,
            over: Int,
        );
        fn feo_hz_copy_hits(history: *const History, addr: u64, size: u64) -> i32;
        fn nvn_sparse_pool(pool: *const c_void) -> i32;
        fn nvn_sparse_backing_hits(
            pool: *const c_void,
            addr: u64,
            size: u64,
            hits: unsafe extern "C" fn(u64, u64) -> i32,
        ) -> i32;
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn vis_post(mode: u32, addr: u64) {
        unsafe {
            let c = &feo_m1_completion;
            let mut op = Post {
                kind: VISIBILITY,
                mode,
                addr,
                ..Post::default()
            };
            let n = *c.nslots;
            if n == 1 {
                op.data = 1;
                op.visibility = (**c.slots).buffer;
                op.ty = (**c.slots).index;
            } else if n > 1 {
                let bytes = 8 + n as usize * size_of::<Slot>();
                let list = malloc(bytes);
                if list.is_null() {
                    dm_log(
                        c"[dm] [nvn-mtl] FATAL no memory for visibility results (%zu bytes)"
                            .as_ptr(),
                        bytes,
                    );
                    std::process::abort();
                }
                list.cast::<i32>().write(n);
                ptr::copy_nonoverlapping(*c.slots, list.byte_add(8).cast(), n as usize);
                op.visibility = list;
            }
            *c.nslots = 0;
            *c.current = -1;
            (c.append)(op);
        }
    }

    impl Completion {
        unsafe fn append_range(&self, kind: i32, addr: u64, end: u64) {
            unsafe {
                if feo_hz_extend(*self.records, *self.count, kind, addr, end) == 0 {
                    (self.append)(Post {
                        kind,
                        addr,
                        end,
                        ..Post::default()
                    });
                }
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m1_shadow_write(addr: u64, n: u64) {
        unsafe {
            if n != 0 && nvn_shadow_arm(addr, n) != 0 {
                feo_m1_completion.append_range(SHADOW, addr, addr.saturating_add(n));
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn post_shadow_order(a: *const Post, b: *const Post) -> i32 {
        unsafe { (*a).addr.cmp(&(*b).addr) as i32 }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn post_shadow_coalesce() {
        unsafe {
            let c = &feo_m1_completion;
            *c.count = feo_hz_coalesce(*c.records, *c.count);
        }
    }

    #[unsafe(no_mangle)]
    pub(super) unsafe extern "C" fn buffer_copy_note(dst: u64, n: u64) {
        if n == 0 {
            return;
        }
        unsafe {
            let c = &feo_m1_completion;
            c.append_range(COPY, dst, dst.wrapping_add(n));
            (c.backing)(dst, n);
            feo_hz_copy_note(c.history, *c.generation, dst, n, c.lo, c.hi, c.len, c.over);
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn b2b_range_dep(lo: u64, n: u64) -> i32 {
        unsafe { feo_hz_copy_hits(feo_m1_completion.history, lo, n) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn b2b_texture_dep(texture: *const u8) -> i32 {
        unsafe {
            let c = &feo_m1_completion;
            if (*c.command).is_null()
                || (*c.history).generation != *c.generation
                || (*c.history).hi == 0
            {
                return 0;
            }
            let addr = texture.add(88).cast::<u64>().read();
            let n = texture.add(48).cast::<u64>().read();
            if addr == 0 || n == 0 {
                return 0;
            }
            let pool = texture.add(96).cast::<Ptr>().read();
            if nvn_sparse_pool(pool) != 0 {
                nvn_sparse_backing_hits(pool, addr, n, b2b_range_dep)
            } else {
                b2b_range_dep(addr, n)
            }
        }
    }
}

// Draw copies retain the resolved objects until the pass ends. An immediate
// copy only borrows them. Do not hold a Rust slice across blit_buf: its
// encoder transition can land earlier deferred work and reenter replay.
mod transfer {
    use super::*;
    use core::{ffi::c_char, sync::atomic::AtomicBool};

    #[repr(C)]
    #[derive(Default)]
    struct Copy {
        src: u64,
        dst: u64,
        size: u64,
        from_offset: u64,
        to_offset: u64,
        from: Ptr,
        to: Ptr,
    }

    type Defer = unsafe extern "C-unwind" fn(u64, u64, u64) -> i32;

    #[repr(C)]
    struct Transfers {
        queue: *mut Copy,
        len: Int,
        generation: Word,
        writes: Word,
        indirect: Word,
        hazard: unsafe extern "C-unwind" fn(u64, u64, u32),
        open: unsafe extern "C" fn() -> i32,
        draw: Defer,
        uniform: Defer,
        conditional: unsafe extern "C" fn(u64, u64, u64),
        pending: unsafe extern "C" fn(u64, u64, i32) -> i32,
        pool_gen: unsafe extern "C" fn() -> u64,
    }

    const _: () = {
        assert!(size_of::<Copy>() == 56 && core::mem::offset_of!(Copy, from) == 40);
        assert!(size_of::<Transfers>() == 96);
    };

    unsafe extern "C" {
        static feo_m1_transfers: Transfers;
        fn mtl_addr(addr: u64, n: u64, buf: *mut Ptr, offset: Word) -> i32;
        fn nvn_vpool_note(addr: u64, out: *mut c_char, n: usize);
        fn nvn_buffer_write_ranges(addr: u64, n: u64, note: unsafe extern "C" fn(u64, u64));
        fn objc_storeStrong(slot: *mut Ptr, object: Ptr);
        fn dm_log(format: *const c_char, ...);
    }

    unsafe extern "C-unwind" {
        fn feo_m1_draw_blit(copy: *const Copy, mark: i32);
        fn feo_m1_end_draw_blits();
    }

    #[cold]
    unsafe fn missing(src: u64, dst: u64, size: u64) -> ! {
        unsafe {
            let mut sn = [0; 256];
            let mut dn = [0; 256];
            nvn_vpool_note(src, sn.as_mut_ptr(), sn.len());
            nvn_vpool_note(dst, dn.as_mut_ptr(), dn.len());
            dm_log(c"[dm] [nvn-mtl] FATAL buffer copy address is in no memory pool src=%#llx%s dst=%#llx%s n=%#llx".as_ptr(),
                src,sn.as_ptr(),dst,dn.as_ptr(),size);
            std::process::abort()
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn draw_copy_flush() {
        unsafe {
            let t = &feo_m1_transfers;
            let count = *t.len;
            *t.len = 0;
            for i in 0..count as usize {
                let c = t.queue.add(i);
                feo_m1_draw_blit(c, 0);
                objc_storeStrong(&raw mut (*c).from, ptr::null_mut());
                objc_storeStrong(&raw mut (*c).to, ptr::null_mut());
                c.write(Copy::default());
            }
            feo_m1_end_draw_blits();
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn sub_copy(src: u64, dst: u64, size: u64, replay: i32) {
        if size == 0 {
            return;
        }
        unsafe {
            let t = &feo_m1_transfers;
            (t.hazard)(src, size, 3);
            (t.hazard)(dst, size, 3);
            let forward = replay != 0 && (t.open)() != 0 && (t.draw)(src, dst, size) != 0;
            if !forward && replay != 0 && (t.open)() != 0 && (t.uniform)(src, dst, size) != 0 {
                return;
            }
            (t.conditional)(src, dst, size);
            (t.pending)(dst, size, 2);
            *t.indirect = (*t.indirect).wrapping_add(1);
            let generation = if forward { (t.pool_gen)() } else { 0 };
            let mut c = Copy {
                src,
                dst,
                size,
                ..Copy::default()
            };
            if mtl_addr(src, size, &mut c.from, &mut c.from_offset) == 0
                || mtl_addr(dst, size, &mut c.to, &mut c.to_offset) == 0
            {
                missing(src, dst, size);
            }
            static WARNED: AtomicBool = AtomicBool::new(false);
            if src != dst
                && src < dst.wrapping_add(size)
                && dst < src.wrapping_add(size)
                && !WARNED.swap(true, Ordering::Relaxed)
            {
                dm_log(c"[dm] [nvn-mtl] [RED] buffer copy with overlapping source and destination (src %#llx dst %#llx, %llu bytes): the result is undefined".as_ptr(),
                    src,dst,size);
            }
            if forward
                && generation == (t.pool_gen)()
                && (*t.len == 0 || generation == *t.generation)
            {
                *t.generation = generation;
                let slot = t.queue.add(*t.len as usize);
                // draw_copy_defer has checked the queue limit and the slot
                // was cleared by the preceding drain.
                let (from, to) = (c.from, c.to);
                c.from = ptr::null_mut();
                c.to = ptr::null_mut();
                slot.write(c);
                objc_storeStrong(&raw mut (*slot).from, from);
                objc_storeStrong(&raw mut (*slot).to, to);
                *t.len += 1;
                *t.writes = (*t.writes).wrapping_add(1);
                nvn_buffer_write_ranges(dst, size, super::completion::buffer_copy_note);
            } else {
                feo_m1_draw_blit(&c, (src != dst) as i32);
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C-unwind" fn mtl_sub_copy(src: u64, dst: u64, size: u64) {
        unsafe { sub_copy(src, dst, size, 0) }
    }

    #[repr(C)]
    struct Update {
        lo: u64,
        hi: u64,
        physical: [u64; 2],
        gpu: u64,
        offset: usize,
        buffer: Ptr,
    }

    #[repr(C)]
    struct Uniforms {
        updates: *const Update,
        count: Int,
        copies: Int,
        version: Word,
        reads: Word,
        handles: Word,
        counter: *mut u32,
    }

    const _: () = assert!(size_of::<Update>() == 56 && size_of::<Uniforms>() == 56);

    unsafe extern "C" {
        static feo_m1_uniforms: Uniforms;
        fn feo_m1_encode_copy(dst: u64, n: u64, buffer: Ptr, offset: u64, src: Ptr, start: usize);
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m1_flush_updates() {
        unsafe {
            let u = &feo_m1_uniforms;
            super::deferred::ubd_pf_reset();
            let n = *u.count;
            *u.count = 0;
            *u.copies = 0;
            *u.version = (*u.version).wrapping_add(1);
            *u.reads = (*u.reads).wrapping_add(1);
            *u.handles = (*u.handles).wrapping_add(1);
            for i in 0..n as usize {
                let entry = u.updates.add(i);
                let lo = (*entry).lo;
                let len = (*entry).hi.wrapping_sub(lo);
                let mut buffer = ptr::null_mut();
                let mut offset = 0;
                if mtl_addr(lo, len, &mut buffer, &mut offset) != 0 {
                    feo_m1_encode_copy(lo, len, buffer, offset, (*entry).buffer, (*entry).offset);
                    *u.counter = (*u.counter).wrapping_add(1);
                }
            }
        }
    }
}

// These controls are sampled once, like the renderer's other replay options.
// Keep atoi semantics for numeric settings and the exact "0" off switch for
// booleans. OnceLock also avoids a data race between flattening and replay.
mod options {
    use core::ffi::{CStr, c_char};
    use std::sync::OnceLock;

    unsafe extern "C" {
        fn getenv(name: *const c_char) -> *mut c_char;
        fn atoi(s: *const c_char) -> i32;
        fn dm_log(format: *const c_char, ...);
    }

    fn numeric(name: &CStr, default: i32) -> i32 {
        unsafe {
            let e = getenv(name.as_ptr());
            if e.is_null() { default } else { atoi(e) }
        }
    }

    fn switch(name: &CStr, reason: &CStr) -> i32 {
        unsafe {
            let e = getenv(name.as_ptr());
            if !e.is_null() && CStr::from_ptr(e) == c"0" {
                dm_log(
                    c"[dm] [nvn-mtl] %s=0: %s".as_ptr(),
                    name.as_ptr(),
                    reason.as_ptr(),
                );
                0
            } else {
                1
            }
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn ubd_on() -> i32 {
        static ON: OnceLock<i32> = OnceLock::new();
        *ON.get_or_init(|| {
            switch(
                c"DM_NVN_UB_DEFER",
                c"uniform updates inside a pass end the pass as before",
            )
        })
    }

    #[unsafe(no_mangle)]
    extern "C" fn ubd_lazy() -> i32 {
        static LIMIT: OnceLock<i32> = OnceLock::new();
        *LIMIT.get_or_init(|| numeric(c"DM_NVN_UB_LAZY", 160).max(0))
    }

    #[unsafe(no_mangle)]
    pub(super) extern "C" fn ub_partial_on() -> i32 {
        static ON: OnceLock<i32> = OnceLock::new();
        *ON.get_or_init(||switch(c"DM_NVN_UB_PARTIAL",c"a binding the deferred uniform updates cover only in part ends the pass as before"))
    }

    #[unsafe(no_mangle)]
    extern "C" fn mtl_ub_snap_mode() -> i32 {
        static MODE: OnceLock<i32> = OnceLock::new();
        *MODE.get_or_init(|| {
            let mode=numeric(c"DM_NVN_UB_SNAP",2).clamp(0,2);
            if mode!=2 {
                let why=if mode==0 {
                    c"uniform ranges are read from memory when the GPU runs the draw"
                } else {
                    c"uniform ranges the CPU wrote are copied from memory when their draw is encoded, not when the game submitted"
                };
                unsafe {dm_log(c"[dm] [nvn-mtl] DM_NVN_UB_SNAP=%d: %s".as_ptr(),mode,why.as_ptr());}
            }
            mode
        })
    }

    #[unsafe(no_mangle)]
    extern "C" fn mtl_b2t_snap_on() -> i32 {
        static ON: OnceLock<i32> = OnceLock::new();
        *ON.get_or_init(|| {
            switch(
                c"DM_NVN_B2T_SNAP",
                c"buffer-to-texture copies read live pool memory at replay time",
            )
        })
    }

    #[unsafe(no_mangle)]
    extern "C" fn mtl_sb_snap_on() -> i32 {
        static ON: OnceLock<i32> = OnceLock::new();
        *ON.get_or_init(|| {
            switch(
                c"DM_NVN_SB_SNAP",
                c"compute storage buffers are read from live pool memory at replay time",
            )
        })
    }
}
