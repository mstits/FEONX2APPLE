// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Texture descriptor planning, dirty mip selection and sparse Metal placement.
//! The driver owns all Metal objects and serializes slot mutations with g_sp_mu.
//! Persistent lists use libc allocations because the renderer frees them on reset.

use crate::formats::nvn_fmt_to_mtl;
use crate::layout::{
    TexDesc, TexLayout, g_nvn_fmt_lut, nvn_tex_data_size, nvn_tex_layout, nvn_tex_level_offset,
};
use crate::metal_helpers::{Map, nvn_hm_del, nvn_hm_put};
use core::{
    ffi::{c_char, c_void},
    ptr, slice,
    sync::atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
};

#[repr(C)]
struct Texture {
    magic: u32,
    d: TexDesc,
    has_layout: u8,
    swizzle: [core::mem::MaybeUninit<u8>; 3],
    layout: TexLayout,
    mem: *const u8,
    pool: *const c_void,
    offset: i64,
    package: [core::mem::MaybeUninit<u8>; 8],
    serial: u64,
}

#[unsafe(no_mangle)]
extern "C" fn pf_srgb_linear(pf: usize) -> usize {
    match pf {
        71 | 81 | 131 | 133 | 135 | 153 => pf - 1, // RGBA8, BGRA8, BC1/2/3/7
        186..=190 | 192..=200 => pf + 18,          // ASTC footprints
        _ => 0,
    }
}

#[unsafe(no_mangle)]
extern "C" fn tex_need_pfv(base: usize, view: usize) -> i32 {
    i32::from(
        base != view
            && (base == 0 || pf_srgb_linear(view) != base)
            && (view == 0 || pf_srgb_linear(base) != view),
    )
}

#[unsafe(no_mangle)]
extern "C" fn mtl_pf_bytes(pf: usize) -> usize {
    match pf as u32 {
        10..=14 => 1,
        20 | 22..=25 | 30..=34 | 40..=43 => 2,
        53..=55 | 60 | 62..=65 | 70..=74 | 80 | 81 | 90..=94 => 4,
        103..=105 | 110 | 112..=115 => 8,
        123..=125 => 16,
        _ => 0,
    }
}

#[repr(C)]
struct Latches {
    keys: [AtomicU32; 32],
    count: AtomicU32,
}

impl Latches {
    fn has(&self, pf: usize, kind: usize) -> bool {
        let n = self.count.load(Acquire) as usize;
        n > 0
            && self.keys[..n]
                .iter()
                .any(|k| k.load(Relaxed) == key(pf, kind))
    }
}

fn key(pf: usize, kind: usize) -> u32 {
    0x8000_0000 | (pf as u32 & 65535) | ((kind as u32 & 255) << 16)
}

#[unsafe(no_mangle)]
extern "C" fn feo_tile_latch(table: &Latches, pf: usize, kind: usize) {
    if !table.has(pf, kind) {
        let n = table.count.load(Relaxed);
        if let Some(k) = table.keys.get(n as usize) {
            k.store(key(pf, kind), Relaxed);
            table.count.store(n + 1, Release);
        }
    }
}

#[repr(C)]
struct Descriptor {
    kind: u32,
    width: u32,
    height: u32,
    depth: u32,
    layers: u32,
    levels: u32,
    samples: u32,
}

#[unsafe(no_mangle)]
extern "C" fn feo_tile_desc(d: &TexDesc, out: &mut Descriptor) -> i32 {
    *out = Descriptor {
        kind: 2,
        width: d.width.max(1),
        height: d.height.max(1),
        depth: 1,
        layers: 1,
        levels: d.levels.max(1),
        samples: 1,
    };
    // Translated shaders sample 1D textures as one row. A cube array
    // needs a 2D array base with one layer for every face.
    match d.target {
        0 => out.height = 1,
        2 => {
            out.kind = 7;
            out.depth = d.depth.max(1);
        }
        3 => {
            out.kind = 3;
            out.height = 1;
            out.layers = d.height.max(1);
        }
        4 | 8 | 9 => {
            out.kind = 3;
            out.layers = if d.target == 8 { 6 } else { d.depth.max(1) };
        }
        5 | 6 => {
            out.kind = 4;
            if d.target == 6 {
                out.kind = 8;
                out.layers = d.depth.max(1);
            }
            out.samples = d.samples as u32;
            out.levels = 1;
        }
        10 => return 1,
        _ => (),
    }
    if out.layers > 2048 {
        return 113;
    }
    let fit = 32 - out.width.max(out.height).max(out.depth).leading_zeros();
    if out.levels > fit {
        out.levels = fit;
        return 114;
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_tile_usage(
    table: &Latches,
    kind: usize,
    pf: usize,
    format: i32,
    packaged: i32,
    extra: usize,
) -> usize {
    let mut usage = 1 | extra;
    if packaged == 0 && !matches!(format, 0x41..=0x50 | 0x79..=0x94) {
        usage |= 4;
    }
    // Stencil views and RGB9E5 render targets need format reinterpretation
    // up front. Other pairs pay only after the first actual view upgrade.
    if pf == 260 || (pf == 93 && usage & 4 != 0) || (usage & 16 == 0 && table.has(pf, kind)) {
        usage |= 16;
    }
    usage
}

fn level_size(d: &TexDesc, l: u32) -> [u32; 3] {
    let h = if matches!(d.target, 0 | 3) {
        1
    } else {
        d.height
    };
    let z = if d.target == 2 { d.depth } else { 1 };
    [d.width, h, z].map(|x| x.checked_shr(l).unwrap_or(0).max(1))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_lsize(t: &Texture, l: u32, w: *mut u32, h: *mut u32, z: *mut u32) {
    let [x, y, depth] = level_size(&t.d, l);
    unsafe {
        w.write(x);
        h.write(y);
        if !z.is_null() {
            z.write(depth);
        }
    }
}

type Visit = unsafe extern "C" fn(*const u8, usize, *mut c_void) -> i32;

unsafe extern "C" {
    fn nvn_deswizzle_visit(
        d: *const TexDesc,
        level: u32,
        layer: u32,
        src: *const u8,
        visit: Option<Visit>,
        ctx: *mut c_void,
    ) -> i32;
    fn nvn_dirty_since_span(span: *const c_void, addr: usize, len: usize, stamp: u64) -> i32;
    fn nvn_sparse_pages(pool: *const c_void, a: u64, n: u64, out: *mut *const u8) -> i32;
    fn calloc(count: usize, len: usize) -> *mut u8;
    fn free(p: *mut c_void);
    fn realloc(p: *mut c_void, bytes: usize) -> *mut c_void;
    fn dm_log(format: *const c_char, ...);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mem_any(mut p: *const u8, mut n: usize) -> i32 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        while n >= 32 {
            let [a, b] = p.cast::<[u128; 2]>().read_unaligned();
            if a | b != 0 {
                return 1;
            }
            p = p.add(32);
            n -= 32;
        }
        i32::from(slice::from_raw_parts(p, n).iter().any(|&v| v != 0))
    }
}

// An untouched CPU_NO_ACCESS render target can contain non-finite values
// from previous allocations. They survive zero-weight blending on Metal.
fn storage_float_size(pf: usize) -> i32 {
    match pf {
        25 | 65 | 115 => 2,
        55 | 92 | 105 | 125 => 4,
        _ => 0,
    }
}

unsafe extern "C" fn span_has_nonfinite(p: *const u8, n: usize, ctx: *mut c_void) -> i32 {
    let pf = unsafe { ctx.cast::<usize>().read() };
    if n < 2 {
        return 0;
    }
    let bytes = unsafe { slice::from_raw_parts(p, n) };
    let bad = match pf {
        92 => bytes.as_chunks::<4>().0.iter().any(|&b| {
            let x = u32::from_ne_bytes(b);
            (x >> 6) & 31 == 31 || (x >> 17) & 31 == 31 || x >> 27 == 31
        }),
        25 | 65 | 115 => bytes
            .as_chunks::<2>()
            .0
            .iter()
            .any(|&b| u16::from_ne_bytes(b) & 0x7c00 == 0x7c00),
        _ => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&b| u32::from_ne_bytes(b) & 0x7f80_0000 == 0x7f80_0000),
    };
    i32::from(bad)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_nonfinite(
    t: &Texture,
    mut pf: usize,
    levels: u32,
    storage: *const u8,
) -> i32 {
    if storage_float_size(pf) == 0 {
        return 0;
    }
    let ctx = ptr::from_mut(&mut pf).cast();
    if t.d.flags & 0x50 != 0 {
        let Some(f) = g_nvn_fmt_lut.get(t.d.format as usize) else {
            return 0;
        };
        if f.bpb == 0 || f.bw != 1 || f.bh != 1 {
            return 0;
        }
        let [w, h, z] = level_size(&t.d, 0);
        let step = t.layout.layer_size as usize / t.d.height.max(1) as usize;
        let row = w as usize * f.bpb as usize;
        if z != 1 || step < row || step.wrapping_mul(h as usize) > t.layout.size as usize {
            return 0;
        }
        return i32::from(
            (0..h as usize)
                .any(|r| unsafe { span_has_nonfinite(storage.add(r * step), row, ctx) != 0 }),
        );
    }
    for l in 0..levels.min(t.d.levels.max(1)) {
        for y in 0..t.layout.layers.max(1) {
            let rc =
                unsafe { nvn_deswizzle_visit(&t.d, l, y, storage, Some(span_has_nonfinite), ctx) };
            if rc != 0 {
                return i32::from(rc > 0);
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn linear_copy_row(
    dst: *mut u8,
    src: *const u8,
    size: usize,
    off: usize,
    bytes: usize,
) {
    let n = size.saturating_sub(off).min(bytes);
    unsafe {
        if n > 0 {
            ptr::copy_nonoverlapping(src.add(off), dst, n);
        }
        if n < bytes {
            dst.add(n).write_bytes(0, bytes - n);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_written(
    t: &Texture,
    span: *const c_void,
    since: u64,
    levels: u32,
    layers: u32,
    nup: *mut u32,
) -> *mut u8 {
    let mut layout = TexLayout::default();
    unsafe {
        nvn_tex_layout(&t.d, &mut layout);
    }
    let size = unsafe { nvn_tex_data_size(&layout) };
    let stride = layout.layer_size;
    if span.is_null()
        || !(1..=16).contains(&levels)
        || levels > t.d.levels
        || stride == 0
        || size != unsafe { nvn_tex_data_size(&t.layout) }
        || stride != t.layout.layer_size
        || u64::from(layers).wrapping_mul(stride) != size
    {
        return ptr::null_mut();
    }
    let need = unsafe { calloc(levels as usize * layers as usize, 1) };
    if need.is_null() {
        return need;
    }
    let mut offsets = [stride; 17];
    for l in 0..=levels {
        if l < t.d.levels {
            offsets[l as usize] = unsafe { nvn_tex_level_offset(&t.d, l) };
        }
    }
    let dirty = |p, n| unsafe { nvn_dirty_since_span(span, p, n as usize, since) != 0 };
    let mut count = 0_u32;
    for y in 0..layers {
        let base = (t.mem as usize).wrapping_add((y as usize).wrapping_mul(stride as usize));
        if !dirty(base, stride) {
            continue;
        }
        for (l, pair) in offsets[..=levels as usize].windows(2).enumerate() {
            if pair[1] <= pair[0] || dirty(base.wrapping_add(pair[0] as usize), pair[1] - pair[0]) {
                unsafe {
                    need.add(l * layers as usize + y as usize).write(1);
                }
                count = count.wrapping_add(1);
            }
        }
    }
    unsafe {
        nup.write(count);
    }
    need
}

const PAGE: u64 = 4096;
const TILE: u64 = 65536;

#[cold]
fn allocation_failed() -> ! {
    unsafe {
        dm_log(c"[dm] [nvn-mtl] FATAL sparse texture tile allocation".as_ptr());
    }
    std::process::abort()
}

fn page_count(va: u64, n: u64) -> usize {
    (va.wrapping_add(n).wrapping_add(PAGE - 1) >> 12).wrapping_sub(va >> 12) as usize
}

fn physical_pages(pool: *const c_void, va: u64, n: u64) -> Option<Vec<*const u8>> {
    let count = page_count(va, n);
    let mut pages = Vec::new();
    pages
        .try_reserve_exact(count)
        .unwrap_or_else(|_| allocation_failed());
    unsafe {
        if nvn_sparse_pages(
            pool,
            va & !(PAGE - 1),
            count as u64 * PAGE,
            pages.as_mut_ptr(),
        ) == 0
        {
            return None;
        }
        pages.set_len(count);
    }
    Some(pages)
}

type Resolve = unsafe extern "C" fn(u64, u64, *mut u64) -> i32;
type Note = unsafe extern "C" fn(u64, u64);

fn resolve_gpu(resolve: Resolve, lo: u64, n: u64) -> Option<u64> {
    let mut gpu = 0;
    (unsafe { resolve(lo, n, &mut gpu) } != 0).then_some(gpu)
}

// Read-only gathers may bridge small holes in a source buffer. If a
// span crosses pools, retry its contiguous runs and then individual pages.
fn gather_span(pages: &[(u64, usize)], pt: &mut [u64], resolve: Resolve) -> bool {
    let lo = pages[0].0;
    let size = pages[pages.len() - 1].0.wrapping_add(PAGE).wrapping_sub(lo);
    if let Some(gpu) = resolve_gpu(resolve, lo, size) {
        for &(addr, index) in pages {
            pt[index] = gpu.wrapping_add(addr - lo);
        }
        true
    } else {
        false
    }
}

fn gather(pages: &[*const u8], pt: &mut [u64], resolve: Resolve) -> bool {
    let mut mapped = Vec::new();
    mapped
        .try_reserve_exact(pages.len())
        .unwrap_or_else(|_| allocation_failed());
    for (i, &addr) in pages.iter().enumerate() {
        if !addr.is_null() {
            mapped.push((addr as u64, i));
        }
    }
    mapped.sort_unstable_by_key(|p| p.0);
    let mut ok = true;
    for span in mapped.chunk_by(|a, b| b.0 - a.0 <= PAGE + (1 << 20)) {
        if gather_span(span, pt, resolve) {
            continue;
        }
        for run in span.chunk_by(|a, b| b.0 - a.0 <= PAGE) {
            if gather_span(run, pt, resolve) {
                continue;
            }
            for &(addr, index) in run {
                if let Some(gpu) = resolve_gpu(resolve, addr, PAGE) {
                    pt[index] = gpu;
                } else {
                    ok = false;
                }
            }
        }
    }
    ok
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_pages(
    pool: *const c_void,
    va: u64,
    n: u64,
    out: *mut u64,
    resolve: Resolve,
    note: Option<Note>,
) -> i32 {
    let count = page_count(va, n);
    let pages = physical_pages(pool, va, n);
    if count == 0 {
        return i32::from(pages.is_some());
    }
    unsafe {
        out.write_bytes(0, count);
    }
    let Some(pages) = pages else {
        return 0;
    };
    let pt = unsafe { slice::from_raw_parts_mut(out, count) };
    let Some(note) = note else {
        return i32::from(gather(&pages, pt, resolve));
    };
    // Stores must preserve virtual order and record each physical run once.
    let mut ok = true;
    let mut i = 0;
    while i < count {
        let addr = pages[i] as u64;
        if addr == 0 {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < count && pages[end] as u64 == (pages[end - 1] as u64).wrapping_add(PAGE) {
            end += 1;
        }
        let bytes = (end - i) as u64 * PAGE;
        unsafe {
            note(addr, bytes);
        }
        if let Some(gpu) = resolve_gpu(resolve, addr, bytes) {
            for (k, item) in pt[i..end].iter_mut().enumerate() {
                *item = gpu.wrapping_add(k as u64 * PAGE);
            }
        } else {
            for k in i..end {
                pt[k] = resolve_gpu(resolve, pages[k] as u64, PAGE).unwrap_or(0);
                ok &= pt[k] != 0;
            }
        }
        i = end;
    }
    i32::from(ok)
}

#[repr(C)]
struct Store {
    lo: u64,
    hi: u64,
    fence: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_wait(
    t: &Texture,
    stores: *const Store,
    n: u32,
    lost: u64,
    done: u64,
) -> u64 {
    let stores = unsafe { slice::from_raw_parts(stores, n.min(256) as usize) };
    let mut wait = if lost > done { lost } else { 0 };
    if (wait != 0 || stores.iter().any(|s| s.fence > done))
        && let Some(pages) = physical_pages(t.pool, t.mem as u64, t.layout.size)
    {
        for p in pages {
            if p.is_null() {
                continue;
            }
            let a = p as u64;
            for s in stores {
                if s.fence > wait && s.fence > done && a < s.hi && s.lo < a.wrapping_add(PAGE) {
                    wait = s.fence;
                }
            }
        }
    }
    wait
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Late {
    slot: u32,
    fence: u64,
}

#[repr(C)]
struct Slots {
    free: *mut u32,
    nfree: usize,
    capacity: usize,
    late: *mut Late,
    pending: usize,
    late_capacity: usize,
    live: u64,
    peak: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Tile {
    physical: usize,
    stamp: u64,
    refs: u32,
    format: i32,
    drawn: u8,
}

#[repr(C)]
struct Shared {
    tiles: *mut Tile,
    len: usize,
    buckets: *mut u32,
    capacity: usize,
    used: usize,
    shared: u64,
}

unsafe fn grow<T>(p: *mut T, len: usize) -> *mut T {
    let Some(bytes) = len.checked_mul(size_of::<T>()) else {
        allocation_failed()
    };
    let result = unsafe { realloc(p.cast(), bytes) };
    if result.is_null() {
        allocation_failed();
    }
    result.cast()
}

impl Slots {
    fn retire(&mut self, slot: u32, fence: u64, slab: bool) {
        if self.pending == self.late_capacity {
            self.late_capacity = (self.late_capacity * 2).max(if slab { 256 } else { 1024 });
            self.late = unsafe { grow(self.late, self.late_capacity) };
        }
        unsafe {
            self.late.add(self.pending).write(Late {
                slot,
                fence: fence.wrapping_add(1),
            });
        }
        self.pending += 1;
        self.live = self.live.wrapping_sub(1);
    }

    fn collect(&mut self, done: u64) {
        let mut kept = 0;
        for i in 0..self.pending {
            let item = unsafe { *self.late.add(i) };
            if item.fence > done {
                if i != kept {
                    unsafe {
                        self.late.add(kept).write(item);
                    }
                }
                kept += 1;
            } else {
                if self.nfree == self.capacity {
                    self.capacity = (self.capacity * 2).max(256);
                    self.free = unsafe { grow(self.free, self.capacity) };
                }
                unsafe {
                    self.free.add(self.nfree).write(item.slot);
                }
                self.nfree += 1;
            }
        }
        self.pending = kept;
    }

    fn add_heap(&mut self, base: u32, count: usize) {
        if self.capacity < count {
            self.capacity = count;
            self.free = unsafe { grow(self.free, count) };
        }
        for i in 0..count {
            unsafe {
                self.free
                    .add(i)
                    .write(base.wrapping_add((count - i - 1) as u32));
            }
        }
        self.nfree = count;
    }
}

type NewHeap = unsafe extern "C" fn(i32, u64, *mut u32) -> i32;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_alloc(
    slots: &mut Slots,
    shared: *mut Shared,
    done: u64,
    new_heap: NewHeap,
    out: *mut u32,
) -> i32 {
    slots.collect(done);
    if slots.nfree == 0 {
        let mut base = 0;
        let slab = shared.is_null();
        if unsafe { new_heap(i32::from(slab), slots.live, &mut base) } == 0 {
            return 0;
        }
        slots.add_heap(base, if slab { 256 } else { 1024 });
    }
    slots.nfree -= 1;
    let slot = unsafe { *slots.free.add(slots.nfree) };
    slots.live += 1;
    slots.peak = slots.peak.max(slots.live);
    if let Some(table) = unsafe { shared.as_mut() } {
        let index = slot as usize;
        if index >= table.len {
            let len = (index / 1024 + 1) * 1024;
            unsafe {
                table.tiles = grow(table.tiles, len);
                table.tiles.add(table.len).write_bytes(0, len - table.len);
            }
            table.len = len;
        }
        unsafe {
            table.tiles.add(index).write(Tile {
                refs: 1,
                ..Tile::default()
            });
        }
    }
    unsafe {
        out.write(slot);
    }
    1
}

// Preserve the pin's bucket order. Pool finalization walks buckets in order,
// which determines the order of reuse after the GPU passes the fence.
fn bucket(p: usize, format: i32, mask: usize) -> usize {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    (((p as u64 >> 16) ^ (format as u64).wrapping_mul(K)).wrapping_mul(K) >> 20) as usize & mask
}

impl Shared {
    fn tile(&self, slot: u32) -> &Tile {
        unsafe { &*self.tiles.add(slot as usize) }
    }
    fn tile_mut(&mut self, slot: u32) -> &mut Tile {
        unsafe { &mut *self.tiles.add(slot as usize) }
    }
    fn entry(&self, i: usize) -> u32 {
        unsafe { *self.buckets.add(i) }
    }
    fn home(&self, slot: u32) -> usize {
        let t = self.tile(slot);
        bucket(t.physical, t.format, self.capacity - 1)
    }
    fn insert(&mut self, slot: u32) {
        let mut i = self.home(slot);
        while self.entry(i) != 0 {
            i = (i + 1) & (self.capacity - 1);
        }
        unsafe {
            *self.buckets.add(i) = slot + 1;
        }
    }
    fn expand(&mut self) {
        let old = self.buckets;
        let n = self.capacity;
        self.capacity = (2 * n).max(4096);
        self.buckets = unsafe { calloc(self.capacity, size_of::<u32>()).cast() };
        if self.buckets.is_null() {
            allocation_failed();
        }
        for i in 0..n {
            let e = unsafe { *old.add(i) };
            if e != 0 {
                self.insert(e - 1);
            }
        }
        unsafe {
            free(old.cast());
        }
    }
    fn remove(&mut self, slot: u32) {
        let mask = self.capacity - 1;
        let mut hole = self.home(slot);
        while self.entry(hole) != slot + 1 {
            if self.entry(hole) == 0 {
                return;
            }
            hole = (hole + 1) & mask;
        }
        self.used -= 1;
        self.shared -= 1;
        let mut j = (hole + 1) & mask;
        while self.entry(j) != 0 {
            let entry = self.entry(j);
            let home = self.home(entry - 1);
            // Shift only entries whose probe path crosses this hole.
            if (hole.wrapping_sub(home) & mask) < (j.wrapping_sub(home) & mask) {
                unsafe {
                    *self.buckets.add(hole) = entry;
                }
                hole = j;
            }
            j = (j + 1) & mask;
        }
        unsafe {
            *self.buckets.add(hole) = 0;
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_tile_find(table: &Shared, p: usize, fmt: i32) -> u32 {
    if table.capacity == 0 {
        return u32::MAX;
    }
    let mask = table.capacity - 1;
    let mut i = bucket(p, fmt, mask);
    while table.entry(i) != 0 {
        let slot = table.entry(i) - 1;
        let tile = table.tile(slot);
        if tile.physical == p && tile.format == fmt {
            return slot;
        }
        i = (i + 1) & mask;
    }
    u32::MAX
}

#[unsafe(no_mangle)]
extern "C" fn feo_tile_put(table: &mut Shared, slot: u32) {
    if table.used >= table.capacity / 2 {
        table.expand();
    }
    table.insert(slot);
    table.used += 1;
    table.shared += 1;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_release(
    slots: &mut Slots,
    shared: *mut Shared,
    slot: u32,
    fence: &AtomicU64,
) {
    if let Some(table) = unsafe { shared.as_mut() } {
        let t = table.tile_mut(slot);
        t.refs = t.refs.saturating_sub(1);
        // A GPU draw can leave the slot newer than its physical memory.
        // Retain it until the pool itself goes away.
        if t.refs != 0 || (t.physical != 0 && t.drawn != 0) {
            return;
        }
        if t.physical != 0 {
            table.remove(slot);
        }
        *table.tile_mut(slot) = Tile::default();
    }
    slots.retire(slot, fence.load(SeqCst), shared.is_null());
}

#[unsafe(no_mangle)]
extern "C" fn feo_tile_gone(
    slots: &mut Slots,
    table: &mut Shared,
    lo: usize,
    size: usize,
    fence: &AtomicU64,
) {
    let mut i = 0;
    while table.used != 0 && i < table.capacity {
        let entry = table.entry(i);
        if entry != 0 && (lo..lo.wrapping_add(size)).contains(&table.tile(entry - 1).physical) {
            let slot = entry - 1;
            table.remove(slot);
            let tile = table.tile_mut(slot);
            if tile.refs != 0 {
                tile.physical = 0;
                tile.drawn = 0;
            } else {
                *tile = Tile::default();
                slots.retire(slot, fence.load(SeqCst), false);
            }
            // Backward deletion may have moved another entry into i.
        } else {
            i += 1;
        }
    }
}

const _: () = {
    assert!(size_of::<Texture>() == 128);
    assert!(size_of::<Entry>() == 160);
    assert!(size_of::<Alias>() == 56);
    assert!(size_of::<Walk>() == 56);
    assert!(size_of::<Tile>() == 32);
    assert!(size_of::<Slots>() == 64);
    assert!(size_of::<Shared>() == 48);
    assert!(size_of::<Latches>() == 132);
    assert!(size_of::<Descriptor>() == 28);
};

// NvSparse owns these per-level arrays. For 3D textures several NVN
// quadrants share a Metal column, including at the truncated outer edges.
#[repr(C)]
struct Grid {
    x: *mut u32,
    y: *mut u32,
    z: *mut u32,
    tile: *mut u32,
    offset: *mut u64,
    mx: *mut u32,
    my: *mut u32,
    column: *mut u32,
    tw: u32,
    th: u32,
    td: u32,
    mw: u32,
    mh: u32,
    tiled: u32,
    levels: u32,
    layers: u32,
    stride: u64,
    tail_offset: u64,
    tail: u32,
    per_layer: u32,
    columns: u32,
}

const _: () = assert!(size_of::<Grid>() == 128);

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_grid(g: &mut Grid, d: &TexDesc, bytes: &mut u64) -> i32 {
    let volume = g.td != 1;
    let mut offset = 0;
    let mut tiles = 0u32;
    let mut columns = 0u32;
    for l in 0..g.tiled {
        let [w, h, z] = level_size(d, l);
        let x = w.div_ceil(g.tw);
        let y = h.div_ceil(g.th);
        let z = z.div_ceil(g.td);
        let count = (u64::from(x) * u64::from(y)).wrapping_mul(u64::from(z));
        let i = l as usize;
        unsafe {
            g.x.add(i).write(x);
            g.y.add(i).write(y);
            g.z.add(i).write(z);
            g.tile.add(i).write(tiles);
            g.offset.add(i).write(offset);
        }
        let next = if l + 1 < g.levels {
            unsafe { nvn_tex_level_offset(d, l + 1) }
        } else {
            g.stride
        };
        if next.wrapping_sub(offset) != count.wrapping_mul(TILE) {
            *bytes = next.wrapping_sub(offset);
            return l as i32;
        }
        offset = next;
        tiles = tiles.wrapping_add(count as u32);
        if volume {
            let mx = w.div_ceil(g.mw);
            let my = h.div_ceil(g.mh);
            unsafe {
                g.mx.add(i).write(mx);
                g.my.add(i).write(my);
                g.column.add(i).write(columns);
            }
            columns = columns.wrapping_add(mx.wrapping_mul(my).wrapping_mul(z));
        }
    }
    g.tail = tiles;
    g.per_layer = tiles.wrapping_add(u32::from(g.tiled < g.levels));
    g.columns = columns.wrapping_add(u32::from(volume && g.tiled < g.levels));
    g.tail_offset = offset;
    -1
}

type TileVisit = unsafe extern "C" fn(*mut c_void, u32, u32);
type Clear = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u32, u32);
#[repr(C)]
struct Walk {
    ctx: *mut c_void,
    t: *const Texture,
    slots: *const u32,
    mapped: *const u8,
    refs: *const u16,
    visit: TileVisit,
    clear: Clear,
}

impl Walk {
    fn mapped(&self, index: usize) -> bool {
        unsafe {
            if self.mapped.is_null() {
                *self.slots.add(index) != 0
            } else {
                *self.mapped.add(index) != 0
            }
        }
    }
    fn visit(&self, layer: u32, id: u32) {
        unsafe {
            (self.visit)(self.ctx, layer, id);
        }
    }

    // Restore zeroes for the unmapped quadrants of live slab-columns
    // before reissuing uploads lost when a batch was dropped.
    fn clear_columns(&self, g: &Grid) {
        for l in 0..g.tiled {
            let i = l as usize;
            let [w, h, z] = level_size(unsafe { &(*self.t).d }, l);
            let (nx, ny, nz, mut col) =
                unsafe { (*g.mx.add(i), *g.my.add(i), *g.z.add(i), *g.column.add(i)) };
            for plane in 0..nz {
                for row in 0..ny {
                    for x in 0..nx {
                        if unsafe { *self.refs.add(col as usize) } != 0 {
                            let (a, b, c) = (x * g.mw, row * g.mh, plane * g.td);
                            unsafe {
                                (self.clear)(
                                    self.ctx,
                                    l,
                                    a,
                                    b,
                                    c,
                                    g.mw.min(w - a),
                                    g.mh.min(h - b),
                                    g.td.min(z - c),
                                );
                            }
                        }
                        col += 1;
                    }
                }
            }
        }
    }

    fn range(&self, g: &Grid, [lo, hi]: [u64; 2]) {
        let base = unsafe { (*self.t).mem as u64 };
        let end = base.wrapping_add(g.stride.wrapping_mul(u64::from(g.layers)));
        let hi = hi.min(end);
        if lo.max(base) >= hi || g.stride == 0 {
            return;
        }
        let mut pos = lo.saturating_sub(base) & !(TILE - 1);
        while pos < hi - base {
            let layer = (pos / g.stride) as u32;
            let offset = pos % g.stride;
            if offset >= g.tail_offset {
                self.visit(layer, g.tail);
                pos += g.stride - offset;
            } else {
                let mut l = 0;
                while l + 1 < g.tiled as usize && offset >= unsafe { *g.offset.add(l + 1) } {
                    l += 1;
                }
                let tile = unsafe { *g.tile.add(l) + ((offset - *g.offset.add(l)) / TILE) as u32 };
                self.visit(layer, tile);
                pos += TILE;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_walk(
    g: &Grid,
    walk: &Walk,
    whole: i32,
    tiles: *const u32,
    n: usize,
    ranges: *mut [u64; 2],
    nr: i32,
) {
    if !walk.mapped.is_null() && whole == 3 {
        walk.clear_columns(g);
    }
    if !tiles.is_null() {
        for &id in unsafe { slice::from_raw_parts(tiles, n) } {
            if (id as u64) < u64::from(g.layers) * u64::from(g.per_layer)
                && walk.mapped(id as usize)
            {
                walk.visit(id / g.per_layer, id % g.per_layer);
            }
        }
    } else if nr < 0 {
        for layer in 0..g.layers {
            let base = layer as usize * g.per_layer as usize;
            for i in 0..g.per_layer {
                if whole < 2 || walk.mapped(base + i as usize) {
                    walk.visit(layer, i);
                }
            }
        }
    } else if nr > 0 {
        let ranges = unsafe { slice::from_raw_parts_mut(ranges, nr as usize) };
        ranges.sort_unstable_by_key(|r| r[0]);
        let mut span = ranges[0];
        for &range in &ranges[1..] {
            if range[0] > span[1] {
                walk.range(g, span);
                span = range;
            } else {
                span[1] = span[1].max(range[1]);
            }
        }
        walk.range(g, span);
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Alias {
    pool: u64,
    offset: i64,
    d: TexDesc,
}

#[unsafe(no_mangle)]
extern "C" fn tex_alias_key(t: &Texture) -> Alias {
    let mut d = t.d;
    d.flags &= !4; // Image write usage changes the view but not the storage.
    if d.target == 8 {
        d.depth = 6;
    }
    if matches!(d.target, 8 | 9) {
        d.target = 4;
    }
    Alias {
        pool: t.pool as u64,
        offset: t.offset,
        d,
    }
}

#[unsafe(no_mangle)]
extern "C" fn pkg_share_key_from(key: &Alias) -> Alias {
    let mut result = *key;
    let mut pf = 0;
    if unsafe { nvn_fmt_to_mtl(key.d.format, &mut pf, ptr::null_mut()) } == 1 && pf != 0 {
        let linear = pf_srgb_linear(pf as usize);
        result.d.format = -(if linear == 0 { pf } else { linear as u32 } as i32);
    }
    result
}

fn eligible(t: Option<&Texture>, family: bool) -> i32 {
    let Some(t) = t else {
        return 0;
    };
    let d = &t.d;
    let compressed = matches!(d.format, 0x41..=0x50 | 0x79..=0x94);
    i32::from(
        !t.pool.is_null()
            && t.has_layout == 0
            && d.flags & 0x73 == 0
            && d.flags & 12 != 0
            && (!compressed || (!family && d.flags & 8 != 0))
            && d.target == 1
            && d.depth == 1
            && d.levels >= 1
            && d.samples <= 1
            && d.stride == 0,
    )
}

#[unsafe(no_mangle)]
extern "C" fn image_shape(t: Option<&Texture>) -> i32 {
    eligible(t, false)
}

#[unsafe(no_mangle)]
extern "C" fn family_shape(t: Option<&Texture>) -> i32 {
    eligible(t, true)
}

// Two independent intrusive lists index each live description. Callers
// hold g_smu. The renderer still walks siblings in most-recent-first order.
#[repr(C)]
struct Entry {
    t: Texture,
    links: [[*mut Entry; 2]; 2],
}

#[repr(C)]
struct Images {
    serial: *mut Map,
    heads: [*mut Map; 2],
}

impl Images {
    unsafe fn unlink(&self, e: *mut Entry) {
        unsafe {
            let key = [(*e).t.pool as u64, (*e).t.offset as u64];
            for (i, &map) in self.heads.iter().enumerate() {
                let [prev, next] = (*e).links[i];
                if !prev.is_null() {
                    (*prev).links[i][1] = next;
                } else if !next.is_null() {
                    nvn_hm_put(map, key.as_ptr().cast(), next.cast());
                } else {
                    nvn_hm_del(map, key.as_ptr().cast());
                }
                if !next.is_null() {
                    (*next).links[i][0] = prev;
                }
            }
            free(e.cast());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_image_put(m: &Images, e: *mut Entry) {
    unsafe {
        let old = nvn_hm_put(m.serial, ptr::addr_of!((*e).t.serial).cast(), e.cast());
        if !old.is_null() {
            m.unlink(old.cast());
        }
        let key = [(*e).t.pool as u64, (*e).t.offset as u64];
        for (i, &map) in m.heads.iter().enumerate() {
            let head = nvn_hm_put(map, key.as_ptr().cast(), e.cast()).cast::<Entry>();
            (*e).links[i] = [ptr::null_mut(), head];
            if !head.is_null() {
                (*head).links[i][0] = e;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_image_del(m: &Images, serial: u64) {
    unsafe {
        let old = nvn_hm_del(m.serial, ptr::from_ref(&serial).cast());
        if !old.is_null() {
            m.unlink(old.cast());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_tile_image_drop(m: &Images, pool: *const c_void) {
    unsafe {
        let mut e = nvn_hm_del(m.heads[0], ptr::from_ref(&pool).cast()).cast::<Entry>();
        while !e.is_null() {
            let next = (*e).links[0][1];
            let key = [pool as u64, (*e).t.offset as u64];
            nvn_hm_del(m.heads[1], key.as_ptr().cast());
            nvn_hm_del(m.serial, ptr::addr_of!((*e).t.serial).cast());
            free(e.cast());
            e = next;
        }
    }
}
