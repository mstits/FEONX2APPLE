// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Submission-thread texture copies and GPU storage writeback. Batch arrays,
//! arena allocations and the edge buffer remain owned by the renderer. A
//! temporary pool mapping holds a retained buffer until its fence completes.

use crate::layout::{TexDesc, TexLayout, g_nvn_fmt_lut, nvn_tex_level_offset};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
};
use std::sync::OnceLock;

type Id = *mut c_void;
type Tex = *const Texture;
#[repr(C, packed)]
struct Texture {
    magic: u32,
    desc: TexDesc,
    has_layout: u8,
    mode: [MaybeUninit<u8>; 3],
    layout: TexLayout,
    mem: u64,
    pool: *const Pool,
    offset: i64,
    package: [MaybeUninit<u8>; 8],
    serial: u64,
}

// The guest may only provide byte alignment for the mapped pool header.
#[repr(C, packed)]
struct Pool {
    magic: u32,
    flags: u32,
    memory: usize,
    size: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Size(usize, usize, usize);

#[repr(C)]
struct Blit {
    buffer: Id,
    offset: usize,
    row: usize,
    image: usize,
    size: Size,
    dst: Id,
    slice: usize,
    level: usize,
    origin: Size,
    source: Id,
    to_buffer: u8,
    barrier: u8,
}

#[repr(C)]
struct Copies {
    barrier: unsafe extern "C-unwind" fn(Id),
    to_buffer:
        unsafe extern "C-unwind" fn(Id, Id, usize, usize, Size, Size, Id, usize, usize, usize),
    from_buffer:
        unsafe extern "C-unwind" fn(Id, Id, usize, usize, usize, Size, Id, usize, usize, Size),
    texture: unsafe extern "C-unwind" fn(Id, Id, usize, usize, Size, Size, Id, usize, usize, Size),
    add: unsafe extern "C-unwind" fn(Id, Id),
}

unsafe extern "C" {
    static feo_tex_copies: Copies;
}

// The queued buffer and texture references are borrowed from the upload. Only
// texture-to-texture copies update the last-source barrier tracker.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_tex_blits(enc: Id, queue: *const Blit, count: usize) {
    let mut from = ptr::null_mut();
    const ZERO: Size = Size(0, 0, 0);
    unsafe {
        let copies = &feo_tex_copies;
        for x in core::slice::from_raw_parts(queue, count) {
            if x.barrier != 0 {
                (copies.barrier)(enc);
            }
            if x.to_buffer != 0 {
                (copies.to_buffer)(
                    enc, x.source, x.slice, x.level, x.origin, x.size, x.buffer, x.offset, x.row,
                    x.image,
                );
            } else if x.source.is_null() {
                (copies.from_buffer)(
                    enc, x.buffer, x.offset, x.row, x.image, x.size, x.dst, x.slice, x.level,
                    x.origin,
                );
            } else {
                if x.source != from {
                    from = x.source;
                    (copies.barrier)(enc);
                }
                (copies.texture)(
                    enc, x.source, x.slice, x.level, ZERO, x.size, x.dst, x.slice, x.level, ZERO,
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_tex_targets(set: Id, queue: *const Blit, count: usize) {
    for i in 0..count {
        unsafe {
            let dst = (*queue.add(i)).dst;
            if !dst.is_null() {
                (feo_tex_copies.add)(set, dst);
            }
        }
    }
}

unsafe extern "C" {
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn tex_storage_ok(tex: Tex, uncached: i32) -> i32;
    fn tex_cpu_written(tex: *const c_void) -> i32;
    fn mtl_fmt_depth(format: usize) -> i32;
    fn mtl_fmt_block(format: usize) -> i32;
    fn feo_m7_dispatch_block_bytes(format: usize) -> usize;
}

unsafe extern "C-unwind" {
    fn feo_m7_dispatch_storage_dst(tex: Tex) -> i32;
}

macro_rules! property {
    ($id:expr, $name:expr) => {{
        static SEL: OnceLock<usize> = OnceLock::new();
        let sel = *SEL.get_or_init(|| sel_registerName($name.as_ptr()) as usize);
        let send: unsafe extern "C-unwind" fn(Id, Id) -> usize =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send($id, sel as Id)
    }};
}

fn compressed(format: i32) -> bool {
    matches!(format, 0x41..=0x50 | 0x79..=0x94)
}

// Reuploads require writeback even in uncached pools. Otherwise limit the
// bandwidth cost of mirroring GPU-only textures to CPU-readable cached pools.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_tex_target(t: Tex) -> i32 {
    let Some(tex) = (unsafe { t.as_ref() }) else {
        return 0;
    };
    let d = tex.desc;
    if tex.mem == 0 || tex.pool.is_null() || d.samples > 1 || matches!(d.target, 3 | 10) {
        return 0;
    }
    unsafe {
        // The transfer backend takes an aligned tex_t. Replay packets may
        // embed a byte-aligned copy, so realign only that uncommon case.
        #[repr(C, align(8))]
        struct Aligned(Texture);
        let aligned;
        let transfer = if t.addr() & 7 == 0 {
            t
        } else {
            aligned = Aligned(t.read_unaligned());
            &aligned.0
        };
        i32::from(
            feo_m7_dispatch_storage_dst(transfer) != 0
                || ((*tex.pool).flags & 2 == 0
                    && tex_storage_ok(t, i32::from(!compressed(d.format))) != 0
                    && tex_cpu_written(t.cast()) == 0),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_tex_host(t: &Texture, mt: Id) -> i32 {
    let d = t.desc;
    let Some(fmt) = g_nvn_fmt_lut.get(d.format as usize) else {
        return 0;
    };
    unsafe {
        if mt.is_null() || fmt.bpb == 0 || property!(mt, c"sampleCount") != 1 {
            return 0;
        }
        let pf = property!(mt, c"pixelFormat");
        i32::from(
            mtl_fmt_depth(pf) == 0
                && pf != 253
                && feo_m7_dispatch_block_bytes(pf) == usize::from(fmt.bpb)
                && compressed(d.format) == (mtl_fmt_block(pf) != 0)
                && property!(mt, c"width") == d.width as usize
                && (property!(mt, c"textureType") != 7
                    || property!(mt, c"depth") == d.depth as usize),
        )
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Geometry {
    base: u64,
    stride: u64,
    x0: u32,
    x1: u32,
    y: u32,
    rows: u32,
    th: u32,
    td: u32,
    columns: u32,
    blocks_y: u32,
    volume: u32,
    z: u32,
    linear: u32,
    bpb: u32,
    level: u32,
    rect: [i32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Band {
    lo: u64,
    hi: u64,
    y: u32,
    rows: u32,
}

#[repr(C)]
struct Store {
    encoder: *mut Id,
    pipeline: Id,
    source: u64,
    pitch: u64,
    image: u64,
    edges: Id,
    edge_ranges: [u64; 3],
}

// Matches swz's parameter buffer in deswz.metal. The arena slot is 160
// bytes. Only the 144 bytes read by the kernel are initialized.
#[repr(C)]
struct Parameters {
    source_offset: u64,
    dst_offset: u64,
    base: u64,
    pitch: u64,
    image: u64,
    layer_stride: u64,
    edge_ranges: [u64; 3],
    page_table: u64,
    va: u64,
    first_page: u64,
    x0: u32,
    x1: u32,
    y: u32,
    rows: u32,
    th: u32,
    columns: u32,
    gob_order: u32,
    td: u32,
    z: u32,
    blocks_y: u32,
    volume: u32,
    linear: u32,
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, pool) == 96);
    assert!(size_of::<Blit>() == 120 && offset_of!(Blit, barrier) == 113);
    assert!(size_of::<Geometry>() == 88 && offset_of!(Geometry, rect) == 68);
    assert!(size_of::<Store>() == 72 && offset_of!(Store, edge_ranges) == 48);
    assert!(size_of::<Parameters>() == 144 && offset_of!(Parameters, x0) == 96);
    assert!(size_of::<Band>() == 24);
};

unsafe extern "C" {
    fn getpagesize() -> i32;
    fn feo_gsb_bands(size: u64, geo: &Geometry, count: u32, out: *mut Band) -> i32;
}

unsafe extern "C-unwind" {
    fn mtl_gpu_addr(addr: u64, len: u64, buf: *mut Id, offset: *mut u64, gpu: *mut u64) -> i32;
    fn feo_tex_arena(size: usize, gpu: *mut u64) -> *mut u8;
    fn feo_tex_encoder(encoder: *mut Id) -> Id;
    fn feo_tex_pages(pool: *const c_void, addr: u64, len: u64, table: *mut u64) -> i32;
    fn feo_tex_temp(addr: u64, len: u64) -> i32;
    fn feo_tex_mapping(lo: u64, hi: u64, base: *mut u64, gpu: *mut u64) -> i32;
    fn feo_tex_written(tex: Tex);
    fn feo_tex_missed(tex: Tex, level: u32);
    fn enc_c_pso(encoder: Id, pipeline: Id);
    fn enc_c_args(encoder: Id, address: u64, index: usize);
    fn enc_c_dispatch(encoder: Id, groups: Size, threads: Size);
}

struct Destination {
    gpu: u64,
    offset: u64,
    table: u64,
    lo: u64,
}

impl Band {
    fn temporary(self, va: u64) -> bool {
        self.hi > self.lo
            && unsafe { feo_tex_temp(va.wrapping_add(self.lo), self.hi - self.lo) != 0 }
    }

    fn map(self, va: u64, size: u64) -> Option<Destination> {
        let mut gpu = 0;
        if self.temporary(va) {
            let mask = unsafe { getpagesize() } as u64 - 1;
            let lo = va.wrapping_add(self.lo) & !mask;
            let hi = va.wrapping_add(self.hi).wrapping_add(mask) & !mask;
            let mut base = 0;
            if hi > lo && unsafe { feo_tex_mapping(lo, hi, &mut base, &mut gpu) != 0 } {
                // The mapping can start after the texture. In that case the
                // kernel adds a negative byte offset to the level address.
                return Some(Destination {
                    gpu: gpu.wrapping_add(va.saturating_sub(base)),
                    offset: va.min(base).wrapping_sub(base),
                    table: 0,
                    lo: 0,
                });
            }
        }
        let mut buffer = ptr::null_mut();
        let mut offset = 0;
        (unsafe { mtl_gpu_addr(va, size, &mut buffer, &mut offset, &mut gpu) } != 0).then_some(
            Destination {
                gpu,
                offset: 0,
                table: 0,
                lo: 0,
            },
        )
    }
}

impl Store {
    unsafe fn sparse(&self, t: &Texture, g: &Geometry, n: u32) -> Option<Destination> {
        let va = t.mem;
        let desc = t.desc;
        let next = g.level.wrapping_add(1);
        let end = if next < t.desc.levels.max(1) {
            unsafe { nvn_tex_level_offset(&desc, next) }
        } else {
            t.layout.layer_size
        };
        let span = end.wrapping_sub(unsafe { nvn_tex_level_offset(&desc, g.level) });
        let layers = if g.volume != 0 {
            0
        } else {
            u64::from(n.wrapping_sub(1)).wrapping_mul(g.stride)
        };
        let lo = g.base;
        let hi = lo
            .wrapping_add(layers)
            .wrapping_add(span)
            .min(t.layout.size);
        if va & 15 != 0 || hi <= lo {
            unsafe { feo_tex_missed(t, g.level) };
            return None;
        }
        let start = va.wrapping_add(lo);
        let pages = (va.wrapping_add(hi).wrapping_add(4095) >> 12).wrapping_sub(start >> 12);
        let mut gpu = 0;
        unsafe {
            let table = feo_tex_arena((pages as usize).wrapping_mul(8), &mut gpu);
            (feo_tex_pages(t.pool.cast(), start, hi - lo, table.cast()) != 0).then_some(
                Destination {
                    gpu,
                    offset: 0,
                    table: gpu,
                    lo,
                },
            )
        }
    }

    unsafe fn emit(&self, t: &Texture, g: &Geometry, n: u32, src_off: u64, dst: Destination) {
        let va = t.mem;
        let mut address = 0;
        unsafe {
            let p = feo_tex_arena(160, &mut address).cast::<Parameters>();
            p.write(Parameters {
                source_offset: src_off,
                dst_offset: dst.offset,
                base: g.base,
                pitch: self.pitch,
                image: self.image,
                layer_stride: g.stride,
                edge_ranges: self.edge_ranges,
                page_table: dst.table,
                va,
                first_page: va.wrapping_add(dst.lo) >> 12,
                x0: g.x0,
                x1: g.x1,
                y: g.y,
                rows: g.rows,
                th: g.th,
                columns: g.columns,
                gob_order: u32::from(t.desc.gob_order),
                td: g.td,
                z: g.z,
                blocks_y: g.blocks_y,
                volume: g.volume,
                linear: g.linear,
            });
            let mut enc = *self.encoder;
            if enc.is_null() {
                enc = feo_tex_encoder(self.encoder);
                enc_c_pso(enc, self.pipeline);
            }
            enc_c_args(enc, self.source, 0);
            enc_c_args(enc, dst.gpu, 1);
            enc_c_args(enc, address, 2);
            let edges = if self.edges.is_null() {
                dst.gpu
            } else {
                property!(self.edges, c"gpuAddress") as u64
            };
            enc_c_args(enc, edges, 3);
            let nx = g.x1.wrapping_sub(g.x0 & !15).wrapping_add(15) / 16;
            enc_c_dispatch(
                enc,
                Size(nx.div_ceil(32) as usize, g.rows as usize, n as usize),
                Size(32, 1, 1),
            );
        }
    }
}

// Every path records one hazard before the first write, with the original
// full texture size. A split store still records it when all bands fail to
// map, but the caller must not publish a successful store in that case.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_tex_store(
    s: &Store,
    t: &Texture,
    g: &Geometry,
    n: u32,
    noted: i32,
    sparse: i32,
) -> i32 {
    let va = t.mem;
    let note = || {
        if noted == 0 {
            unsafe { feo_tex_written(t) }
        }
    };
    unsafe {
        if sparse != 0 {
            let Some(dst) = s.sparse(t, g, n) else {
                return 0;
            };
            note();
            s.emit(t, g, n, 0, dst);
        } else {
            let mut bands = [Band::default(); 10];
            let count = feo_gsb_bands(t.layout.size, g, n, bands.as_mut_ptr()) as usize;
            if count != 0 && bands[0].temporary(va) {
                note();
                let mut emitted = false;
                for &band in &bands[1..=count] {
                    let Some(dst) = band.map(va, t.layout.size) else {
                        continue;
                    };
                    let sub = Geometry {
                        y: band.y,
                        rows: band.rows,
                        ..*g
                    };
                    let off = u64::from(band.y.wrapping_sub(g.y)).wrapping_mul(s.pitch);
                    s.emit(t, &sub, 1, off, dst);
                    emitted = true;
                }
                return i32::from(emitted);
            }
            let Some(dst) = bands[0].map(va, t.layout.size) else {
                return 0;
            };
            note();
            s.emit(t, g, n, 0, dst);
        }
    }
    1
}

// Texture reclamation runs at submission boundaries, before an encoder can
// acquire any of the upload slots. The pressure callback may concurrently
// request the next trim and the GPU completion thread may retire resources.
use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};

#[repr(C)]
#[derive(Default)]
struct Dead {
    count: u32,
    serials: u32,
    pinned: u32,
    bytes: u64,
}

#[repr(C)]
#[derive(Default)]
struct Report {
    start: u64,
    before: u64,
    after: u64,
    heap_bytes: u64,
    spare_bytes: u64,
    package_bytes: u64,
    scratch_bytes: u64,
    upload_bytes: u64,
    dead: Dead,
    heaps: u32,
    spares: u32,
    packages: u32,
    scratch: u32,
    uploads: u32,
    idle: u32,
    level: i32,
    budget: i32,
}

type Trim = unsafe extern "C-unwind" fn(u64, *mut u32) -> u64;

#[repr(C)]
struct Pressure {
    now: *const u32,
    last: *mut u32,
    level: *mut i32,
    sweep: *mut u32,
    census_ns: *mut u64,
    busy: *const AtomicI32,
    done: *const AtomicU64,
    serial: *const u64,
    fence: *const AtomicU64,
    total: unsafe extern "C-unwind" fn() -> u64,
    clock: unsafe extern "C-unwind" fn() -> u64,
    census: unsafe extern "C-unwind" fn(),
    targets: unsafe extern "C-unwind" fn(i32) -> Dead,
    spare: unsafe extern "C-unwind" fn(i32, *mut u32) -> u64,
    movie: unsafe extern "C-unwind" fn(i32),
    patches: unsafe extern "C-unwind" fn(i32),
    evict: unsafe extern "C-unwind" fn(u32, *mut u32) -> u64,
    scratch: Trim,
    snapshots: [Trim; 3],
    pipelines: unsafe extern "C-unwind" fn(i32) -> u32,
    commit: unsafe extern "C-unwind" fn(),
    deferred: unsafe extern "C-unwind" fn(u64, u64, i32, *mut u64, *mut u64) -> u64,
    wait: unsafe extern "C-unwind" fn(u64, u64),
}

const _: () = {
    assert!(size_of::<Report>() == 120 && offset_of!(Report, heaps) == 88);
    assert!(size_of::<Pressure>() == 25 * size_of::<usize>());
};

unsafe extern "C" {
    static feo_tex_pressure: Pressure;
    fn res_budget_pressure(bytes: u64, ws: u64) -> i32;
    fn mp_act_level() -> i32;
    fn nvn_shadow_trim(done: u64, serial: u64, idle: u64) -> u64;
    fn feo_m2_pressure(count: *mut u32) -> u64;
    fn defer_drain_wait();
    fn rh_trim_n(all: i32, out: *mut u32) -> u64;
}

impl Pressure {
    // Deciseconds. Escalation and a new time origin bypass the cooldown.
    unsafe fn budget_level(&self, ws: u64) -> i32 {
        unsafe {
            if mp_act_level() == 0 {
                return 0;
            }
            let pressure = res_budget_pressure((self.total)(), ws);
            if pressure == 0 {
                *self.level = 0;
            }
            if pressure < 2 {
                return 0;
            }
            let critical = pressure >= 3;
            let cooldown = if critical { 10 } else { 100 };
            let now = *self.now;
            let last = *self.last;
            if last != 0 && pressure <= *self.level && now >= last && now - last < cooldown {
                return 0;
            }
            *self.last = now;
            *self.level = pressure;
            1 + i32::from(critical)
        }
    }

    unsafe fn count(&self) -> u64 {
        unsafe { (self.deferred)(0, 0, 0, ptr::null_mut(), ptr::null_mut()) }
    }

    unsafe fn reclaim(&self, report: &mut Report) {
        unsafe {
            defer_drain_wait();
            (self.commit)();
            let mut count = 0;
            let bytes = rh_trim_n(1, &mut count);
            if count != 0 {
                report.heaps = report.heaps.wrapping_add(count);
                report.heap_bytes = report.heap_bytes.wrapping_add(bytes);
                (self.commit)();
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_tex_trim(request: i32, ws: u64, output: *mut Report) -> i32 {
    unsafe {
        let p = &feo_tex_pressure;
        let level = if request == 0 {
            p.budget_level(ws)
        } else {
            request
        };
        if level == 0 {
            return 0;
        }
        let budget = i32::from(request == 0);
        let critical = level >= 2;
        let start = (p.clock)();
        let interval = if budget != 0 {
            300_000_000_000
        } else {
            30_000_000_000
        };
        if (*p.census_ns == 0 || start.wrapping_sub(*p.census_ns) >= interval)
            && (*p.busy).swap(1, Ordering::AcqRel) == 0
        {
            *p.census_ns = start;
            (p.census)();
        }
        let mut r = Report {
            start,
            level,
            budget,
            idle: if critical { 50 } else { 300 },
            ..Report::default()
        };
        r.dead = (p.targets)(i32::from(critical));
        r.spare_bytes = (p.spare)(1, &mut r.spares);
        (p.movie)(1);
        (p.patches)(1);
        r.package_bytes = (p.evict)(r.idle, &mut r.packages);
        *p.sweep = *p.now;
        r.scratch_bytes = (p.scratch)(0, &mut r.scratch);
        for trim in p.snapshots {
            trim(0, &mut 0);
        }
        nvn_shadow_trim((*p.done).load(Ordering::SeqCst), *p.serial, 0);
        r.upload_bytes = feo_m2_pressure(&mut r.uploads);
        if critical {
            (p.pipelines)(1);
        }
        r.before = p.count();
        p.reclaim(&mut r);

        // Measure the queue under its mutex after reclamation. A budget
        // warning may already have cleared by then. Wait only for fences
        // belonging to committed work and cap the wait at 250 ms.
        let current = (*p.fence).load(Ordering::Acquire);
        let mut wait = 0;
        let mut pending = 0;
        r.after = (p.deferred)(
            if critical { current } else { 0 },
            ws,
            budget,
            &mut wait,
            &mut pending,
        );
        let released = r
            .dead
            .bytes
            .wrapping_add(r.package_bytes)
            .wrapping_add(r.spare_bytes)
            .wrapping_add(r.upload_bytes);
        if wait != 0 && pending.max(released) >= 32 << 20 {
            (p.wait)(wait, 250_000_000);
            p.reclaim(&mut r);
            r.after = p.count();
        }
        output.write(r);
    }
    1
}
