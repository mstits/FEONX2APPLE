// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Storage ownership and partial texture writes for NVN. The renderer calls
//! this from both record and submit threads. Keep the owner -> CPU -> range
//! lock order. Never release a texture or flush a package under these locks.
use crate::{
    layout::{TexDesc, TexLayout, nvn_tex_layout, nvn_tex_level_gobs},
    metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put},
    texture::Grid,
};
use core::{
    ffi::c_void,
    mem::offset_of,
    ptr,
    sync::atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
};

use core::cell::UnsafeCell;

#[repr(transparent)]
struct Shared<T>(UnsafeCell<T>);
// SAFETY: each table has a renderer lock. KEPT is submit-thread only.
unsafe impl<T> Sync for Shared<T> {}

type Id = *mut c_void;
type Arg = *const c_void;
const CPU_NO_ACCESS: u32 = 1;
const VIRTUAL: u32 = 0x200;
const DISPLAY_VIDEO: i32 = 3;
const IMAGE: i32 = 4;
const COMPRESSIBLE: i32 = 8;
const LINEAR: i32 = 0x50;
const SPARSE: i32 = 0x20;
const VOLUME: i32 = 2;
const BUFFER: i32 = 10;

#[repr(C, packed)]
struct Pool {
    magic: u32,
    flags: u32,
    mem: usize,
    size: usize,
}

// Read only immutable fields, including in command records that contain
// unaligned texture copies. A release may have only the original pool key.
#[repr(C, packed)]
struct Texture {
    magic: u32,
    d: TexDesc,
    has_layout: u8,
    mode: u8,
    swizzle: u16,
    layout: TexLayout,
    mem: usize,
    pool: *const Pool,
    offset: isize,
    package: [u8; 8],
    serial: u64,
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, has_layout) == 44);
    assert!(offset_of!(Texture, layout) == 48 && offset_of!(Texture, mem) == 88);
    assert!(offset_of!(Texture, pool) == 96 && offset_of!(Texture, serial) == 120);
    assert!(offset_of!(Pool, flags) == 4 && offset_of!(Pool, size) == 16);
};

unsafe extern "C" {
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_span(a: usize, n: usize) -> Arg;
    fn nvn_dirty_protect(a: usize, n: usize);
    fn nvn_dirty_since_cached(span: *mut Arg, a: usize, n: usize, stamp: u64) -> i32;
    fn nvn_sparse_pool(pool: Arg) -> i32;
    fn getpagesize() -> i32;
    fn free(p: Id);
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn os_unfair_lock_lock(m: *mut u32);
    fn os_unfair_lock_unlock(m: *mut u32);
    static mut g_smu: u32;
    static mut g_cpu_tex_mu: u32;
    static mut g_gws_mu: c_void;
    fn own_tex_live_locked(serial: u64) -> i32;
    fn own_note(serial: u64);
    fn own_epoch();
    fn mtl_tex_gpu_owned(serial: u64) -> i32;
    fn feo_surface_wait(t: Arg);
    fn mtl_gpu_write_pending_range(a: u64, size: u64) -> i32;
    fn feo_surface_alias(t: *const Texture) -> i32;
    fn feo_surface_resolved(serial: u64) -> i32;
    fn feo_surface_any(t: *const Texture) -> i32;
    fn feo_surface_log(t: *const Texture, unc: i32);
    fn feo_surface_promote(serial: u64, format: i32);
}

// GPU writes are disjoint half-open spans. Splitting a span preserves the
// dirty stamp on BOTH remnants. Partial pages belong to neighbours too, so
// only whole pages of the overlap can establish that the CPU rewrote it.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Span {
    lo: usize,
    hi: usize,
    stamp: u64,
    seen: u64,
    range: Arg,
    taken: i32,
}

fn pages(lo: usize, hi: usize) -> (usize, usize) {
    let mask = unsafe { getpagesize() } as usize - 1;
    let begin = lo.wrapping_add(mask) & !mask;
    (begin, (hi & !mask).saturating_sub(begin))
}

impl Span {
    fn stamp(&mut self) {
        let (a, n) = pages(self.lo, self.hi);
        self.stamp = unsafe { nvn_dirty_now() };
        self.seen = self.stamp;
        self.range = if n > 0 {
            unsafe { nvn_dirty_span(a, n) }
        } else {
            ptr::null()
        };
        if !self.range.is_null() {
            unsafe { nvn_dirty_protect(a, n) }
        }
    }
    fn owns(&mut self, lo: usize, hi: usize) -> bool {
        let (a, n) = pages(lo.max(self.lo), hi.min(self.hi));
        if n == 0 {
            // A sub-page texture covered entirely by the write still counts.
            return self.lo <= lo && self.hi >= hi;
        }
        self.range.is_null()
            || unsafe { nvn_dirty_since_cached(&mut self.range, a, n, self.stamp) == 0 }
    }
    fn rewrite(&mut self) {
        let now = unsafe { nvn_dirty_now() };
        if self.seen == now {
            return;
        }
        self.seen = now;
        if !self.owns(self.lo, self.hi) {
            self.stamp();
            if self.taken != 0 {
                self.taken = 0;
                NEW_GPU_WRITE.store(true, SeqCst);
            }
        }
    }
}

#[unsafe(no_mangle)]
static g_gws_clear_gen: AtomicU64 = AtomicU64::new(0);
static NEW_GPU_WRITE: AtomicBool = AtomicBool::new(false);
static SPANS: Shared<Vec<Span>> = Shared(UnsafeCell::new(Vec::new()));

fn with_spans<R>(f: impl FnOnce(&mut Vec<Span>) -> R) -> R {
    // g_gws_mu also protects direct calls to gws_set in the NVN fixtures.
    unsafe {
        pthread_mutex_lock(&raw mut g_gws_mu);
        let r = f(&mut *SPANS.0.get());
        pthread_mutex_unlock(&raw mut g_gws_mu);
        r
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_surface_spans(n: *mut usize) -> *const Span {
    unsafe {
        let v = &*SPANS.0.get();
        if !n.is_null() {
            *n = v.len()
        }
        v.as_ptr()
    }
}

fn first(spans: &[Span], lo: usize) -> usize {
    spans.partition_point(|s| s.hi <= lo)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn gws_find(lo: usize) -> usize {
    first(unsafe { &*SPANS.0.get() }, lo)
}

fn end(spans: &[Span], mut i: usize, hi: usize) -> usize {
    while i < spans.len() && spans[i].lo < hi {
        i += 1
    }
    i
}

fn replace(spans: &mut Vec<Span>, i: usize, lo: usize, hi: usize, write: bool) {
    let j = end(spans, i, hi);
    if !write {
        if i == j {
            return;
        }
        g_gws_clear_gen.fetch_add(1, Release);
    }
    let left = (i < j && spans[i].lo < lo).then(|| Span { hi: lo, ..spans[i] });
    let right = (i < j && spans[j - 1].hi > hi).then(|| Span {
        lo: hi,
        ..spans[j - 1]
    });
    let mid = i + usize::from(left.is_some());
    let next = mid + usize::from(write) + usize::from(right.is_some());
    let len = spans.len();
    if next > j {
        spans.resize(len + (next - j), Span::default());
    }
    if j < len && next != j {
        spans.copy_within(j..len, next)
    }
    spans.truncate(len - j + next);
    if let Some(s) = left {
        spans[i] = s;
    }
    if let Some(s) = right {
        spans[next - 1] = s;
    }
    if write {
        spans[mid] = Span {
            lo,
            hi,
            ..Span::default()
        };
        spans[mid].stamp();
        NEW_GPU_WRITE.store(true, SeqCst);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gws_set(lo: usize, hi: usize) {
    let v = unsafe { &mut *SPANS.0.get() };
    let i = first(v, lo);
    replace(v, i, lo, hi, true)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_gpu_written(t: *const Texture) {
    if let Some(t) = unsafe { t.as_ref() }
        && t.tracked()
    {
        let (lo, hi) = (t.mem, t.end());
        with_spans(|v| {
            let i = first(v, lo);
            if i < v.len() && v[i].lo == lo && v[i].hi == hi {
                v[i].rewrite()
            } else {
                replace(v, i, lo, hi, true)
            }
        });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_storage_cpu_written(t: *const Texture) {
    if let Some(t) = unsafe { t.as_ref() }
        && t.tracked()
    {
        gws_drop_range(t.mem, t.end())
    }
}

#[unsafe(no_mangle)]
extern "C" fn gws_drop_range(lo: usize, hi: usize) {
    if hi > lo {
        with_spans(|v| {
            let i = first(v, lo);
            replace(v, i, lo, hi, false)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gws_drop_pool(pool: *const Pool) {
    let p = unsafe { &*pool };
    if p.mem != 0 && p.flags & VIRTUAL == 0 {
        with_spans(|v| {
            let i = first(v, p.mem);
            let j = end(v, i, p.mem.wrapping_add(p.size));
            v.drain(i..j);
        });
    }
}

#[unsafe(no_mangle)]
extern "C" fn gws_owned(lo: usize, hi: usize) -> i32 {
    with_spans(|v| {
        let i = first(v, lo);
        for s in &mut v[i..] {
            if s.lo >= hi {
                break;
            }
            if s.owns(lo, hi) {
                return 1;
            }
        }
        0
    })
}

// Pool and serial indices retain the renderer's probe order, including
// backward shifts when a CPU-visible package is promoted to a GPU texture.
// nvn_teardown.inc can also free live tables with libc at shutdown.
fn allocate<T>(value: T) -> *mut T {
    let p = unsafe { calloc(1, size_of::<T>()).cast::<T>() };
    if p.is_null() {
        std::alloc::handle_alloc_error(std::alloc::Layout::new::<T>())
    }
    unsafe { p.write(value) }
    p
}
#[repr(transparent)]
struct Table(Map);
impl Table {
    const fn empty() -> Self {
        Self(Map {
            keys: ptr::null_mut(),
            vals: ptr::null_mut(),
            klen: 8,
            cap: 0,
            n: 0,
        })
    }
    fn get(&self, key: u64) -> Id {
        unsafe { nvn_hm_get(&self.0, (&raw const key).cast()) }
    }
    fn remove(&mut self, key: u64) -> Id {
        unsafe { nvn_hm_del(&mut self.0, (&raw const key).cast()) }
    }
    fn put(&mut self, key: u64, value: Id) -> Id {
        unsafe { nvn_hm_put(&mut self.0, (&raw const key).cast(), value) }
    }
    fn at(&self, i: u32) -> Id {
        unsafe { self.0.vals.add(i as usize).read() }
    }
}
impl Drop for Table {
    fn drop(&mut self) {
        unsafe {
            free(self.0.keys.cast());
            free(self.0.vals.cast())
        }
    }
}

struct Uncompressed {
    lo: usize,
    hi: usize,
    format: i32,
}
#[repr(C)]
struct CpuPool {
    live: Table,
    retired: Table,
    unc: Table,
}
impl CpuPool {
    fn contains(&self, s: u64) -> bool {
        !self.live.get(s).is_null() || !self.retired.get(s).is_null()
    }
}
impl Drop for CpuPool {
    fn drop(&mut self) {
        for i in 0..self.unc.0.cap {
            let p = self.unc.at(i).cast::<Uncompressed>();
            if !p.is_null() {
                unsafe { free(p.cast()) }
            }
        }
    }
}

#[unsafe(export_name = "g_cpu_pool_bits")]
static POOL_BITS: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
#[unsafe(export_name = "g_cpu_pools")]
static CPU_POOLS: Shared<Table> = Shared(UnsafeCell::new(Table::empty()));
#[unsafe(export_name = "g_cpu_tex_n")]
static LIVE: Shared<u32> = Shared(UnsafeCell::new(0));
fn pool_bit(pool: *const Pool) -> (&'static AtomicU64, u64) {
    let hash = ((pool.addr().max(1) >> 3).wrapping_mul(0x9e37_79b9_7f4a_7c15)) >> 52;
    (&POOL_BITS[hash >> 6], 1u64 << (hash & 63))
}

fn with_cpu<R>(f: impl FnOnce(&mut u32) -> R) -> R {
    unsafe {
        os_unfair_lock_lock(&raw mut g_cpu_tex_mu);
        let r = f(&mut *LIVE.0.get());
        os_unfair_lock_unlock(&raw mut g_cpu_tex_mu);
        r
    }
}

// g_cpu_tex_mu held. Do not dereference the key, which can outlive the pool.
#[unsafe(no_mangle)]
unsafe extern "C" fn cpu_pool_get(pool: *const Pool, make: i32) -> *mut CpuPool {
    let pools = unsafe { &mut *CPU_POOLS.0.get() };
    let key = pool.addr().max(1) as u64;
    let cp = pools.get(key).cast::<CpuPool>();
    if !cp.is_null() || make == 0 {
        return cp;
    }
    let cp = allocate(CpuPool {
        live: Table::empty(),
        retired: Table::empty(),
        unc: Table::empty(),
    });
    pools.put(key, cp.cast());
    let (word, bit) = pool_bit(pool);
    word.fetch_or(bit, Release);
    cp
}

#[unsafe(no_mangle)]
extern "C" fn cpu_tex_drop_pool(pool: Arg) {
    if pool.is_null() {
        return;
    }
    with_cpu(|live| unsafe {
        let cp = (&mut *CPU_POOLS.0.get())
            .remove(pool.addr() as u64)
            .cast::<CpuPool>();
        if !cp.is_null() {
            *live -= (*cp).live.0.n;
            ptr::drop_in_place(cp);
            free(cp.cast());
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn mtl_cpu_tex_count() -> u32 {
    with_cpu(|n| *n)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_cpu_written(t: *const Texture) {
    let t = unsafe { &*t };
    let s = t.serial;
    if s == 0 {
        return;
    }
    // Serialize with Finalize. A poll of a previously recorded texture can
    // first classify it after its owner has already been retired.
    unsafe { os_unfair_lock_lock(&raw mut g_smu) };
    with_cpu(|count| unsafe {
        let live = own_tex_live_locked(s) != 0;
        if live || (!t.pool.is_null() && t.mem != 0) {
            let cp = &mut *cpu_pool_get(t.pool, 1);
            if !cp.contains(s) {
                let table = if live {
                    *count += 1;
                    &mut cp.live
                } else {
                    &mut cp.retired
                };
                table.put(s, t.pool.addr().max(1) as Id);
                own_note(s);
                feo_surface_log(t, -1);
            }
        }
    });
    unsafe { os_unfair_lock_unlock(&raw mut g_smu) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_surface_retire(t: *const Texture) {
    let t = unsafe { &*t };
    with_cpu(|live| unsafe {
        if let Some(cp) = cpu_pool_get(t.pool, 0).as_mut() {
            let pool = cp.live.remove(t.serial);
            if !pool.is_null() {
                *live -= 1;
                if !t.pool.is_null() && t.mem != 0 {
                    cp.retired.put(t.serial, pool);
                }
            }
        }
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_cpu_written(t: *const Texture) -> i32 {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return 0;
    };
    let (word, bit) = pool_bit(t.pool);
    if t.serial == 0 || word.load(Acquire) & bit == 0 {
        return 0;
    }
    with_cpu(|_| unsafe {
        cpu_pool_get(t.pool, 0)
            .as_ref()
            .is_some_and(|cp| cp.contains(t.serial)) as i32
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cpu_unc_take(t: *const Texture) {
    let t = unsafe { &*t };
    let (lo, hi) = (t.mem, t.end());
    let u = allocate(Uncompressed {
        lo,
        hi,
        format: t.d.format,
    });
    with_cpu(|_| unsafe {
        let cp = &mut *cpu_pool_get(t.pool, 1);
        let old = cp.unc.put(t.serial, u.cast());
        if !old.is_null() {
            free(old)
        }
    });
    with_spans(|v| {
        let i = first(v, lo);
        for s in &mut v[i..] {
            if s.lo >= hi {
                break;
            }
            s.taken = 1;
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn feo_surface_collect() -> u32 {
    if !NEW_GPU_WRITE.load(Relaxed) || !NEW_GPU_WRITE.swap(false, SeqCst) {
        return 0;
    }
    let mut items = Vec::new();
    with_cpu(|live| unsafe {
        let pools = &*CPU_POOLS.0.get();
        for p in 0..pools.0.cap {
            let Some(cp) = pools.at(p).cast::<CpuPool>().as_mut() else {
                continue;
            };
            if cp.unc.0.n == 0 {
                continue;
            }
            let mut i = 0;
            while i < cp.unc.0.cap {
                let u = cp.unc.at(i).cast::<Uncompressed>();
                if u.is_null() || gws_owned((*u).lo, (*u).hi) == 0 {
                    i += 1;
                    continue;
                }
                let s = cp.unc.0.keys.cast::<u64>().add(i as usize).read_unaligned();
                items.push((s, (*u).format));
                cp.unc.remove(s);
                if !cp.live.remove(s).is_null() {
                    *live -= 1
                }
                cp.retired.remove(s);
                free(u.cast());
                // Deletion can move the next matching entry into this slot.
            }
        }
    });
    let n = items.len();
    for (serial, format) in items {
        unsafe {
            feo_surface_promote(serial, format);
            own_note(serial)
        }
    }
    n as u32
}

impl Texture {
    fn end(&self) -> usize {
        self.mem.wrapping_add(self.layout.size as usize)
    }
    fn cpu_visible(&self) -> bool {
        !self.pool.is_null() && unsafe { (*self.pool).flags & (CPU_NO_ACCESS | VIRTUAL) == 0 }
    }
    fn tracked(&self) -> bool {
        self.mem != 0 && self.layout.size != 0 && self.cpu_visible()
    }
    fn compressed(&self) -> bool {
        matches!(self.d.format,0x41..=0x50|0x79..=0x94)
    }
    fn depth(&self) -> bool {
        matches!(self.d.format, 0x31..=0x36)
    }
    fn unc(&self) -> bool {
        !self.compressed() && self.d.target != VOLUME
    }
    fn gpu_only(&self) -> bool {
        self.depth() || self.d.flags & DISPLAY_VIDEO != 0
    }
    fn linear_store(&self) -> bool {
        self.d.flags & LINEAR != 0 && self.d.flags & (0x40 | IMAGE) != 0
    }
    fn backing_allowed(&self) -> bool {
        self.d.target != BUFFER
            && self.d.flags & (COMPRESSIBLE | LINEAR) == 0
            && (self.d.flags & IMAGE == 0 || self.compressed())
    }
    fn storage_ok(&self, unc: bool) -> bool {
        self.mem != 0
            && self.has_layout == 0
            && self.d.samples <= 1
            && self.backing_allowed()
            && (if unc {
                !self.gpu_only()
            } else {
                self.d.flags & SPARSE == 0
            })
            && self.cpu_visible()
    }
    fn gpu_written(&self) -> bool {
        gws_owned(self.mem, self.end()) != 0
    }
    fn uses_backing(&self) -> bool {
        if self.mem == 0 {
            return false;
        }
        if self.has_layout != 0 || unsafe { tex_cpu_written(self) } != 0 {
            return true;
        }
        if self.pool.is_null() || !self.backing_allowed() {
            return false;
        }
        let flags = unsafe { (*self.pool).flags };
        if flags & VIRTUAL != 0 {
            return unsafe { nvn_sparse_pool(self.pool.cast()) != 0 };
        }
        self.d.flags & SPARSE != 0
            && flags & CPU_NO_ACCESS == 0
            && self.d.samples <= 1
            && self.d.target != 3
            && self.compressed()
    }
    // A CPU flush is already synchronized. A poll of apparently empty memory
    // can instead defer the decision until a pending GPU write completes.
    unsafe fn rewrite(&self, check_gpu: bool) -> i32 {
        const UPLOADED: i32 = 0;
        const GPU: i32 = 1;
        const GPU_NOW: i32 = 2;
        const ZERO: i32 = 3;
        const PENDING: i32 = 4;
        let unc = self.unc();
        let allowed = self.storage_ok(unc);
        if !allowed && ((unc && self.gpu_only()) || unsafe { mtl_tex_gpu_owned(self.serial) } != 0)
        {
            return GPU;
        }
        if (!allowed || unc) && self.gpu_written() {
            return GPU_NOW;
        }
        if unsafe { feo_surface_resolved(self.serial) == 0 && feo_surface_any(self) == 0 } {
            if check_gpu
                && unsafe { mtl_gpu_write_pending_range(self.mem as u64, self.layout.size) } != 0
            {
                return PENDING;
            }
            return ZERO;
        }
        unsafe { mtl_tex_cpu_written(self) };
        if unc || (!allowed && !self.compressed()) {
            unsafe { cpu_unc_take(self) }
        }
        UPLOADED
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_cpu_content(t: *const Texture) -> i32 {
    let t = unsafe { &*t };
    let unc = t.unc();
    if !t.storage_ok(unc) || ((unc || unsafe { feo_surface_alias(t) } != 0) && t.gpu_written()) {
        return 0;
    }
    unsafe {
        feo_surface_wait(ptr::from_ref(t).cast());
        if feo_surface_any(t) == 0 {
            return 0;
        }
        if unc {
            cpu_unc_take(t)
        }
        feo_surface_log(t, unc as i32)
    }
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_cpu_rewritten(t: *const Texture) -> i32 {
    unsafe { (*t).rewrite(true) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_cpu_flushed(t: *const Texture) -> i32 {
    unsafe { (*t).rewrite(false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_storage_ok(t: *const Texture, unc: i32) -> i32 {
    unsafe { (*t).storage_ok(unc != 0) as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_from_storage(t: *const Texture) -> i32 {
    unsafe { (*t).uses_backing() as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_unc(t: *const Texture) -> i32 {
    unsafe { (*t).unc() as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_storage_readable(t: *const Texture) -> i32 {
    let t = unsafe { &*t };
    (t.mem != 0
        && t.d.samples <= 1
        && !matches!(t.d.target, 5 | 6 | BUFFER)
        && t.d.flags & LINEAR == 0) as i32
}
#[unsafe(no_mangle)]
unsafe extern "C" fn linear_gpu_may_write(t: *const Texture) -> i32 {
    unsafe { (*t).linear_store() as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn linear_storage_ok(t: *const Texture) -> i32 {
    let t = unsafe { &*t };
    (t.d.flags & LINEAR != 0
        && t.mem != 0
        && (!t.linear_store() || (t.cpu_visible() && !t.gpu_written()))) as i32
}

// A multisample image may share storage with its doubled single-sample
// counterpart. The renderer still probes physical layout on each GPU.
fn pair_candidate(d: TexDesc) -> bool {
    d.flags & (DISPLAY_VIDEO | LINEAR | SPARSE) == 0
        && d.depth == 1
        && d.levels == 1
        && d.stride == 0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pair_shape(t: *const Texture) -> i32 {
    let t = unsafe { &*t };
    let Some(pool) = (unsafe { t.pool.as_ref() }) else {
        return 0;
    };
    (pool.mem != 0
        && pool.flags & CPU_NO_ACCESS != 0
        && unsafe { nvn_sparse_pool(t.pool.cast()) } == 0
        && t.has_layout == 0
        && pair_candidate(t.d)
        && !t.depth()
        && !t.compressed()
        && ((t.d.target == 1 && t.d.samples <= 1) || (t.d.target == 5 && t.d.samples == 4)))
        as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pair_of(a: *const TexDesc, b: *const TexDesc) -> i32 {
    let (a, b) = unsafe { (a.read_unaligned(), b.read_unaligned()) };
    if a.format != b.format || (a.samples > 1) == (b.samples > 1) || !pair_candidate(b) {
        return 0;
    }
    let (multi, single) = if a.samples > 1 { (a, b) } else { (b, a) };
    if multi.target != 5
        || multi.samples != 4
        || single.target != 1
        || single.width != multi.width.wrapping_mul(2)
        || single.height != multi.height.wrapping_mul(2)
    {
        return 0;
    }
    let mut la = TexLayout::default();
    let mut lb = TexLayout::default();
    unsafe {
        nvn_tex_layout(&a, &mut la);
        nvn_tex_layout(&b, &mut lb)
    }
    (la.size != 0 && la.size == lb.size) as i32
}

// A decoder publishes a staging slot only after copying the whole frame.
// Slot references stay with the driver. The mutex protects index changes,
// retirements, alias notes and the decision to recycle an idle slot.
#[repr(C)]
#[derive(Default)]
struct Movie {
    mem: usize,
    size: u64,
    owner: u64,
    generation: u64,
    uploaded: u64,
    uploaded_serial: u64,
    last_write: u64,
    width: u32,
    height: u32,
    format: u32,
    bpb: u32,
    retired: i32,
    overflow: i32,
    aliases: i32,
    serials: [u64; 8],
    slots: [Id; 6],
    count: i32,
    latest: Id,
}
#[repr(C)]
#[derive(Default)]
struct Notes {
    serials: [u64; 9],
    count: i32,
    epoch: i32,
}

const _: () = {
    assert!(offset_of!(Movie, serials) == 88 && offset_of!(Movie, slots) == 152);
    assert!(offset_of!(Movie, latest) == 208 && size_of::<Movie>() == 216);
    assert!(size_of::<Notes>() == 80);
};

unsafe extern "C" {
    static mut g_movie_mu: c_void;
    fn feo_movie_compat(a: u32, b: u32) -> i32;
    fn movie_free_detached(m: *mut Movie);
    fn feo_movie_idle(slot: Id) -> i32;
    fn calloc(n: usize, bytes: usize) -> *mut u8;
}

#[unsafe(export_name = "g_movie_pools")]
static MOVIES: Shared<Table> = Shared(UnsafeCell::new(Table::empty()));
#[unsafe(no_mangle)]
static g_movie_live_n: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

// Only the submit thread accesses the deferred note list. Overflow requires
// a full descriptor epoch change at the next submission.
#[unsafe(export_name = "g_movie_kept")]
static KEPT: Shared<[u64; 8]> = Shared(UnsafeCell::new([0; 8]));
#[unsafe(no_mangle)]
static mut g_nmovie_kept: i32 = 0;
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_kept_add(serial: u64) {
    unsafe {
        let n = g_nmovie_kept;
        if n < 0 || serial == 0 {
            return;
        }
        let list = &mut *KEPT.0.get();
        if list[..n as usize].contains(&serial) {
            return;
        }
        if let Some(slot) = list.get_mut(n as usize) {
            *slot = serial;
            g_nmovie_kept = n + 1
        } else {
            g_nmovie_kept = -1
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_kept_flush() {
    unsafe {
        if g_nmovie_kept < 0 {
            own_epoch()
        } else {
            for i in 0..g_nmovie_kept {
                own_note((*KEPT.0.get())[i as usize])
            }
        }
        g_nmovie_kept = 0;
    }
}

impl Movie {
    fn matches(&self, t: &Texture) -> bool {
        self.generation != 0
            && self.size == t.layout.size
            && self.width == t.d.width
            && self.height == t.d.height
            && t.d.target == 1
            && t.d.samples <= 1
            && (self.owner == t.serial
                || (self.retired == 0
                    && unsafe { feo_movie_compat(t.d.format as u32, self.format) } != 0))
    }
    fn remember(&mut self, serial: u64) {
        let n = self.aliases as usize;
        if serial == self.owner || self.overflow != 0 || self.serials[..n].contains(&serial) {
            return;
        }
        if let Some(slot) = self.serials.get_mut(n) {
            *slot = serial;
            self.aliases += 1
        } else {
            self.overflow = 1
        }
    }
    fn notes(&self) -> Notes {
        let mut notes = Notes {
            epoch: self.overflow,
            ..Notes::default()
        };
        let begin = usize::from(self.owner != 0);
        notes.serials[0] = self.owner;
        let end = begin + self.aliases as usize;
        notes.serials[begin..end].copy_from_slice(&self.serials[..self.aliases as usize]);
        notes.count = end as i32;
        notes
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn movie_match_locked(m: *const Movie, t: *const Texture) -> i32 {
    unsafe { m.as_ref().is_some_and(|m| m.matches(&*t)) as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_notes_take_locked(m: *const Movie) -> Notes {
    unsafe { m.as_ref() }.map_or_else(Notes::default, Movie::notes)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_notes_emit(notes: *const Notes) {
    unsafe {
        let notes = &*notes;
        if notes.epoch != 0 {
            own_epoch()
        } else {
            for &s in &notes.serials[..notes.count as usize] {
                own_note(s)
            }
        }
    }
}

unsafe fn movie_pool(pool: *const Pool, create: bool) -> *mut Table {
    let pools = unsafe { &mut *MOVIES.0.get() };
    let key = pool.addr().max(1) as u64;
    let mut p = pools.get(key).cast::<Table>();
    if p.is_null() && create {
        p = allocate(Table::empty());
        pools.put(key, p.cast());
    }
    p
}
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_lookup_locked(t: *const Texture) -> *mut Movie {
    unsafe {
        if let Some(t) = t.as_ref()
            && t.mem != 0
            && let Some(pm) = movie_pool(t.pool, false).as_ref()
        {
            return pm.get(t.mem as u64).cast();
        }
    }
    ptr::null_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_movie_prepare(
    t: *const Texture,
    bpb: u32,
    old: *mut *mut Movie,
) -> *mut Movie {
    unsafe {
        let t = &*t;
        let pm = &mut *movie_pool(t.pool, true);
        let key = t.mem as u64;
        if let Some(m) = pm.get(key).cast::<Movie>().as_mut() {
            if m.width == t.d.width
                && m.height == t.d.height
                && m.format == t.d.format as u32
                && m.size == t.layout.size
            {
                if m.retired != 0 || m.owner != t.serial {
                    m.owner = t.serial;
                    m.retired = 0;
                    m.aliases = 0;
                    m.overflow = 0;
                }
                return m;
            }
            *old = pm.remove(key).cast();
            g_movie_live_n.fetch_sub(1, Relaxed);
        }
        // Detached entries are released with free() after ARC drops their slots.
        let m = calloc(1, size_of::<Movie>()).cast::<Movie>();
        if m.is_null() {
            return m;
        }
        m.write(Movie {
            mem: t.mem,
            size: t.layout.size,
            owner: t.serial,
            width: t.d.width,
            height: t.d.height,
            format: t.d.format as u32,
            bpb,
            ..Movie::default()
        });
        pm.put(key, m.cast());
        g_movie_live_n.fetch_add(1, Relaxed);
        m
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_movie_snapshot(
    t: *const Texture,
    generation: *mut u64,
    owner: *mut u64,
    uploaded: *mut u64,
) -> i32 {
    unsafe {
        let Some(m) = movie_lookup_locked(t).as_mut() else {
            return 0;
        };
        if !m.matches(&*t) {
            return 0;
        }
        *generation = m.generation;
        *owner = m.owner;
        *uploaded = if m.uploaded == m.generation {
            m.uploaded_serial
        } else {
            0
        };
        m.remember((*t).serial);
        1
    }
}

enum Action {
    Reinit,
    Retire,
    Active,
    Drop,
}
unsafe fn movie_action(t: *const Texture, action: Action) -> i32 {
    if g_movie_live_n.load(Relaxed) == 0 || t.is_null() || unsafe { (*t).mem } == 0 {
        return 0;
    }
    let mut drop = ptr::null_mut::<Movie>();
    let mut notes = None;
    let mut matched = false;
    unsafe {
        pthread_mutex_lock(&raw mut g_movie_mu);
        if let Some(m) = movie_lookup_locked(t).as_mut() {
            let t = &*t;
            match action {
                Action::Active => matched = m.matches(t),
                Action::Retire => {
                    if m.owner == t.serial {
                        m.retired = 1
                    }
                }
                Action::Reinit if m.retired == 0 => {}
                Action::Drop | Action::Reinit => {
                    if matches!(action, Action::Drop) {
                        notes = Some(m.notes())
                    }
                    drop = (*movie_pool(t.pool, false)).remove(t.mem as u64).cast();
                    g_movie_live_n.fetch_sub(1, Relaxed);
                }
            }
        }
        pthread_mutex_unlock(&raw mut g_movie_mu);
        if !drop.is_null() {
            movie_free_detached(drop)
        }
        if let Some(notes) = notes {
            movie_notes_emit(&notes)
        }
    }
    matched as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn movie_tex_reinit(t: *const Texture) {
    unsafe {
        movie_action(t, Action::Reinit);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_tex_retire(t: *const Texture) {
    unsafe {
        movie_action(t, Action::Retire);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_movie_active(t: *const Texture) -> i32 {
    unsafe { movie_action(t, Action::Active) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_movie_drop(t: *const Texture) {
    unsafe {
        movie_action(t, Action::Drop);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_tex_drop_pool(pool: Arg) {
    if pool.is_null() || g_movie_live_n.load(Relaxed) == 0 {
        return;
    }
    unsafe {
        pthread_mutex_lock(&raw mut g_movie_mu);
        let pm = (&mut *MOVIES.0.get())
            .remove(pool.addr() as u64)
            .cast::<Table>();
        if !pm.is_null() {
            g_movie_live_n.fetch_sub((*pm).0.n, Relaxed);
        }
        pthread_mutex_unlock(&raw mut g_movie_mu);
        if !pm.is_null() {
            for i in 0..(*pm).0.cap {
                let m = (*pm).at(i);
                if !m.is_null() {
                    movie_free_detached(m.cast())
                }
            }
            ptr::drop_in_place(pm);
            free(pm.cast());
        }
    }
}

// Collect detached references in traversal order. Release outside the lock.
// The latest slot also has a separate retain when it is in the ring.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_movie_trim(now: u64, idle: u64, all: i32, drops: *mut Id) -> i32 {
    let mut n = 0;
    unsafe {
        let pools = &*MOVIES.0.get();
        for p in 0..pools.0.cap {
            let Some(pm) = pools.at(p).cast::<Table>().as_ref() else {
                continue;
            };
            for i in 0..pm.0.cap {
                if n >= 64 {
                    return n as i32;
                }
                let Some(m) = pm.at(i).cast::<Movie>().as_mut() else {
                    continue;
                };
                if all == 0 && now.wrapping_sub(m.last_write) < idle {
                    continue;
                }
                if !m.latest.is_null()
                    && m.uploaded >= m.generation
                    && feo_movie_idle(m.latest) != 0
                {
                    drops.add(n).write(m.latest);
                    n += 1;
                    m.latest = ptr::null_mut();
                }
                let mut w = 0;
                for k in 0..m.count as usize {
                    let slot = m.slots[k];
                    if n < 64 && slot != m.latest && feo_movie_idle(slot) != 0 {
                        drops.add(n).write(slot);
                        n += 1;
                    } else {
                        m.slots[w] = slot;
                        w += 1;
                    }
                }
                m.count = w as i32;
            }
        }
    }
    n as i32
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Region {
    x: i32,
    y: i32,
    z: i32,
    width: i32,
    height: i32,
    depth: i32,
}

unsafe fn copy_rows(dst: *mut u8, src: *const u8, dp: usize, sp: usize, bytes: usize, rows: usize) {
    if bytes == 0 || rows == 0 {
        return;
    }
    unsafe {
        if bytes == dp && dp == sp {
            ptr::copy_nonoverlapping(src, dst, rows * bytes)
        } else {
            for y in 0..rows {
                ptr::copy_nonoverlapping(src.add(y * sp), dst.add(y * dp), bytes)
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_movie_copy(
    dst: *mut u8,
    src: *const u8,
    pitch: usize,
    capacity: usize,
    row: usize,
    bytes: usize,
    height: usize,
    shrink: i32,
) {
    unsafe {
        if shrink != 0 && (bytes != pitch || height * pitch != capacity) {
            dst.write_bytes(0, capacity)
        }
        copy_rows(dst, src, pitch, row, bytes, height);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_movie_read(
    dst: *mut u8,
    src: *const u8,
    pitch: usize,
    capacity: usize,
    row: usize,
    bpb: usize,
    r: *const Region,
) -> i32 {
    let r = unsafe { r.read_unaligned() };
    if r.x < 0 || r.y < 0 || r.width < 0 || r.height < 0 || pitch == 0 {
        return -1;
    }
    let x = r.x as usize * bpb;
    let y = r.y as usize;
    let bytes = r.width as usize * bpb;
    let rows = r.height as usize;
    if x + bytes > pitch || y + rows > capacity / pitch {
        return -1;
    }
    if bytes > 0 && rows > 0 {
        let stride = if row == 0 { bytes } else { row };
        unsafe { copy_rows(dst, src.add(y * pitch + x), stride, pitch, bytes, rows) }
    }
    1
}

#[repr(C)]
struct Plan {
    bytes: usize,
    rows: usize,
    depth: usize,
    align: usize,
    pitch: usize,
    image: usize,
    total: usize,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_wt_kind(t: *const Texture) -> i32 {
    let t = unsafe { &*t };
    let d = t.d;
    (d.flags & LINEAR == 0
        && d.samples <= 1
        && matches!(d.target, 1 | VOLUME | 4 | 8 | 9)
        && crate::formats::rb_packed_shift(d.format) == 0
        && crate::formats::rgb3_comp_bytes(d.format) == 0
        && !t.depth()) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_wt_plan(
    t: *const Texture,
    level: u32,
    r: *const Region,
    bw: i32,
    bh: i32,
    bpb: i32,
    out: *mut Plan,
) -> i32 {
    const MAX: usize = 1 << 20;
    let t = unsafe { &*t };
    let r = unsafe { r.read_unaligned() };
    if unsafe { feo_wt_kind(t) } == 0
        || level >= 32
        || bw <= 0
        || bh <= 0
        || bpb <= 0
        || r.x < 0
        || r.y < 0
        || r.z < 0
        || r.width <= 0
        || r.height <= 0
        || r.depth < 0
    {
        return 0;
    }
    let fits = |at: i32, len: i32, block: i32, side: u32| {
        at % block == 0 && (len % block == 0 || (at as u32 + len as u32) == (side >> level).max(1))
    };
    if !fits(r.x, r.width, bw, t.d.width) || !fits(r.y, r.height, bh, t.d.height) {
        return 0;
    }
    let bpb = bpb as usize;
    let bytes = (r.width as usize).div_ceil(bw as usize) * bpb;
    let rows = (r.height as usize).div_ceil(bh as usize);
    let depth = r.depth.max(1) as usize;
    let (align, pitch) = if bpb.is_power_of_two() {
        (bpb.max(16), bytes.next_multiple_of(16))
    } else {
        (bpb, bytes)
    };
    if pitch > MAX || rows > MAX || depth > MAX {
        return 0;
    }
    let image = pitch * rows;
    let total = image * depth;
    if total > MAX {
        return 0;
    }
    unsafe {
        out.write(Plan {
            bytes,
            rows,
            depth,
            align,
            pitch,
            image,
            total,
        })
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_wt_copy(
    plan: &Plan,
    dst: *mut u8,
    src: *const u8,
    row: usize,
    image: usize,
) {
    for z in 0..plan.depth {
        unsafe {
            copy_rows(
                dst.add(z * plan.image),
                src.add(z * image),
                plan.pitch,
                row,
                plan.bytes,
                plan.rows,
            )
        }
    }
}

unsafe extern "C" {
    fn nvn_deswizzle_geom(
        d: *const TexDesc,
        level: u32,
        layer: u32,
        row: *mut u32,
        rows: *mut u32,
        slices: *mut u32,
        base: *mut u64,
        th: *mut u32,
        td: *mut u32,
        bpb: *mut u32,
    ) -> i32;
    fn CFRetain(value: Arg) -> Arg;
    fn realloc(p: Id, size: usize) -> Id;
}

// The first call validates every slice before the driver acquires a slab.
// The second writes through a writable alias. Grid and edge share the native
// transfer implementation, so the inner copy never recomputes GOB geometry.
#[unsafe(no_mangle)]
unsafe extern "C" fn wt_bl_check_or_write(
    dst: *mut u8,
    capacity: usize,
    t: *const Texture,
    level: u32,
    layer0: u32,
    r: *const Region,
    src: *const u8,
    row: usize,
    image: usize,
    bw: i32,
    bh: i32,
    bpb: i32,
) -> i32 {
    let d = unsafe { (*t).d };
    let r = unsafe { r.read_unaligned() };
    if bw <= 0
        || bh <= 0
        || bpb <= 0
        || r.x < 0
        || r.y < 0
        || r.z < 0
        || r.width <= 0
        || r.height <= 0
        || r.depth < 0
    {
        return -1;
    }
    let x = (r.x / bw) as usize * bpb as usize;
    let y = (r.y / bh) as usize;
    let bytes = (r.width as usize).div_ceil(bw as usize) * bpb as usize;
    let rows = (r.height as usize).div_ceil(bh as usize);
    let depth = r.depth.max(1) as usize;
    let gobs = unsafe { nvn_tex_level_gobs(&d, level) } as usize;
    for z in 0..depth {
        let index = r.z as usize + z;
        let (layer, slice) = if d.target == VOLUME {
            (0, index)
        } else {
            let Some(layer) = layer0.checked_add(index as u32) else {
                return -1;
            };
            (layer, 0)
        };
        let (mut pitch, mut height, mut slices, mut base, mut th, mut td, mut unit) =
            (0, 0, 0, 0, 0, 0, 0);
        if unsafe {
            nvn_deswizzle_geom(
                &d,
                level,
                layer,
                &mut pitch,
                &mut height,
                &mut slices,
                &mut base,
                &mut th,
                &mut td,
                &mut unit,
            )
        } != 0
            || unit != bpb as u32
            || slice >= slices as usize
            || x + bytes > pitch as usize
            || y + rows > height as usize
        {
            return -1;
        }
        let Some(grid) = Grid::new(
            gobs.max(pitch.div_ceil(64) as usize),
            height as usize,
            th,
            td,
            d.gob_order != 0,
        ) else {
            return -1;
        };
        let start = base as usize + grid.slice(slice);
        let last = grid.row(y + rows - 1) + grid.col(x + bytes - 1);
        if start + (last & !511) + 512 > capacity {
            return -1;
        }
        if dst.is_null() {
            continue;
        }
        for j in 0..rows {
            unsafe {
                crate::texture::edge::<false>(
                    grid,
                    dst.add(start + grid.row(y + j)),
                    src.add(z * image + j * row).cast_mut(),
                    x,
                    bytes,
                )
            }
        }
    }
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Patch {
    slab: Arg,
    pkg: Arg,
    offset: usize,
    row: usize,
    image: usize,
    generation: u64,
    own: u64,
    x: u32,
    y: u32,
    z: u32,
    w: u32,
    h: u32,
    d: u32,
    level: u16,
    slice: u16,
    flight: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Bounds {
    tex: Arg,
    level: u16,
    slice: u16,
    x0: u16,
    y0: u16,
    x1: u16,
    y1: u16,
    z0: u16,
    z1: u16,
}

const _: () = {
    assert!(size_of::<Region>() == 24 && size_of::<Plan>() == 56);
    assert!(
        size_of::<Bounds>() == 24 && size_of::<Patch>() == 88 && offset_of!(Patch, flight) == 84
    );
};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_wt_append(
    list: *mut *mut Patch,
    n: *mut usize,
    cap: *mut usize,
    p: &Patch,
    volume: i32,
    layer: u32,
) -> usize {
    let count = if volume != 0 { 1 } else { p.d as usize };
    unsafe {
        if *n + count > *cap {
            let nc = (*n + count).next_power_of_two().max(256);
            let grown = realloc((*list).cast(), nc * size_of::<Patch>()).cast::<Patch>();
            if grown.is_null() {
                return 0;
            }
            *list = grown;
            *cap = nc;
        }
        for z in 0..count {
            let mut entry = *p;
            entry.slab = CFRetain(p.slab);
            entry.pkg = CFRetain(p.pkg);
            if volume == 0 {
                entry.offset += z * p.image;
                entry.slice = layer.wrapping_add(p.z).wrapping_add(z as u32) as u16;
                entry.z = 0;
                entry.d = 1;
            }
            entry.flight = u8::from(z == 0);
            (*list).add(*n + z).write(entry);
        }
        *n += count;
    }
    count
}

// Pull one package's patches in order. Leave other packages and the backing
// allocation in place for the next submission.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_wt_take(
    list: *mut Patch,
    n: *mut usize,
    target: Arg,
    out: *mut *mut Patch,
) -> usize {
    let (mut kept, mut taken) = (0, 0usize);
    unsafe {
        for i in 0..*n {
            let p = list.add(i).read();
            if p.pkg == target {
                if taken == 0 || (taken >= 32 && taken.is_power_of_two()) {
                    let cap = (2 * taken).max(32);
                    let next = realloc((*out).cast(), cap * size_of::<Patch>()).cast::<Patch>();
                    if next.is_null() {
                        return usize::MAX;
                    }
                    *out = next;
                }
                (*out).add(taken).write(p);
                taken += 1;
            } else {
                if kept != i {
                    list.add(kept).write(p)
                }
                kept += 1;
            }
        }
        *n = kept;
    }
    taken
}

// Metal 4 can execute blits concurrently until a 64x64 tile of a given
// subresource is touched twice. A full wave forces the same boundary.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_wt_wave(wave: *mut Bounds, n: *mut i32, p: &Patch, tex: Arg) -> i32 {
    let b = Bounds {
        tex,
        level: p.level,
        slice: p.slice,
        x0: (p.x >> 6) as u16,
        y0: (p.y >> 6) as u16,
        x1: (p.x.wrapping_add(p.w).wrapping_sub(1) >> 6) as u16,
        y1: (p.y.wrapping_add(p.h).wrapping_sub(1) >> 6) as u16,
        z0: p.z as u16,
        z1: p.z.wrapping_add(p.d).wrapping_sub(1) as u16,
    };
    let len = unsafe { *n } as usize;
    let hit = len == 256
        || unsafe { core::slice::from_raw_parts(wave, len) }
            .iter()
            .any(|a| {
                a.tex == b.tex
                    && a.level == b.level
                    && a.slice == b.slice
                    && a.x0 <= b.x1
                    && b.x0 <= a.x1
                    && a.y0 <= b.y1
                    && b.y0 <= a.y1
                    && a.z0 <= b.z1
                    && b.z0 <= a.z1
            });
    let at = if hit { 0 } else { len };
    unsafe {
        wave.add(at).write(b);
        *n = (at + 1) as i32
    }
    hit as i32
}
