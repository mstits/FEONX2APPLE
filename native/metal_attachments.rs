// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! CPU planning for storage mirrors and clean attachment clears. The submit
//! thread owns the render queue and holds. The renderer locks the temporary
//! mapping cache and owns every retained Metal object passed through it.

use crate::layout::{TexDesc, TexLayout, g_nvn_fmt_lut, level_info};
use core::{ffi::c_void, mem::MaybeUninit, ptr, slice};

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    magic: u32,
    desc: TexDesc,
    mode: [MaybeUninit<u8>; 4],
    storage: TexLayout,
    mem: *const u8,
    owner: [MaybeUninit<u64>; 3],
    serial: u64,
}

unsafe extern "C" {
    fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
    fn nvn_sparse_read_alias(lo: u64, hi: u64) -> i32;
    // Both encoders pass the same tex_t ABI using different field views.
    fn tex_storage_overlap(a: *const c_void, b: *const c_void) -> i32;
    // The texture transfer module validates the mip and its complete grid.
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
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Span {
    lo: u64,
    hi: u64,
}

impl Span {
    fn overlaps(self, other: Span) -> bool {
        self.lo < other.hi && other.lo < self.hi
    }
}

// The renderer owns allocation and teardown. Calling grow can relocate
// the array, so no borrowed range survives this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gsb_hold(
    data: *mut Span,
    n: i32,
    capacity: i32,
    mut lo: u64,
    size: u64,
    grow: extern "C" fn() -> *mut Span,
) -> i32 {
    let len = n as usize;
    let ranges = if len == 0 {
        &[][..]
    } else {
        unsafe { slice::from_raw_parts(data, len) }
    };
    let mut hi = lo.saturating_add(size);
    let first = ranges.partition_point(|r| r.hi < lo);
    let mut end = first;
    while end < len && ranges[end].lo <= hi {
        lo = lo.min(ranges[end].lo);
        hi = hi.max(ranges[end].hi);
        end += 1;
    }
    let data = if first == end && n == capacity {
        grow()
    } else {
        data
    };
    unsafe {
        if end != first + 1 && end < len {
            ptr::copy(data.add(end), data.add(first + 1), len - end);
        }
        data.add(first).write(Span { lo, hi });
    }
    (len - (end - first) + 1) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gsb_held(data: *const Span, n: i32, lo: u64, size: u64) -> i32 {
    let ranges = unsafe { slice::from_raw_parts(data, n as usize) };
    let hi = lo.saturating_add(size);
    if hi <= ranges[0].lo || lo >= ranges[ranges.len() - 1].hi {
        return 0;
    }
    let i = ranges.partition_point(|r| r.hi <= lo);
    i32::from(ranges.get(i).is_some_and(|r| r.lo < hi))
}

#[repr(C)]
struct Region {
    x: i32,
    y: i32,
    z: i32,
    width: i32,
    height: i32,
    depth: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Geometry {
    base: u64,
    layer_stride: u64,
    xb0: u32,
    xb1: u32,
    by0: u32,
    rows: u32,
    th: u32,
    td: u32,
    columns: u32,
    blocks_y: u32,
    volume: u32,
    z0: u32,
    linear: u32,
    bpb: u32,
    level: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Geometry {
    // Clip the requested box, then widen it to whole compression blocks.
    fn new(
        t: &Texture,
        level: u32,
        first: u32,
        count: u32,
        region: Option<&Region>,
    ) -> Option<Self> {
        let d = &t.desc;
        let fmt = g_nvn_fmt_lut.get(d.format as usize)?;
        if count == 0 || fmt.bpb == 0 || level >= d.levels.max(1) || level >= 32 {
            return None;
        }
        let (bw, bh, bpb) = (u32::from(fmt.bw), u32::from(fmt.bh), u32::from(fmt.bpb));
        let w = (d.width >> level).max(1) as i32;
        let h = (d.height >> level).max(1) as i32;
        let (x, y, right, bottom) = match region {
            Some(r) => (
                r.x.max(0),
                r.y.max(0),
                r.x.saturating_add(r.width).min(w),
                r.y.saturating_add(r.height).min(h),
            ),
            None => (0, 0, w, h),
        };
        if right <= x || bottom <= y {
            return None;
        }
        let bx = x as u32 / bw;
        let by = y as u32 / bh;
        let bx_end = (right as u32).div_ceil(bw);
        let by_end = (bottom as u32).div_ceil(bh);
        let mut g = Self {
            level,
            bpb,
            x: (bx * bw) as i32,
            y: (by * bh) as i32,
            width: ((bx_end * bw).min(w as u32) - bx * bw) as i32,
            height: ((by_end * bh).min(h as u32) - by * bh) as i32,
            xb0: bx.checked_mul(bpb)?,
            xb1: bx_end.checked_mul(bpb)?,
            by0: by,
            rows: by_end - by,
            ..Self::default()
        };
        if d.flags & 0x10 != 0 {
            if d.target != 1
                || level != 0
                || first != 0
                || count != 1
                || bw != 1
                || bh != 1
                || d.height == 0
            {
                return None;
            }
            let pitch = t.storage.layer_size / u64::from(d.height);
            g.linear = pitch.try_into().ok()?;
            return (g.xb1 <= g.linear && pitch * u64::from(by_end) <= t.storage.size).then_some(g);
        }
        let volume = d.target == 2;
        let mut row = 0;
        let mut rows = 0;
        let mut slices = 0;
        let mut bytes = 0;
        let layer = if volume { 0 } else { first };
        if unsafe {
            nvn_deswizzle_geom(
                d,
                level,
                layer,
                &mut row,
                &mut rows,
                &mut slices,
                &mut g.base,
                &mut g.th,
                &mut g.td,
                &mut bytes,
            )
        } != 0
            || bytes != bpb
            || g.xb1 > row
            || by_end > rows
        {
            return None;
        }
        let (storage, columns, ..) = level_info(d, level)?;
        if volume {
            if first.wrapping_add(count) > slices {
                return None;
            }
            g.volume = 1;
            g.z0 = first;
        } else if slices != 1 || g.td != 0 || first.wrapping_add(count) > storage.layers {
            return None;
        }
        g.layer_stride = storage.layer_size;
        g.columns = columns.max(row.div_ceil(64));
        g.blocks_y = rows.div_ceil(8 << g.th);
        Some(g)
    }

    // Bound all destination bytes touched by one dispatch. A tiled image
    // can start and end in separate depth blocks of the same mip.
    fn span(&self, size: u64, count: u32) -> Span {
        let whole = Span { lo: 0, hi: size };
        if size == 0 || self.rows == 0 || count == 0 || self.xb1 <= self.xb0 {
            return whole;
        }
        let last = self.by0 + self.rows - 1;
        let layers = u64::from(count - 1) * self.layer_stride;
        let (lo, hi) = if self.linear != 0 {
            let pitch = u64::from(self.linear);
            (
                u64::from(self.by0) * pitch + u64::from(self.xb0 & !15),
                layers + u64::from(last) * pitch + u64::from(self.xb1),
            )
        } else {
            let block = 512u64 << (self.th + self.td);
            let at = |x: u32, y: u32, z: u32| {
                let plane = u64::from(z >> self.td) * u64::from(self.blocks_y);
                let row = plane + u64::from(y >> (3 + self.th));
                (row * u64::from(self.columns) + u64::from(x >> 6)) * block
            };
            let z = if self.volume != 0 {
                self.z0 + count - 1
            } else {
                0
            };
            (
                at(self.xb0, self.by0, self.z0),
                at(self.xb1 - 1, last, z) + block + if self.volume == 0 { layers } else { 0 },
            )
        };
        let lo = self.base + lo;
        let hi = (self.base + hi).min(size);
        if lo < hi { Span { lo, hi } } else { whole }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gsb_geom(
    t: &Texture,
    level: u32,
    first: u32,
    count: u32,
    region: *const Region,
    out: *mut Geometry,
) -> i32 {
    let Some(g) = Geometry::new(t, level, first, count, unsafe { region.as_ref() }) else {
        return -1;
    };
    unsafe { out.write(g) };
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Band {
    span: Span,
    y: u32,
    rows: u32,
}

// Index zero is the entire copy. Split only when an unwired mapping can
// avoid a horizontal gap and there are at most nine bands to encode.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gsb_bands(size: u64, g: &Geometry, count: u32, out: *mut Band) -> i32 {
    const SMALL: u64 = 256 << 10;
    let span = if size > SMALL {
        g.span(size, count)
    } else {
        Span { lo: 0, hi: size }
    };
    unsafe {
        out.write(Band {
            span,
            y: g.by0,
            rows: g.rows,
        })
    };
    if size <= SMALL
        || g.linear != 0
        || g.volume != 0
        || count != 1
        || g.rows == 0
        || g.xb1 <= g.xb0
    {
        return 0;
    }
    let shift = 3 + g.th;
    let first = g.by0 >> shift;
    let last = (g.by0 + g.rows - 1) >> shift;
    if !(1..=8).contains(&(last - first)) || ((g.xb1 - 1) >> 6) - (g.xb0 >> 6) + 1 >= g.columns {
        return 0;
    }
    for i in first..=last {
        let y = g.by0.max(i << shift);
        let rows = (g.by0 + g.rows).min((i + 1) << shift) - y;
        let part = Geometry { by0: y, rows, ..*g };
        let band = Band {
            span: part.span(size, 1),
            y,
            rows,
        };
        unsafe { out.add((i - first + 1) as usize).write(band) };
    }
    (last - first + 1) as i32
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Temporary {
    span: Span,
    fence: u64,
    dead: i32,
    buffer: *mut c_void,
}

unsafe fn mappings<'a>(data: *mut Temporary, count: i32) -> &'a mut [Temporary] {
    if count == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(data, count as usize) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gsb_retire(
    data: *mut Temporary,
    count: &mut i32,
    done: u64,
    drops: *mut *mut c_void,
) -> i32 {
    let entries = unsafe { mappings(data, *count) };
    let mut n = 0;
    for i in 0..entries.len() {
        if n < 64 && entries[i].fence <= done {
            unsafe { drops.add(n).write(entries[i].buffer) };
            n += 1;
        } else if n != 0 {
            entries[i - n] = entries[i];
        }
    }
    *count -= n as i32;
    n as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gsb_drop(data: *mut Temporary, count: i32, lo: u64, hi: u64) {
    for entry in unsafe { mappings(data, count) } {
        if entry.span.overlaps(Span { lo, hi }) {
            entry.dead = 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gsb_reuse(
    data: *mut Temporary,
    count: i32,
    lo: u64,
    hi: u64,
    fence: u64,
) -> *const Temporary {
    for entry in unsafe { mappings(data, count) } {
        if entry.dead == 0 && entry.span.lo <= lo && hi <= entry.span.hi {
            entry.fence = entry.fence.max(fence);
            return entry;
        }
    }
    ptr::null()
}

const MIRRORS: usize = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct Mirror {
    texture: Texture,
    object: *mut c_void,
    level: u32,
    first: u32,
    count: u32,
    span: Span,
}

impl Mirror {
    fn end(&self) -> u32 {
        self.first.wrapping_add(self.count)
    }

    fn aliases(&self, t: &Texture) -> bool {
        unsafe {
            tex_storage_overlap(ptr::from_ref(&self.texture).cast(), ptr::from_ref(t).cast()) != 0
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rtmd_hits(entries: *const Mirror, n: i32, env: Span, query: Span) -> i32 {
    if n == 0 || query.hi <= query.lo {
        return 0;
    }
    let active = unsafe { slice::from_raw_parts(entries, n as usize) };
    if unsafe { nvn_sparse_alias(query.lo, query.hi) } != 0
        && active
            .iter()
            .any(|m| unsafe { nvn_sparse_read_alias(m.span.lo, m.span.hi) != 0 })
    {
        return 1;
    }
    i32::from(env.overlaps(query) && active.iter().any(|m| m.span.overlaps(query)))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rtmd_overlap(
    entries: *const Mirror,
    n: i32,
    t: *const Texture,
    aliases_only: i32,
) -> i32 {
    if n == 0 {
        return 0;
    }
    let Some(t) = (unsafe { t.as_ref() }) else {
        return 0;
    };
    let active = unsafe { slice::from_raw_parts(entries, n as usize) };
    i32::from(active.iter().any(|m| {
        if m.texture.serial == t.serial {
            aliases_only == 0
        } else {
            m.aliases(t)
        }
    }))
}

// Return 1 for a covered write, -1 if the queue must be drained before
// insertion, or 0 for a new write. Each removed record owns one retain.
// Object releases happen in the renderer, in the original queue order.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rtmd_merge(
    entries: *mut Mirror,
    count: &mut i32,
    new: &mut Mirror,
    release: extern "C" fn(*mut c_void),
) -> i32 {
    let mut active = unsafe { slice::from_raw_parts_mut(entries, *count as usize) };
    let mut end = new.end();
    let mut candidate = false;
    for m in active.iter() {
        if m.texture.serial == new.texture.serial {
            if m.object != new.object {
                return -1;
            }
            if m.level == new.level {
                if m.first <= new.first && end <= m.end() {
                    return 1;
                }
                candidate |= m.first <= end && new.first <= m.end();
            }
        } else if m.aliases(&new.texture) {
            return -1;
        }
    }
    // Merging a later slice can bridge an earlier gap. Iterate to closure.
    while candidate {
        let mut kept = 0;
        for i in 0..active.len() {
            let m = &active[i];
            if m.texture.serial == new.texture.serial
                && m.object == new.object
                && m.level == new.level
                && m.first <= end
                && new.first <= m.end()
            {
                new.first = new.first.min(m.first);
                end = end.max(m.end());
                release(m.object);
            } else {
                if kept != i {
                    active[kept] = active[i];
                }
                kept += 1;
            }
        }
        candidate = kept < active.len() && kept != 0;
        active = &mut active[..kept];
    }
    new.count = end.wrapping_sub(new.first);
    *count = active.len() as i32;
    if active.len() == MIRRORS { -1 } else { 0 }
}

#[repr(C)]
struct Plan {
    geometry: Geometry,
    pitch: usize,
    image: usize,
    offset: usize,
    batch_size: usize,
    batch_end: i32,
    index: i32,
    shift: i32,
    ok: i32,
}

type Prepare = extern "C" fn(&Mirror, *mut Geometry, *mut i32) -> i32;

// Pack valid entries densely. Offsets are 256-byte aligned, and the first
// record carries the exclusive end and byte count for its batch. A single
// oversized image is still eligible for its own staging allocation.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rtmd_plan(
    entries: *const Mirror,
    n: i32,
    plans: *mut Plan,
    prepare: Prepare,
) -> i32 {
    const CAP: usize = 8 << 20;
    let mut start = 0;
    let mut total = 0usize;
    let mut valid = 0;
    for (i, m) in unsafe { slice::from_raw_parts(entries, n as usize) }
        .iter()
        .enumerate()
    {
        if m.count == 0 || m.object.is_null() {
            continue;
        }
        let mut g = MaybeUninit::uninit();
        let mut shift = 0;
        if prepare(m, g.as_mut_ptr(), &mut shift) == 0 {
            continue;
        }
        let geometry = unsafe { g.assume_init() };
        let pitch = ((geometry.xb1 - (geometry.xb0 & !15)) as usize + 15) & !15;
        let image = pitch.wrapping_mul(geometry.rows as usize);
        let padded = image.wrapping_mul(m.count as usize).wrapping_add(255) & !255;
        if valid != start && total.wrapping_add(padded) > CAP {
            start = valid;
            total = 0;
        }
        let plan = Plan {
            geometry,
            pitch,
            image,
            offset: total,
            batch_size: 0,
            batch_end: 0,
            index: i as i32,
            shift,
            ok: 1,
        };
        unsafe { plans.add(valid).write(plan) };
        total = total.wrapping_add(padded);
        valid += 1;
        unsafe {
            (*plans.add(start)).batch_size = total;
            (*plans.add(start)).batch_end = valid as i32;
        }
    }
    valid as i32
}

#[repr(C)]
#[derive(Default)]
struct DepthClear {
    object: *const c_void,
    depth: f64,
    stencil: u32,
    depth_ok: u8,
    stencil_ok: u8,
    depth_dirty: [u32; 2],
    stencil_dirty: [u32; 2],
}

#[repr(C)]
#[derive(Default)]
struct ColorClear {
    object: *const c_void,
    rgba: [f64; 4],
    valid: u8,
}

#[repr(C)]
struct ClearCache<T, const N: usize> {
    entries: [T; N],
}

impl<T: Default, const N: usize> ClearCache<T, N> {
    fn find(
        &mut self,
        next: &mut u32,
        key: *const c_void,
        create: bool,
        object: impl Fn(&mut T) -> &mut *const c_void,
    ) -> *mut c_void {
        if key.is_null() {
            return ptr::null_mut();
        }
        let mut free = None;
        for (i, entry) in self.entries.iter_mut().enumerate() {
            let current = *object(entry);
            if current == key {
                return ptr::from_mut(entry).cast();
            }
            if current.is_null() && free.is_none() {
                free = Some(i);
            }
        }
        if !create {
            return ptr::null_mut();
        }
        let index = free.unwrap_or_else(|| {
            let index = *next as usize % N;
            *next = next.wrapping_add(1);
            index
        });
        let slot = &mut self.entries[index];
        *slot = T::default();
        *object(slot) = key;
        ptr::from_mut(slot).cast()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_cc_find(
    cache: *mut c_void,
    color: i32,
    next: &mut u32,
    key: *const c_void,
    create: i32,
) -> *mut c_void {
    if color != 0 {
        let colors = unsafe { &mut *cache.cast::<ClearCache<ColorClear, 64>>() };
        colors.find(next, key, create != 0, |e| &mut e.object)
    } else {
        let depths = unsafe { &mut *cache.cast::<ClearCache<DepthClear, 16>>() };
        depths.find(next, key, create != 0, |e| &mut e.object)
    }
}

type Scan = extern "C" fn(usize, usize, *mut usize, *mut usize) -> i32;

// The dirty depth/stencil box constrains both clear-only passes and
// draw-based area shrinking. A mismatched clear always needs every tile.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_cc_extent(
    cache: *const DepthClear,
    mask: u32,
    depth: f64,
    stencil: u32,
    width: usize,
    height: usize,
    scan: Option<Scan>,
    out: *mut [usize; 2],
) -> i32 {
    let mut dirty = [0; 2];
    if mask != 0 {
        let Some(c) = (unsafe { cache.as_ref() }) else {
            return 0;
        };
        if mask & 1 != 0 {
            if c.depth_ok == 0 || c.depth != depth {
                return 0;
            }
            dirty = c.depth_dirty;
        }
        if mask & 2 != 0 {
            if c.stencil_ok == 0 || c.stencil != stencil {
                return 0;
            }
            dirty[0] = dirty[0].max(c.stencil_dirty[0]);
            dirty[1] = dirty[1].max(c.stencil_dirty[1]);
        }
    }
    let mut w = 0;
    let mut h = 0;
    if let Some(scan) = scan {
        if scan(width, height, &mut w, &mut h) == 0 {
            return 0;
        }
    } else if dirty.contains(&0) {
        return 0;
    }
    w = w.max(dirty[0] as usize);
    h = h.max(dirty[1] as usize);
    if w.wrapping_mul(h).wrapping_mul(2) > width.wrapping_mul(height) {
        return 0;
    }
    unsafe { out.write([w, h]) };
    1
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && core::mem::offset_of!(Texture, serial) == 120);
    assert!(size_of::<Geometry>() == 88 && size_of::<Band>() == 24);
    assert!(size_of::<Temporary>() == 40 && size_of::<Mirror>() == 168);
    assert!(size_of::<Plan>() == 136);
    assert!(size_of::<ClearCache<DepthClear, 16>>() == 640);
    assert!(size_of::<ClearCache<ColorClear, 64>>() == 3072);
};
