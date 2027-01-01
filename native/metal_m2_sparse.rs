// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN upload staging and placement-sparse tile updates. The replay thread owns
//! each scan. It holds g_sp_mu while walking the grid. Metal resources remain
//! strongly held by the batch and command records until their normal retirement.

use crate::layout::{TexDesc, TexLayout};
use core::{ffi::c_void, mem::MaybeUninit, ptr};

type Object = *mut c_void;
const TILE: usize = 65536;
const SLICE_GROUP: u32 = 16;
const HEAP_TILES: u32 = 1024;
const HEAP_GROUPS: u32 = 256;

#[repr(C)]
struct Texture {
    magic: u32,
    d: TexDesc,
    swizzle: [MaybeUninit<u8>; 4],
    layout: TexLayout,
    mem: *const u8,
    pool: Object,
    offset: i64,
    package: [MaybeUninit<u8>; 8],
    serial: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Grid {
    x: *const u32,
    y: *const u32,
    z: *const u32,
    tile: *const u32,
    offset: *const u64,
    mx: *const u32,
    my: *const u32,
    column: *const u32,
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

#[repr(C)]
struct SharedTile {
    address: usize,
    stamp: u64,
    refs: u32,
    format: i32,
    drawn: u8,
}

#[repr(C)]
struct Scan {
    batch: *mut Batch,
    sparse: Object,
    texture: *const Texture,
    grid: Grid,
    slots: *mut u32,
    columns: *mut u32,
    mapped: *mut u8,
    undrawn: *mut u8,
    refs: *mut u16,
    counts: *mut u64,
    tile: *mut u8,
    tail: *mut u8,
    stamp: u64,
    generation: u64,
    previous: u64,
    uploaded: u64,
    unmapped: u64,
    zero_bytes: usize,
    off: usize,
    bw: u32,
    bh: u32,
    bpb: u32,
    gpu: i32,
    force: i32,
    barrier: i32,
    blitted: i32,
    heaps: u32,
}

#[repr(C)]
struct Mapping {
    unmap: usize,
    origin: [usize; 3],
    size: [usize; 3],
    level: usize,
    layer: usize,
    offset: usize,
}

#[repr(C)]
struct TileApi {
    allocate: unsafe extern "C" fn(*mut u32) -> i32,
    allocate_group: unsafe extern "C" fn(*mut u32) -> i32,
    release: unsafe extern "C" fn(u32),
    release_group: unsafe extern "C" fn(u32),
    entry: unsafe extern "C" fn(u32) -> *mut SharedTile,
    find: unsafe extern "C" fn(usize, i32) -> u32,
    put: unsafe extern "C" fn(u32),
    clear: unsafe extern "C" fn(Object, u32),
    contig: unsafe extern "C" fn(Object, u32, usize),
    range: unsafe extern "C" fn(Object, u32, Object, u64, u64),
    grid: unsafe extern "C" fn(Object) -> Grid,
    zero: unsafe extern "C" fn(usize) -> Id,
    lost: unsafe extern "C" fn(Id) -> i32,
    collect: unsafe extern "C" fn(Id, *const u64, i32, *mut u32, usize, *mut *mut u32) -> usize,
    lock: Id,
    heaps: *const Id,
    slabs: *const Id,
    lost_count: *const AtomicI32,
    frame: *const AtomicU64,
    live: *const u64,
    peak: *const u64,
    slab_live: *const u64,
    slab_peak: *const u64,
    shared: *const u64,
}

unsafe extern "C" {
    static feo_m2_tiles: TileApi;
    fn feo_m2_queue_tiles(tex: Id, heap: Id, ops: *mut Mapping, n: usize);
    fn feo_m2_sparse_error(code: i32, level: u32, format: i32);
    fn realloc(p: Object, n: usize) -> Object;
    fn tex_lsize(t: *const c_void, l: u32, w: *mut u32, h: *mut u32, d: *mut u32);
    fn nvn_sparse_tile_state(pool: Object, a: u64, n: u64, generation: u64, stamp: u64) -> i32;
    fn nvn_sparse_tile_phys(pool: Object, a: u64) -> *const u8;
    fn nvn_sparse_protect_tile(pool: Object, a: u64, n: u64);
    fn nvn_sparse_copy(pool: *const c_void, dst: *mut u8, a: u64, n: u64) -> u64;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_since(addr: usize, len: usize, stamp: u64) -> i32;
    fn nvn_dirty_protect_sparse(addr: usize, len: usize);
    fn nvn_deswizzle_from(
        d: *const TexDesc,
        level: u32,
        layer: u32,
        src: *const u8,
        base: u64,
        dst: *mut u8,
        pitch: usize,
    ) -> i32;
    fn nvn_deswizzle_tile(
        d: *const TexDesc,
        l: u32,
        x: u32,
        y: u32,
        src: *const u8,
        dst: *mut u8,
        pitch: usize,
        w: *mut u32,
        h: *mut u32,
    ) -> i32;
    fn nvn_deswizzle_tile_3d(
        d: *const TexDesc,
        l: u32,
        x: u32,
        y: u32,
        z: u32,
        src: *const u8,
        dst: *mut u8,
        pitch: usize,
        image: usize,
        w: *mut u32,
        h: *mut u32,
        nz: *mut u32,
    ) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Size([usize; 3]);

impl From<[u32; 3]> for Size {
    fn from(v: [u32; 3]) -> Self {
        Self(v.map(|n| n as usize))
    }
}

impl Texture {
    fn size(&self, l: u32) -> [u32; 3] {
        let (mut w, mut h, mut d) = (0, 0, 0);
        unsafe { tex_lsize(ptr::from_ref(self).cast(), l, &mut w, &mut h, &mut d) };
        [w, h, d]
    }
}

#[derive(Clone, Copy)]
struct Tile {
    level: u32,
    layer: u32,
    index: u32,
    pos: [u32; 3],
    addr: u64,
    bytes: u64,
    tail: bool,
}

impl Scan {
    // The walker validates the layer and the tile index against this exact
    // grid. A mip tail is one tile with its own (possibly smaller) byte span.
    fn locate(&self, layer: u32, i: u32) -> Tile {
        let g = &self.grid;
        let base = unsafe { (*self.texture).mem as u64 }.wrapping_add(u64::from(layer) * g.stride);
        let index = layer.wrapping_mul(g.per_layer).wrapping_add(i);
        if i == g.tail {
            return Tile {
                level: g.tiled,
                layer,
                index,
                pos: [0; 3],
                addr: base.wrapping_add(g.tail_offset),
                bytes: g.stride - g.tail_offset,
                tail: true,
            };
        }
        unsafe {
            let mut l = 0;
            while l + 1 < g.tiled as usize && i >= *g.tile.add(l + 1) {
                l += 1;
            }
            let j = i - *g.tile.add(l);
            let nx = *g.x.add(l);
            let ny = *g.y.add(l);
            let row = j / nx;
            Tile {
                level: l as u32,
                layer,
                index,
                pos: [j % nx, row % ny, row / ny],
                addr: base
                    .wrapping_add(*g.offset.add(l))
                    .wrapping_add(u64::from(j) * TILE as u64),
                bytes: TILE as u64,
                tail: false,
            }
        }
    }

    fn record(&self, t: Tile, at: [u32; 3], depth: u32, slot: Option<u32>) {
        let slab = !self.mapped.is_null();
        let (capacity, scale) = if slab {
            (HEAP_GROUPS, SLICE_GROUP)
        } else {
            (HEAP_TILES, 1)
        };
        let op = Mapping {
            unmap: usize::from(slot.is_none()),
            origin: at.map(|n| n as usize),
            size: [1, 1, depth as usize],
            level: t.level as usize,
            layer: t.layer as usize,
            offset: (slot.unwrap_or(0) % capacity * scale) as usize,
        };
        unsafe {
            batch_record(
                self.batch,
                slot.map_or(self.heaps, |s| s / capacity),
                slab.into(),
                op,
            )
        }
    }

    fn protect(&self, t: Tile) {
        unsafe {
            let pool = (*self.texture).pool;
            (feo_m2_tiles.range)(self.sparse, t.index, pool, t.addr, t.bytes);
            nvn_sparse_protect_tile(pool, t.addr, t.bytes);
        }
    }

    fn pitch(&self, [w, h, _]: [u32; 3]) -> (usize, usize) {
        let row = w.div_ceil(self.bw) as usize * self.bpb as usize;
        (row, row * h.div_ceil(self.bh) as usize)
    }

    fn zero(&mut self, l: u32, origin: [u32; 3], size: [u32; 3]) {
        if self.zero_bytes == 0 || size.contains(&0) {
            return;
        }
        let (row, img) = self.pitch(size);
        if img * size[2] as usize > self.zero_bytes {
            return;
        }
        unsafe {
            batch_copy(
                self.batch,
                1,
                0,
                row,
                img,
                size.into(),
                0,
                l as usize,
                origin.into(),
            )
        }
        self.blitted = 1;
    }

    fn upload_tail(&mut self, t: Tile) {
        let tex = unsafe { &*self.texture };
        unsafe {
            self.tail = realloc(self.tail.cast(), t.bytes as usize).cast();
            if self.tail.is_null() {
                feo_m2_sparse_error(0, 0, 0);
                return;
            }
            nvn_sparse_copy(tex.pool, self.tail, t.addr, t.bytes);
        }
        let base = u64::from(t.layer) * self.grid.stride + self.grid.tail_offset;
        for level in t.level..self.grid.levels {
            let size = tex.size(level);
            let (row, img) = self.pitch(size);
            let bytes = img * size[2] as usize;
            unsafe {
                let dst = batch_stage(self.batch, bytes, &mut self.off);
                if nvn_deswizzle_from(&tex.d, level, t.layer, self.tail, base, dst, row) != 0 {
                    feo_m2_sparse_error(147, level, tex.d.format);
                    break;
                }
                batch_copy(
                    self.batch,
                    0,
                    self.off,
                    row,
                    img,
                    size.into(),
                    t.layer as usize,
                    level as usize,
                    Size([0; 3]),
                );
            }
            self.off += (bytes + 255) & !255;
            if !self.mapped.is_null() {
                self.blitted = 1
            }
        }
        self.uploaded += 1;
    }

    fn upload_tile(&mut self, t: Tile, src: *const u8, origin: [u32; 3], extent: [u32; 3]) -> bool {
        let tex = unsafe { &*self.texture };
        let [x, y, z] = t.pos;
        let row = (self.grid.tw / self.bw) as usize * self.bpb as usize;
        let mut img = row * (self.grid.th / self.bh) as usize;
        let (mut width, mut rows, mut depth) = (0, 0, 1);
        let slab = !self.mapped.is_null();
        unsafe {
            if src.is_null() {
                nvn_sparse_copy(tex.pool, self.tile, t.addr, TILE as u64);
            } else {
                ptr::copy_nonoverlapping(src, self.tile, TILE)
            }
            let dst = batch_stage(self.batch, TILE, &mut self.off);
            let err = if slab {
                nvn_deswizzle_tile_3d(
                    &tex.d, t.level, x, y, z, self.tile, dst, row, img, &mut width, &mut rows,
                    &mut depth,
                )
            } else {
                let rc = nvn_deswizzle_tile(
                    &tex.d, t.level, x, y, self.tile, dst, row, &mut width, &mut rows,
                );
                img = row * rows as usize;
                rc
            };
            if err != 0 {
                feo_m2_sparse_error(148, t.level, tex.d.format);
                return false;
            }
            if width != 0 && rows != 0 && depth != 0 {
                batch_copy(
                    self.batch,
                    self.barrier << 1,
                    self.off,
                    row,
                    img,
                    extent.into(),
                    t.layer as usize,
                    t.level as usize,
                    origin.into(),
                );
                if slab {
                    self.blitted = 1;
                    self.barrier = 0;
                }
            }
        }
        self.off += TILE;
        self.uploaded += 1;
        true
    }

    // A shared physical tile is addressed directly. A virtual address may
    // already name a different page by the time the guest memory is copied.
    fn visit_2d(&mut self, layer: u32, i: u32) {
        let t = self.locate(layer, i);
        let tex = unsafe { &*self.texture };
        let st = unsafe {
            nvn_sparse_tile_state(tex.pool, t.addr, t.bytes, self.generation, self.previous)
        }
        .max(0);
        let sl = unsafe { self.slots.add(t.index as usize) };
        let count = unsafe { self.counts.add(t.level as usize) };
        let [tx, ty, _] = t.pos;
        let (tw, th) = (self.grid.tw, self.grid.th);
        let origin = [tx * tw, ty * th, 0];
        let [lw, lh, _] = tex.size(if t.tail { 0 } else { t.level });
        let mapped = st & 1 != 0;
        let p = if mapped && !t.tail && origin[0] + tw <= lw && origin[1] + th <= lh {
            unsafe { nvn_sparse_tile_phys(tex.pool, t.addr) }
        } else {
            ptr::null()
        };
        let api = unsafe { &feo_m2_tiles };
        unsafe {
            if *sl != 0 {
                let slot = *sl - 1;
                let e = &*(api.entry)(slot);
                if !mapped || e.address != p as usize || (!p.is_null() && e.format != tex.d.format)
                {
                    self.record(t, t.pos, 1, None);
                    (api.release)(slot);
                    *sl = 0;
                    *count -= 1;
                    self.unmapped += u64::from(!mapped);
                    if self.gpu == 0 {
                        (api.clear)(self.sparse, t.index)
                    }
                } else if self.gpu != 0
                    || if e.drawn != 0 {
                        nvn_dirty_since(p as usize, TILE, e.stamp) == 0
                    } else {
                        self.force == 0
                            && if p.is_null() {
                                st & 2 == 0
                            } else {
                                nvn_dirty_since(p as usize, TILE, e.stamp) == 0
                            }
                    }
                {
                    return;
                }
            }
            if !mapped {
                return;
            }
            if *sl == 0 {
                let mut slot = if p.is_null() {
                    u32::MAX
                } else {
                    (api.find)(p as usize, tex.d.format)
                };
                let fresh = slot == u32::MAX;
                if fresh {
                    if (api.allocate)(&mut slot) == 0 {
                        return;
                    }
                } else {
                    (*(api.entry)(slot)).refs += 1
                }
                if slot / HEAP_TILES >= self.heaps {
                    feo_m2_sparse_error(146, 0, 0);
                    (api.release)(slot);
                    return;
                }
                self.record(t, t.pos, 1, Some(slot));
                *sl = slot + 1;
                *count += 1;
                *self.undrawn = 1;
                if fresh && !p.is_null() {
                    let e = &mut *(api.entry)(slot);
                    e.address = p as usize;
                    e.format = tex.d.format;
                    e.stamp = nvn_dirty_now();
                    (api.put)(slot);
                }
                if self.gpu != 0 {
                    if fresh && !p.is_null() {
                        nvn_dirty_protect_sparse(p as usize, TILE)
                    }
                    self.uploaded += 1;
                    return;
                }
                if !p.is_null() {
                    (api.contig)(self.sparse, t.index, p as usize)
                }
                if !fresh {
                    let e = &*(api.entry)(slot);
                    if e.drawn != 0 && nvn_dirty_since(p as usize, TILE, e.stamp) == 0 {
                        return;
                    }
                }
            }
            if p.is_null() {
                self.protect(t)
            } else {
                nvn_dirty_protect_sparse(p as usize, TILE)
            }
            if t.tail {
                self.upload_tail(t)
            } else if self.upload_tile(
                t,
                p,
                origin,
                [
                    tw.min(lw.wrapping_sub(origin[0])),
                    th.min(lh.wrapping_sub(origin[1])),
                    1,
                ],
            ) && !p.is_null()
            {
                (*(api.entry)(*sl - 1)).stamp = self.stamp;
            }
        }
    }

    // Allocate a whole column before publishing any mapping. A short last
    // slab or a failed second allocation must never expose a half-column.
    fn map_column(&self, t: Tile, slots: *mut u32, pos: [u32; 3], depth: u32) -> bool {
        let api = unsafe { &feo_m2_tiles };
        let n = depth.div_ceil(SLICE_GROUP) as usize;
        let mut got = [0u32; 2];
        for i in 0..n {
            let ok = unsafe { (api.allocate_group)(&mut got[i]) } != 0;
            if !ok || got[i] / HEAP_GROUPS >= self.heaps {
                unsafe {
                    if ok {
                        feo_m2_sparse_error(146, 0, 0);
                        (api.release_group)(got[i]);
                    }
                    for &slot in &got[..i] {
                        (api.release_group)(slot)
                    }
                }
                return false;
            }
        }
        for (u, &slot) in got[..n].iter().enumerate() {
            let z = u as u32 * SLICE_GROUP;
            self.record(
                t,
                [pos[0], pos[1], pos[2] + z],
                (depth - z).min(SLICE_GROUP),
                Some(slot),
            );
            unsafe { slots.add(u).write(slot + 1) }
        }
        true
    }

    fn visit_3d(&mut self, i: u32) {
        let t = self.locate(0, i);
        let tex = unsafe { &*self.texture };
        let g = &self.grid;
        let l = t.level as usize;
        let [x, y, z] = t.pos;
        let [w, h, d] = tex.size(t.level);
        let origin = [x * g.tw, y * g.th, z * g.td];
        let extent = [
            g.tw.min(w.wrapping_sub(origin[0])),
            g.th.min(h.wrapping_sub(origin[1])),
            g.td.min(d.wrapping_sub(origin[2])),
        ];
        let (col, pos, depth) = if t.tail {
            (g.columns - 1, [0; 3], 1)
        } else {
            let mx = x / (g.mw / g.tw);
            let my = y / (g.mh / g.th);
            let col = unsafe { *g.column.add(l) + (z * *g.my.add(l) + my) * *g.mx.add(l) + mx };
            (col, [mx, my, origin[2]], extent[2])
        };
        let st = unsafe {
            nvn_sparse_tile_state(tex.pool, t.addr, t.bytes, self.generation, self.previous)
        }
        .max(0);
        unsafe {
            let slots = g.td / SLICE_GROUP;
            let cs = self.columns.add(col as usize * slots as usize);
            let rc = self.refs.add(col as usize);
            let mapped = self.mapped.add(i as usize);
            let count = self.counts.add(l);
            if st & 1 == 0 {
                if *mapped == 0 {
                    return;
                }
                *mapped = 0;
                *count -= 1;
                self.unmapped += 1;
                if self.gpu == 0 {
                    (feo_m2_tiles.clear)(self.sparse, i)
                }
                *rc -= 1;
                if *rc == 0 {
                    for u in 0..slots {
                        let slot = cs.add(u as usize);
                        if *slot != 0 {
                            let off = u * SLICE_GROUP;
                            self.record(
                                t,
                                [pos[0], pos[1], pos[2] + off],
                                (depth - off).min(SLICE_GROUP),
                                None,
                            );
                            (feo_m2_tiles.release_group)(*slot - 1);
                            *slot = 0;
                        }
                    }
                } else if self.gpu == 0 {
                    self.zero(t.level, origin, extent);
                }
                return;
            }
            if *mapped != 0 {
                if self.gpu != 0 || (self.force == 0 && st & 2 == 0) {
                    return;
                }
            } else {
                if *rc == 0 {
                    if !self.map_column(t, cs, pos, depth) {
                        return;
                    }
                    if !t.tail {
                        let mx = pos[0] * g.mw;
                        let my = pos[1] * g.mh;
                        self.zero(
                            t.level,
                            [mx, my, pos[2]],
                            [
                                g.mw.min(w.wrapping_sub(mx)),
                                g.mh.min(h.wrapping_sub(my)),
                                depth,
                            ],
                        );
                        self.barrier = 1;
                    }
                }
                *rc += 1;
                *mapped = 1;
                *count += 1;
                if self.gpu != 0 {
                    self.uploaded += 1;
                    return;
                }
            }
        }
        self.protect(t);
        if t.tail {
            self.upload_tail(t)
        } else {
            self.upload_tile(t, ptr::null(), origin, extent);
        }
    }
}

const _: () = {
    assert!(size_of::<Texture>() == 128);

    assert!(size_of::<Mapping>() == 80);
    assert!(size_of::<TileApi>() == 24 * 8);
    assert!(size_of::<Grid>() == 128);
};

// All Objective-C objects in this table are borrowed. An upload batch holds
// zero-copy sources, parameter blocks and integer views through completion.
// A split inside up_alloc requires a fresh source in the new batch.
#[repr(C)]
struct UploadApi {
    gpu: *const i32,
    dispatched: *mut i32,
    untracked: *mut i32,
    blits: *mut i32,
    seq: *const u32,
    encoder: *const Object,
    table: *const Object,
    bytes: *mut u64,
    cpu: *mut u64,
    dispatches: *mut u64,
    uploads: *mut u64,
    zero_serial: *mut u64,
    zero_levels: *mut i32,
    zero: *mut u32,
    blocks: *mut u32,
    begin: unsafe extern "C" fn(),
    flush: unsafe extern "C" fn(),
    staged: unsafe extern "C" fn(usize, *mut usize) -> Object,
    shared: unsafe extern "C" fn(usize, *mut usize) -> Object,
    big: unsafe extern "C" fn(u64, u64, *mut u64, i32) -> Object,
    pages: unsafe extern "C" fn(Object, u64, u64, *mut u64, i32) -> i32,
    cpu_wait: unsafe extern "C" fn(*const Texture) -> i32,
    store_wait: unsafe extern "C" fn(*const Texture),
    queue: *mut *mut Blit,
    capacity: *mut i32,
    views: *mut Id,
    written: unsafe extern "C" fn(*const Texture, Object, u64, u32, u32, *mut u32) -> *mut u8,
    zblock: unsafe extern "C" fn() -> i32,
}
unsafe extern "C" {
    static feo_m2_upload_api: UploadApi;
    fn feo_m2_upload_error(code: i32, t: *const Texture, n: u64);
    fn feo_m2_upload_end(tex: Object, direct: i32);
    fn nvn_dirty_protect(a: usize, n: usize);
    fn nvn_sparse_pool(pool: *const c_void) -> i32;
    fn nvn_sparse_protect(pool: *const c_void, a: u64, n: u64) -> i32;
    fn free(mem: Object);
    fn malloc(n: usize) -> Object;
    fn mtl_addr(addr: u64, n: u64, buf: *mut Object, offset: *mut u64) -> i32;
    fn nvn_deswz_gpu_sparse_supported() -> i32;
    fn nvn_deswz_gpu_direct_m4(
        enc: Object,
        table: Object,
        params: Object,
        poff: usize,
        src: Object,
        off: usize,
        d: *const TexDesc,
        level: u32,
        view: Object,
    ) -> i32;
    fn nvn_deswz_gpu_encode_layers_m4(
        enc: Object,
        table: Object,
        params: Object,
        poff: usize,
        src: Object,
        src_buf_off: usize,
        mo: usize,
        sparse: i32,
        d: *const TexDesc,
        level: u32,
        first: u32,
        count: u32,
        stg: Object,
        offset: usize,
        row: usize,
        image: usize,
    ) -> i32;
    fn nvn_deswizzle(
        d: *const TexDesc,
        level: u32,
        layer: u32,
        src: *const u8,
        dst: *mut u8,
        row: usize,
    ) -> i32;
    fn linear_copy_row(dst: *mut u8, src: *const u8, size: usize, off: usize, bytes: usize);
}

// Memory allocated by the NVN shared helpers and temporary ownership of the
// gather table use the C allocator, including on a failed encode.
struct Scratch(*mut u8);
impl Drop for Scratch {
    fn drop(&mut self) {
        unsafe { free(self.0.cast()) }
    }
}

#[derive(Clone, Copy)]
struct Mip {
    size: [u32; 3],
    pitch: usize,
    row: usize,
    rows: usize,
    image: usize,
    bytes: usize,
}

struct Upload<'a> {
    api: &'a UploadApi,
    tex: &'a Texture,
    target: Object,
    previous: Object,
    linear: bool,
    sparse: bool,
    direct: bool,
    rgb: i32,
    shift: i32,
    layers: u32,
    levels: u32,
    need: Scratch,
    total: usize,
    stamp: *mut u64,
    mips: [Mip; 32],
}

impl Upload<'_> {
    fn protect(&self) {
        if self.stamp.is_null() {
            return;
        }
        // A write between the dirty stamp and page protection must still
        // appear at the next look. Never take the stamp after protection.
        let t = self.tex;
        unsafe {
            *self.stamp = nvn_dirty_now();
            if self.sparse {
                *self.api.untracked =
                    i32::from(nvn_sparse_protect(t.pool, t.mem as u64, t.layout.size) == 0);
            } else {
                nvn_dirty_protect(t.mem as usize, t.layout.size as usize)
            }
        }
    }

    fn written(&self, l: u32, y: u32) -> bool {
        self.need.0.is_null() || unsafe { *self.need.0.add((l * self.layers + y) as usize) != 0 }
    }

    fn plan(&mut self, span: Object, since: u64, taken: *mut u32) {
        let a = self.api;
        let d = &self.tex.d;
        let fmt = crate::layout::g_nvn_fmt_lut
            .get(d.format as usize)
            .copied()
            .unwrap_or(crate::layout::Fmt {
                bw: 1,
                bh: 1,
                bpb: 0,
            });
        let bpb = fmt.bpb as usize;
        let mbpb = if self.rgb != 0 {
            4 * self.rgb as usize
        } else {
            bpb
        };
        unsafe { *a.untracked = 0 }
        self.protect();
        if !self.previous.is_null()
            && !self.stamp.is_null()
            && !self.sparse
            && !self.linear
            && bpb != 0
        {
            let n = self.layers * self.levels;
            let mut count = 0;
            let need = Scratch(unsafe {
                (a.written)(self.tex, span, since, self.levels, self.layers, &mut count)
            });
            if !need.0.is_null() && count != n {
                if !taken.is_null() {
                    unsafe { *taken = n - count }
                }
                self.need = need;
            }
        }
        for l in 0..self.levels {
            let size = self.tex.size(l);
            let cols = size[0].div_ceil(fmt.bw.into()) as usize;
            let rows = size[1].div_ceil(fmt.bh.into()) as usize;
            let row = cols * mbpb;
            let image = row * rows;
            let bytes = image * size[2] as usize;
            self.mips[l as usize] = Mip {
                size,
                pitch: cols * bpb,
                row,
                rows,
                image,
                bytes,
            };
            let layers = if self.need.0.is_null() {
                self.layers as usize
            } else {
                (0..self.layers).filter(|&y| self.written(l, y)).count()
            };
            self.total += bytes * layers;
        }
        unsafe { *a.bytes = (*a.bytes).wrapping_add(self.total as u64) }
    }

    fn encode_direct(&self, src: Object, off: u64) -> bool {
        let a = self.api;
        unsafe {
            let view = feo_m2_upload_view(self.target);
            if view.is_null() {
                return false;
            }
            for l in 0..self.levels {
                let mut poff = 0;
                let params = (a.shared)(128, &mut poff);
                if nvn_deswz_gpu_direct_m4(
                    *a.encoder,
                    *a.table,
                    params,
                    poff,
                    src,
                    off as usize,
                    &self.tex.d,
                    l,
                    view,
                ) != 0
                {
                    // Fence the levels already dispatched before fallback writes.
                    feo_m2_upload_end(ptr::null_mut(), -1);
                    return false;
                }
                *a.dispatched = 1;
                *a.dispatches += 1;
            }
            *a.uploads += 1;
            feo_m2_upload_end(self.target, 1);
        }
        true
    }

    fn encode_staged(
        &self,
        src: Object,
        off: u64,
        table_off: usize,
        stg: Object,
        mut dst: usize,
    ) -> bool {
        let a = self.api;
        if src.is_null() || unsafe { (*a.encoder).is_null() } {
            return false;
        }
        for level in 0..self.levels {
            let m = self.mips[level as usize];
            let mut y = 0;
            while y < self.layers {
                if !self.written(level, y) {
                    unsafe {
                        copy_previous(
                            self.previous,
                            m.size.into(),
                            self.target,
                            y as usize,
                            level as usize,
                        )
                    }
                    y += 1;
                    continue;
                }
                let mut end = y + 1;
                if m.size[2] == 1 {
                    if self.need.0.is_null() {
                        end = self.layers
                    } else {
                        while end < self.layers && self.written(level, end) {
                            end += 1
                        }
                    }
                }
                unsafe {
                    let mut poff = 0;
                    let params = (a.shared)(128, &mut poff);
                    if nvn_deswz_gpu_encode_layers_m4(
                        *a.encoder,
                        *a.table,
                        params,
                        poff,
                        src,
                        table_off,
                        off as usize,
                        self.sparse.into(),
                        &self.tex.d,
                        level,
                        y,
                        end - y,
                        stg,
                        dst,
                        m.pitch,
                        m.image,
                    ) != 0
                    {
                        return false;
                    }
                    *a.dispatched = 1;
                    for k in y..end {
                        up_blit_add(
                            stg,
                            dst,
                            m.pitch,
                            m.image,
                            m.size.into(),
                            self.target,
                            k as usize,
                            level as usize,
                        );
                        dst += m.bytes;
                    }
                }
                y = end;
            }
        }
        true
    }

    fn gpu(&self, lookup: *mut i32) -> bool {
        let a = self.api;
        let t = self.tex;
        let (addr, len) = (t.mem as u64, t.layout.size);
        let mut src = ptr::null_mut();
        let mut off = 0;
        let mut pages = Scratch(ptr::null_mut());
        let mut page_bytes = 0;
        let mut temporary = false;
        unsafe {
            if !self.sparse {
                (a.begin)();
                src = (a.big)(addr, len, &mut off, 1);
                temporary = !src.is_null();
            }
            *lookup = 1;
            let valid = if self.sparse {
                if nvn_deswz_gpu_sparse_supported() != 0
                    && addr & 15 == 0
                    && !((a.zblock)() != 0 && (0x79..=0x94).contains(&t.d.format))
                {
                    let count = ((addr + len + 4095) >> 12) - (addr >> 12);
                    page_bytes = count as usize * 8;
                    pages = Scratch(malloc(page_bytes).cast());
                    if pages.0.is_null() {
                        feo_m2_upload_error(0, t, count)
                    }
                    (a.begin)();
                    (a.pages)(t.pool, addr, len, pages.0.cast(), 0) != 0
                } else {
                    false
                }
            } else {
                temporary || mtl_addr(addr, len, &mut src, &mut off) != 0
            };
            *lookup = 0;
            if !valid {
                if !self.sparse {
                    feo_m2_upload_error(40, t, 0)
                }
                return false;
            }
            let batch = *a.seq;
            (a.begin)();
            if self.direct && self.need.0.is_null() && off & 7 == 0 && self.encode_direct(src, off)
            {
                return true;
            }
            let mut dst = 0;
            let stg = (a.staged)(self.alloc_size(), &mut dst);
            let changed = batch != *a.seq;
            let mut table_off = 0;
            if self.sparse {
                if !changed || (a.pages)(t.pool, addr, len, pages.0.cast(), 0) != 0 {
                    src = (a.shared)(page_bytes, &mut table_off);
                    ptr::copy_nonoverlapping(
                        pages.0,
                        feo_m2_contents(src).add(table_off),
                        page_bytes,
                    );
                    off = addr;
                }
            } else if temporary && changed {
                src = (a.big)(addr, len, &mut off, 0);
            }
            drop(pages);
            let before = *a.blits;
            if self.encode_staged(src, off, table_off, stg, dst) {
                feo_m2_upload_end(self.target, 0);
                true
            } else {
                // Failed dispatches only touched private staging. Undo every
                // recorded blit for this texture before the CPU takes over.
                *a.blits = before;
                feo_m2_upload_end(ptr::null_mut(), 0);
                feo_m2_upload_error(if src.is_null() { 196 } else { 41 }, t, 0);
                false
            }
        }
    }

    fn alloc_size(&self) -> usize {
        if self.total == 0 { 16 } else { self.total }
    }

    fn cpu(&self) {
        let a = self.api;
        let t = self.tex;
        let mut copy = Scratch(ptr::null_mut());
        let mut src = t.mem;
        unsafe {
            *a.cpu += 1;
            if (a.cpu_wait)(t) != 0 {
                self.protect()
            }
            if self.sparse {
                copy = Scratch(malloc(t.layout.size.max(1) as usize).cast());
                if copy.0.is_null() {
                    feo_m2_upload_error(-1, t, t.layout.size)
                }
                (a.store_wait)(t);
                nvn_sparse_copy(t.pool, copy.0, t.mem as u64, t.layout.size);
                src = copy.0;
            }
            (a.begin)();
            let stg = feo_m2_upload_buffer(self.alloc_size());
            let contents = feo_m2_contents(stg);
            let zb = (a.zblock)() != 0 && (0x79..=0x94).contains(&t.d.format);
            if zb {
                *a.zero_serial = t.serial;
                *a.zero_levels = self.levels.min(16) as i32;
                a.zero.write_bytes(0, 16);
                a.blocks.write_bytes(0, 16);
            }
            let mut off = 0;
            for l in 0..self.levels {
                let m = self.mips[l as usize];
                let depth = m.size[2] as usize;
                for y in 0..self.layers {
                    if !self.written(l, y) {
                        copy_previous(
                            self.previous,
                            m.size.into(),
                            self.target,
                            y as usize,
                            l as usize,
                        );
                        continue;
                    }
                    let dst = contents.add(off);
                    if self.linear {
                        let size = t.layout.size as usize;
                        let row = (t.layout.layer_size / u64::from(t.d.height.max(1))) as usize;
                        if l != 0 || y != 0 || depth != 1 || row == 0 || m.rows > size / row {
                            feo_m2_upload_error(153, t, row as u64);
                            break;
                        }
                        for r in 0..m.rows {
                            linear_copy_row(dst.add(r * m.row), src, size, r * row, m.pitch)
                        }
                    } else if nvn_deswizzle(&t.d, l, y, src, dst, m.row) != 0 {
                        feo_m2_upload_error(9, t, 0);
                        break;
                    }
                    if self.rgb != 0 {
                        crate::formats::rgb3_expand_rows(
                            dst,
                            m.size[0] as usize,
                            m.rows,
                            depth,
                            m.row,
                            m.image,
                            self.rgb,
                            crate::formats::rgb3_alpha_bits(t.d.format),
                        );
                    }
                    if self.shift != 0 {
                        crate::formats::rb_swap_rows(
                            dst,
                            m.pitch,
                            m.rows,
                            depth,
                            m.pitch,
                            m.pitch * m.rows,
                            self.shift,
                        );
                    }
                    if zb && l < 16 {
                        let blocks = m.bytes / 16;
                        let mut zeros = 0;
                        for i in 0..blocks {
                            zeros += u32::from(dst.cast::<u128>().add(i).read_unaligned() == 0)
                        }
                        *a.zero.add(l as usize) += zeros;
                        *a.blocks.add(l as usize) += blocks as u32;
                    }
                    up_blit_add(
                        stg,
                        off,
                        m.row,
                        m.image,
                        m.size.into(),
                        self.target,
                        y as usize,
                        l as usize,
                    );
                    off += m.bytes;
                }
            }
            drop(copy);
            (a.flush)();
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m2_upload(
    t: &Texture,
    target: Object,
    previous: Object,
    stamp: *mut u64,
    span: Object,
    since: u64,
    taken: *mut u32,
    levels: u32,
    direct: i32,
    lookup: *mut i32,
) {
    let api = unsafe { &feo_m2_upload_api };
    let layers = match t.d.target {
        4 | 9 => t.d.depth,
        8 => 6,
        3 => t.d.height,
        _ => 1,
    };
    let mut u = Upload {
        api,
        tex: t,
        target,
        previous,
        linear: t.d.flags & 0x50 != 0,
        sparse: !t.pool.is_null() && unsafe { nvn_sparse_pool(t.pool) != 0 },
        direct: direct != 0,
        shift: crate::formats::rb_packed_shift(t.d.format),
        rgb: crate::formats::rgb3_comp_bytes(t.d.format),
        layers,
        levels,
        need: Scratch(ptr::null_mut()),
        total: 0,
        stamp,
        mips: [Mip {
            size: [0; 3],
            pitch: 0,
            row: 0,
            rows: 0,
            image: 0,
            bytes: 0,
        }; 32],
    };
    u.plan(span, since, taken);
    if u.linear || u.shift != 0 || u.rgb != 0 || unsafe { *api.gpu == 0 } || !u.gpu(lookup) {
        u.cpu();
    }
}

const _: () = assert!(size_of::<UploadApi>() == 28 * 8);

use crate::metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName};
use core::{
    ffi::c_char,
    sync::atomic::{
        AtomicI32, AtomicU64,
        Ordering::{Relaxed, SeqCst},
    },
};
use std::sync::OnceLock;

// Cache the selector at each typed call site. Buffer.length is queried on
// the staging fast path and must not take the Objective-C selector lock.
macro_rules! message {
    ($receiver:expr, $name:literal $(, $ty:ty => $arg:expr)* ; $result:ty) => {{
        static SELECTOR:OnceLock<usize>=OnceLock::new();
        let sel=*SELECTOR.get_or_init(||sel_registerName($name.as_ptr()) as usize) as Id;
        let call:unsafe extern "C-unwind" fn(Id, Id $(,$ty)*)->$result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        call($receiver,sel $(,$arg)*)
    }};
}

const BLOCK: usize = 32 << 20;
const LIMIT: usize = 128 << 20;
const MIN_BLOCK: usize = 4 << 20;
const PRIVATE: usize = 32;
const MONOTONIC: u32 = 6;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Age {
    used: u64,
    overflow: u64,
    window: u64,
    peak: usize,
}

// These are the original strong slots, not additional roots. They must
// remain visible to the existing renderer reset and memory-pressure paths.
#[repr(C)]
struct Staging {
    device: *const Id,
    primary: *mut Id,
    overflow: *mut Id,
    current: *mut Id,
    parameters: *mut Id,
    keep: *mut Id,
    old: *mut Id,
    cb: *const Id,
    off: *mut usize,
    capacity: *mut usize,
    parameter_off: *mut usize,
    demand: *mut usize,
    staging: *mut usize,
    want: *mut usize,
    src_bytes: *mut usize,
    src_budget: *mut usize,
    ages: *mut Age,
    idle: *mut i64,
    report: *mut i32,
    said: *mut u64,
    trimmed: *mut u64,
    bytes: *mut u64,
    made: *mut u64,
    held: *mut AtomicU64,
    swaps: *mut u64,
    swapped: *mut u64,
    sources: *mut u64,
    slot: *mut u32,
    over_used: *mut i32,
    busy: *const AtomicI32,
    pending: *const AtomicI32,
    lock: Id,
    cond: Id,
    defer: unsafe extern "C" fn(Id),
    remove: unsafe extern "C" fn(Id),
    commit: unsafe extern "C" fn(),
    publish: unsafe extern "C" fn(),
    track: unsafe extern "C" fn() -> i32,
    wait_stat: unsafe extern "C" fn(i32, u64, i32),
}

unsafe extern "C" {
    static feo_m2_staging: Staging;
    fn feo_m2_reside(b: Id, temporary: i32);
    fn objc_storeStrong(slot: *mut Id, obj: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(token: Id);
    fn getenv(name: *const c_char) -> *mut c_char;
    fn strtoll(text: *const c_char, end: *mut *mut c_char, base: i32) -> i64;
    fn atoi(text: *const c_char) -> i32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn pthread_cond_timedwait_relative_np(cv: Id, mutex: Id, delay: *const [i64; 2]) -> i32;
    fn pthread_cond_broadcast(cv: Id) -> i32;
    fn dm_log(fmt: *const c_char, ...);
    fn getpagesize() -> i32;
}

fn reuse() -> bool {
    static REUSE: OnceLock<bool> = OnceLock::new();
    *REUSE.get_or_init(|| unsafe {
        let e = getenv(c"DM_NVN_UPLOAD_REUSE".as_ptr());
        e.is_null() || atoi(e) != 0
    })
}

unsafe fn positive_number(text: *const c_char, max: u64) -> u64 {
    if text.is_null() {
        return 0;
    }
    unsafe {
        let mut end = ptr::null_mut();
        let n = strtoll(text, &mut end, 10);
        if n > 0 && (n as u64) <= max && *end == 0 {
            n as u64
        } else {
            0
        }
    }
}

fn block_size(n: usize) -> usize {
    n.max(MIN_BLOCK).next_power_of_two()
}

fn split(used: usize, extra: usize, limit: usize) -> bool {
    used != 0 && extra > limit.saturating_sub(used)
}

unsafe fn length(b: Id) -> usize {
    if b.is_null() {
        0
    } else {
        unsafe { message!(b,c"length";usize) }
    }
}

impl Staging {
    fn idle_ns(&self) -> u64 {
        unsafe {
            if *self.idle < 0 {
                let e = getenv(c"DM_NVN_UPLOAD_IDLE_MS".as_ptr());
                let ms = if !e.is_null() && *e != 0 {
                    *self.report = 1;
                    positive_number(e, i64::MAX as u64 / 1_000_000)
                } else {
                    let ws = message!(*self.device,c"recommendedMaxWorkingSetSize";u64);
                    let small = ws > 0 && ws < 6 << 30;
                    *self.report = small.into();
                    if small { 2000 } else { 0 }
                };
                *self.idle = (ms * 1_000_000) as i64;
            }
            *self.idle as u64
        }
    }

    fn sync(&self) -> u64 {
        unsafe {
            let mut held = 0;
            for i in 0..3 {
                held += length(*self.primary.add(i)) + length(*self.overflow.add(i));
            }
            (*self.held).store(held as u64, Relaxed);
            held as u64
        }
    }

    unsafe fn idle_drop(&self, p: *mut Id) {
        unsafe {
            if (*p).is_null() {
                return;
            }
            *self.trimmed += 1;
            *self.bytes += length(*p) as u64;
            (self.remove)(*p);
            objc_storeStrong(p, ptr::null_mut());
            self.sync();
        }
    }

    fn trim(&self) {
        let period = self.idle_ns();
        unsafe {
            if *self.report == 0 || !(*self.cb).is_null() {
                return;
            }
            let now = clock_gettime_nsec_np(MONOTONIC);
            let before = *self.trimmed;
            if period != 0 {
                for i in 0..3 {
                    let age = &mut *self.ages.add(i);
                    if age.used == 0 || (*self.busy.add(i)).load(SeqCst) != 0 {
                        continue;
                    }
                    let primary = self.primary.add(i);
                    let over = self.overflow.add(i);
                    if now.wrapping_sub(age.used) >= period {
                        self.idle_drop(primary);
                        self.idle_drop(over);
                        *self.want.add(i) = 0;
                        *age = Age::default();
                        continue;
                    }
                    if now.wrapping_sub(age.overflow) >= period {
                        self.idle_drop(over)
                    }
                    if now.wrapping_sub(age.window) >= period {
                        if length(*primary) > block_size(age.peak) {
                            self.idle_drop(primary)
                        }
                        *self.want.add(i) = age.peak;
                        age.peak = 0;
                        age.window = now;
                    }
                }
            }
            if *self.trimmed != before {
                (self.commit)()
            }
            if *self.said == 0
                || now.wrapping_sub(*self.said) >= 30_000_000_000
                || (before == 0 && *self.trimmed != 0)
            {
                *self.said = now;
                dm_log(c"[dm] [nvn-mtl] upload staging: slots hold %zu MiB; %llu blocks allocated, %llu trimmed (%llu MiB total)".as_ptr(),
                    (self.sync()>>20) as usize,*self.made,*self.trimmed,*self.bytes>>20);
            }
        }
    }

    fn pressure(&self) -> (u32, u64) {
        let (mut count, mut total) = (0, 0);
        unsafe {
            for i in 0..3 {
                if (!(*self.cb).is_null() && i == *self.slot as usize)
                    || (*self.busy.add(i)).load(SeqCst) != 0
                {
                    continue;
                }
                let before = count;
                for p in [self.primary.add(i), self.overflow.add(i)] {
                    if !(*p).is_null() && *p != *self.current {
                        count += 1;
                        total += length(*p) as u64;
                        (self.defer)(*p);
                        objc_storeStrong(p, ptr::null_mut());
                    }
                }
                if count != before {
                    *self.want.add(i) = 0;
                    *self.ages.add(i) = Age::default();
                }
            }
        }
        if count != 0 {
            self.sync();
        }
        (count, total)
    }

    unsafe fn new_block(&self, slot: *mut Id, capacity: usize, private: bool) {
        unsafe {
            let storage = if private { PRIVATE } else { 0 };
            let b = Owned(
                message!(*self.device,c"newBufferWithLength:options:",usize=>capacity,usize=>storage;Id),
            );
            if b.0.is_null() {
                dm_log(
                    c"[dm] [nvn-mtl] FATAL failed to create the upload staging block %#zx".as_ptr(),
                    capacity,
                );
                std::process::abort();
            }
            objc_storeStrong(slot, b.0);
            feo_m2_reside(b.0, 0);
            if private {
                *self.made += 1
            }
        }
    }

    fn shared(&self, n: usize, off: &mut usize) -> Id {
        let need = (n + 63) & !63;
        unsafe {
            let p = self.parameters;
            if (*p).is_null() || *self.parameter_off + need > length(*p) {
                if !(*p).is_null() {
                    (self.defer)(*p)
                }
                self.new_block(p, need.max(64 << 10), false);
                *self.parameter_off = 0;
            }
            *off = *self.parameter_off;
            *self.parameter_off += need;
            *p
        }
    }

    // The previous block remains live until its recorded copies complete.
    // Only transient buffers need the keep list. Slot storage stays resident.
    fn retire(&self, i: usize) {
        unsafe {
            let b = *self.current;
            if b.is_null() {
                return;
            }
            *self.swaps += 1;
            *self.swapped += *self.capacity as u64;
            if b == *self.primary.add(i) || b == *self.overflow.add(i) {
                return;
            }
            let pool = objc_autoreleasePoolPush();
            if (*self.old).is_null() {
                let table =
                    message!(objc_getClass(c"NSHashTable".as_ptr()),c"weakObjectsHashTable";Id);
                objc_storeStrong(self.old, table);
            }
            message!(*self.old,c"addObject:",Id=>b;());
            objc_autoreleasePoolPop(pool);
            if (*self.keep).is_null() {
                let array = message!(objc_getClass(c"NSMutableArray".as_ptr()),c"array";Id);
                objc_storeStrong(self.keep, array);
            }
            message!(*self.keep,c"addObject:",Id=>b;());
        }
    }

    fn select(&self, p: *mut Id, want: usize) {
        unsafe {
            if !(*p).is_null() && length(*p) < want {
                (self.defer)(*p);
                objc_storeStrong(p, ptr::null_mut());
                self.sync();
            }
            if (*p).is_null() {
                self.new_block(p, want, true);
                self.sync();
            }
            objc_storeStrong(self.current, *p);
            *self.capacity = length(*p);
        }
    }

    fn alloc(&self, n: usize, off: &mut usize) -> Id {
        let need = (n + 255) & !255;
        unsafe {
            if ((*self.current).is_null() || need > *self.capacity - *self.off)
                && split(*self.staging, need.max(BLOCK), LIMIT)
            {
                // The caller has completed the preceding texture. Splitting
                // a batch here cannot sever a dispatch from its copies.
                (feo_m2_upload_api.flush)();
                (feo_m2_upload_api.begin)();
            }
            *self.demand += need.min(BLOCK - *self.demand);
            let i = *self.slot as usize;
            if (*self.current).is_null() && need <= BLOCK {
                let demand = if reuse() {
                    need.max(*self.want.add(i))
                } else {
                    need
                };
                self.select(self.primary.add(i), block_size(demand));
                *self.staging += *self.capacity;
                *self.off = 0;
            }
            if (*self.current).is_null() || *self.off + need > *self.capacity {
                self.retire(i);
                if reuse() && need <= BLOCK && *self.over_used == 0 {
                    self.select(self.overflow.add(i), BLOCK);
                    *self.over_used = 1;
                } else {
                    *self.capacity = need.max(BLOCK);
                    self.new_block(self.current, *self.capacity, true);
                }
                *self.staging += *self.capacity;
                *self.off = 0;
            }
            *off = *self.off;
            *self.off += need;
            *self.current
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m2_stage(n: usize, off: &mut usize) -> Id {
    unsafe { feo_m2_staging.alloc(n, off) }
}
#[unsafe(no_mangle)]
extern "C" fn feo_m2_shared_stage(n: usize, off: &mut usize) -> Id {
    unsafe { feo_m2_staging.shared(n, off) }
}
#[unsafe(no_mangle)]
extern "C" fn feo_m2_idle() {
    unsafe { feo_m2_staging.trim() }
}
#[unsafe(no_mangle)]
extern "C" fn feo_m2_pressure(count: &mut u32) -> u64 {
    let (n, bytes) = unsafe { feo_m2_staging.pressure() };
    *count = n;
    bytes
}
#[unsafe(no_mangle)]
extern "C" fn feo_m2_mark(slot: u32) {
    unsafe {
        let s = &feo_m2_staging;
        let n = *s.demand;
        if reuse() {
            let want = &mut *s.want.add(slot as usize);
            *want = (*want).max(n);
        }
        if n != 0 && s.idle_ns() != 0 {
            let a = &mut *s.ages.add(slot as usize);
            a.used = clock_gettime_nsec_np(MONOTONIC);
            if *s.over_used != 0 {
                a.overflow = a.used
            }
            if a.window == 0 {
                a.window = a.used
            }
            a.peak = a.peak.max(n);
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn feo_m2_source(addr: u64, len: u64, off: &mut u64, may_split: i32) -> Id {
    unsafe {
        let s = &feo_m2_staging;
        let pg = getpagesize() as u64;
        let start = addr & !(pg - 1);
        let end = addr.wrapping_add(len).wrapping_add(pg - 1) & !(pg - 1);
        let bytes = end.wrapping_sub(start) as usize;
        if *s.src_budget == usize::MAX {
            let mb = positive_number(getenv(c"DM_NVN_UPLOAD_SRC_MB".as_ptr()), u64::MAX >> 20);
            *s.src_budget = (mb << 20) as usize;
        }
        let budget = *s.src_budget;
        if may_split != 0 && budget != 0 && split(*s.src_bytes, bytes, budget) {
            (feo_m2_upload_api.flush)();
            (feo_m2_upload_api.begin)();
        }
        let b = Owned(
            message!(*s.device,c"newBufferWithBytesNoCopy:length:options:deallocator:",Id=>start as Id,
            usize=>bytes,usize=>0,Id=>ptr::null_mut();Id),
        );
        if !b.0.is_null() {
            *s.sources += 1;
            if budget != 0 {
                *s.src_bytes += bytes
            }
            feo_m2_reside(b.0, 1);
            message!(*s.keep,c"addObject:",Id=>b.0;());
            *off = addr - start;
        }
        b.0
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m2_wait(v: &AtomicI32, site: i32) {
    unsafe {
        let s = &feo_m2_staging;
        let blocked = v.load(SeqCst) != 0;
        let mut start = 0;
        if blocked {
            start = clock_gettime_nsec_np(8); // CLOCK_UPTIME_RAW
            pthread_mutex_lock(s.lock);
            while v.load(SeqCst) != 0 {
                pthread_cond_timedwait_relative_np(s.cond, s.lock, &[0, 10_000_000]);
            }
            pthread_mutex_unlock(s.lock);
        }
        if (s.track)() != 0 {
            (s.wait_stat)(site, start, blocked.into())
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m2_acquire(slot: u32, site: i32) {
    unsafe {
        let s = &feo_m2_staging;
        let busy = &*s.busy.add(slot as usize);
        // Publish the encoder's current block before sleeping. The commit
        // for the preceding batch can still be waiting inside that block.
        if busy.load(SeqCst) != 0 {
            (s.publish)()
        }
        feo_m2_wait(busy, site);
        busy.store(1, SeqCst);
        *s.slot = slot;
        *s.demand = 0;
        *s.src_bytes = 0;
        *s.over_used = 0;
    }
}
#[unsafe(no_mangle)]
extern "C" fn up_complete(slot: u32) {
    unsafe {
        let s = &feo_m2_staging;
        (*s.busy.add(slot as usize)).store(0, SeqCst);
        (*s.pending).fetch_sub(1, SeqCst);
        pthread_mutex_lock(s.lock);
        pthread_cond_broadcast(s.cond);
        pthread_mutex_unlock(s.lock);
    }
}
const _: () = assert!(size_of::<Staging>() == 39 * 8);

// Access public ivars through the offsets relocated by the Objective-C
// runtime. In particular the weak texture slot is never loaded as a raw id.
macro_rules! sparse_offset {
    ($s:expr,$name:ident,$ty:ty) => {{
        unsafe extern "C" {
            #[link_name=concat!("OBJC_IVAR_$_NvSparse.",stringify!($name))]
            static OFFSET: u32;
        }
        ($s).byte_add(OFFSET as usize).cast::<$ty>()
    }};
}

macro_rules! field {
    ($s:expr,$name:ident,$ty:ty) => {
        (*sparse_offset!($s, $name, $ty))
    };
}

struct HeapOps {
    heap: Owned,
    memory: Scratch,
    n: usize,
    capacity: usize,
}

struct Batch {
    tex: Id,
    zero: Id,
    stg: Owned,
    ops: Vec<HeapOps>,
}

unsafe fn batch_record(batch: *mut Batch, heap: u32, slab: i32, op: Mapping) {
    unsafe {
        let list = &mut (&mut (*batch).ops)[heap as usize];
        if op.unmap == 0 && list.heap.0.is_null() {
            let array = if slab != 0 {
                *feo_m2_tiles.slabs
            } else {
                *feo_m2_tiles.heaps
            };
            let h = message!(array,c"objectAtIndexedSubscript:",usize=>heap as usize;Id);
            list.heap = Owned(objc_retain(h));
        }
        if list.capacity == list.n {
            list.capacity = (list.capacity * 2).max(64);
            list.memory.0 =
                realloc(list.memory.0.cast(), list.capacity * size_of::<Mapping>()).cast();
            if list.memory.0.is_null() {
                std::process::abort()
            }
        }
        list.memory.0.cast::<Mapping>().add(list.n).write(op);
        list.n += 1;
    }
}

unsafe fn batch_stage(batch: *mut Batch, len: usize, off: &mut usize) -> *mut u8 {
    unsafe {
        let b = &mut *batch;
        if b.stg.0.is_null() || *off + len > length(b.stg.0) {
            let s = &feo_m2_staging;
            b.stg = Owned(
                message!(*s.device,c"newBufferWithLength:options:",usize=>len.max(8<<20),usize=>0;Id),
            );
            if b.stg.0.is_null() {
                std::process::abort()
            }
            (feo_m2_upload_api.begin)();
            feo_m2_reside(b.stg.0, 0);
            message!(*s.keep,c"addObject:",Id=>b.stg.0;());
            *off = 0;
        }
        feo_m2_contents(b.stg.0).add(*off)
    }
}

unsafe extern "C" fn batch_copy(
    batch: *mut Batch,
    flags: i32,
    off: usize,
    row: usize,
    image: usize,
    size: Size,
    layer: usize,
    level: usize,
    origin: Size,
) {
    unsafe {
        let src = if flags & 1 != 0 {
            (feo_m2_upload_api.begin)();
            (*batch).zero
        } else {
            (*batch).stg.0
        };
        let blit = Blit {
            src,
            off,
            row,
            image,
            size,
            dst: (*batch).tex,
            layer,
            level,
            origin,
            barrier: u8::from(flags & 2 != 0),
            ..Blit::default()
        };
        enqueue(blit)
    }
}

#[repr(C)]
struct Walk {
    ctx: Id,
    t: *const Texture,
    slots: *const u32,
    mapped: *const u8,
    refs: *const u16,
    visit: unsafe extern "C" fn(Id, u32, u32),
    clear: unsafe extern "C" fn(Id, u32, u32, u32, u32, u32, u32, u32),
}

unsafe extern "C" fn visit_2d(c: Id, layer: u32, i: u32) {
    unsafe { (*c.cast::<Scan>()).visit_2d(layer, i) }
}
unsafe extern "C" fn visit_3d(c: Id, _layer: u32, i: u32) {
    unsafe { (*c.cast::<Scan>()).visit_3d(i) }
}
unsafe extern "C" fn clear_column(c: Id, l: u32, x: u32, y: u32, z: u32, w: u32, h: u32, d: u32) {
    let c = unsafe { &mut *c.cast::<Scan>() };
    c.zero(l, [x, y, z], [w, h, d]);
    c.barrier = 1;
}

unsafe extern "C" {
    fn objc_retain(obj: Id) -> Id;
    fn objc_loadWeakRetained(slot: *mut Id) -> Id;
    fn nvn_dirty_own_writes() -> u64;
    fn nvn_dirty_sparse_log_now() -> u64;
    fn nvn_dirty_sparse_log_take(cursor: *mut u64, pages: *mut usize, max: usize) -> i32;
    fn nvn_dirty_sparse_writes() -> u64;
    fn nvn_sparse_shadow_gen() -> u64;
    fn nvn_sparse_shadow_since(pool: *const c_void, addr: u64, n: u64, stamp: u64) -> i32;
    fn nvn_sparse_gen() -> u64;
    fn nvn_sparse_log_seq(pool: *const c_void) -> u64;
    fn nvn_sparse_log_read(pool: *const c_void, seq: *mut u64, out: *mut [u64; 2], n: i32) -> i32;
    fn sp_dedup_blks(pages: *const usize, n: i32, blocks: *mut u64) -> i32;
    fn feo_tile_walk(
        grid: &Grid,
        walk: &Walk,
        whole: i32,
        tiles: *const u32,
        n: usize,
        ranges: *mut [u64; 2],
        nr: i32,
    );
}

unsafe fn sparse_report(c: &Scan) {
    static LOOKS: AtomicU64 = AtomicU64::new(0);
    if c.uploaded == 0 && c.unmapped == 0 {
        return;
    }
    let count = LOOKS.fetch_add(1, Relaxed) + 1;
    if count > 20 && !count.is_multiple_of(500) {
        return;
    }
    unsafe {
        let a = &feo_m2_tiles;
        let serial = (*c.texture).serial;
        if !c.mapped.is_null() {
            dm_log(c"[dm] [nvn-mtl] sparse 3D texture ser=%llu: %llu tiles uploaded, %llu unmapped; 3D slab-columns live %llu (%llu MB), peak %llu (%llu MB)".as_ptr(),
                serial,c.uploaded,c.unmapped,*a.slab_live,*a.slab_live>>2,*a.slab_peak,*a.slab_peak>>2);
        } else {
            dm_log(c"[dm] [nvn-mtl] sparse texture ser=%llu: %llu tiles uploaded, %llu unmapped; %llu tiles mapped in all (%llu of them shared by physical memory), peak %llu (%llu MB)".as_ptr(),
                serial,c.uploaded,c.unmapped,*a.live,*a.shared,*a.peak,*a.peak>>4);
        }
    }
}

// A targeted walk changes no global write baseline. A complete walk takes
// the write stamp before reading pages, then publishes it after the scan.
unsafe fn sync_tiles(s: Id, t: &Texture, whole: i32, tiles: *const u32, n: usize) {
    unsafe {
        let tex = Owned(objc_loadWeakRetained(sparse_offset!(s, tex, Id)));
        if tex.0.is_null() || (!tiles.is_null() && n == 0) {
            return;
        }
        let gpu = field!(s, gpu, i32);
        let a = &feo_m2_tiles;
        if gpu == 0 {
            (feo_m2_upload_api.cpu_wait)(t);
        }
        if whole != 0 {
            field!(s, wown, u64) = nvn_dirty_own_writes()
        }
        let generation = nvn_sparse_gen();
        let stamp = nvn_dirty_now();
        let cursor = nvn_dirty_sparse_log_now();
        let shadow = nvn_sparse_shadow_gen();
        let writes = nvn_dirty_sparse_writes();
        let mut ranges = Scratch(ptr::null_mut());
        let mut nr = -1;
        if whole == 1 {
            field!(s, seq, u64) = nvn_sparse_log_seq(t.pool)
        }
        if whole != 0 {
            field!(s, wseen, u64) = writes;
            field!(s, sp_dlog_cur, u64) = cursor;
            field!(s, wsh_seen, u64) = shadow;
            field!(s, wframe, u64) = (*a.frame).load(SeqCst);
        } else if tiles.is_null() {
            ranges = Scratch(malloc(4096 * 16).cast());
            if ranges.0.is_null() {
                std::process::abort()
            }
            nr = nvn_sparse_log_read(t.pool, sparse_offset!(s, seq, u64), ranges.0.cast(), 4096);
            if nr == 0 {
                return;
            }
        }
        let slab = field!(s, is3d, u8) != 0;
        let heaps = message!(if slab {*a.slabs}else{*a.heaps},c"count";usize) as u32 + 64;
        let zero = if slab {
            (a.zero)(512 << 10)
        } else {
            ptr::null_mut()
        };
        let mut batch = Batch {
            tex: tex.0,
            zero,
            stg: Owned(ptr::null_mut()),
            ops: (0..=heaps)
                .map(|_| HeapOps {
                    heap: Owned(ptr::null_mut()),
                    memory: Scratch(ptr::null_mut()),
                    n: 0,
                    capacity: 0,
                })
                .collect(),
        };
        let tile = Scratch(malloc(TILE).cast());
        if tile.0.is_null() {
            std::process::abort()
        }
        let grid = (a.grid)(s);
        let fmt = crate::layout::g_nvn_fmt_lut[t.d.format as usize];
        let mut c = Scan {
            batch: &mut batch,
            sparse: s,
            texture: t,
            grid,
            slots: field!(s, slot, *mut u32),
            columns: field!(s, col_slot, *mut u32),
            mapped: field!(s, mapped3d, *mut u8),
            undrawn: sparse_offset!(s, undrawn, u8),
            refs: field!(s, col_rc, *mut u16),
            counts: field!(s, nmap, *mut u64),
            tile: tile.0,
            tail: ptr::null_mut(),
            stamp,
            generation: field!(s, gen, u64),
            previous: field!(s, stamp, u64),
            uploaded: 0,
            unmapped: 0,
            zero_bytes: length(zero),
            off: 0,
            bw: fmt.bw.into(),
            bh: fmt.bh.into(),
            bpb: fmt.bpb.into(),
            gpu,
            force: (whole == 3).into(),
            barrier: 0,
            blitted: 0,
            heaps,
        };
        let walk = Walk {
            ctx: ptr::from_mut(&mut c).cast(),
            t,
            slots: c.slots,
            mapped: c.mapped,
            refs: c.refs,
            visit: if slab { visit_3d } else { visit_2d },
            clear: clear_column,
        };
        pthread_mutex_lock(a.lock);
        feo_tile_walk(&grid, &walk, whole, tiles, n, ranges.0.cast(), nr);
        pthread_mutex_unlock(a.lock);
        drop(tile);
        free(c.tail.cast());
        drop(ranges);
        if whole != 0 {
            field!(s, gen, u64) = generation;
            field!(s, stamp, u64) = stamp
        }
        // The last bucket holds unmaps. Submit it first so a change of
        // physical backing cannot leave a shared slot mapped twice.
        for h in core::iter::once(heaps).chain(0..heaps) {
            let list = &mut batch.ops[h as usize];
            if list.n != 0 {
                let ops = core::mem::replace(&mut list.memory.0, ptr::null_mut());
                feo_m2_queue_tiles(tex.0, list.heap.0, ops.cast(), list.n);
            }
        }
        if c.blitted != 0 || (c.uploaded != 0 && gpu == 0) {
            feo_m2_upload_end(tex.0, 0)
        }
        sparse_report(&c);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sparse_sync(s: Id, t: &Texture, whole: i32) {
    unsafe { sync_tiles(s, t, whole, ptr::null(), 0) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sparse_look(s: Id, t: &Texture) {
    unsafe {
        if nvn_sparse_log_seq(t.pool) != field!(s, seq, u64) {
            sparse_sync(s, t, 0)
        }
        if field!(s, gpu, i32) != 0 {
            return;
        }
        let a = &feo_m2_tiles;
        if (*a.lost_count).load(Relaxed) != 0 {
            let tex = Owned(objc_loadWeakRetained(sparse_offset!(s, tex, Id)));
            if (a.lost)(tex.0) != 0 {
                sparse_sync(s, t, 3);
                return;
            }
        }
        let log = nvn_dirty_sparse_log_now();
        let shadow = nvn_sparse_shadow_gen();
        let mut cursor = field!(s, sp_dlog_cur, u64);
        if log != cursor {
            let mut pages = [0usize; 512];
            let np = nvn_dirty_sparse_log_take(&mut cursor, pages.as_mut_ptr(), pages.len());
            if np < 0 {
                sparse_sync(s, t, 2);
                return;
            }
            if np > 0 {
                let mut blocks = [0u64; 512];
                let nb = sp_dedup_blks(pages.as_ptr(), np, blocks.as_mut_ptr());
                let mut stack = [0u32; 256];
                let mut hits = stack.as_mut_ptr();
                let count = (a.collect)(
                    s,
                    blocks.as_ptr(),
                    nb,
                    stack.as_mut_ptr(),
                    stack.len(),
                    &mut hits,
                );
                if count != 0 {
                    sync_tiles(s, t, 0, hits, count)
                }
                if hits != stack.as_mut_ptr() {
                    free(hits.cast())
                }
            }
            field!(s, sp_dlog_cur, u64) = cursor;
        }
        if shadow != field!(s, wsh_seen, u64) {
            if nvn_sparse_shadow_since(t.pool, t.mem as u64, t.layout.size, field!(s, stamp, u64))
                != 0
            {
                sparse_sync(s, t, 2)
            } else {
                field!(s, wsh_seen, u64) = shadow;
                field!(s, wseen, u64) = nvn_dirty_sparse_writes();
            }
        }
    }
}

// Copy records borrow all objects. The current batch retains buffers and
// views separately, including the source of a partial re-upload.
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Blit {
    src: Id,
    off: usize,
    row: usize,
    image: usize,
    size: Size,
    dst: Id,
    layer: usize,
    level: usize,
    origin: Size,
    texture: Id,
    readback: u8,
    barrier: u8,
}

unsafe fn enqueue(b: Blit) {
    unsafe {
        let a = &feo_m2_upload_api;
        let n = *a.blits;
        if n == *a.capacity {
            let cap = if n == 0 {
                256
            } else {
                n.checked_mul(2).unwrap_or_else(|| std::process::abort())
            };
            let data = realloc((*a.queue).cast(), cap as usize * size_of::<Blit>());
            if data.is_null() {
                std::process::abort()
            }
            *a.queue = data.cast();
            *a.capacity = cap;
        }
        (*a.queue).add(n as usize).write(b);
        *a.blits = n + 1;
    }
}

unsafe fn retain_view(src: Id, unique: bool) {
    unsafe {
        let p = feo_m2_upload_api.views;
        if (*p).is_null() {
            let array = message!(objc_getClass(c"NSMutableArray".as_ptr()),c"array";Id);
            objc_storeStrong(p, array);
        }
        if !unique || message!(*p,c"lastObject";Id) != src {
            message!(*p,c"addObject:",Id=>src;())
        }
    }
}

unsafe fn copy_previous(src: Id, size: Size, dst: Id, layer: usize, level: usize) {
    unsafe {
        enqueue(Blit {
            texture: src,
            size,
            dst,
            layer,
            level,
            ..Blit::default()
        });
        retain_view(src, true)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn up_blit_add_at(
    src: Id,
    off: usize,
    row: usize,
    image: usize,
    size: Size,
    dst: Id,
    layer: usize,
    level: usize,
    origin: Size,
) {
    unsafe {
        enqueue(Blit {
            src,
            off,
            row,
            image,
            size,
            dst,
            layer,
            level,
            origin,
            ..Blit::default()
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn up_blit_add(
    src: Id,
    off: usize,
    row: usize,
    image: usize,
    size: Size,
    dst: Id,
    layer: usize,
    level: usize,
) {
    unsafe {
        up_blit_add_at(
            src,
            off,
            row,
            image,
            size,
            dst,
            layer,
            level,
            Size::default(),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn up_t2b_add(
    texture: Id,
    layer: usize,
    level: usize,
    origin: Size,
    size: Size,
    src: Id,
    off: usize,
    row: usize,
    image: usize,
) {
    unsafe {
        enqueue(Blit {
            texture,
            src,
            off,
            row,
            image,
            size,
            dst: ptr::null_mut(),
            layer,
            level,
            origin,
            readback: 1,
            barrier: 1,
        });
        retain_view(texture, false);
    }
}

unsafe fn feo_m2_contents(buf: Id) -> *mut u8 {
    unsafe { message!(buf,c"contents";*mut u8) }
}

unsafe fn feo_m2_upload_buffer(n: usize) -> Id {
    unsafe {
        let s = &feo_m2_staging;
        let b = Owned(message!(*s.device,c"newBufferWithLength:options:",usize=>n,usize=>0;Id));
        feo_m2_reside(b.0, 0);
        message!(*s.keep,c"addObject:",Id=>b.0;());
        b.0
    }
}

#[repr(C)]
struct Range(usize, usize);

unsafe fn feo_m2_upload_view(tex: Id) -> Id {
    unsafe {
        let levels = Range(0, message!(tex,c"mipmapLevelCount";usize));
        let layers = Range(0, message!(tex,c"arrayLength";usize));
        let v = Owned(
            message!(tex,c"newTextureViewWithPixelFormat:textureType:levels:slices:",
            usize=>113,usize=>3,Range=>levels,Range=>layers;Id),
        );
        if !v.0.is_null() {
            retain_view(v.0, false)
        }
        v.0
    }
}

const _: () = assert!(size_of::<Blit>() == 120 && core::mem::offset_of!(Blit, barrier) == 113);
