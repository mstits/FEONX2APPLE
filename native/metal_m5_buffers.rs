// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Replay-side resource tables. Borrowed buffers belong to the renderer's
//! residency set or the current submission arena. Metal owns strong references.
//! The replay thread serializes arena and descriptor cache updates.

#[path = "metal_more_binding.rs"]
mod more_binding;

use core::{
    ffi::{CStr, c_char, c_void},
    ptr, slice,
    sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering},
};

type Object = *mut c_void;
type Query = unsafe extern "C" fn(u64, u64) -> i32;

unsafe extern "C" {
    fn free(pointer: Object);
    fn realloc(pointer: Object, bytes: usize) -> Object;
}

unsafe fn grow<T>(base: *mut T, count: usize) -> *mut T {
    let p = unsafe { realloc(base.cast(), count * size_of::<T>()) };
    if p.is_null() {
        std::process::abort();
    }
    p.cast()
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Buffer {
    stage: i32,
    reg: i32,
    address: u64,
    size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Binding {
    kind: u8,
    write: u8,
    texture: u8,
    format: u8,
    reg: u16,
    aid: u16,
    offset: u16,
    count: u16,
    other: u16,
    sampler: u8,
    fetch: u8,
    atomic: u8,
    fixed: u16,
    border: u8,
    raw: u8,
    bias: u16,
    length: u8,
    image: u8,
    pair: u8,
}

#[repr(C)]
struct Pool {
    lo: u64,
    hi: u64,
    base: u64,
    buffer: Object,
    gpu: u64,
    key: Object,
    resident: i32,
    born: u64,
    end: u64,
    reach: i32,
    tex_reads: u32,
    other: u32,
    len: u64,
    flags: u32,
    skip: i32,
}

const ENTRIES: usize = 16384;
const HEADER: usize = 12;
const DIRECTORY: usize = ENTRIES * 8 + HEADER;

#[derive(Clone, Copy, Default, PartialEq)]
#[repr(C)]
struct Entry {
    lo: u64,
    hi: u64,
    delta: u64,
    reserved: u32,
    span: u32,
}

#[repr(C)]
struct Range {
    lo: u64,
    hi: u64,
    delta: u64,
    index: u32,
}

#[derive(Default)]
#[repr(C)]
struct Plan {
    base: u64,
    span: u64,
    cells: u32,
    blocks: u32,
    l1_offset: u32,
    l2_offset: u32,
    l1: usize,
    pad: usize,
    l2: usize,
    words: usize,
    valid: i32,
    wide: i32,
}

// Same directory builder used by the public NVN entry points in gmem.rs.
unsafe extern "C" {
    fn nvn_gmem_coalesce(input: *const Range, count: usize, output: *mut Range) -> usize;
    fn nvn_gmem_plan(ranges: *const Range, count: usize, offset: u32, plan: *mut Plan);
    fn nvn_gmem_radix_build(entries: *const u8, n: i32, base: u32, words: *mut usize) -> *mut u32;
    fn nvn_gmem_fill(
        plan: *const Plan,
        ranges: *const Range,
        n: usize,
        zero: u64,
        l2: u64,
        radix: u32,
        header: *mut u32,
        tail: *mut u32,
    );
}

#[repr(C)]
struct Directory {
    pools: *mut Pool,
    order: *const i32,
    count: i32,
    previous_count: i32,
    previous: *const Entry,
    zero: u64,
    buffer: Object,
    wide: *mut AtomicI32,
    meets: Query,
    skip: unsafe extern "C" fn(*const Pool) -> i32,
    materialize: unsafe extern "C" fn(*mut Pool),
    unlock: unsafe extern "C" fn(),
    allocate: unsafe extern "C" fn(Object, usize, *mut u64) -> *mut u32,
    overflow: i32,
    tail: usize,
    radix: usize,
}

const _: () = {
    assert!(size_of::<Pool>() == 104);
    assert!(size_of::<Plan>() == 72 && size_of::<Range>() == 32);
    assert!(size_of::<Entry>() == 32);
    assert!(size_of::<Binding>() == 28 && size_of::<Buffer>() == 24);
};

// Clip overlaps in pool order. No entry crosses a 4 GiB window, and a full
// window becomes two 2 GiB entries so the span fits in the shader's u32.
fn append_pool(entries: &mut Vec<Entry>, pool: &Pool) -> bool {
    let mut lo = pool.lo.max(entries.last().unwrap().hi);
    while lo < pool.hi {
        if entries.len() == ENTRIES {
            return false;
        }
        let boundary = (lo | u64::from(u32::MAX)).saturating_add(1);
        let mut hi = pool.hi.min(boundary);
        if hi - lo > u64::from(u32::MAX) {
            hi = lo + (1 << 31);
        }
        entries.push(Entry {
            lo,
            hi,
            delta: pool.gpu.wrapping_sub(pool.base),
            reserved: 0,
            span: (hi - lo) as u32,
        });
        lo = hi;
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_directory(d: &mut Directory) -> i32 {
    // The caller holds the pool mutex on entry. Materialization may create a
    // buffer but cannot invalidate pool addresses during this walk.
    let mut entries = Vec::with_capacity((d.count as usize + 1).min(ENTRIES));
    entries.push(Entry::default());
    for i in 0..d.count as usize {
        let p = unsafe { d.pools.add(*d.order.add(i) as usize) };
        unsafe {
            if ((*p).reach == 3 && (*p).resident == 0) || (d.meets)((*p).lo, (*p).hi) == 0 {
                continue;
            }
            (*p).skip = i32::from((d.skip)(p) != 0);
            if (*p).skip != 0 || (*p).lo.max(entries.last().unwrap().hi) >= (*p).hi {
                continue;
            }
            if (*p).resident == 0 {
                (d.materialize)(p);
            }
            if !append_pool(&mut entries, &*p) {
                d.overflow += 1;
            }
        }
    }
    unsafe { (d.unlock)() };
    let count = entries.len();
    if count == d.previous_count as usize
        && !d.previous.is_null()
        && unsafe { slice::from_raw_parts(d.previous, count) } == entries
    {
        return 0;
    }

    // Reuse the same allocation for the coalesced ranges. Unchanged maps
    // never allocate the unused half-megabyte of entry sentinels.
    let mut ranges: Vec<_> = entries[1..]
        .iter()
        .enumerate()
        .map(|(i, e)| Range {
            lo: e.lo,
            hi: e.hi,
            delta: e.delta,
            index: (i + 1) as u32,
        })
        .collect();
    let mut plan = Plan::default();
    let data = ranges.as_mut_ptr();
    let n = unsafe { nvn_gmem_coalesce(data, ranges.len(), data) };
    unsafe { nvn_gmem_plan(data, n, DIRECTORY as u32, &mut plan) };
    unsafe { (*d.wide).store(plan.wide, Ordering::Relaxed) };
    let mut radix_offset = 0;
    let mut radix = ptr::null_mut();
    if plan.wide != 0 {
        radix_offset = (DIRECTORY + plan.words) as u32;
        radix = unsafe {
            nvn_gmem_radix_build(
                entries.as_ptr().cast(),
                count as i32,
                radix_offset,
                &mut d.radix,
            )
        };
        if radix.is_null() {
            return -1;
        }
    }
    d.tail = plan.words;
    let mut gpu = 0;
    unsafe {
        let words = (d.allocate)(d.buffer, 4 * (DIRECTORY + d.tail + d.radix), &mut gpu);
        let table = words.cast::<Entry>();
        ptr::copy_nonoverlapping(entries.as_ptr(), table, count);
        for i in count..ENTRIES {
            table.add(i).write(Entry {
                lo: u64::MAX,
                ..Entry::default()
            });
        }
        let tail = words.add(DIRECTORY);
        nvn_gmem_fill(
            &plan,
            data,
            n,
            d.zero,
            gpu.wrapping_add(4 * u64::from(plan.l2_offset)),
            radix_offset,
            tail.sub(HEADER),
            tail,
        );
        if !radix.is_null() {
            ptr::copy_nonoverlapping(radix, tail.add(plan.words), d.radix);
            free(radix.cast());
        }
    }
    count as i32
}

#[repr(C)]
struct Pointer {
    reg: u8,
    offset: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Span {
    lo: u64,
    hi: u64,
}

#[repr(C)]
#[derive(Default)]
struct Known {
    ranges: [Span; 32],
    generation: u64,
    count: usize,
    next: usize,
}

#[repr(C)]
struct Discovery {
    generation: *const AtomicU64,
    bindings: *const AtomicU64,
    reads: *const AtomicU64,
    added: *const AtomicU64,
    bytes: *const AtomicU64,
    pending: unsafe extern "C" fn(u64, u64, *mut u64, *mut i32) -> i32,
    readable: Query,
    mapped: Query,
    lookup: unsafe extern "C" fn(u64, *mut Span) -> i32,
    touch: unsafe extern "C" fn(*const u8, u64),
    address: unsafe extern "C" fn(*const u8, u64),
}

impl Known {
    fn refresh(&mut self, generation: u64) {
        if self.generation != generation {
            self.count = 0;
            self.generation = generation;
        }
    }

    fn remember(&mut self, range: Span) {
        let index = if self.count < 32 {
            self.count += 1;
            self.count - 1
        } else {
            let index = self.next;
            self.next = (index + 1) & 31;
            index
        };
        self.ranges[index] = range;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_discover(
    api: &Discovery,
    known: &mut Known,
    sites: *const Pointer,
    n: i32,
    buffers: *const Buffer,
) {
    let generation = || unsafe { (*api.generation).load(Ordering::Relaxed) };
    known.refresh(generation());
    if sites.is_null() {
        return;
    }
    unsafe { (*api.bindings).fetch_add(1, Ordering::SeqCst) };
    for site in unsafe { slice::from_raw_parts(sites, n as usize) } {
        let b = unsafe { &*buffers.add(site.reg as usize) };
        let off = u64::from(site.offset);
        if b.address == 0 || (b.size != 0 && off + 8 > b.size) {
            continue;
        }
        let Some(at) = b.address.checked_add(off).filter(|at| *at <= u64::MAX - 8) else {
            continue;
        };
        let mut value = 0;
        let mut kind = 0;
        unsafe {
            if (api.pending)(at, 8, &mut value, &mut kind) == 0 {
                // A declared size does not imply CPU-readable storage.
                if (api.readable)(at, 8) == 0 || (api.mapped)(at, 8) == 0 {
                    continue;
                }
                value = (at as *const u64).read_unaligned();
            }
            (*api.reads).fetch_add(1, Ordering::SeqCst);
        }
        if value == 0
            || known.ranges[..known.count]
                .iter()
                .any(|r| value >= r.lo && value < r.hi)
        {
            continue;
        }
        let mut range = Span::default();
        let fresh = unsafe { (api.lookup)(value, &mut range) };
        if range.hi <= range.lo {
            continue;
        }
        let len = range.hi - range.lo;
        unsafe {
            if fresh != 0 {
                (*api.added).fetch_add(1, Ordering::SeqCst);
                (*api.bytes).fetch_add(len, Ordering::SeqCst);
            }
            (api.touch)(range.lo as *const u8, len);
            (api.address)(range.lo as *const u8, len);
        }
        known.refresh(generation());
        known.remember(range);
    }
}

const STAGES: usize = 7;
const SAMP: u8 = 2;
const TEX: u8 = 3;
const SAMPT: u8 = 11;
const TEXU: u8 = 13;
const SAMPU: u8 = 14;
const SAMPI: u8 = 15;
const TEXA: u8 = 19;
const SAMPH: u8 = 25;
const C2: u8 = 255;

#[repr(C)]
#[derive(Default)]
struct ReadCache {
    address: u64,
    size: u64,
    dirty: u64,
    pool: u64,
    sparse: u64,
    pending: i32,
    state: u8,
    base: *const u8,
}

#[repr(C)]
struct ReadRequest {
    cache: *mut ReadCache,
    dirty: u64,
    pool: u64,
    sparse: u64,
    pending: i32,
    stage: i32,
    reg: i32,
    offset: i32,
    deferred: i32,
    snapshots: i32,
    storage_over: i32,
    pending_over: i32,
}

// The miss path is shared with the prior Rust replay reader.
unsafe extern "C" {
    fn feo_buffer_read(
        access: *const c_void,
        request: *mut ReadRequest,
        buffer: *const Buffer,
        len: usize,
        out: *mut u8,
    ) -> i32;
}

#[repr(C)]
#[derive(Default)]
struct Local {
    bases: [*const u8; 16],
    sizes: [u64; 16],
    probed: u16,
}

#[repr(C)]
struct Uniform {
    slots: *const [Buffer; 16],
    cache: *mut [ReadCache; 16],
    textures: *const [u64; 256],
    samplers: *const [u64; 128],
    texture_base: *const i32,
    sampler_base: *const i32,
    access: *const c_void,
    pending: *const i32,
    storage_over: *const i32,
    pending_over: *const i32,
    deferred: *const i32,
    dirty: *const u64,
    replay: unsafe extern "C" fn() -> i32,
    pool: unsafe extern "C" fn() -> u64,
    sparse: unsafe extern "C" fn() -> u64,
    snapshots: unsafe extern "C" fn(u64) -> i32,
    c2: unsafe extern "C" fn(i32, u32) -> u64,
    bound: unsafe extern "C" fn(i32, i32) -> u64,
    zero: unsafe extern "C" fn() -> i32,
}

const _: () = {
    assert!(size_of::<ReadRequest>() == 64 && size_of::<ReadCache>() == 56);
    assert!(size_of::<Local>() == 264);
};

fn valid_range(offset: i32, size: u64, len: usize) -> bool {
    offset >= 0 && offset as u64 <= size && (len as u64) <= size - offset as u64
}

fn sampler_id(handle: u32, base: i32) -> i32 {
    let sid = (handle >> 20) as i32;
    if sid == 0 {
        -i32::from(handle != 0)
    } else {
        base.wrapping_add(sid)
    }
}

fn bound_sampler(handle: u64) -> i32 {
    let id = (handle >> 20) as i32;
    if id == 0 && handle != 0 { -1 } else { id }
}

impl Uniform {
    // The local loop cache is scoped to one stage and one argument encode.
    // It never survives a submission, a deferred update, or a pool change.
    unsafe fn read(
        &self,
        local: *mut Local,
        stage: i32,
        reg: i32,
        off: i32,
        len: usize,
        out: *mut u8,
    ) -> i32 {
        if reg as usize >= 16 || stage as usize >= STAGES {
            unsafe { out.write_bytes(0, len) };
            return 0;
        }
        let index = reg as usize;
        if let Some(rc) = unsafe { local.as_mut() } {
            if rc.probed & (1 << index) == 0 {
                rc.probed |= 1 << index;
                rc.bases[index] = unsafe { self.base(stage, reg, &mut rc.sizes[index]) };
            }
            let base = rc.bases[index];
            if !base.is_null() {
                if valid_range(off, rc.sizes[index], len) {
                    unsafe { out.copy_from_nonoverlapping(base.add(off as usize), len) };
                    return 1;
                }
                unsafe { out.write_bytes(0, len) };
                return 0;
            }
        }
        let u = unsafe { &(*self.slots.add(stage as usize))[index] };
        if u.address == 0 || !valid_range(off, u.size, len) {
            unsafe { out.write_bytes(0, len) };
            return 0;
        }
        let mut request = unsafe { self.request(u, stage, reg, off) };
        if let Some(base) = unsafe { request.clean_base(u) } {
            unsafe { out.copy_from_nonoverlapping(base.add(off as usize), len) };
            return 1;
        }
        request.snapshots = unsafe { (self.snapshots)(u.size) };
        unsafe { feo_buffer_read(self.access, &mut request, u, len, out) }
    }

    unsafe fn request(&self, u: &Buffer, stage: i32, reg: i32, off: i32) -> ReadRequest {
        unsafe {
            let cacheable =
                (self.replay)() != 0 && *self.storage_over == 0 && u.size <= u64::MAX - u.address;
            let cache = if cacheable {
                self.cache
                    .add(stage as usize)
                    .cast::<ReadCache>()
                    .add(reg as usize)
            } else {
                ptr::null_mut()
            };
            let (dirty, pool, sparse) = if cacheable && *self.pending_over == 0 {
                (*self.dirty, (self.pool)(), (self.sparse)())
            } else {
                (0, 0, 0)
            };
            ReadRequest {
                cache,
                dirty,
                pool,
                sparse,
                pending: *self.pending,
                stage,
                reg,
                offset: off,
                deferred: *self.deferred,
                snapshots: 0,
                storage_over: *self.storage_over,
                pending_over: *self.pending_over,
            }
        }
    }

    unsafe fn base(&self, stage: i32, reg: i32, size: &mut u64) -> *const u8 {
        if reg as usize >= 16 || stage as usize >= STAGES {
            return ptr::null();
        }
        let u = unsafe { &(*self.slots.add(stage as usize))[reg as usize] };
        if u.address == 0 || u.size == 0 {
            return ptr::null();
        }
        let mut r = unsafe { self.request(u, stage, reg, 0) };
        if r.cache.is_null() || r.pending_over != 0 {
            return ptr::null();
        }
        let mut base = unsafe { r.clean_base(u) };
        if base.is_none() && u.size >= 4 {
            let mut temp = [0; 4];
            r.snapshots = unsafe { (self.snapshots)(u.size) };
            if unsafe { feo_buffer_read(self.access, &mut r, u, 4, temp.as_mut_ptr()) } != 0 {
                base = unsafe { r.clean_base(u) };
            }
        }
        if let Some(base) = base {
            *size = u.size;
            base
        } else {
            ptr::null()
        }
    }

    unsafe fn word(&self, rc: *mut Local, stage: i32, reg: i32, offset: i32) -> Option<u32> {
        let mut word = 0u32;
        let ok = unsafe { self.read(rc, stage, reg, offset, 4, (&raw mut word).cast()) };
        (ok != 0).then_some(word)
    }

    unsafe fn handle(&self, rc: *mut Local, stage: i32, b: &Binding) -> u32 {
        let mut word = unsafe { self.word(rc, stage, b.reg.into(), b.offset.into()) }.unwrap_or(0);
        if b.other != 0 {
            let other = unsafe { self.word(rc, stage, b.sampler.into(), i32::from(b.other) - 1) }
                .unwrap_or(0);
            word |= if b.raw != 0 { other << 20 } else { other };
        }
        word
    }

    unsafe fn sampler(&self, rc: *mut Local, stage: i32, b: &Binding, k: i32) -> i32 {
        if b.other != 0 && b.sampler == C2 {
            return bound_sampler(unsafe { (self.c2)(stage, u32::from(b.other) - 1) });
        }
        let offset = i32::from(b.offset) + 8 * k.max(0);
        let base = unsafe { *self.sampler_base };
        if b.raw != 0 {
            // A readable zero names the reserved sampler. A failed read
            // selects the dummy instead.
            let Some(mut sid) = (unsafe { self.word(rc, stage, b.reg.into(), offset) }) else {
                return 0;
            };
            if b.other != 0 {
                sid |= unsafe { self.word(rc, stage, b.sampler.into(), i32::from(b.other) - 1) }
                    .unwrap_or(0)
                    >> 20;
            }
            return if sid == 0 {
                -1
            } else {
                sampler_id(sid << 20, base)
            };
        }
        let handle = if k < 0 {
            unsafe { self.handle(rc, stage, b) }
        } else {
            unsafe { self.word(rc, stage, b.reg.into(), offset) }.unwrap_or(0)
        };
        sampler_id(handle, base)
    }

    unsafe fn bound_sampler(&self, rc: *mut Local, stage: i32, b: &Binding) -> i32 {
        let reg = b.reg as usize;
        let base = unsafe { *self.sampler_base };
        match b.kind {
            SAMPU => unsafe { self.sampler(rc, stage, b, -1) },
            SAMPI => {
                if reg == 0 {
                    -1
                } else {
                    base.wrapping_add(reg as i32)
                }
            }
            _ if stage as usize >= STAGES => 0,
            SAMPT if reg < 256 => {
                let word = unsafe { (*self.textures.add(stage as usize))[reg] as u32 };
                sampler_id(word, base)
            }
            SAMPT => 0,
            _ if reg < 128 => {
                let word = unsafe { (*self.samplers.add(stage as usize))[reg] as u32 };
                let sid = (word >> 20) as i32;
                if sid == 0 { 0 } else { base.wrapping_add(sid) }
            }
            _ => 0,
        }
    }

    unsafe fn texture_id(&self, word: u32) -> i32 {
        let id = (word & 0xfffff) as i32;
        if word == 0 {
            -1
        } else if id == 0 {
            unsafe { (self.zero)() }
        } else {
            unsafe { (*self.texture_base).wrapping_add(id) }
        }
    }

    unsafe fn bound_texture(&self, word: u64) -> i32 {
        if word == 0 {
            -1
        } else if word & 0xfffff == 0 {
            unsafe { (self.zero)() }
        } else {
            (word & 0xfffff) as i32
        }
    }
}

impl ReadRequest {
    unsafe fn clean_base(&self, u: &Buffer) -> Option<*const u8> {
        let c = unsafe { self.cache.as_ref()? };
        (self.pending_over == 0
            && c.state == 1
            && c.address == u.address
            && c.size == u.size
            && c.pending == self.pending
            && c.dirty == self.dirty
            && c.pool == self.pool
            && c.sparse == self.sparse)
            .then_some(c.base)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_read(
    api: &Uniform,
    rc: *mut Local,
    stage: i32,
    reg: i32,
    off: i32,
    len: usize,
    out: *mut u8,
) -> i32 {
    unsafe { api.read(rc, stage, reg, off, len, out) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_base(api: &Uniform, stage: i32, reg: i32, size: &mut u64) -> *const u8 {
    unsafe { api.base(stage, reg, size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_handle(api: &Uniform, rc: *mut Local, stage: i32, b: &Binding) -> u32 {
    unsafe { api.handle(rc, stage, b) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_sampler(
    api: &Uniform,
    rc: *mut Local,
    stage: i32,
    b: &Binding,
    k: i32,
) -> i32 {
    unsafe { api.sampler(rc, stage, b, k) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_bound_sampler(
    api: &Uniform,
    rc: *mut Local,
    stage: i32,
    b: &Binding,
) -> i32 {
    unsafe { api.bound_sampler(rc, stage, b) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_pair(
    api: &Uniform,
    stage: i32,
    b: &Binding,
    bindings: *const Binding,
    count: i32,
) -> i32 {
    let rc = ptr::null_mut();
    unsafe {
        if b.kind == SAMPT {
            return if b.reg < 256 {
                api.bound_texture((api.bound)(stage, b.reg.into()))
            } else {
                -1
            };
        }
        if b.pair != 0 && i32::from(b.pair) <= count {
            let t = &*bindings.add(b.pair as usize - 1);
            match t.kind {
                TEX => return api.bound_texture((api.bound)(stage, t.reg.into())),
                TEXU if t.count == 0 => return api.texture_id(api.handle(rc, stage, t)),
                TEXA if t.count == 1 => return api.bound_texture((api.c2)(stage, t.offset.into())),
                _ => {}
            }
        }
        if b.kind == SAMPU && b.count == 0 && b.raw == 0 {
            let word = if b.other != 0 && b.sampler == C2 {
                api.word(rc, stage, b.reg.into(), b.offset.into())
                    .unwrap_or(0)
            } else {
                api.handle(rc, stage, b)
            };
            return api.texture_id(word);
        }
    }
    -1
}

unsafe extern "C" {
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn nvn_border(
        color: *const f32,
        wrap: *const u8,
        reduction: i32,
        nearest: *mut i32,
        twin: *mut i32,
        weights: *mut f32,
    ) -> i32;
}

#[repr(C)]
#[derive(Default)]
struct Sampler {
    filters: [u8; 2],
    wrap: [u8; 3],
    compare: [u8; 2],
    reduction: u8,
    lod: [f32; 4],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Default)]
struct BorderCache {
    shader: *const c_void,
    arguments: u64,
    feedback: u64,
    registration: u64,
    need: i32,
    count: i32,
    ids: [i32; 8],
}

#[repr(C)]
struct Border {
    cache: *mut BorderCache,
    arguments: *const u64,
    feedback: *const AtomicU64,
    registration: *const AtomicU64,
    submission: *const u64,
    lock: *mut u32,
    count: *const i32,
    valid: *const *const u8,
    samplers: *const *const Sampler,
}

impl Border {
    // Caller holds the registry lock. A registered sampler's parameters
    // are available even when the corresponding Metal object is still lazy.
    unsafe fn needs(&self, sid: i32) -> bool {
        unsafe {
            if sid <= 0 || sid >= *self.count || *(*self.valid).add(sid as usize) == 0 {
                return false;
            }
            let p = &*(*self.samplers).add(sid as usize);
            let (mut nearest, mut twin, mut weights) = (0, 0, [0.; 4]);
            nvn_border(
                p.color.as_ptr(),
                p.wrap.as_ptr(),
                p.reduction.into(),
                &mut nearest,
                &mut twin,
                weights.as_mut_ptr(),
            ) != 0
        }
    }
}

fn border_binding(b: &&Binding) -> bool {
    b.border != 0 && matches!(b.kind, SAMP | SAMPT | SAMPU | SAMPI)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_border(
    api: &Uniform,
    state: &Border,
    shader: *const c_void,
    stage: i32,
    bindings: *const Binding,
    count: i32,
    mode: *mut u8,
) -> i32 {
    let list = if count > 0 {
        unsafe { slice::from_raw_parts(bindings, count as usize) }
    } else {
        &[]
    };
    let resolve = |b: &Binding| unsafe { api.bound_sampler(ptr::null_mut(), stage, b) };
    let mut simple = None;
    if (stage as usize) < STAGES && unsafe { (api.replay)() } != 0 {
        let mode = unsafe { &mut *mode };
        if *mode == 0 {
            *mode = if list.iter().any(|b| b.border != 0 && b.kind == SAMPU) {
                2
            } else {
                1
            };
        }
        let registration = unsafe {
            if *state.submission != 0 {
                *state.submission
            } else {
                (*state.registration).load(Ordering::Acquire)
            }
        };
        let feedback = unsafe { (*state.feedback).load(Ordering::Acquire) };
        let arguments = unsafe { *state.arguments.add(stage as usize) };
        let cache = unsafe { &mut *state.cache.add(stage as usize) };
        let current = cache.shader == shader && cache.registration == registration;
        if *mode == 1 {
            if current && cache.arguments == arguments && cache.feedback == feedback {
                return cache.need;
            }
            simple = Some((cache, arguments, feedback, registration));
        } else if *mode == 2 {
            // UBO-backed samplers can change without an argument generation
            // change. Compare the actual IDs outside the registration lock.
            let mut ids = [0; 8];
            let mut iter = list.iter().filter(border_binding);
            let mut n = 0;
            for (slot, binding) in ids.iter_mut().zip(&mut iter) {
                *slot = resolve(binding);
                n += 1;
            }
            if iter.next().is_none() {
                if current && cache.count == n as i32 && cache.ids[..n] == ids[..n] {
                    return cache.need;
                }
                unsafe { os_unfair_lock_lock(state.lock) };
                let need = i32::from(ids[..n].iter().any(|&sid| unsafe { state.needs(sid) }));
                unsafe { os_unfair_lock_unlock(state.lock) };
                cache.shader = shader;
                cache.arguments = 0;
                cache.feedback = 0;
                cache.registration = registration;
                cache.need = need;
                cache.count = n as i32;
                cache.ids[..n].copy_from_slice(&ids[..n]);
                return need;
            }
        }
    }
    unsafe { os_unfair_lock_lock(state.lock) };
    let need = i32::from(
        list.iter()
            .filter(border_binding)
            .any(|b| unsafe { state.needs(resolve(b)) }),
    );
    unsafe { os_unfair_lock_unlock(state.lock) };
    if let Some((cache, arguments, feedback, registration)) = simple {
        cache.shader = shader;
        cache.arguments = arguments;
        cache.feedback = feedback;
        cache.registration = registration;
        cache.need = need;
        cache.count = -1;
    }
    need
}

// A table keeps the CPU-side resolution across submissions. Its GPU slice
// only survives the current arena epoch. Both are protected by g_rmu.
#[repr(C)]
#[derive(Default)]
struct HandleTable {
    buffer: Object,
    gpu: u64,
    epoch: u64,
    registration: u64,
    serial: u64,
    pass: u64,
    submission: u64,
    transient: u64,
    retired: u64,
    address: u64,
    pending: i32,
    copy: *mut u8,
    serials: *mut u64,
    elements: *mut u64,
    leads: *mut u32,
    bytes: u32,
    capacity: u32,
    element_capacity: u32,
    lead_capacity: u32,
    count: u32,
    sampler: i32,
    texture: i32,
    format: i32,
    texture_base: i32,
    sampler_base: i32,
    c2: i32,
    valid: i32,
}

#[repr(C)]
struct Arena {
    offset: usize,
    cpu: *mut u8,
    gpu: u64,
}

type Take = unsafe extern "C" fn(usize, *mut Object) -> Arena;

#[repr(C)]
struct TableApi {
    tables: *mut HandleTable,
    next: *mut u32,
    reg: *const AtomicU64,
    serial: *const AtomicU64,
    epoch: *const u64,
    pass: *const u64,
    submission: *const u64,
    transient: *const u64,
    reads: *mut u64,
    generation: *mut u64,
    written: unsafe extern "C" fn(*const HandleTable, u64, u64) -> i32,
    take: Take,
    mark: unsafe extern "C" fn(i32),
    dummy: unsafe extern "C" fn(*const Binding) -> u64,
    sampler: unsafe extern "C" fn(i32, u32) -> u64,
    texture: unsafe extern "C" fn(i32, i32, *mut u64, *mut u32, *mut u32) -> u64,
    clock: unsafe extern "C" fn() -> u64,
    report: unsafe extern "C" fn(u64, *const Binding, u32),
}

const _: () = assert!(size_of::<HandleTable>() == 168);

impl HandleTable {
    unsafe fn reserve(&mut self, bytes: usize, n: usize) {
        // The renderer frees copy and serials at teardown. Pack the resource
        // IDs and optional leads into the second allocation, so they share
        // that lifetime even when a cache line is repurposed.
        if self.copy.is_null() || bytes > self.capacity as usize {
            self.capacity = bytes.max(8) as u32;
            self.copy = unsafe { grow(self.copy, self.capacity as usize) };
        }
        if n > self.element_capacity as usize {
            self.serials = unsafe { grow(self.serials.cast::<u8>(), n * 20).cast() };
            self.elements = unsafe { self.serials.add(n) };
            self.leads = unsafe { self.elements.add(n).cast() };
            self.element_capacity = n as u32;
            self.lead_capacity = n as u32;
        }
    }

    unsafe fn emit(&mut self, api: &TableApi) {
        let count = self.count as usize + 1;
        let head = 16 + 8 * count;
        let metadata = if self.sampler == 0 && self.texture == 9 {
            4 * count
        } else {
            0
        };
        unsafe {
            let at = (api.take)(head + metadata, &mut self.buffer);
            let header = [
                self.count,
                if metadata != 0 { head as u32 } else { 0 },
                0,
                0,
            ];
            at.cpu.copy_from_nonoverlapping(header.as_ptr().cast(), 16);
            at.cpu
                .add(16)
                .copy_from_nonoverlapping(self.elements.cast(), 8 * count);
            if metadata != 0 {
                at.cpu
                    .add(head)
                    .copy_from_nonoverlapping(self.leads.cast(), metadata);
            }
            self.gpu = at.gpu;
            self.epoch = *api.epoch;
        }
    }
}

// Not on the guest stack. The same registry lock that guards the handle
// tables serializes all accesses, including the backing scratch storage.
struct Scratch {
    now: [u64; 8192],
    elements: [u64; 8193],
    leads: [u32; 8193],
}

static mut TABLE_SCRATCH: Scratch = Scratch {
    now: [0; 8192],
    elements: [0; 8193],
    leads: [0; 8193],
};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_table(
    api: &TableApi,
    u: &Uniform,
    stage: i32,
    b: &Binding,
) -> *mut HandleTable {
    let slot = if b.reg < 16 && (stage as usize) < STAGES {
        unsafe { Some(&(*u.slots.add(stage as usize))[b.reg as usize]) }
    } else {
        None
    };
    let offset = u64::from(b.offset);
    let address = slot.map_or(0, |s| s.address.wrapping_add(offset));
    let bytes = slot.filter(|s| s.address != 0).map_or(0, |s| {
        s.size.saturating_sub(offset).min(65536) as usize & !7
    });
    let (reg, serial) = unsafe {
        (
            (*api.reg).load(Ordering::SeqCst),
            (*api.serial).load(Ordering::SeqCst),
        )
    };
    let sampler = b.kind == SAMPH;
    let tbuf = !sampler && b.texture == 9;
    let c2 = if sampler && b.other != 0 && b.sampler == C2 {
        unsafe { u.sampler(ptr::null_mut(), stage, b, 0) }
    } else {
        -2
    };
    let (tb, sb) = unsafe { (*u.texture_base, *u.sampler_base) };
    let tables = unsafe { slice::from_raw_parts_mut(api.tables, 64) };
    let mut first_free = None;
    let found = tables.iter().enumerate().find_map(|(i, p)| {
        if p.valid == 0 {
            first_free.get_or_insert(i);
            None
        } else {
            (p.address == address
                && p.sampler == i32::from(sampler)
                && p.texture == i32::from(b.texture)
                && p.format == i32::from(b.format)
                && p.texture_base == tb
                && p.sampler_base == sb
                && p.c2 == c2)
                .then_some(i)
        }
    });
    let current = found.filter(|&i| {
        let p = &tables[i];
        p.registration == reg
            && p.serial == serial
            && p.bytes as usize == bytes
            && (p.transient == 0 || p.transient == unsafe { *api.submission })
            && (p.retired == 0 || p.retired == unsafe { *api.transient })
    });
    if let Some(i) = current {
        let p = &mut tables[i];
        unsafe {
            if p.epoch == *api.epoch
                && p.pass == *api.pass
                && p.submission == *api.submission
                && (api.written)(p, address, address.wrapping_add(bytes as u64)) == 0
            {
                p.pending = *u.pending;
                return p;
            }
        }
    }
    let scratch = &raw mut TABLE_SCRATCH;
    let scratch = unsafe { &mut *scratch };
    let now = &mut scratch.now[..bytes / 8];
    unsafe { *api.reads = (*api.reads).wrapping_add(1) };
    for (chunk, part) in now.chunks_mut(512).enumerate() {
        unsafe {
            u.read(
                ptr::null_mut(),
                stage,
                b.reg.into(),
                i32::from(b.offset) + 4096 * chunk as i32,
                size_of_val(part),
                part.as_mut_ptr().cast(),
            );
        }
    }
    if let Some(i) = current {
        let p = &mut tables[i];
        if bytes == 0 || unsafe { slice::from_raw_parts(p.copy.cast::<u64>(), bytes / 8) } == now {
            if !sampler {
                for &word in &now[..p.count as usize] {
                    unsafe { (api.mark)(u.texture_id(word as u32)) };
                }
            }
            unsafe {
                if p.epoch != *api.epoch {
                    p.emit(api);
                }
                p.pass = *api.pass;
                p.submission = *api.submission;
                p.pending = *u.pending;
            }
            return p;
        }
    }
    let start = unsafe { (api.clock)() };
    let index = found.or(first_free).unwrap_or_else(|| unsafe {
        let i = *api.next;
        *api.next = i.wrapping_add(1);
        i as usize % 64
    });
    let p = &mut tables[index];
    let n = now
        .iter()
        .rposition(|&word| word as u32 != 0)
        .map_or(0, |last| last + 1);
    let dummy = unsafe { (api.dummy)(b) };
    unsafe { p.reserve(bytes, n + 1) };
    let elements = &mut scratch.elements[..=n];
    let leads = &mut scratch.leads[..=n];
    if tbuf {
        leads.fill(0);
    }
    let mut retired = 0;
    for (i, &raw) in now[..n].iter().enumerate() {
        let word = raw as u32;
        let mut value = 0;
        let id = if sampler {
            let sid = if c2 == -2 { sampler_id(word, sb) } else { c2 };
            unsafe { (api.sampler)(sid, word) }
        } else {
            unsafe {
                (api.texture)(
                    u.texture_id(word),
                    b.texture.into(),
                    &mut value,
                    &mut leads[i],
                    &mut retired,
                )
            }
        };
        unsafe { p.serials.add(i).write(value) };
        elements[i] = if id == 0 { dummy } else { id };
    }
    elements[n] = dummy;
    unsafe { p.copy.copy_from_nonoverlapping(now.as_ptr().cast(), bytes) };
    let same = found.is_some()
        && p.count as usize == n
        && unsafe { slice::from_raw_parts(p.elements, n + 1) } == elements
        && (!tbuf || unsafe { slice::from_raw_parts(p.leads, n + 1) } == leads);
    if !same {
        unsafe {
            p.elements
                .copy_from_nonoverlapping(elements.as_ptr(), n + 1);
            if tbuf {
                p.leads.copy_from_nonoverlapping(leads.as_ptr(), n + 1);
            }
        }
    }
    p.registration = reg;
    p.serial = serial;
    p.address = address;
    p.bytes = bytes as u32;
    p.count = n as u32;
    p.sampler = sampler.into();
    p.texture = b.texture.into();
    p.format = b.format.into();
    p.texture_base = tb;
    p.sampler_base = sb;
    p.c2 = c2;
    p.valid = 1;
    unsafe {
        p.pass = *api.pass;
        p.submission = *api.submission;
        p.pending = *u.pending;
        p.transient = if retired & 1 != 0 { *api.submission } else { 0 };
        p.retired = if retired & 2 != 0 { *api.transient } else { 0 };
        if !same || p.epoch != *api.epoch {
            p.emit(api);
        }
        if !same {
            *api.generation = (*api.generation).wrapping_add(1);
            (api.report)(start, b, n as u32);
        }
    }
    p
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PoolCache {
    lo: u64,
    hi: u64,
    base: u64,
    buffer: Object,
    gpu: u64,
    length: u64,
    generation: u64,
    end: u64,
    reach: i32,
    flags: u32,
    whole: u8,
}

#[repr(C)]
#[derive(Default)]
struct SlotCache {
    address: u64,
    length: u64,
    generation: u64,
    gpu: u64,
    buffer: Object,
    pool: PoolCache,
    copy_length: u64,
    submission: u64,
    fence: u64,
    epoch: u64,
    storage: u64,
    snapshots: u64,
    snap_gpu: u64,
    table: Object,
    pending: i32,
    snap_buffer: Object,
}

#[repr(C)]
struct Snapshot {
    address: u64,
    size: u32,
    generation: u32,
    gpu: u64,
    cpu: *mut u8,
    buffer: Object,
    copied: u32,
    state: u8,
}

#[repr(C)]
#[derive(Default)]
struct UniformCopy {
    address: u64,
    size: u64,
    copied: u64,
    submission: u64,
    epoch: u64,
    generation: u64,
    gpu: u64,
    buffer: Object,
}

#[repr(C)]
#[derive(Default)]
struct Prepared {
    address: u64,
    live: u64,
    need: u64,
    submission: u64,
    epoch: u64,
    writers: u64,
    updates: u64,
    gpu: u64,
    pending_gen: u32,
    storage_gen: u32,
    pending: i32,
    buffer: Object,
}

#[repr(C)]
#[derive(Default)]
struct Sizes {
    table: [u32; 16],
    gpu: u64,
    epoch: u64,
    generation: u64,
    buffer: Object,
}

type Map = unsafe extern "C" fn(u64, u64, *mut Object, *mut u64, *mut u64) -> i32;
type SpanLookup = unsafe extern "C" fn(u64, *mut u64, *mut u64) -> i32;

#[repr(C)]
struct SlotApi {
    uniform: *const Uniform,
    prepared: *mut Prepared,
    memo: *mut SlotCache,
    copies: *mut UniformCopy,
    sizes: *mut Sizes,
    bound: *const u16,
    pending_gen: *const u32,
    storage_gen: *const u32,
    submission: *const u64,
    epoch: *const u64,
    writes: *const u64,
    updates: *const u64,
    blits: *mut u64,
    snapshots: *const u64,
    size_gen: *const u64,
    fence: *const AtomicU64,
    table: *const Object,
    made: *mut u64,
    bytes: *mut u64,
    reused: *mut u64,
    direct: *mut u64,
    slab: *mut u64,
    address: Map,
    span: SpanLookup,
    lookup: unsafe extern "C" fn(u64, u64, u64, *mut PoolCache, *mut u64) -> i32,
    insert: unsafe extern "C" fn(u64, u64, *const PoolCache),
    pool: unsafe extern "C" fn(u64, u64) -> *const PoolCache,
    mode: unsafe extern "C" fn() -> i32,
    clean: unsafe extern "C" fn(u64, u64) -> *const Snapshot,
    pending: Query,
    storage: Query,
    live: Query,
    alias: Query,
    readable: Query,
    deferred: Query,
    covers: Query,
    shadow: unsafe extern "C" fn(u64, u64) -> u64,
    partial: unsafe extern "C" fn(u64, u64, *mut u64, *mut *const u8) -> i32,
    track: unsafe extern "C" fn(u64, u64),
    take: Take,
    contents: unsafe extern "C" fn(Object) -> *const u8,
    blit: unsafe extern "C" fn(i32, u64, u64, Object, u64, Object, u64),
    zero: unsafe extern "C" fn(*mut Object) -> u64,
    report: unsafe extern "C" fn(i32, Object, i32, i32, *const Buffer, u64, u32),
}

const _: () = {
    assert!(size_of::<PoolCache>() == 80);
    assert!(size_of::<SlotCache>() == 200);
    assert!(size_of::<Prepared>() == 88);
    assert!(size_of::<Sizes>() == 96);
    assert!(size_of::<UniformCopy>() == 64);
    assert!(size_of::<Snapshot>() == 48);
};

unsafe extern "C" {
    fn feo_buffer_pad(
        access: *const c_void,
        lo: u64,
        live: u64,
        src: *const u8,
        dst: *mut u8,
        deferred: i32,
        storage_over: i32,
        snapshot: i32,
    ) -> i32;
    fn feo_buffer_sizes(slots: *const Buffer, cached: *const u32, result: *mut u32) -> i32;
}

#[derive(Default)]
struct Address {
    buffer: Object,
    offset: u64,
    gpu: u64,
}

fn rounded(size: u64) -> u64 {
    size.wrapping_add(255) & !255
}

unsafe fn extent(extents: *const u32, reg: usize, size: u64) -> u64 {
    if !extents.is_null() && reg < 16 {
        let n = unsafe { *extents.add(reg) };
        if n != 0 {
            return size.min(u64::from(n));
        }
    }
    size
}

unsafe fn increment(value: *mut u64, n: u64) {
    unsafe { *value = (*value).wrapping_add(n) };
}

impl SlotApi {
    unsafe fn map(&self, address: u64, size: u64) -> Option<Address> {
        let mut result = Address::default();
        let ok = unsafe {
            (self.address)(
                address,
                size,
                &mut result.buffer,
                &mut result.offset,
                &mut result.gpu,
            )
        };
        (ok != 0).then_some(result)
    }

    // A full bank may be advertised over a smaller allocation. Accept a
    // shorter mapping only if it includes every statically known read.
    unsafe fn bounded(&self, slot: &Buffer, extent: u64, need: u32) -> Option<Address> {
        unsafe { self.map(slot.address, slot.size) }.or_else(|| {
            if extent < slot.size && extent >= u64::from(need) {
                unsafe { self.map(slot.address, extent) }
            } else {
                None
            }
        })
    }

    unsafe fn memo_address(
        &self,
        cache: &mut SlotCache,
        slot: &Buffer,
        generation: u64,
    ) -> Option<Address> {
        let (address, len) = (slot.address, slot.size);
        if cache.generation == generation && cache.address == address && cache.length == len {
            return Some(Address {
                buffer: cache.buffer,
                offset: 0,
                gpu: cache.gpu,
            });
        }
        cache.snap_buffer = ptr::null_mut();
        let pool = &mut cache.pool;
        let mut gpu = 0;
        let mapped = if cache.generation == generation
            && address >= pool.lo
            && address < pool.hi
            && address.checked_add(len).is_some_and(|end| end <= pool.end)
        {
            Address {
                buffer: pool.buffer,
                offset: 0,
                gpu: pool.gpu.wrapping_add(address.wrapping_sub(pool.base)),
            }
        } else if unsafe { (self.lookup)(generation, address, len, pool, &mut gpu) } != 0 {
            Address {
                buffer: pool.buffer,
                offset: 0,
                gpu,
            }
        } else {
            let Some(mapped) = (unsafe { self.map(address, len) }) else {
                cache.address = 0;
                pool.hi = 0;
                return None;
            };
            let hit = unsafe { (self.pool)(address, len) };
            if !hit.is_null() && unsafe { (*hit).buffer } == mapped.buffer {
                unsafe {
                    *pool = *hit;
                    (self.insert)(generation, address, hit);
                }
            } else {
                pool.hi = 0;
            }
            mapped
        };
        cache.address = address;
        cache.length = len;
        cache.generation = generation;
        cache.buffer = mapped.buffer;
        cache.gpu = mapped.gpu;
        Some(mapped)
    }

    unsafe fn snapshot(&self, slot: &Buffer, len: u64, direct: Address) -> Address {
        let address = slot.address;
        let need = if len < slot.size {
            len
        } else {
            rounded(slot.size)
        };
        let fallback = || {
            unsafe { increment(self.direct, 1) };
            direct
        };
        if len == 0 || need > 4096 || unsafe { *(*self.uniform).storage_over } != 0 {
            return fallback();
        }
        if let Some(snap) = unsafe { (self.clean)(address, need).as_ref() } {
            let n = u64::from(snap.copied);
            if unsafe {
                (self.pending)(address, n) != 0
                    || (self.storage)(address, address.wrapping_add(n)) != 0
            } {
                return fallback();
            }
            unsafe { increment(self.slab, 1) };
            return Address {
                buffer: snap.buffer,
                offset: 0,
                gpu: snap.gpu,
            };
        }
        let copied = if need > slot.size {
            let (mut lo, mut hi) = (0, 0);
            if unsafe { (self.span)(address, &mut lo, &mut hi) } != 0 && hi > address {
                need.min(hi - address)
            } else {
                slot.size
            }
        } else {
            need
        };
        let end = address.wrapping_add(copied);
        if unsafe {
            (self.pending)(address, copied) != 0
                || (self.storage)(address, end) != 0
                || (self.live)(address, end) != 0
                || (self.alias)(address, end) != 0
                || (self.readable)(address, copied) == 0
        } {
            return fallback();
        }
        let index = ((address >> 8) ^ (address >> 21) ^ (need << 3)) as usize & 4095;
        let entry = unsafe { self.copies.add(index) };
        unsafe {
            if (*entry).address == address
                && (*entry).size == need
                && (*entry).copied == copied
                && (*entry).submission == *self.submission
                && (*entry).epoch == *self.epoch
                && (*entry).generation == *self.snapshots
            {
                increment(self.reused, 1);
                return Address {
                    buffer: (*entry).buffer,
                    offset: 0,
                    gpu: (*entry).gpu,
                };
            }
            let mut buffer = ptr::null_mut();
            let at = (self.take)(need as usize, &mut buffer);
            at.cpu
                .copy_from_nonoverlapping(address as *const u8, copied as usize);
            at.cpu
                .add(copied as usize)
                .write_bytes(0, (need - copied) as usize);
            (self.track)(address, end);
            *entry = UniformCopy {
                address,
                size: need,
                copied,
                submission: *self.submission,
                epoch: *self.epoch,
                generation: *self.snapshots,
                gpu: at.gpu,
                buffer,
            };
            increment(self.made, 1);
            increment(self.bytes, copied);
            Address {
                buffer,
                offset: at.offset as u64,
                gpu: at.gpu,
            }
        }
    }

    unsafe fn cached_snapshot(
        &self,
        cache: &mut SlotCache,
        slot: &Buffer,
        len: u64,
        direct: Address,
    ) -> Address {
        unsafe {
            let u = &*self.uniform;
            if !cache.snap_buffer.is_null()
                && cache.copy_length == len
                && cache.submission == *self.submission
                && cache.fence == (*self.fence).load(Ordering::SeqCst)
                && cache.epoch == *self.epoch
                && cache.table == *self.table
                && cache.pending == *u.pending
                && cache.storage == u64::from(*self.storage_gen)
                && cache.snapshots == *self.snapshots
            {
                increment(self.reused, 1);
                return Address {
                    buffer: cache.snap_buffer,
                    offset: 0,
                    gpu: cache.snap_gpu,
                };
            }
            let original = direct.buffer;
            let value = self.snapshot(slot, len, direct);
            if value.buffer != original {
                cache.copy_length = len;
                cache.submission = *self.submission;
                cache.fence = (*self.fence).load(Ordering::SeqCst);
                cache.epoch = *self.epoch;
                cache.table = *self.table;
                cache.pending = *u.pending;
                cache.storage = (*self.storage_gen).into();
                cache.snapshots = *self.snapshots;
                cache.snap_gpu = value.gpu;
                cache.snap_buffer = value.buffer;
            }
            value
        }
    }

    unsafe fn live_bytes(&self, slot: &Buffer, buffer: Object) -> u64 {
        let bound = rounded(slot.size);
        if slot.size != 0
            && bound <= u64::MAX - slot.address
            && unsafe { self.map(slot.address, bound) }.is_some_and(|a| a.buffer == buffer)
        {
            bound
        } else {
            slot.size
        }
    }

    unsafe fn prepared(&self, index: usize, address: u64, live: u64, need: u32) -> Option<Address> {
        unsafe {
            let p = &*self.prepared.add(index);
            (!p.buffer.is_null()
                && p.submission == *self.submission
                && p.epoch == *self.epoch
                && p.address == address
                && p.live == live
                && p.need == u64::from(need)
                && p.pending_gen == *self.pending_gen
                && p.pending == *(*self.uniform).pending
                && p.storage_gen == *self.storage_gen
                && p.updates == *self.updates
                && p.writers == (*self.writes).wrapping_sub(*self.blits))
            .then_some(Address {
                buffer: p.buffer,
                offset: 0,
                gpu: p.gpu,
            })
        }
    }

    unsafe fn contents(&self, a: &Address) -> *const u8 {
        let base = unsafe { (self.contents)(a.buffer) };
        if base.is_null() {
            base
        } else {
            base.wrapping_add(a.offset as usize)
        }
    }

    unsafe fn fill(&self, address: u64, live: u64, source: *const u8, target: *mut u8) -> bool {
        unsafe {
            let u = &*self.uniform;
            feo_buffer_pad(
                u.access,
                address,
                live,
                source,
                target,
                *u.deferred,
                *u.storage_over,
                (u.snapshots)(live),
            ) != 0
        }
    }
}

// GPU-written short slots must be copied before the encoder opens. A probe
// never schedules work. The copy itself counts as a write, so its generation
// is subtracted from the writer epoch when checking a prepared slot.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_prepare(
    api: &SlotApi,
    stage: i32,
    prepare: i32,
    extents: *const u32,
    n: u8,
    regs: *const u8,
    short: *const u32,
    needs: *const u32,
) -> i32 {
    if stage as usize >= STAGES {
        return 0;
    }
    let mut copied = 0;
    for i in 0..n as usize {
        let reg = unsafe { *regs.add(i) as usize };
        let index = stage as usize * 16 + reg;
        let slot = unsafe { &(*(*api.uniform).slots.add(stage as usize))[reg] };
        if slot.address == 0 || slot.size.wrapping_sub(1) >= u64::from(unsafe { *short.add(i) }) {
            continue;
        }
        let need = unsafe { *needs.add(i) };
        let Some(a) = (unsafe { api.bounded(slot, extent(extents, reg, slot.size), need) }) else {
            continue;
        };
        let live = unsafe { api.live_bytes(slot, a.buffer) };
        unsafe {
            if api.prepared(index, slot.address, live, need).is_some()
                || api.fill(slot.address, live, api.contents(&a), ptr::null_mut())
            {
                continue;
            }
            if prepare == 0 {
                return 1;
            }
            let mut buffer = ptr::null_mut();
            let at = (api.take)(need as usize, &mut buffer);
            at.cpu
                .add(live as usize)
                .write_bytes(0, need as usize - live as usize);
            if live != 0 {
                (api.blit)(
                    stage,
                    slot.address,
                    live,
                    a.buffer,
                    a.offset,
                    buffer,
                    at.offset as u64,
                );
                increment(api.blits, 1);
            }
            *api.prepared.add(index) = Prepared {
                address: slot.address,
                live,
                need: need.into(),
                submission: *api.submission,
                epoch: *api.epoch,
                writers: (*api.writes).wrapping_sub(*api.blits),
                updates: *api.updates,
                gpu: at.gpu,
                pending_gen: *api.pending_gen,
                storage_gen: *api.storage_gen,
                pending: *(*api.uniform).pending,
                buffer,
            };
        }
        copied = 1;
    }
    copied
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_slot(
    api: &SlotApi,
    shader: Object,
    stage: i32,
    extents: *const u32,
    b: &Binding,
    generation: u64,
    out: &mut Object,
) -> u64 {
    let reg = b.reg as usize;
    if reg >= 16 || stage as usize >= STAGES {
        unsafe {
            (api.report)(0, shader, stage, b.reg.into(), ptr::null(), 0, 0);
            return (api.zero)(out);
        }
    }
    let index = stage as usize * 16 + reg;
    let u = unsafe { &*api.uniform };
    let slot = unsafe { &(*u.slots.add(stage as usize))[reg] };
    let len = unsafe { extent(extents, reg, slot.size) };
    let lo = slot.address;
    let hi = lo.wrapping_add(len);
    let need = u32::from(b.fixed) * 4;
    let padded = rounded(slot.size) < u64::from(need);
    let valid = lo != 0 && slot.size != 0;
    if valid && !padded {
        let replay = unsafe { (u.replay)() != 0 };
        let memo = unsafe { api.memo.add(index) };
        let mapped = if replay {
            unsafe { api.memo_address(&mut *memo, slot, generation) }
        } else {
            unsafe { api.map(lo, slot.size) }
        };
        if let Some(a) = mapped
            && unsafe { *u.deferred == 0 || (api.deferred)(lo, hi) == 0 }
        {
            let result = unsafe {
                if (api.mode)() == 0 {
                    a
                } else if replay && *u.storage_over == 0 && *u.pending_over == 0 {
                    api.cached_snapshot(&mut *memo, slot, len, a)
                } else {
                    api.snapshot(slot, len, a)
                }
            };
            *out = result.buffer;
            return result.gpu;
        }
    }
    let mapping = if valid {
        unsafe { api.bounded(slot, len, need) }
    } else {
        None
    };
    let Some(mut a) = mapping else {
        unsafe {
            let empty = slot.size == 0 && (*api.bound.add(stage as usize) >> reg & 1) != 0;
            (api.report)(empty.into(), shader, stage, b.reg.into(), slot, 0, 0);
            return (api.zero)(out);
        }
    };
    if padded {
        let live = unsafe { api.live_bytes(slot, a.buffer) };
        let source = unsafe { api.contents(&a) };
        if let Some(prepared) = unsafe { api.prepared(index, lo, live, need) } {
            *out = prepared.buffer;
            a.gpu = prepared.gpu;
        } else {
            unsafe {
                let at = (api.take)(need as usize, out);
                if !api.fill(lo, live, source, at.cpu) {
                    (api.report)(2, shader, stage, b.reg.into(), slot, live, need);
                    if !source.is_null() && (api.readable)(lo, live) != 0 {
                        at.cpu.copy_from_nonoverlapping(source, live as usize);
                    } else {
                        at.cpu.write_bytes(0, live as usize);
                    }
                }
                at.cpu
                    .add(live as usize)
                    .write_bytes(0, need as usize - live as usize);
                a.gpu = at.gpu;
            }
        }
        unsafe { (api.report)(3, shader, stage, b.reg.into(), slot, live, need) };
        return a.gpu;
    }
    unsafe {
        if *u.deferred != 0 && (api.deferred)(lo, hi) != 0 {
            if (api.covers)(lo, hi) != 0 {
                a.gpu = (api.shadow)(lo, hi);
            } else {
                let mut cpu = ptr::null();
                let mut gpu = 0;
                if (api.partial)(lo, hi, &mut gpu, &mut cpu) != 0 {
                    a.gpu = gpu;
                } else {
                    (api.report)(4, shader, stage, b.reg.into(), slot, 0, 0);
                }
            }
        } else if (api.mode)() != 0 {
            a = api.snapshot(slot, len, a);
        }
    }
    *out = a.buffer;
    a.gpu
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_sizes(api: &SlotApi, stage: i32, out: &mut Object) -> u64 {
    let valid = (stage as usize) < STAGES;
    let mut table = [0; 16];
    unsafe {
        let mut slots = ptr::null();
        let mut old = ptr::null();
        let mut generation = 0;
        if valid {
            let entry = &*api.sizes.add(stage as usize);
            generation = *api.size_gen.add(stage as usize);
            if entry.epoch == *api.epoch && entry.gpu != 0 {
                if entry.generation == generation {
                    *out = entry.buffer;
                    return entry.gpu;
                }
                old = entry.table.as_ptr();
            }
            slots = (*api.uniform).slots.add(stage as usize).cast::<Buffer>();
        }
        if feo_buffer_sizes(slots, old, table.as_mut_ptr()) != 0 {
            let entry = &mut *api.sizes.add(stage as usize);
            entry.generation = generation;
            *out = entry.buffer;
            return entry.gpu;
        }
        let at = (api.take)(64, out);
        at.cpu.copy_from_nonoverlapping(table.as_ptr().cast(), 64);
        if valid {
            *api.sizes.add(stage as usize) = Sizes {
                table,
                gpu: at.gpu,
                epoch: *api.epoch,
                generation,
                buffer: *out,
            };
        }
        at.gpu
    }
}

const SBUFP: u8 = 6;
const UBOP: u8 = 12;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_length(table: *mut u32, index: u8, len: u64, offset: u64) {
    if table.is_null() || index == 0 {
        return;
    }
    let before = if offset <= len { offset >> 2 } else { 0 };
    let total = before + (len.saturating_sub(offset) >> 2);
    let out = unsafe { table.add(2 * (index as usize - 1)) };
    unsafe {
        out.write(before.min(u32::MAX.into()) as u32);
        out.add(1).write(total.min(u32::MAX.into()) as u32);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_bounded(
    mask: &AtomicU32,
    fits: i32,
    b: &Binding,
    slot: *const Buffer,
    address: u64,
    room: u64,
    hit: i32,
    whole: i32,
) -> i32 {
    if b.length == 0 || fits == 0 {
        return 0;
    }
    let bit = 1 << (b.length - 1).min(31);
    if mask.load(Ordering::Relaxed) & bit != 0 {
        return 0;
    }
    let safe = if let Some(u) = unsafe { slot.as_ref() } {
        let need = u.size.checked_add(3).map_or(u64::MAX, |n| n & !3);
        matches!(b.kind, SBUFP | UBOP)
            && u.address != 0
            && u.address & 3 == 0
            && u.size != 0
            && need <= room
    } else {
        hit != 0 && whole != 0 && address != 0 && address & 3 == 0
    };
    if safe {
        return 0;
    }
    mask.fetch_or(bit, Ordering::Release);
    1
}

type Pages = unsafe extern "C" fn(u64, *mut u64, u64) -> *mut *const u8;
type CpuMap = unsafe extern "C" fn(u64, u64, *mut Object, *mut u64) -> i32;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_store(
    slot: &Buffer,
    word: u64,
    value: u32,
    map: CpuMap,
    pages: Pages,
    fill: unsafe extern "C" fn(u64, u64, u32, Object, u64),
) {
    if slot.address == 0 {
        return;
    }
    let offset = word.wrapping_mul(4);
    let dst = slot.address.wrapping_add(offset);
    let mut buffer = ptr::null_mut();
    let mut target = 0;
    unsafe {
        if map(dst, 4, &mut buffer, &mut target) == 0 {
            if offset.wrapping_add(4) > slot.size || dst & 3 != 0 {
                return;
            }
            let mut size = 4;
            let source = pages(dst, &mut size, 0);
            if source.is_null() {
                return;
            }
            let at = (*source as u64).wrapping_add(dst & 4095);
            free(source.cast());
            if size < 4 || map(at, 4, &mut buffer, &mut target) == 0 {
                return;
            }
        }
        fill(dst, 4, value, buffer, target);
    }
}

#[repr(C)]
#[derive(Default)]
struct SparseMap {
    address: u64,
    size: u64,
    direct: u64,
    pool: u64,
    sparse: u64,
    end: u32,
    buffer: Object,
}

#[repr(C)]
struct StorageApi {
    entries: *mut SparseMap,
    sparse: unsafe extern "C" fn() -> u64,
    pool: unsafe extern "C" fn() -> u64,
    pages: Pages,
    replace: unsafe extern "C" fn(usize, *mut *const u8, u64),
    address: unsafe extern "C" fn(Object) -> u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_sparse(
    api: &StorageApi,
    table: *mut u32,
    b: &Binding,
    address: u64,
    size: u64,
    direct: u64,
) -> u64 {
    if table.is_null()
        || b.length == 0
        || !matches!(b.kind, SBUFP | UBOP)
        || address == 0
        || size <= direct
        || address & 3 != 0
        || size / 4 > i32::MAX as u64
    {
        return 0;
    }
    let sparse = unsafe { (api.sparse)() };
    if sparse == 0 {
        return 0;
    }
    let pool = unsafe { (api.pool)() };
    let i = ((address >> 12).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58) as usize;
    unsafe {
        let entry = api.entries.add(i);
        if (*entry).address != address
            || (*entry).size != size
            || (*entry).direct != direct
            || (*entry).pool != pool
            || (*entry).sparse != sparse
        {
            let mut span = size;
            let source = (api.pages)(address, &mut span, direct);
            let count =
                (address.wrapping_add(span).wrapping_add(4095) >> 12).wrapping_sub(address >> 12);
            // ARC assigns the strong buffer field. Write only scalar metadata
            // here. Eviction is deferred to the current submission's fence.
            (api.replace)(i, source, count);
            (*entry).address = address;
            (*entry).size = size;
            (*entry).direct = direct;
            (*entry).pool = pool;
            (*entry).sparse = sparse;
            (*entry).end = if (*entry).buffer.is_null() {
                0
            } else {
                (span >> 2) as u32
            };
        }
        if (*entry).buffer.is_null() {
            return 0;
        }
        let gpu = (api.address)((*entry).buffer);
        let out = table.add(64 + 4 * (b.length as usize - 1));
        let words = [
            gpu as u32,
            (gpu >> 32) as u32,
            (address as u32 & 4095) >> 2,
            (*entry).end,
        ];
        out.copy_from_nonoverlapping(words.as_ptr(), 4);
        u64::from((*entry).end) << 2
    }
}

#[derive(Default)]
struct MissingSlots {
    keys: Vec<u64>,
    overflow: bool,
}

impl MissingSlots {
    fn note(&mut self, name: &[u8], stage: i32, reg: i32, unmapped: bool) -> i32 {
        let mut key = 1469598103934665603u64;
        for &byte in name {
            key = (key ^ u64::from(byte)).wrapping_mul(1099511628211);
        }
        let code = ((stage as u32 as u64) << 16) | ((reg as u32 as u64) << 1) | u64::from(unmapped);
        key = (key ^ code).wrapping_mul(1099511628211);
        if self.keys.contains(&key) {
            0
        } else if self.keys.len() < 64 {
            self.keys.push(key);
            1
        } else if !self.overflow {
            self.overflow = true;
            -1
        } else {
            0
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_missing(
    name: *const c_char,
    stage: i32,
    reg: i32,
    unmapped: i32,
) -> i32 {
    use std::sync::Mutex;
    static MISSING: Mutex<MissingSlots> = Mutex::new(MissingSlots {
        keys: Vec::new(),
        overflow: false,
    });
    let name = unsafe { CStr::from_ptr(name) };
    MISSING.lock().unwrap_or_else(|e| e.into_inner()).note(
        name.to_bytes(),
        stage,
        reg,
        unmapped != 0,
    )
}

type ShaderKey = [u8; 24];
type Log = unsafe extern "C" fn(*const c_char);

#[derive(Clone, Copy)]
#[repr(C)]
struct Run {
    key: ShaderKey,
    runs: u32,
}

#[repr(C)]
struct List {
    count: u32,
    zeros: u32,
    notes: [[u8; 176]; 4],
    // Followed by count Run entries in the same allocation.
}

#[repr(C)]
struct Tally {
    key: ShaderKey,
    failures: u32,
    runs: u32,
}

#[repr(C)]
struct Recent {
    fence: u64,
    list: *mut List,
}

#[repr(C)]
struct Indirect {
    fence: u64,
    address: u64,
    offset: u64,
    buffer: Object,
    key: ShaderKey,
}

unsafe extern "C" {
    fn malloc(size: usize) -> Object;
}

impl List {
    fn size(&self) -> usize {
        size_of::<Self>() + self.count as usize * size_of::<Run>()
    }

    unsafe fn runs(&self) -> &[Run] {
        unsafe { slice::from_raw_parts(ptr::from_ref(self).add(1).cast(), self.count as usize) }
    }

    unsafe fn names(&self, detailed: bool) -> String {
        use std::fmt::Write;
        let mut result = String::new();
        for run in unsafe { self.runs() }.iter().take(200) {
            if !result.is_empty() {
                result.push(' ');
            }
            result.push_str(key_text(&run.key));
        }
        if self.count == 0 {
            result.push_str("none");
        } else if self.count > 200 {
            if detailed {
                let _ = write!(result, " and {} more", self.count - 200);
            } else {
                result.push_str(" and more");
            }
        }
        result
    }
}

fn key_bytes(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
}

fn key_text(bytes: &[u8]) -> &str {
    std::str::from_utf8(key_bytes(bytes)).unwrap_or("?")
}

fn log_line(log: Log, mut line: String) {
    line.push('\0');
    unsafe { log(line.as_ptr().cast()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_tally(
    list: &List,
    entries: &mut *mut Tally,
    count: &mut u32,
    capacity: &mut u32,
    failure: u64,
    submitted: u64,
    addresses: u64,
    location: *const c_char,
    log: Log,
) {
    use std::fmt::Write;
    // A feedback handler owns the list. The caller serializes these writes
    // with the same mutex used by the in-flight hang report.
    for run in unsafe { list.runs() } {
        let mut index = 0;
        while index < *count
            && unsafe { key_bytes(&(*entries.add(index as usize)).key) != key_bytes(&run.key) }
        {
            index += 1;
        }
        if index == *count {
            if *count == *capacity {
                *capacity = (*capacity * 2).max(256);
                *entries = unsafe { grow(*entries, *capacity as usize) };
            }
            unsafe {
                entries.add(index as usize).write(Tally {
                    key: run.key,
                    failures: 0,
                    runs: 0,
                })
            };
            *count += 1;
        }
        let tally = unsafe { &mut *entries.add(index as usize) };
        tally.failures = tally.failures.wrapping_add(1);
        tally.runs = run.runs;
    }
    if failure > 16 {
        return;
    }
    let where_ = unsafe { CStr::from_ptr(location) }.to_string_lossy();
    let names = unsafe { list.names(true) };
    log_line(
        log,
        format!(
            "[RED] game shaders of failed command buffer #{failure} ({where_}): {}: {names}",
            list.count
        ),
    );
    let mut ranked = String::new();
    if *count == 0 {
        ranked.push_str("none");
    } else {
        let all = unsafe { slice::from_raw_parts_mut(*entries, *count as usize) };
        all.sort_unstable_by(|x, y| {
            y.failures
                .cmp(&x.failures)
                .then(x.runs.cmp(&y.runs))
                .then_with(|| key_bytes(&x.key).cmp(key_bytes(&y.key)))
        });
        for entry in all.iter().take(30) {
            if !ranked.is_empty() {
                ranked.push_str(", ");
            }
            let _ = write!(
                ranked,
                "{} {}/{}",
                key_text(&entry.key),
                entry.failures,
                entry.runs
            );
        }
    }
    log_line(
        log,
        format!(
            "[RED] game shaders by failed/ran over {failure} failed of {submitted} command buffers: {ranked}"
        ),
    );
    let mut notes = if list.zeros == 0 {
        String::from(" (none)")
    } else {
        String::from(": ")
    };
    for (i, note) in list.notes.iter().take(list.zeros as usize).enumerate() {
        if i != 0 {
            notes.push_str("; ");
        }
        notes.push_str(key_text(note));
    }
    log_line(
        log,
        format!(
            "[RED] zero GPU addresses in failed command buffer #{failure}: {}{notes} ({addresses} in the run)",
            list.zeros
        ),
    );
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_take_list(
    runs: *const Run,
    count: u32,
    notes: *const [u8; 176],
    zeros: u32,
) -> *mut List {
    let size = size_of::<List>() + count as usize * size_of::<Run>();
    let list = unsafe { malloc(size) }.cast::<List>();
    if !list.is_null() {
        unsafe {
            list.write(List {
                count,
                zeros,
                notes: [[0; 176]; 4],
            });
            (*list)
                .notes
                .as_mut_ptr()
                .copy_from_nonoverlapping(notes, (zeros as usize).min(4));
            if count != 0 {
                list.add(1)
                    .cast::<Run>()
                    .copy_from_nonoverlapping(runs, count as usize);
            }
        }
    }
    list
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_save_list(
    recent: &mut [Recent; 64],
    next: &mut u32,
    fence: u64,
    list: *const List,
) {
    let Some(list) = (unsafe { list.as_ref() }) else {
        return;
    };
    let copy = unsafe { malloc(list.size()) }.cast::<List>();
    if !copy.is_null() {
        let entry = &mut recent[*next as usize % 64];
        unsafe {
            copy.cast::<u8>()
                .copy_from_nonoverlapping(ptr::from_ref(list).cast(), list.size());
            free(entry.list.cast());
        }
        *next = next.wrapping_add(1);
        *entry = Recent { fence, list: copy };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_flight(
    recent: &[Recent; 64],
    indirect: &[Indirect; 64],
    fence: u64,
    contents: unsafe extern "C" fn(Object) -> *const u8,
    log: Log,
) {
    for r in recent
        .iter()
        .filter(|r| r.fence == fence && !r.list.is_null())
    {
        let list = unsafe { &*r.list };
        let names = unsafe { list.names(false) };
        log_line(
            log,
            format!(
                "[RED] game shaders of the command buffer of fence {fence}: {}: {names}",
                list.count
            ),
        );
    }
    for d in indirect
        .iter()
        .filter(|d| d.fence == fence && !d.buffer.is_null())
    {
        let [x, y, z] = unsafe {
            contents(d.buffer)
                .add(d.offset as usize)
                .cast::<[u32; 3]>()
                .read_unaligned()
        };
        let addr = if d.address == 0 {
            String::from("0")
        } else {
            format!("{:#x}", d.address)
        };
        log_line(
            log,
            format!(
                "[RED]   its indirect dispatch of {}: {x} x {y} x {z} groups now at {addr}",
                key_text(&d.key)
            ),
        );
    }
}

// Completion reads only the directory associated with this log, never a
// rebuilt directory from a later segment.
#[repr(C)]
struct Hit {
    index: u16,
    learned: u16,
}

#[repr(C)]
struct Ages {
    min: f64,
    max: f64,
}

type Age = unsafe extern "C" fn(u64, u64, u16, u16, u64) -> f64;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_collect(
    hits: *const Hit,
    count: i32,
    table: *const u8,
    writes: *mut Span,
    now: u64,
    age: Age,
) -> Ages {
    let mut ages = Ages {
        min: 1e30,
        max: -1.0,
    };
    for (i, hit) in unsafe { slice::from_raw_parts(hits, count as usize) }
        .iter()
        .enumerate()
    {
        let span = unsafe {
            table
                .add(hit.index as usize * 32)
                .cast::<Span>()
                .read_unaligned()
        };
        if !writes.is_null() {
            unsafe { writes.add(i).write_unaligned(span) };
        }
        if hit.learned != 0 {
            let elapsed = unsafe { age(span.lo, span.hi, hit.index, hit.learned, now) };
            if elapsed >= 0.0 {
                ages.min = ages.min.min(elapsed);
                ages.max = ages.max.max(elapsed);
            }
        }
    }
    ages
}

type Writeback = unsafe extern "C" fn(u64, u64);

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_writeback(ranges: *mut Span, count: usize, write: Writeback) {
    if count == 0 {
        return;
    }
    let spans = unsafe { slice::from_raw_parts_mut(ranges, count) };
    spans.sort_unstable_by_key(|range| range.lo);
    let mut merged = spans[0];
    for &next in &spans[1..] {
        if next.lo > merged.hi {
            unsafe { write(merged.lo, merged.hi.wrapping_sub(merged.lo)) };
            merged.lo = next.lo;
        }
        merged.hi = merged.hi.max(next.hi);
    }
    unsafe { write(merged.lo, merged.hi.wrapping_sub(merged.lo)) };
}

type Ranges = unsafe extern "C" fn(*const u64, *const u64, i32);

#[repr(C)]
struct Notifications {
    storage_gen: *mut u32,
    dirty: *mut u64,
    handles: *mut u64,
    report: *const Object,
    report_gen: *const u64,
    drain_sub: *const u64,
    drain_gen: *const u64,
    drain_over: *const i32,
    vertices: *const i32,
    storage_over: *mut i32,
    pending_gen: *const u32,
    report_sub: *mut u64,
    report_key: *mut u64,
    report_version: *mut u64,
    draw_sub: *mut u64,
    draw_key: *mut u64,
    draw_version: *mut u64,
    storage_key: *mut u64,
    storage_version: *mut u64,
    arm_sub: *mut u64,
    arm_key: *mut u64,
    arm_version: *mut u64,
    arm_hit: *mut i32,
    record: Ranges,
    note: unsafe extern "C" fn(u64, u64),
    vertex: Ranges,
    mode: unsafe extern "C" fn() -> i32,
    deferred: Ranges,
    insert: unsafe extern "C" fn(*const u64, *const u64, i32) -> i32,
    generation: unsafe extern "C" fn() -> u64,
    arm: unsafe extern "C" fn(*const u64, *const u64, *const u8, i32) -> i32,
}

// Only the replay thread updates these version records. Callbacks can bump
// generations, so each completed notification saves the new generation.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_notify(
    api: &Notifications,
    lo: *const u64,
    hi: *const u64,
    hot: *const u8,
    n: i32,
    sub: u64,
    key: u64,
) -> i32 {
    unsafe {
        *api.storage_gen = (*api.storage_gen).wrapping_add(1);
        increment(api.dirty, 1);
        increment(api.handles, 1);
        if !(*api.report).is_null()
            && (*api.report_sub != sub
                || *api.report_key != key
                || *api.report_version != *api.report_gen)
        {
            (api.record)(lo, hi, n);
            *api.report_sub = sub;
            *api.report_key = key;
            *api.report_version = *api.report_gen;
        }
        if *api.drain_sub == sub
            && *api.drain_over == 0
            && (*api.draw_sub != sub || *api.draw_version != *api.drain_gen || *api.draw_key != key)
        {
            for i in 0..n as usize {
                if *api.drain_over != 0 {
                    break;
                }
                let start = *lo.add(i);
                (api.note)(start, (*hi.add(i)).wrapping_sub(start));
            }
            *api.draw_sub = sub;
            *api.draw_key = key;
            *api.draw_version = *api.drain_gen;
        }
        if *api.vertices != 0 {
            (api.vertex)(lo, hi, n);
        }
        if (api.mode)() != 0 {
            (api.deferred)(lo, hi, n);
        }
        if *api.storage_over == 0
            && (*api.storage_version != u64::from(*api.pending_gen) || *api.storage_key != key)
        {
            if (api.insert)(lo, hi, n) == 0 {
                *api.storage_over = 1;
            }
            *api.storage_version = u64::from(*api.pending_gen);
            *api.storage_key = key;
        }
        let generation = (api.generation)();
        if *api.arm_sub != sub || *api.arm_key != key || *api.arm_version != generation {
            *api.arm_hit = (api.arm)(lo, hi, hot, n);
            *api.arm_sub = sub;
            *api.arm_key = key;
            *api.arm_version = (api.generation)();
        }
        *api.arm_hit
    }
}
