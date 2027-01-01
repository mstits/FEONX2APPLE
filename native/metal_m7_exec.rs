// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal command replay. Only the submission thread mutates the replay state.
//! All field pointers in the bridge are permanent. Do not keep Rust references
//! to their targets across an encoder callback: ending a pass can drain queues
//! and change the bindings. Buffer and texture objects stay owned by ARC.
use core::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of},
    ptr::{self, null},
};

type Bytes = *const u8;
type Opaque = *const c_void;
type Void = unsafe extern "C-unwind" fn();
type Check = unsafe extern "C-unwind" fn() -> i32;
type Span = unsafe extern "C-unwind" fn(u64, u64) -> i32;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Range {
    address: u64,
    size: u64,
}

impl Range {
    fn overlaps(self, other: Self) -> bool {
        self.size != 0
            && other.size != 0
            && if self.address <= other.address {
                other.address - self.address < self.size
            } else {
                self.address - other.address < other.size
            }
    }

    fn end(self) -> Option<u64> {
        self.address.checked_add(self.size)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CopyRecord {
    src: u64,
    dst: u64,
    size: u64,
    // Metal offsets and strong object references are never read or moved.
    metal: MaybeUninit<[u64; 4]>,
}

impl CopyRecord {
    fn source(self) -> Range {
        Range {
            address: self.src,
            size: self.size,
        }
    }

    fn target(self) -> Range {
        Range {
            address: self.dst,
            size: self.size,
        }
    }

    fn forward(self, read: Range) -> Option<Range> {
        let offset = read.address.checked_sub(self.dst)?;
        if read.size > self.size.checked_sub(offset)? {
            return None;
        }
        Some(Range {
            address: self.src.checked_add(offset)?,
            ..read
        })
    }
}

// Scan newest first. Partial coverage from a later write rules out using
// an earlier source, even when the earlier copy covered the whole read.
fn hit(copies: &[CopyRecord], read: Range, write: bool) -> Option<CopyRecord> {
    copies
        .iter()
        .rev()
        .find(|c| read.overlaps(c.target()) || write && read.overlaps(c.source()))
        .copied()
}

#[repr(C)]
struct Texture {
    magic: u32,
    target: i32,
    format: i32,
    flags: u32,
    samples: i32,
    width: u32,
    height: u32,
    dimensions: MaybeUninit<[u32; 5]>,
    size: u64,
    layout: MaybeUninit<[u64; 4]>,
    mem: u64,
    owner: MaybeUninit<[u64; 3]>,
    serial: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct View {
    flags: u8,
    target: u8,
    base: u8,
    levels: u8,
    format: u16,
    layer: u16,
    layers: u16,
    rest: MaybeUninit<[u8; 6]>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Targets {
    n: i32,
    color: [*const Texture; 8],
    views: [View; 8],
    active: [u8; 8],
    depth: *const Texture,
    depth_view: View,
    has_depth_view: u8,
}

impl Targets {
    unsafe fn conflicts(&self, src: Range, dst: Option<Range>) -> bool {
        core::iter::once(self.depth)
            .chain(self.color.iter().copied().take(self.n.max(0) as usize))
            .any(|texture| {
                if texture.is_null() {
                    return false;
                }
                let mem = unsafe { (*texture).mem };
                if mem == 0 {
                    return false;
                }
                let range = Range {
                    address: mem,
                    size: unsafe { (*texture).size },
                };
                range.size == 0 || range.overlaps(src) || dst.is_some_and(|d| range.overlaps(d))
            })
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Indexed {
    primitive: i32,
    format: i32,
    count: i32,
    parameters: [i32; 3],
    index: u64,
    indirect: u64,
    multi: u64,
    tail: MaybeUninit<[u32; 2]>,
}

#[repr(C)]
struct Uniform {
    stage: i32,
    index: i32,
    range: Range,
}

#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    texture_type: u8,
    pixel_class: u8,
    register: u16,
    data: MaybeUninit<[u8; 10]>,
    atomic: u8,
    tail: MaybeUninit<[u8; 11]>,
}

#[repr(C)]
struct Stage {
    reflection: Opaque,
    bindings: *const Binding,
    count: i32,
}

#[repr(C)]
struct CopyApi {
    copies: *const CopyRecord,
    count: *const i32,
    vertices: *const Range,
    uniforms: *const Uniform,
    targets: *const Targets,
    superset: *const Targets,
    subset: *const i32,
    overflow: *const i32,
    uniform_count: *const i32,
    uniform_copy: *mut i32,
    epoch: *mut u64,
    pool_generation: *const u64,
    next: *mut Bytes,
    pass: *const u64,
    encoder: *const Opaque,
    storage_hits: Span,
    hardware_hits: Span,
    gpu_live: Span,
    held: unsafe extern "C-unwind" fn(Opaque, u64) -> i32,
    uniform_hits: Span,
    uniform_covers: Span,
    uniform_read: unsafe extern "C-unwind" fn(u64, usize, *mut c_void),
    pending: Span,
    pending_read: unsafe extern "C-unwind" fn(i32, u64, u64, *mut c_void, *mut i32) -> i32,
    snap: unsafe extern "C-unwind" fn(u64, u64, u64) -> Bytes,
    contents: unsafe extern "C-unwind" fn(Opaque, i32) -> Bytes,
    note_read: unsafe extern "C-unwind" fn(u64, u64),
    note_write: unsafe extern "C-unwind" fn(u64, u64),
    generation: unsafe extern "C-unwind" fn() -> u64,
    texture_ok: unsafe extern "C-unwind" fn(i32, i32) -> i32,
    stages: unsafe extern "C-unwind" fn(*mut Stage) -> i32,
    streams: unsafe extern "C-unwind" fn(Opaque) -> u32,
    bytes: unsafe extern "C-unwind" fn(i32, Opaque, Opaque, *const Indexed) -> u64,
    bind: unsafe extern "C-unwind" fn(u32, Range),
    draw: unsafe extern "C-unwind" fn(Opaque, *const Indexed),
    end: Void,
}

unsafe extern "C" {
    static feo_m7_exec_copy_api: CopyApi;
    fn nvn_sparse_gen() -> u64;
    fn nvn_sparse_read_alias(lo: u64, hi: u64) -> i32;
    fn nvn_host_readable(a: u64, n: u64) -> i32;
    fn mtl_addr(addr: u64, len: u64, buffer: *mut *mut c_void, offset: *mut u64) -> i32;
    fn mtl_pool_span_flags(a: u64, lo: *mut u64, hi: *mut u64, flags: *mut u32) -> i32;
    fn vconv_ncomp(format: i32) -> i32;
    fn vconv_i2f(format: i32, bits: *mut i32, sign: *mut i32) -> i32;
    fn vconv_elem(format: i32, src: Bytes, dst: *mut f32);
    fn vattr_bytes(format: i32) -> i32;
}
unsafe extern "C-unwind" {
    fn mtl_sub_update(data: Opaque, dst: u64, n: u64);
}

const COPY_LIMIT: u64 = 65536;

impl CopyApi {
    // The replay thread is the only owner of this list. Callbacks that
    // might change it are always invoked after the last use of the slice.
    unsafe fn list(&self) -> &[CopyRecord] {
        unsafe { core::slice::from_raw_parts(self.copies, *self.count as usize) }
    }

    unsafe fn busy(&self, lo: u64, hi: u64) -> bool {
        unsafe {
            *self.overflow != 0
                || (self.storage_hits)(lo, hi) != 0
                || (self.hardware_hits)(lo, hi) != 0
        }
    }

    unsafe fn defer(&self, copy: CopyRecord, index: Option<u64>) -> bool {
        let source = copy.source();
        let target = copy.target();
        let (Some(hi), Some(end)) = (source.end(), target.end()) else {
            return false;
        };
        if source.overlaps(target) {
            return false;
        }
        let CopyRecord { src, dst, size, .. } = copy;
        unsafe {
            if let Some(index) = index {
                if *self.count == 32
                    || size > COPY_LIMIT
                    || (src | dst) & 3 != 0
                    || (index != dst && !(0..16).any(|i| (*self.vertices.add(i)).address == dst))
                    || nvn_sparse_gen() != 0
                {
                    return false;
                }
            } else if *self.uniform_count >= 512 || size > 4096 {
                return false;
            }

            // A forwarded vertex fetch may start earlier than a blit.
            if *self.overflow != 0
                || (self.pending)(src, size) != -1
                || (self.storage_hits)(src, hi) != 0
                || (self.hardware_hits)(src, hi) != 0
                || (self.gpu_live)(src, hi) != 0
                || (self.held)(src as Opaque, size) != 0
            {
                return false;
            }

            if index.is_some() {
                return (self.uniform_hits)(dst, end) == 0
                    && !self
                        .list()
                        .iter()
                        .any(|prior| target.overlaps(prior.source()))
                    && !(*self.targets).conflicts(source, Some(target));
            }
            if (self.uniform_hits)(src, hi) != 0
                || hit(self.list(), source, false).is_some()
                || hit(self.list(), target, true).is_some()
                || nvn_sparse_read_alias(src, hi) != 0
                || nvn_host_readable(src, size) == 0
            {
                return false;
            }
            let targets = if *self.subset != 0 {
                self.superset
            } else {
                self.targets
            };
            if (*targets).conflicts(source, None) {
                return false;
            }

            let (mut low, mut high, mut flags) = (0, 0, 0);
            if mtl_pool_span_flags(src, &mut low, &mut high, &mut flags) == 0
                || flags & 1 != 0
                || hi > high
            {
                return false;
            }
            let (mut sb, mut db, mut so, mut offset) = (ptr::null_mut(), ptr::null_mut(), 0, 0);
            if mtl_addr(src, size, &mut sb, &mut so) == 0
                || mtl_addr(dst, size, &mut db, &mut offset) == 0
            {
                return false;
            }
            let bytes = (self.contents)(sb, 1);
            if bytes.is_null() {
                return false;
            }
            (self.note_read)(src, hi);
            *self.epoch = (*self.epoch).wrapping_add(1);
            mtl_sub_update(bytes.wrapping_add(so as usize).cast(), dst, size);
            *self.uniform_copy = 1;
            (self.note_write)(dst, size);
            true
        }
    }

    unsafe fn shader_ok(&self, stage: &Stage, slot: usize) -> bool {
        for i in 0..stage.count {
            let b = unsafe { &*stage.bindings.add(i as usize) };
            if b.write != 0 || b.atomic != 0 {
                return false;
            }
            match b.kind {
                1 if b.register < 16 => {
                    let u = unsafe { (*self.uniforms.add(slot * 16 + b.register as usize)).range };
                    if u.address == 0 {
                        continue;
                    }
                    let Some(size) = u.size.checked_add(255) else {
                        return false;
                    };
                    if u.size == 0
                        || hit(
                            unsafe { self.list() },
                            Range {
                                size: size & !255,
                                ..u
                            },
                            false,
                        )
                        .is_some()
                    {
                        return false;
                    }
                }
                3 if b.register < 256 && b.texture_type != 9 => {
                    if unsafe { (self.texture_ok)(slot as i32, b.register as i32) } == 0 {
                        return false;
                    }
                }
                // Samplers, support, C1, border, push constants and CB sizes.
                2 | 7 | 8 | 11 | 15 | 26 | 27 | 32 => {}
                _ => return false,
            }
        }
        true
    }

    unsafe fn resolve(&self, di: &mut Indexed, forwarded: &mut [Range; 16]) -> Option<u32> {
        unsafe {
            if (self.generation)() != *self.pool_generation
                || nvn_sparse_gen() != 0
                || di.indirect != 0
                || di.multi != 0
                || di.count <= 0
                || !matches!(di.format, 1 | 2)
                || di.primitive != 4
            {
                return None;
            }
            let mut stages = [const {
                Stage {
                    reflection: null(),
                    bindings: null(),
                    count: 0,
                }
            }; 2];
            if (self.stages)(stages.as_mut_ptr()) == 0
                || !self.shader_ok(&stages[0], 0)
                || !self.shader_ok(&stages[1], 1)
            {
                return None;
            }
            let bytes = (di.count as u64) << di.format;
            let indices = Range {
                address: di.index,
                size: bytes,
            };
            if let Some(c) = hit(self.list(), indices, false) {
                di.index = c.forward(indices)?.address;
            }
            let rf = stages[0].reflection;
            let mut mask = 0;
            let mut streams = (self.streams)(rf);
            while streams != 0 {
                let s = streams.trailing_zeros() as usize;
                streams &= streams - 1;
                let output = forwarded.get_mut(s)?;
                let range = *self.vertices.add(s);
                if range.address == 0 || range.size == 0 {
                    continue;
                }
                let Some(c) = hit(self.list(), range, false) else {
                    continue;
                };
                *output = if let Some(all) = c.forward(range) {
                    all
                } else {
                    // Dynamic vertex bindings often cover more than this draw.
                    // Bound the index scan and retry with the fetched prefix.
                    if bytes > COPY_LIMIT {
                        return None;
                    }
                    let size = (self.bytes)(s as i32, rf, null(), di);
                    if size == 0 || size > range.size {
                        return None;
                    }
                    let prefix = Range { size, ..range };
                    let Some(c) = hit(self.list(), prefix, false) else {
                        continue;
                    };
                    c.forward(prefix)?
                };
                mask |= 1 << s;
            }
            Some(mask)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_exec_defer(
    src: u64,
    dst: u64,
    size: u64,
    index: u64,
    uniform: i32,
) -> i32 {
    let copy = CopyRecord {
        src,
        dst,
        size,
        metal: MaybeUninit::uninit(),
    };
    unsafe { feo_m7_exec_copy_api.defer(copy, (uniform == 0).then_some(index)) as i32 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_exec_copy_hit(address: u64, size: u64) -> i32 {
    hit(
        unsafe { feo_m7_exec_copy_api.list() },
        Range { address, size },
        false,
    )
    .is_some() as i32
}

unsafe fn draw_copy(di: *const Indexed) {
    unsafe {
        let api = &feo_m7_exec_copy_api;
        let mut local = *di;
        let mut forwarded = [Range::default(); 16];
        let mut saved = [Range::default(); 16];
        let Some(mask) = api.resolve(&mut local, &mut forwarded) else {
            (api.end)();
            (api.draw)(null(), di);
            return;
        };
        let mut slots = mask;
        while slots != 0 {
            let s = slots.trailing_zeros() as usize;
            slots &= slots - 1;
            saved[s] = *api.vertices.add(s);
            (api.bind)(s as u32, forwarded[s]);
        }
        let next = api.next.replace(null());
        let pass = *api.pass;
        (api.draw)(null(), &local);
        *api.next = next;
        let mut slots = mask;
        while slots != 0 {
            let s = slots.trailing_zeros() as usize;
            slots &= slots - 1;
            (api.bind)(s as u32, saved[s]);
        }
        if !(*api.encoder).is_null() && pass != *api.pass {
            (api.end)();
        }
    }
}

unsafe fn mapped(lo: u64, n: u64) -> Bytes {
    unsafe {
        let (mut mb, mut offset) = (ptr::null_mut(), 0);
        if mtl_addr(lo, n, &mut mb, &mut offset) == 0 || nvn_host_readable(lo, n) == 0 {
            return null();
        }
        let bytes = (feo_m7_exec_copy_api.contents)(mb, 0);
        if bytes.is_null() {
            null()
        } else {
            bytes.wrapping_add(offset as usize)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_exec_vertices(lo: u64, hi: u64) -> Bytes {
    unsafe {
        let api = &feo_m7_exec_copy_api;
        let n = hi.wrapping_sub(lo);
        if nvn_sparse_read_alias(lo, hi) != 0
            || (api.pending)(lo, n) != -1
            || api.busy(lo, hi)
            || (api.gpu_live)(lo, hi) != 0
        {
            return null();
        }
        mapped(lo, n)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_exec_uniform(reg: i32, off: u16, out: *mut f32) -> i32 {
    if !(0..16).contains(&reg) {
        return 0;
    }
    unsafe {
        let api = &feo_m7_exec_copy_api;
        let u = (*api.uniforms.add(reg as usize)).range;
        let n = off as u64 + 4;
        if u.address == 0 || n > u.size {
            return 0;
        }
        let Some(end) = u.address.checked_add(n) else {
            return 0;
        };
        let a = end - 4;
        if *api.uniform_count != 0 && (api.uniform_hits)(a, end) != 0 {
            if (api.uniform_covers)(a, end) == 0 {
                return 0;
            }
            (api.uniform_read)(a, 4, out.cast());
            return 1;
        }
        let pending = (api.pending)(a, 4);
        if pending == -2 {
            return 0;
        }
        if pending >= 0 {
            let mut kind = 0;
            return (api.pending_read)(pending, a, 4, out.cast(), &mut kind);
        }
        if api.busy(a, end) {
            return 0;
        }
        let mut bytes = (api.snap)(u.address, u.size, n);
        if bytes.is_null() {
            if (api.gpu_live)(a, end) != 0 || nvn_sparse_read_alias(a, end) != 0 {
                return 0;
            }
            bytes = mapped(a, 4);
            if bytes.is_null() {
                return 0;
            }
        }
        ptr::copy_nonoverlapping(bytes, out.cast(), 4);
        1
    }
}

fn convertible(format: i32) -> bool {
    let (mut bits, mut sign) = (0, 0);
    unsafe { vconv_ncomp(format) != 0 || vconv_i2f(format, &mut bits, &mut sign) != 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_exec_decode(format: i32, bytes: Bytes, dst: *mut f32) -> i32 {
    if format == 0x2e {
        unsafe { ptr::copy_nonoverlapping(bytes, dst.cast(), 16) };
    } else if convertible(format) {
        unsafe { vconv_elem(format, bytes, dst) };
    } else {
        return 0;
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn feo_m7_exec_vertex_size(format: i32) -> i32 {
    if format == 0x2e || convertible(format) {
        unsafe { vattr_bytes(format) }
    } else {
        0
    }
}

// Command replay ----------------------------------------------------------

use core::{
    ffi::c_char,
    sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering},
};
use std::sync::OnceLock;

type Text = *const c_char;
type Cmd = unsafe extern "C-unwind" fn(Bytes);
type Test = unsafe extern "C-unwind" fn(u32) -> i32;
type Taken = unsafe extern "C-unwind" fn(Bytes) -> i32;
type Batch = unsafe extern "C-unwind" fn(Bytes) -> Bytes;
type Compare = unsafe extern "C-unwind" fn(*const Targets, *const Targets) -> i32;

#[repr(C)]
struct Live {
    targets: Targets,
    bound: i32,
    clear: [u8; 8],
    colors: [[f64; 4]; 8],
    barriers: [u64; 8],
    depth: u8,
    stencil: u8,
    depth_value: f64,
    stencil_value: u32,
    scissor: [i32; 4],
    has_scissor: i32,
    prefer: u8,
}

// Prefix of the encoder's state. It is reset as a whole by rp_end_at.
#[repr(C)]
struct Pass {
    mode: i32,
    flags: [i32; 3],
    dual: i32,
    merged: i32,
    subset: i32,
    ever: i32,
    superset: Targets,
    slice: i32,
    low: i32,
    high: i32,
    layer: i32,
    applied: i32,
    face: i32,
    faces: [i32; 2],
    layers: [u8; 8],
    visibility: i32,
    has_visibility: i32,
    alias: [u32; 3],
    index: u64,
    vertex_barrier: i32,
    order: i32,
    late: i32,
    draws: i32,
}

#[repr(C)]
struct ClearColor {
    index: i32,
    mask: i32,
    values: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ClearDepth {
    depth: f32,
    write: i32,
    stencil: i32,
    mask: i32,
}

#[repr(C)]
struct Stamp {
    wall: u64,
    cpu: u64,
}

#[repr(C)]
struct Replay {
    current: *mut Bytes,
    redirect: *mut Bytes,
    returns: *mut Bytes,
    depth: *mut i32,
    tess: *mut i32,
    initialized: *const i32,
    unbound: *mut i32,
    lazy: *const i32,
    mesh: *const i32,
    stamps: *mut i32,
    notes: *mut i32,
    overflow: *mut i32,
    skip: *mut i32,
    tiled: *mut i32,
    faces: *const i32,
    hoisted: *const i32,
    lo: *const u64,
    hi: *const u64,
    runs: *mut u64,
    cuts: *const u64,
    bytes: *mut u64,
    bounds: *mut u64,
    reports: *mut u64,
    resets: *mut u64,
    alloc: *mut u64,
    op: *mut u64,
    opn: *mut u64,
    last: *mut u64,
    visible: *mut i32,
    counting: *mut i32,
    need: *mut i32,
    fence: *const AtomicU64,
    frame: *const AtomicU64,
    init: Void,
    flush: Void,
    land: Void,
    flush_mesh: Void,
    reset: Void,
    clear: Void,
    dump: Check,
    profile: Check,
    allocated: unsafe extern "C-unwind" fn(i32) -> u64,
    keep_clear: Test,
    keep_mesh: Test,
    face: Taken,
    hoist: Taken,
    state: unsafe extern "C-unwind" fn(u32, Bytes) -> i32,
    program_log: unsafe extern "C-unwind" fn(Bytes, Bytes),
    note: unsafe extern "C-unwind" fn(u64, i32, u64),
    value: unsafe extern "C-unwind" fn(u64, *mut u64) -> i32,
    post: unsafe extern "C-unwind" fn(u32, u64),
    scan: Cmd,
    hardware: unsafe extern "C-unwind" fn(u64),
    as_note: unsafe extern "C-unwind" fn(u64, u64, u64),
    copy: unsafe extern "C-unwind" fn(u64, u64, u64, i32),
    update: unsafe extern "C-unwind" fn(Bytes, u64, u64),
    begin: unsafe extern "C-unwind" fn() -> Stamp,
    end: unsafe extern "C-unwind" fn(i32, Stamp),
    draw: unsafe extern "C-unwind" fn(Bytes, *const Indexed),
    multi: Cmd,
    feedback: Cmd,
    b2t: unsafe extern "C-unwind" fn(Bytes, u32),
    t2b: unsafe extern "C-unwind" fn(Bytes, u32),
    t2t: Cmd,
    clear_tex: Cmd,
    mips: Batch,
    clears: Batch,
    draw_tex: Cmd,
    scale: Cmd,
    build: Cmd,
    as_copy: Cmd,
    bind: Cmd,
    rays: Cmd,
    compute: Cmd,
}

#[repr(C)]
struct Graphics {
    live: *mut Live,
    pass: *mut Pass,
    deferred: *mut Targets,
    cb: *const Opaque,
    feedback: *const Opaque,
    diff: *mut Text,
    resume: *mut i32,
    dirty: *mut i32,
    blocked: *const i32,
    writes: *const i32,
    stages: *const i32,
    tf_bar: *mut i32,
    game: *mut u32,
    dispatch: *mut i32,
    omit: *const u8,
    targets: *mut u64,
    unbinds: *mut u64,
    merges: *mut u64,
    subsets: *mut u64,
    slices: *mut u64,
    barrier: *mut u64,
    texture: *mut u64,
    vertex: *mut u64,
    epoch: *const u64,
    mdx: *const u64,
    indices: *mut u64,
    wide: *mut u64,
    restart: *mut u64,
    multi: *mut u64,
    multi_epoch: *mut u64,
    index_count: *mut i32,
    wide_count: *mut i32,
    restart_count: *mut i32,
    cont: Check,
    unbind: Check,
    subset: Check,
    depth: Check,
    lazy: Check,
    vertex_barrier: Check,
    same: Compare,
    prefix: Compare,
    push: Void,
    cut: Void,
    bar: Void,
    layer: unsafe extern "C-unwind" fn(*const Texture, u32, usize),
    full: unsafe extern "C-unwind" fn(*const Texture, *const View, i32) -> i32,
    zero: unsafe extern "C-unwind" fn(i32) -> i32,
    invalid: unsafe extern "C-unwind" fn(i32),
    invalidate: unsafe extern "C-unwind" fn(u64),
    color: unsafe extern "C-unwind" fn(*const ClearColor),
    ds: unsafe extern "C-unwind" fn(*const ClearDepth),
}

#[repr(C)]
struct Submit {
    dirty: *const u32,
    package: *const i32,
    movie: *const i32,
    mirrors: *const i32,
    pending: *const AtomicI32,
    retire: *const AtomicU32,
    generation: *const AtomicU64,
    sparse: *const u64,
    runs: *const u64,
    shadow: *const u64,
    log: *const u64,
    uniform: *mut u64,
    read: *mut u64,
    stop: *mut Bytes,
    side: *const Opaque,
    blit: *const Opaque,
    operations: *const i32,
    nw: *mut i32,
    nr: *mut i32,
    dw: *mut i32,
    dr: *mut i32,
    lo: *mut u64,
    hi: *mut u64,
    draw_lo: *mut u64,
    draw_hi: *mut u64,
    flush: Void,
    end: Void,
    drain: Void,
    preserve: Void,
    program: Void,
}

const _: () = {
    assert!(
        size_of::<Texture>() == 128
            && offset_of!(Texture, size) == 48
            && offset_of!(Texture, mem) == 88
    );
    assert!(
        size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208 && size_of::<View>() == 16
    );
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, atomic) == 16);
    assert!(
        size_of::<Indexed>() == 56
            && offset_of!(Indexed, index) == 24
            && size_of::<CopyRecord>() == 56
    );
    assert!(size_of::<CopyApi>() == 288 && size_of::<Stage>() == 24);
    assert!(size_of::<Live>() == 624 && offset_of!(Live, scissor) == 596);
    assert!(
        offset_of!(Pass, has_visibility) == 316
            && offset_of!(Pass, index) == 336
            && offset_of!(Pass, draws) == 356
    );
    assert!(
        size_of::<Replay>() == 592 && size_of::<Graphics>() == 408 && size_of::<Submit>() == 240
    );
};

unsafe extern "C" {
    static feo_m7_exec_replay: Replay;
    static feo_m7_exec_graphics: Graphics;
    static feo_m7_exec_submit: Submit;
    fn feo_m7_exec_pd(fmt: Text, ...);
    fn dm_log(fmt: Text, ...);
    fn nvn_dirty_gpu_written(address: usize, n: usize);
    fn nvn_dirty_sparse_log_now() -> u64;
    fn nvn_sparse_shadow_gen() -> u64;
    fn nvn_shadow_pending() -> i32;
    fn nvn_shadow_arm(address: u64, size: u64) -> i32;
    fn treg_sparse_notes();
    fn treg_sampled_pkg_notes(force: i32);
    fn sm_rt_slice(a: *const c_void, b: *const c_void, slice: *mut i32) -> i32;
    fn rt_ncolor(t: *const Targets) -> i32;
}

unsafe extern "C-unwind" {
    fn mtl_sub_event(value: *mut u32, mode: u32, v: u32);
    fn mtl_sub_counter(addr: u64, kind: u32);
    fn mtl_sub_report_value(addr: u64, value: u32);
    fn mtl_sub_fill(address: u64, size: u64, value: u32);
}

// C format strings and promoted arguments mirror the host diagnostics.
// Keep the argument evaluations off the normal path when passdump is off.
macro_rules! pd {
    ($message:literal $(, $v:expr)* $(,)?) => {
        if (feo_m7_exec_replay.dump)() != 0 {
            feo_m7_exec_pd(concat!($message, "\0").as_ptr().cast() $(, $v)*)
        }
    };
}
macro_rules! log {
    ($message:literal $(, $v:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $message, "\0").as_ptr().cast() $(, $v)*)
    };
}

// Preserve "first occurrence" diagnostics without affecting the resource
// counters. Each expansion has its own count and runs on the replay thread.
macro_rules! first {
    ($limit:expr) => {{
        static COUNT: AtomicU32 = AtomicU32::new(0);
        COUNT.load(Ordering::Relaxed) < $limit && COUNT.fetch_add(1, Ordering::Relaxed) < $limit
    }};
}

#[inline]
unsafe fn bump(p: *mut u64) -> u64 {
    unsafe {
        *p = (*p).wrapping_add(1);
        *p
    }
}

#[inline]
unsafe fn encoding() -> bool {
    unsafe { !(*feo_m7_exec_copy_api.encoder).is_null() }
}

#[inline]
unsafe fn pass_number() -> u64 {
    unsafe { *feo_m7_exec_copy_api.pass }
}

#[inline]
unsafe fn end_pass() {
    unsafe { (feo_m7_exec_copy_api.end)() }
}

const END: u32 = 0;
const JUMP: u32 = 1;
const BEGIN: u32 = 2;
const CALL: u32 = 3;
const SIGNAL: u32 = 4;
const REPORT: u32 = 5;
const COPY: u32 = 6;
const UPDATE: u32 = 7;
const TARGETS: u32 = 8;
const CLEAR_COLOR: u32 = 9;
const CLEAR_DEPTH: u32 = 10;
const VIEWPORTS: u32 = 11;
const BIND_PROGRAM: u32 = 14;
const OFFSET: u32 = 24;
const DRAW: u32 = 25;
const INDEXED: u32 = 26;
const DISPATCH: u32 = 27;
const BARRIER: u32 = 28;
const TEX_POOL: u32 = 29;
const SAMP_POOL: u32 = 30;
const B2T: u32 = 31;
const STRIDE: u32 = 32;
const BLEND: u32 = 33;
const T2B: u32 = 34;
const IMAGE: u32 = 35;
const T2T: u32 = 36;
const RESET: u32 = 37;
const CLEAR_TEXTURE: u32 = 38;
const CLEAR_BUFFER: u32 = 39;
const DEPTH_CLAMP: u32 = 40;
const CONDITION: u32 = 41;
const FENCE: u32 = 42;
const TF_BIND: u32 = 43;
const TF_STATE: u32 = 44;
const DISCARD: u32 = 45;
const VERTEX_ONE: u32 = 50;
const DRAW_TEX: u32 = 51;
const ALPHA: u32 = 52;
const PUSH: u32 = 53;
const DLSS: u32 = 54;
const MULTI: u32 = 55;
const PATCH: u32 = 58;
const LINE: u32 = 59;
const BUILD_AS: u32 = 60;
const COPY_AS: u32 = 61;
const BIND_AS: u32 = 62;
const RAYS: u32 = 63;
const BOUNDS: u32 = 64;
const VALUE: u32 = 65;

fn binding(op: u32) -> bool {
    matches!(op, VIEWPORTS..=OFFSET | BLEND | IMAGE | DEPTH_CLAMP | DISCARD..=VERTEX_ONE | ALPHA | PUSH | PATCH | LINE | BOUNDS)
}

fn keeps_targets(op: u32) -> bool {
    binding(op) || matches!(op, TARGETS | TEX_POOL | SAMP_POOL | JUMP | CALL)
}

const PRIMITIVES: u32 = 1;
const FRAGMENTS: u32 = 2;
const TILED: u32 = 4;
const INDIRECT: u32 = 8;
const FULL: u32 = PRIMITIVES | INDIRECT;
const ORDER: u32 = PRIMITIVES | FRAGMENTS | TILED;
const INVALIDATE_SHADER: u32 = 32;
const NON_CACHE: u32 = PRIMITIVES | FRAGMENTS | INDIRECT | 0x40 | 0x80;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    op: u32,
    size: u32,
}

#[derive(Clone, Copy)]
struct Command {
    p: Bytes,
    h: Header,
}

impl Command {
    unsafe fn at(p: Bytes) -> Self {
        Self {
            p,
            h: unsafe { p.cast::<Header>().read_unaligned() },
        }
    }

    fn after(self) -> Bytes {
        self.p.wrapping_add(self.h.size as usize)
    }

    fn data(self) -> Bytes {
        self.p.wrapping_add(8)
    }

    unsafe fn read<T: Copy>(self, offset: usize) -> T {
        unsafe { self.data().add(offset).cast::<T>().read_unaligned() }
    }

    unsafe fn keeps_copies(self, copies: &[CopyRecord]) -> bool {
        match self.h.op {
            COPY | INDEXED => true,
            UPDATE => hit(copies, unsafe { self.read(0) }, true).is_none(),
            BARRIER => unsafe { self.read::<u32>(0) & !INVALIDATE_SHADER == 0 },
            op => binding(op),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_exec_flush_copies() {
    unsafe {
        let r = &feo_m7_exec_replay;
        if *r.stamps == 0 {
            return;
        }
        for i in 0..*r.stamps as usize {
            let lo = *r.lo.add(i);
            let n = (*r.hi.add(i)).wrapping_sub(lo);
            nvn_dirty_gpu_written(lo as usize, n as usize);
            *r.bytes = (*r.bytes).wrapping_add(n);
        }
        let runs = bump(r.runs);
        if runs <= 3 || runs.is_multiple_of(500) {
            let suffix = if *r.overflow != 0 {
                c", range list overflowed (merged)"
            } else {
                c""
            };
            log!(
                "buffer copy runs %llu: %llu prefixes submitted for dependent GPU uploads, %.1f MB stamped%s",
                runs,
                *r.cuts,
                *r.bytes as f64 / 1048576.0,
                suffix.as_ptr()
            );
        }
        *r.stamps = 0;
        *r.overflow = 0;
        *r.notes = 1; // Publish outside the registry lock at the next command boundary.
    }
}

impl Replay {
    #[inline]
    unsafe fn pending(&self) -> bool {
        unsafe {
            *self.unbound
                | *self.lazy
                | *self.mesh
                | *self.stamps
                | *self.notes
                | *feo_m7_exec_copy_api.count
                != 0
        }
    }

    unsafe fn drain(&self, cmd: Command) {
        let op = cmd.h.op;
        unsafe {
            // Callback effects matter: the flush of one queue can populate
            // another, so inspect each live count immediately before use.
            if op != END || *self.depth == 0 {
                if *self.unbound != 0 && !keeps_targets(op) {
                    pd!(
                        "M %llu unbound targets land before op %u",
                        pass_number(),
                        op
                    );
                    (self.flush)();
                }
                if *self.lazy != 0 && (self.keep_clear)(op) == 0 {
                    (self.land)();
                }
                if *self.mesh != 0 && (self.keep_mesh)(op) == 0 {
                    (self.flush_mesh)();
                }
                if op != COPY {
                    if *self.stamps != 0 {
                        feo_m7_exec_flush_copies();
                    }
                    if *self.notes != 0 {
                        *self.notes = 0;
                        treg_sparse_notes();
                        treg_sampled_pkg_notes(0);
                    }
                }
            }
            if *feo_m7_exec_copy_api.count != 0 && !cmd.keeps_copies(feo_m7_exec_copy_api.list()) {
                end_pass();
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Barrier {
    Vertex,
    Split,
    Order(u32),
}

impl Pass {
    fn barrier(
        &self,
        bits: u32,
        open: bool,
        writes: bool,
        stages: i32,
        can_keep: impl FnOnce() -> bool,
    ) -> Barrier {
        if !open {
            return Barrier::Order(0);
        }
        let order = (bits & PRIMITIVES) | (u32::from(bits & (FRAGMENTS | TILED) != 0) << 1);
        if !writes || (order == 0 && bits & INDIRECT == 0) {
            return Barrier::Order(order);
        }
        // A vertex-to-vertex barrier cannot order fragment readers or
        // indirect fetch. Only vertex writers in a regular pass qualify.
        if stages == 1
            && bits & INDIRECT == 0
            && (order & 2 == 0 || self.late == 0)
            && self.slice == 0
            && self.face == 0
            && self.draws & 2 == 0
            && can_keep()
        {
            Barrier::Vertex
        } else {
            Barrier::Split
        }
    }

    fn continued(&self) -> bool {
        self.merged != 0 || self.slice != 0 || self.face != 0
    }
}

impl Graphics {
    unsafe fn game_barrier(&self, bits: u32) {
        unsafe {
            let open = encoding();
            let action = (*self.pass).barrier(bits, open, *self.writes != 0, *self.stages, || {
                (self.vertex_barrier)() != 0
            });
            if (feo_m7_exec_replay.dump)() != 0 {
                let message = match action {
                    Barrier::Vertex => c" (render pass open; vertex barrier keeps the pass)",
                    Barrier::Split => c": ends the pass (shader writes)",
                    Barrier::Order(0) if open => c" (render pass open)",
                    Barrier::Order(0) => c"",
                    Barrier::Order(_) => {
                        c" (render pass open; a later shader write is ordered after its draws)"
                    }
                };
                feo_m7_exec_pd(
                    c"I %llu barrier bits %#x%s".as_ptr(),
                    pass_number(),
                    bits,
                    message.as_ptr(),
                );
            }
            match action {
                Barrier::Vertex => {
                    (self.bar)();
                    bump(self.vertex);
                    (*self.pass).vertex_barrier = 1;
                    (*self.pass).draws = 0;
                    if first!(1) {
                        log!(
                            "a game barrier (bits %#x) after vertex-stage shader writes in a draw pass: a barrier from the vertex stage keeps the pass (first case pass %llu)",
                            bits,
                            pass_number()
                        );
                    }
                    pd!(
                        "M %llu vertex-stage writes before the barrier: a barrier from the vertex stage, the pass goes on",
                        pass_number()
                    );
                }
                Barrier::Split => {
                    end_pass();
                    if first!(1) {
                        log!(
                            "a game barrier (bits %#x) after shader writes in a draw pass: the pass ends there (first case pass %llu)",
                            bits,
                            pass_number()
                        );
                    }
                }
                Barrier::Order(order) => (*self.pass).order |= order as i32,
            }
            if !(*self.feedback).is_null() && bits & ORDER != 0 {
                *self.tf_bar = 1;
            }
            if bits & FULL != 0 {
                let stale = |writer: u64| writer != u64::MAX && writer != *self.epoch;
                if stale(*self.mdx) {
                    bump(feo_m7_exec_copy_api.epoch);
                }
                for (writer, count) in [
                    (self.indices, self.index_count),
                    (self.wide, self.wide_count),
                    (self.restart, self.restart_count),
                ] {
                    if stale(*writer) {
                        *count = 0;
                        *writer = u64::MAX;
                    }
                }
                if stale(*self.multi) {
                    *self.multi_epoch = u64::MAX;
                    *self.multi = u64::MAX;
                }
            }
            if bits & ORDER != 0 {
                *feo_m7_exec_replay.tiled = i32::from(bits & (PRIMITIVES | FRAGMENTS) == 0);
            }
            if bits != 0 {
                *self.game |= bits;
                if bits & !NON_CACHE != 0 {
                    bump(self.barrier);
                }
                if bits & !(NON_CACHE | INVALIDATE_SHADER) != 0 {
                    bump(self.texture);
                }
                *self.dispatch = 1;
            }
        }
    }

    unsafe fn set_targets(&self, new: *const Targets) {
        unsafe {
            bump(self.targets);
            *self.resume = 0;
            let r = &feo_m7_exec_replay;
            let live = self.live;
            let pass = self.pass;
            let current = &raw mut (*live).targets;
            let pending = (*live).depth != 0 || (*live).stencil != 0 || (*live).clear != [0; 8];
            let count = (*new).n.clamp(0, 8) as usize;
            let empty = (*new).depth.is_null() && (0..count).all(|i| (*new).color[i].is_null());
            let open = encoding();
            pd!(
                "M %llu set_rt n=%d depth=%d empty=%d enc=%d",
                pass_number(),
                (*new).n,
                (!(*new).depth.is_null()) as i32,
                empty as i32,
                open as i32
            );
            let regular =
                open && (*pass).mode != 1 && (*pass).dual == 0 && !pending && (*live).bound != 0;
            if empty && regular && (self.cont)() != 0 && (self.unbind)() != 0 {
                *r.unbound = 1;
                ptr::copy_nonoverlapping(new, self.deferred, 1);
                if bump(self.unbinds) == 1 {
                    log!("deferred unbind: first case pass %llu", pass_number());
                }
                return;
            }
            *r.unbound = 0;
            if open && (*live).bound != 0 && !empty {
                let subset = (*pass).subset != 0;
                let base = if subset {
                    &raw const (*pass).superset
                } else {
                    current.cast_const()
                };
                let same = (self.same)(base, new) != 0;
                let cont = regular && (self.cont)() != 0;
                let depth_changed = (*current).depth.is_null() != (*new).depth.is_null();
                if same && cont {
                    (*pass).merged = 1;
                    if subset {
                        (*pass).subset = 0;
                        pd!("M %llu the pass's own targets again", pass_number());
                    } else {
                        if bump(self.merges) == 1 {
                            log!(
                                "same-target continuation: first case pass %llu",
                                pass_number()
                            );
                        }
                        pd!("M %llu same-target continuation pass", pass_number());
                    }
                    ptr::copy_nonoverlapping(new, current, 1);
                    if depth_changed {
                        *self.dirty = 1;
                    }
                    return;
                }
                if !same && cont {
                    if ((self.subset)() != 0 || (self.depth)() != 0)
                        && (*pass).slice == 0
                        && (*pass).face == 0
                        && *self.blocked == 0
                        && *self.omit == 0
                        && (self.prefix)(base, new) != 0
                    {
                        if !subset {
                            ptr::copy_nonoverlapping(current, &raw mut (*pass).superset, 1);
                        }
                        (*pass).subset = 1;
                        (*pass).ever = 1;
                        (*pass).merged = 1;
                        ptr::copy_nonoverlapping(new, current, 1);
                        if depth_changed {
                            *self.dirty = 1;
                        }
                        if bump(self.subsets) == 1 {
                            log!(
                                "leading-target continuation: the game's targets are the first %d of the open pass's; it goes on (first case pass %llu)",
                                rt_ncolor(new),
                                pass_number()
                            );
                        }
                        pd!(
                            "M %llu leading-target continuation: the first %d targets of the pass",
                            pass_number(),
                            rt_ncolor(new)
                        );
                        return;
                    }
                    let diff = if (*self.diff).is_null() {
                        c"?".as_ptr()
                    } else {
                        *self.diff
                    };
                    if first!(8) {
                        log!(
                            "same-target continuation refused (%s) pass %llu",
                            diff,
                            pass_number()
                        );
                    }
                    pd!("M %llu new targets (%s)", pass_number(), diff);
                }
                if same && first!(8) {
                    log!(
                        "same targets, no continuation: enc_mode=%d pend=%d rtc=%d pass %llu",
                        (*pass).mode,
                        pending as i32,
                        (self.cont)(),
                        pass_number()
                    );
                }
            }
            if open && (*pass).slice != 0 && !pending && *self.game == 0 {
                let mut layer = 0;
                if sm_rt_slice(current.cast(), new.cast(), &mut layer) != 0
                    && ((*pass).low..=(*pass).high).contains(&layer)
                {
                    ptr::copy_nonoverlapping(new, current, 1);
                    (*pass).layer = layer;
                    bump(self.slices);
                    *r.tiled = 0;
                    for k in 0..count {
                        if (*new).color[k].is_null() {
                            break;
                        }
                        let view = &(*new).views[k];
                        let level = if view.flags & 1 != 0 { view.base } else { 0 };
                        (self.layer)((*new).color[k], level.into(), layer as usize);
                    }
                    pd!(
                        "M %llu slice-merged pass goes on in layer %d",
                        pass_number(),
                        layer
                    );
                    return;
                }
            }
            if pending && !open && !(*self.cb).is_null() && (self.lazy)() != 0 {
                (self.push)();
            } else {
                (r.flush)();
            }
            *r.tiled = 0;
            (self.cut)();
            ptr::copy_nonoverlapping(new, current, 1);
            (*live).bound = 1;
            (*live).prefer = 0;
        }
    }

    unsafe fn clear_color(&self, c: &ClearColor) {
        unsafe {
            let r = &feo_m7_exec_replay;
            if *r.skip != 0 {
                pd!(
                    "c %llu color clear skipped by conditional rendering slot%d",
                    pass_number(),
                    c.index
                );
                return;
            }
            *r.tiled = 0;
            let live = self.live;
            let t = &raw const (*live).targets;
            let slot = c.index as usize;
            let valid = || slot < 8 && c.index < (*t).n && !(*t).color[slot].is_null();
            let full = || {
                (self.full)(
                    (*t).color[slot],
                    &raw const (*t).views[slot],
                    (*t).active[slot] as i32,
                ) != 0
            };
            if !encoding()
                && c.mask == 15
                && c.values == [0.0; 4]
                && (*live).has_scissor != 0
                && valid()
                && !full()
                && (self.zero)(c.index) != 0
            {
                return;
            }
            if (*self.pass).continued() || ((*self.pass).dual != 0 && c.index >= 1) {
                end_pass();
            }
            if !valid() {
                (self.invalid)(c.index);
                return;
            }
            let tex = (*t).color[slot];
            let serial = (*tex).serial;
            let [x, y, w, h] = (*live).scissor;
            if encoding() || c.mask != 15 || !full() {
                static LOG: OnceLock<bool> = OnceLock::new();
                if *LOG.get_or_init(|| std::env::var_os("DM_NVN_CLEARLOG").is_some()) && first!(40)
                {
                    let [red, green, blue, alpha] = c.values.map(f64::from);
                    log!(
                        "color clear drawn as a triangle frame %llu pass %llu target %d ser=%llu %ux%u mid=%d mask=%#x scissor=%d,%d,%d,%d color=%g,%g,%g,%g",
                        (*r.frame).load(Ordering::SeqCst),
                        pass_number(),
                        c.index,
                        serial,
                        (*tex).width,
                        (*tex).height,
                        encoding() as i32,
                        c.mask,
                        x,
                        y,
                        w,
                        h,
                        red,
                        green,
                        blue,
                        alpha
                    );
                }
                (self.color)(c);
                return;
            }
            (self.invalidate)(serial);
            (*live).clear[slot] = 1;
            (*live).barriers[slot] = (*self.barrier).wrapping_add(1);
            (*live).colors[slot] = c.values.map(f64::from);
            pd!(
                "c %llu color clear recorded slot%d ser=%llu mask=%#x scissor=%d:%d,%d,%d,%d",
                pass_number(),
                c.index,
                serial,
                c.mask,
                (*live).has_scissor,
                x,
                y,
                w,
                h
            );
        }
    }

    unsafe fn clear_depth(&self, c: &ClearDepth) {
        unsafe {
            if *feo_m7_exec_replay.skip != 0 {
                pd!(
                    "c %llu depth-stencil clear skipped by conditional rendering",
                    pass_number()
                );
                return;
            }
            *feo_m7_exec_replay.tiled = 0;
            if (*self.pass).continued() {
                end_pass();
            }
            let live = self.live;
            let t = &raw const (*live).targets;
            let d = (*t).depth;
            let partial = !matches!(c.mask & 255, 0 | 255);
            if !d.is_null() {
                let full =
                    (self.full)(d, &raw const (*t).depth_view, (*t).has_depth_view as i32) != 0;
                if full && !encoding() && c.write != 0 && partial {
                    // Avoid loading the depth plane just to overwrite it.
                    // Only stencil needs a triangle for its masked write.
                    (self.invalidate)((*d).serial);
                    (*live).depth = 1;
                    (*live).depth_value = c.depth.into();
                    (self.ds)(&ClearDepth { write: 0, ..*c });
                    return;
                }
                if !full || partial {
                    (self.ds)(c);
                    return;
                }
            }
            if encoding() {
                if first!(1) {
                    log!(
                        "mid-pass depth-stencil clear: ending this pass; the clear moves to the start of the next pass (first case pass %llu)",
                        pass_number()
                    );
                }
                end_pass();
            }
            let serial = if (*t).depth.is_null() {
                0
            } else {
                (*(*t).depth).serial
            };
            if !(*t).depth.is_null() && (c.write != 0 || c.mask != 0) {
                (self.invalidate)(serial);
            }
            if c.write != 0 {
                (*live).depth = 1;
                (*live).depth_value = c.depth.into();
            }
            if c.mask != 0 {
                (*live).stencil = 1;
                (*live).stencil_value = c.stencil as u32;
            }
            pd!(
                "c %llu depth-stencil clear recorded ser=%llu depth=%g depth_mask=%d stencil=%d stencil_mask=%#x",
                pass_number(),
                serial,
                c.depth as f64,
                c.write,
                c.stencil,
                c.mask
            );
        }
    }
}

impl Replay {
    #[cold]
    unsafe fn profile_allocations(&self, op: u32, level: i32) {
        static PREVIOUS: AtomicU32 = AtomicU32::new(u32::MAX);
        static LAST: AtomicU64 = AtomicU64::new(0);
        static PREVIOUS_ALLOCATOR: AtomicU32 = AtomicU32::new(u32::MAX);
        unsafe {
            if level == 2 {
                let now = (self.allocated)(1);
                let prev = PREVIOUS_ALLOCATOR.swap(op, Ordering::Relaxed);
                if prev < 64 && now > *self.last {
                    let p = self.op.add(prev as usize);
                    *p = (*p).wrapping_add(now - *self.last);
                }
                *self.last = now;
                if op < 64 {
                    bump(self.opn.add(op as usize));
                }
            }
            let now = (self.allocated)(0);
            let last = LAST.swap(now, Ordering::Relaxed);
            let prev = PREVIOUS.swap(op, Ordering::Relaxed);
            if prev < 64 && now > last {
                let p = self.alloc.add(prev as usize);
                *p = (*p).wrapping_add(now - last);
            }
        }
    }

    unsafe fn counter(&self, cmd: Command) {
        unsafe {
            let packed = cmd.read::<u64>(0);
            let hint = packed >> 62;
            let kind = packed & ((1 << 62) - 1);
            let reset = cmd.h.op == RESET;
            let counters = if reset { self.resets } else { self.reports };
            bump(counters.add((kind & 31) as usize));
            let split = || encoding() && (*feo_m7_exec_graphics.pass).has_visibility == 0;
            if reset {
                pd!("Q reset type=%llu cmd=%p", kind, cmd.p);
                if kind != 1 {
                    return;
                }
                *self.visible = 1;
                *self.counting = 1;
                (self.clear)();
                (self.reset)();
            } else {
                let address = cmd.read::<u64>(8);
                pd!("Q report type=%llu cmd=%p dst=%#llx", kind, cmd.p, address);
                (self.note)(
                    address,
                    match kind {
                        0 | 16 => 1,
                        1 => 2,
                        _ => 3,
                    },
                    0,
                );
                if kind != 1 {
                    mtl_sub_counter(address, kind as u32);
                    return;
                }
                if *self.visible == 0 {
                    *self.visible = 1;
                    *self.counting = 1;
                    log!(
                        "occlusion queries: samples passed reported with no ResetCounter before it: counting from this report"
                    );
                    if split() {
                        pd!(
                            "M %llu occlusion query counting starts at a report: render pass split here",
                            pass_number()
                        );
                        end_pass();
                    }
                }
                nvn_shadow_arm(address, 16);
                (self.hardware)(address);
                (self.post)(0, address);
            }
            if hint == 0 {
                (self.scan)(cmd.after());
            } else {
                *self.need = i32::from(hint == 2);
            }
            if reset && split() {
                pd!(
                    "M %llu occlusion query counting starts: render pass split here",
                    pass_number()
                );
                end_pass();
            }
        }
    }

    unsafe fn conditional(&self, cmd: Command) {
        unsafe {
            let mode = cmd.read::<i32>(0);
            if mode >= 2 {
                *self.skip = i32::from(mode == 3);
                pd!(
                    "E %llu render enable %d",
                    pass_number(),
                    i32::from(mode == 2)
                );
                return;
            }
            let addr = cmd.read::<u64>(8);
            let (mut x, mut y) = (0, 0);
            let known =
                (self.value)(addr, &mut x) & (self.value)(addr.wrapping_add(16), &mut y) != 0;
            *self.skip = i32::from(known && ((mode != 0) == (x == y)));
            pd!(
                "E %llu conditional render %s addr=%#llx values %llu / %llu%s%s",
                pass_number(),
                if mode != 0 {
                    c"draw if not equal"
                } else {
                    c"draw if equal"
                }
                .as_ptr(),
                addr,
                x,
                y,
                if known { c"" } else { c" (unknown, drawn)" }.as_ptr(),
                if *self.skip != 0 {
                    c" → not drawn"
                } else {
                    c""
                }
                .as_ptr()
            );
        }
    }

    unsafe fn update_uniform(&self, cmd: Command) {
        unsafe {
            let Range { address, size } = cmd.read(0);
            let data = cmd.data().add(16);
            (self.update)(cmd.p, address, size);
            if (self.dump)() != 0 {
                let float = |i: usize| {
                    if size >= (i as u64 + 1) * 4 {
                        data.cast::<f32>().add(i).read_unaligned() as f64
                    } else {
                        0.0
                    }
                };
                feo_m7_exec_pd(
                    c"Y update_ub cmd=%p src=%#llx dst=%#llx bytes=%llu f=%g,%g,%g,%g".as_ptr(),
                    cmd.p,
                    data as u64,
                    address,
                    size,
                    float(0),
                    float(1),
                    float(2),
                    float(3),
                );
            }
            mtl_sub_update(data.cast(), address, size);
        }
    }

    unsafe fn draw_record(&self, cmd: Command) {
        unsafe {
            let op = cmd.h.op;
            if op != MULTI {
                if *self.skip != 0 {
                    return;
                }
                if *self.faces != 0 && (self.face)(cmd.p) != 0 {
                    pd!(
                        "L %llu face-split draw already drawn in an earlier pass (DM_NVN_FACE_MERGE)",
                        pass_number()
                    );
                    return;
                }
            }
            *self.current = cmd.p;
            *feo_m7_exec_copy_api.next = cmd.after();
            // Most records stop just before the indirect fields. Preserve
            // the original address of full records for renderer lookahead.
            let mut buffer = [0u64; 7];
            let mut expand = |full: usize| {
                let n = cmd.h.size.wrapping_sub(8) as usize;
                if n >= full {
                    return cmd.data();
                }
                let p = buffer.as_mut_ptr().cast::<u8>();
                ptr::copy_nonoverlapping(cmd.data(), p, n);
                p.cast_const()
            };
            match op {
                MULTI => {
                    if *self.skip == 0 {
                        (self.multi)(cmd.data());
                    }
                }
                DRAW => (self.draw)(expand(48), null()),
                _ => {
                    let start = (self.begin)();
                    let di = expand(56).cast::<Indexed>();
                    if *feo_m7_exec_copy_api.count != 0 {
                        draw_copy(di);
                    } else {
                        (feo_m7_exec_copy_api.draw)(null(), di);
                    }
                    (*feo_m7_exec_graphics.pass).index = if encoding() { (*di).index } else { 0 };
                    (self.end)(5, start);
                }
            }
            *feo_m7_exec_copy_api.next = null();
        }
    }

    #[cold]
    unsafe fn viewports(&self, cmd: Command) {
        unsafe {
            let first = cmd.read::<i32>(0);
            let n = cmd.read::<i32>(4);
            let pn = pass_number().wrapping_add(u64::from(!encoding()));
            pd!("O %llu set_viewports first=%d n=%d", pn, first, n);
            for i in 0..n.min(4) {
                let v = cmd.read::<[f32; 4]>(8 + i as usize * 24).map(f64::from);
                pd!(
                    "O %llu   vp[%d] = %.0f,%.0f,%.0f,%.0f",
                    pn,
                    first.wrapping_add(i),
                    v[0],
                    v[1],
                    v[2],
                    v[3]
                );
            }
        }
    }

    unsafe fn bind(&self, cmd: Command) {
        unsafe {
            let op = cmd.h.op;
            match op {
                BOUNDS => {
                    bump(self.bounds);
                }
                TF_BIND => {
                    pd!(
                        "Y tf bind %d addr=%#llx size=%llu",
                        cmd.read::<i32>(0),
                        cmd.read::<u64>(8),
                        cmd.read::<u64>(16)
                    );
                }
                TF_STATE => {
                    let names = [c"begin", c"end", c"pause", c"resume"];
                    pd!(
                        "Y tf %s ctl=%#llx",
                        names[(cmd.read::<u32>(0) & 3) as usize].as_ptr(),
                        cmd.read::<u64>(8)
                    );
                }
                DISCARD => pd!("Y rasterizer discard %d", cmd.read::<i32>(0)),
                _ => {}
            }
            (self.state)(op, cmd.data());
            match op {
                TF_STATE => (self.feedback)(cmd.data()),
                BIND_PROGRAM if (self.dump)() != 0 => (self.program_log)(cmd.p, cmd.data()),
                VIEWPORTS if (self.dump)() != 0 => self.viewports(cmd),
                _ => {}
            }
        }
    }

    unsafe fn execute(&self, mut p: Bytes) {
        static DUMP_ALL: OnceLock<bool> = OnceLock::new();
        unsafe {
            *self.tess = 0;
            if *self.initialized == 0 {
                (self.init)();
            }
            let trace = *DUMP_ALL.get_or_init(|| std::env::var_os("DM_NVN_PASSDUMP_ALL").is_some())
                && (self.dump)() != 0;
            let profile = (self.profile)();
            let graphics = &feo_m7_exec_graphics;
            loop {
                let cmd = Command::at(p);
                let Header { op, size } = cmd.h;
                *self.current = p;
                if trace {
                    pd!(
                        "o cmd=%p pass=%llu op=%u size=%u",
                        p,
                        pass_number(),
                        op,
                        size
                    );
                }
                if profile != 0 {
                    self.profile_allocations(op, profile);
                }
                if self.pending() {
                    self.drain(cmd);
                }
                let a = cmd.data();
                match op {
                    END => {
                        // Pass teardown outside the list must not scan expired memory.
                        *self.current = null();
                        return;
                    }
                    BEGIN => {}
                    JUMP => {
                        p = cmd.read(0);
                        continue;
                    }
                    CALL => {
                        let depth = *self.depth;
                        if (0..16).contains(&depth) {
                            *self.returns.add(depth as usize) = cmd.after();
                        }
                        *self.depth = depth.wrapping_add(1);
                        self.execute(cmd.read(0));
                        *self.depth = depth;
                    }
                    SIGNAL => {
                        let dst = cmd.read::<*mut u32>(0);
                        let mode = cmd.read::<u32>(8);
                        let value = cmd.read::<u32>(12);
                        pd!(
                            "Y signal_event cmd=%p dst=%p mode=%u value=%u",
                            p,
                            dst,
                            mode,
                            value
                        );
                        mtl_sub_event(dst, mode, value);
                    }
                    REPORT | RESET => self.counter(cmd),
                    VALUE => {
                        let addr = cmd.read::<u64>(0);
                        let value = cmd.read::<u32>(8);
                        pd!("Q report_value value=%u cmd=%p dst=%#llx", value, p, addr);
                        (self.note)(addr, 1, value.into());
                        mtl_sub_report_value(addr, value);
                    }
                    CONDITION => self.conditional(cmd),
                    FENCE => {
                        let sync = cmd.read::<*mut u32>(0);
                        let fence = (*self.fence).load(Ordering::SeqCst).wrapping_add(1);
                        sync.add(2).cast::<u64>().write(fence);
                        sync.add(1).write(1);
                        pd!("Y fence_sync cmd=%p sync=%p fence=%llu", p, sync, fence);
                    }
                    CLEAR_BUFFER => mtl_sub_fill(cmd.read(0), cmd.read(8), cmd.read(16)),
                    COPY => {
                        let [src, dst, n] = cmd.read::<[u64; 3]>(0);
                        pd!(
                            "Y copy_b2b cmd=%p src=%#llx dst=%#llx bytes=%llu",
                            p,
                            src,
                            dst,
                            n
                        );
                        (self.as_note)(src, dst, n);
                        (self.copy)(src, dst, n, 1);
                    }
                    UPDATE => self.update_uniform(cmd),
                    TARGETS => graphics.set_targets(a.cast()),
                    CLEAR_COLOR => graphics.clear_color(&*a.cast()),
                    CLEAR_DEPTH => graphics.clear_depth(&*a.cast()),
                    MULTI | DRAW | INDEXED => self.draw_record(cmd),
                    TEX_POOL | SAMP_POOL | STRIDE | TF_BIND | TF_STATE => self.bind(cmd),
                    B2T | T2B => {
                        *self.tiled = 0;
                        let copy = if op == B2T { self.b2t } else { self.t2b };
                        copy(a, size);
                    }
                    T2T | CLEAR_TEXTURE => {
                        *self.tiled = 0;
                        let (batch, single) = if op == T2T {
                            (self.mips, self.t2t)
                        } else {
                            (self.clears, self.clear_tex)
                        };
                        let next = batch(p);
                        if next != p {
                            p = next;
                            continue;
                        }
                        single(a);
                    }
                    DRAW_TEX | DLSS | RAYS | DISPATCH => {
                        if op == DISPATCH && *self.hoisted != 0 && (self.hoist)(p) != 0 {
                            pd!(
                                "H %llu dispatch already run ahead of the pass",
                                pass_number()
                            );
                        } else {
                            *self.tiled = 0;
                            let encode = match op {
                                DRAW_TEX => self.draw_tex,
                                DLSS => self.scale,
                                RAYS => self.rays,
                                _ => self.compute,
                            };
                            encode(a);
                        }
                    }
                    BUILD_AS => (self.build)(a),
                    COPY_AS => (self.as_copy)(a),
                    BIND_AS => (self.bind)(a),
                    BARRIER => graphics.game_barrier(cmd.read(0)),
                    _ if binding(op) => self.bind(cmd),
                    _ => {}
                }
                p = cmd.after();
                if !(*self.redirect).is_null() {
                    p = self.redirect.replace(null());
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mtl_exec(p: Bytes) {
    unsafe { feo_m7_exec_replay.execute(p) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_sub_can_coalesce(has_write: i32) -> i32 {
    unsafe {
        let s = &feo_m7_exec_submit;
        let r = &feo_m7_exec_replay;
        let g = &feo_m7_exec_graphics;
        // Keep the common path free of acquire loads until local encoder
        // and delayed write state all permit another submission.
        ((*g.feedback).is_null()
            && *r.stamps == 0
            && *r.notes == 0
            && *g.writes == 0
            && *s.dirty == 0
            && *s.package == 0
            && *s.movie == 0
            && (has_write == 0 || encoding())
            && (*s.pending).load(Ordering::Acquire) == 0
            && (*s.retire).load(Ordering::Acquire) == 0
            && nvn_sparse_gen() == *s.sparse
            && (*s.generation).load(Ordering::Acquire) == *s.runs
            && nvn_sparse_shadow_gen() == *s.shadow
            && nvn_dirty_sparse_log_now() == *s.log
            && nvn_shadow_pending() == 0) as i32
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mtl_sub_coalesce_step(sync: i32, changed: i32, switch: i32) {
    unsafe {
        let s = &feo_m7_exec_submit;
        let g = &feo_m7_exec_graphics;
        if changed != 0 {
            bump(s.uniform);
            bump(s.read);
        }
        bump(feo_m7_exec_copy_api.epoch);
        *s.stop = null();
        if sync != 0 {
            (s.flush)();
            if !(*s.side).is_null() {
                (s.end)();
            }
            if *s.mirrors != 0 {
                (s.drain)();
            }
            if switch != 0 {
                (s.preserve)();
                (s.program)();
            }
            *g.game |= FULL;
            bump(g.barrier);
            bump(g.texture);
            *g.dispatch = 1;
        }
        // The next blit or dispatch must see all earlier writes in the
        // open encoder even when the guest queues were coalesced.
        if !(*s.blit).is_null() && *s.operations != 0 {
            *g.dispatch = 1;
            *s.lo = 0;
            *s.hi = u64::MAX;
            *s.nw = 1;
            *s.nr = 0;
            *s.draw_lo = 0;
            *s.draw_hi = u64::MAX;
            *s.dw = 1;
            *s.dr = 0;
        }
    }
}
