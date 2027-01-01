// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Bindless texture tables. The renderer holds its registry lock during
//! walks and owns the persistent, realloc-backed lists and Metal buffers.
//! Never mutate an in-flight buffer. The log can replay a finished spare
//! only if it belongs to the same build and its whole suffix is present.
use crate::layout::{TexDesc, TexLayout, g_nvn_fmt_lut, nvn_tex_level_offset};
use core::{
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr, slice,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

type Arg = *const c_void;
unsafe extern "C" {
    fn dm_log(fmt: *const c_char, ...);
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn nvn_sparse_pool(pool: Arg) -> i32;
    fn nvn_sparse_copy(pool: Arg, dst: *mut u8, start: u64, n: u64) -> u64;
    fn nvn_deswizzle_from(
        d: *const TexDesc,
        l: u32,
        y: u32,
        src: *const u8,
        at: u64,
        dst: *mut u8,
        pitch: usize,
    ) -> i32;
    fn nvn_deswizzle_pick(
        d: *const TexDesc,
        l: u32,
        y: u32,
        src: *const u8,
        step: u32,
        dst: *mut u8,
        nx: u32,
        ny: u32,
    ) -> i32;
}

unsafe fn grow<T>(ptr: &mut *mut T, count: usize, what: &CStr) {
    let n = count * size_of::<T>();
    let p = unsafe { realloc(ptr.cast(), n) };
    if p.is_null() {
        unsafe {
            dm_log(
                c"[dm] [nvn-mtl] FATAL no memory for %s (%zu bytes)".as_ptr(),
                what.as_ptr(),
                n,
            )
        };
        std::process::abort();
    }
    *ptr = p.cast();
}

const SLOTS: usize = 40;
const HEAD: usize = 16;
#[repr(C)]
struct Log {
    indices: *mut u32,
    values: *mut u64,
    leads: *mut u32,
    end: u64,
    build: u64,
    cap: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_plog_build(log: &mut Log, n: i32, buffer: i32, build: u64) {
    let cap = ((n as u32).wrapping_add(1) / 4).max(64);
    unsafe {
        if cap != log.cap {
            grow(&mut log.indices, cap as usize, c"a pool table's log");
            grow(&mut log.values, cap as usize, c"a pool table's log");
        }
        if buffer == 0 {
            free(log.leads.cast());
            log.leads = ptr::null_mut();
        } else if cap != log.cap || log.leads.is_null() {
            grow(
                &mut log.leads,
                cap as usize,
                c"a texture-buffer pool table's log",
            );
        }
    }
    log.cap = cap;
    log.end = 0;
    log.build = build;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_plog_add(logs: &mut [Log; SLOTS], k: i32, at: u32, value: u64, lead: u32) {
    let Some(l) = logs.get_mut(k as usize).filter(|l| l.cap != 0) else {
        return;
    };
    let pos = (l.end % u64::from(l.cap)) as usize;
    l.end = l.end.wrapping_add(1);
    unsafe {
        l.indices.add(pos).write(at);
        l.values.add(pos).write(value);
        if !l.leads.is_null() {
            l.leads.add(pos).write(lead)
        }
    }
}

// The old head holds the bound and the GPU's read bitmap. Reduce modulo
// once per replay rather than dividing twice for every logged entry.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_plog_replay(
    l: &Log,
    from: u64,
    has_lead: i32,
    src: *const u8,
    dst: *mut u8,
) -> u64 {
    unsafe {
        ptr::copy_nonoverlapping(src, dst, HEAD);
        let count = l.end.wrapping_sub(from);
        if count == 0 {
            return 0;
        }
        let values = dst.add(HEAD).cast::<u64>();
        let leads = if has_lead != 0 && !l.leads.is_null() {
            values.add(*src.cast::<u32>() as usize + 1).cast::<u32>()
        } else {
            ptr::null_mut()
        };
        let mut pos = (from % u64::from(l.cap)) as usize;
        for _ in 0..count {
            let idx = *l.indices.add(pos) as usize;
            values.add(idx).write(*l.values.add(pos));
            if !leads.is_null() {
                leads.add(idx).write(*l.leads.add(pos))
            }
            pos += 1;
            if pos == l.cap as usize {
                pos = 0
            }
        }
        count
    }
}

const MAX_IDS: i32 = 32768;
const ID_ALLOC: &CStr = c"the pool tables' ID lists";
#[repr(C)]
struct IdList {
    ids: *mut i32,
    n: i32,
    cap: i32,
}
#[repr(C)]
struct Marks {
    stamps: *mut u32,
    cap: i32,
    epoch: u32,
}

impl IdList {
    unsafe fn discard(&mut self) {
        unsafe { free(self.ids.cast()) };
        *self = Self {
            ids: ptr::null_mut(),
            n: -1,
            cap: 0,
        };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ids_push(list: &mut IdList, id: i32) {
    if list.n < 0 {
        return;
    }
    unsafe {
        if list.n == MAX_IDS {
            return list.discard();
        }
        if list.n == list.cap {
            list.cap = (list.cap * 2).max(16);
            grow(&mut list.ids, list.cap as usize, ID_ALLOC);
        }
        list.ids.add(list.n as usize).write(id);
        list.n += 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ids_begin(m: &mut Marks) {
    m.epoch = m.epoch.wrapping_add(1);
    if m.epoch == 0 {
        if m.cap != 0 {
            unsafe { m.stamps.write_bytes(0, m.cap as usize) }
        }
        m.epoch = 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ids_mark(m: &mut Marks, id: i32) -> i32 {
    if id < 0 {
        return 0;
    }
    unsafe {
        if id >= m.cap {
            let cap = id + 4096;
            grow(&mut m.stamps, cap as usize, ID_ALLOC);
            m.stamps
                .add(m.cap as usize)
                .write_bytes(0, (cap - m.cap) as usize);
            m.cap = cap;
        }
        let stamp = &mut *m.stamps.add(id as usize);
        if *stamp == m.epoch {
            return 0;
        }
        *stamp = m.epoch;
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ids_add(m: &mut Marks, list: &mut IdList, id: i32) {
    unsafe {
        if list.n >= 0 && feo_ids_mark(m, id) != 0 {
            feo_ids_push(list, id)
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ids_keep(m: &mut Marks, list: &mut IdList, old: &IdList) {
    unsafe {
        if old.n < 0 {
            return list.discard();
        }
        for i in 0..old.n {
            feo_ids_add(m, list, *old.ids.add(i as usize))
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ids_patch(
    m: &mut Marks,
    ids: &mut *mut i32,
    n: &mut usize,
    cap: &mut usize,
    id: i32,
    base: i32,
    len: i32,
    sampler: i32,
) {
    let index = id.wrapping_sub(base);
    if index < 0
        || index >= len
        || (sampler != 0 && index == 0)
        || unsafe { feo_ids_mark(m, id) } == 0
    {
        return;
    }
    unsafe {
        if *n == *cap {
            *cap = (*cap * 2).max(256);
            grow(ids, *cap, c"the pool table patch");
        }
        ids.add(*n).write(id);
    }
    *n += 1;
}

#[repr(C)]
struct Spare {
    buffer: Arg,
    fence: u64,
    build: u64,
    position: u64,
    slot: i32,
    // Metal buffers have immutable lengths. Record it at handoff so a
    // search of 96 spares requires no Objective-C messages.
    len: usize,
}
impl Spare {
    fn live(&self, logs: &[Log; SLOTS]) -> bool {
        logs.get(self.slot as usize)
            .is_some_and(|l| l.build == self.build)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pool_take(
    logs: &[Log; SLOTS],
    spares: *const Spare,
    n: i32,
    done: u64,
    len: usize,
) -> i32 {
    unsafe { slice::from_raw_parts(spares, n as usize) }
        .iter()
        .enumerate()
        .filter(|(_, s)| s.fence <= done && s.len == len)
        .min_by_key(|(_, s)| (s.live(logs), s.fence))
        .map_or(-1, |(i, _)| i as i32)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pool_evict(
    logs: &[Log; SLOTS],
    spares: *const Spare,
    n: i32,
    done: u64,
) -> i32 {
    let list = unsafe { slice::from_raw_parts(spares, n as usize) };
    let mut finished = [0u8; SLOTS];
    for s in list {
        if s.fence <= done && s.live(logs) {
            finished[s.slot as usize] += 1
        }
    }
    // Protect the last ready spare of a live table, even over a pending
    // spare. Otherwise every new patch must allocate or copy a full table.
    list.iter()
        .enumerate()
        .min_by_key(|(_, s)| {
            let priority = if !s.live(logs) {
                0
            } else if s.fence > done {
                2
            } else if finished[s.slot as usize] > 1 {
                1
            } else {
                3
            };
            (priority, s.fence)
        })
        .map_or(-1, |(i, _)| i as i32)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pool_patch(
    l: &Log,
    k: i32,
    spares: *const Spare,
    n: i32,
    done: u64,
    len: usize,
    reason: &mut i32,
) -> i32 {
    let mut best = -1;
    let mut pos = 0;
    *reason = 0;
    for (i, s) in unsafe { slice::from_raw_parts(spares, n as usize) }
        .iter()
        .enumerate()
    {
        if s.slot != k || s.build != l.build || s.len != len {
            continue;
        }
        *reason = (*reason).max(1);
        if s.fence > done {
            continue;
        }
        *reason = 2;
        if l.end.wrapping_sub(s.position) <= l.cap.into() && (best < 0 || s.position > pos) {
            pos = s.position;
            best = i as i32;
        }
    }
    best
}

#[unsafe(no_mangle)]
extern "C" fn feo_pool_len(need: i32, cap: i32) -> i32 {
    let need = need.max(1);
    let step = match need {
        ..=4096 => return need,
        4097..=65536 => 4096,
        _ => 65536,
    };
    let rounded = need.saturating_add(step - 1) & !(step - 1);
    let len = if cap > 0 { rounded.min(cap) } else { rounded };
    need.max(len)
}

#[repr(C)]
struct Texture {
    magic: u32,
    d: TexDesc,
    flags: [MaybeUninit<u8>; 4],
    layout: TexLayout,
    mem: *const u8,
    pool: Arg,
    state: [MaybeUninit<u8>; 16],
    serial: u64,
}
#[repr(C)]
#[derive(Default)]
struct View {
    flags: u8,
    target: u8,
    level: u8,
    levels: u8,
    format: u16,
    layer: u16,
    layers: u16,
    reserved: [u8; 6],
}
#[repr(C)]
struct Registration {
    ok: i32,
    package: i32,
    view: Arg,
    cache: [MaybeUninit<u8>; 60],
    used: u32,
    tail: [MaybeUninit<u8>; 8],
    texture: Texture,
    descriptor: View,
    has_view: i32,
    views: [MaybeUninit<u8>; 268],
    retired: i32,
    gone: i32,
    state: [MaybeUninit<u8>; 88],
}
const _: () = {
    assert!(size_of::<Log>() == 48 && size_of::<Spare>() == 48);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, mem) == 88);
    assert!(size_of::<Registration>() == 600 && offset_of!(Registration, texture) == 88);
    assert!(offset_of!(Registration, retired) == 504 && offset_of!(Registration, used) == 76);
};

#[unsafe(no_mangle)]
extern "C" fn feo_pool_room(
    frame: u64,
    walk: &mut u64,
    spent: &mut u64,
    requested: &mut u64,
    over: &mut i32,
    budget: u64,
    allocated: u64,
) -> u64 {
    if *walk != frame {
        *walk = frame;
        *spent = 0;
        *requested = 0;
    }
    *over = (allocated >= budget).into();
    budget
        .saturating_sub(allocated)
        .min((32u64 << 20).saturating_sub(*spent))
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_pool_limit(
    room: u64,
    base: i32,
    n: i32,
    regs: *const Registration,
    total: i32,
    made: unsafe extern "C-unwind" fn(&Texture) -> i32,
) -> u64 {
    if room == 0 {
        return 0;
    }
    let range = base.max(0)..base.saturating_add(n).min(total);
    let mut sizes = Vec::new();
    if sizes.try_reserve_exact(range.len()).is_err() {
        return u64::MAX;
    }
    let mut sum = 0u64;
    for index in range {
        let reg = unsafe { &*regs.add(index as usize) };
        if reg.ok != 0 && reg.gone == 0 && reg.view.is_null() && unsafe { made(&reg.texture) } == 0
        {
            let size = reg.texture.layout.size.max(1);
            sum = sum.wrapping_add(size);
            sizes.push(size);
        }
    }
    if sum <= room {
        return u64::MAX;
    }
    sizes.sort_unstable();
    let mut limit = 0;
    let mut left = room;
    for size in sizes {
        if size > left {
            break;
        }
        left -= size;
        limit = size;
    }
    limit
}

// Small stand-in textures use the first complete mip chain fitting the
// per-level limit. Otherwise pick regularly spaced blocks of the last mip.
#[repr(C)]
#[derive(Default)]
struct Shape {
    level: u32,
    count: u32,
    width: u32,
    height: u32,
    step: u32,
    nx: u32,
    ny: u32,
}
const STAND_BYTES: usize = 4096;
const GATHER: u64 = 256 << 10;
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_stand_shape(t: &Texture, out: *mut Shape) -> i32 {
    let d = &t.d;
    let Some(fmt) = g_nvn_fmt_lut.get(d.format as usize).filter(|f| f.bpb != 0) else {
        return 0;
    };
    let (bw, bh, bytes) = (u32::from(fmt.bw), u32::from(fmt.bh), usize::from(fmt.bpb));
    let (w, h, levels) = (d.width.max(1), d.height.max(1), d.levels.max(1));
    if levels > w.max(h).ilog2() + 1 {
        return 0;
    }
    let mut bx = 0;
    let mut by = 0;
    for level in 0..levels {
        let width = (w >> level).max(1);
        let height = (h >> level).max(1);
        bx = width.div_ceil(bw);
        by = height.div_ceil(bh);
        if bx as usize * by as usize * bytes <= 1024 {
            unsafe {
                out.write(Shape {
                    level,
                    count: levels - level,
                    width,
                    height,
                    ..Shape::default()
                })
            };
            return 1;
        }
    }
    if bytes > 16 || !bytes.is_power_of_two() {
        unsafe { out.write(Shape::default()) };
        return 0;
    }
    let area = (f64::from(bx) * f64::from(by) * bytes as f64) / STAND_BYTES as f64;
    let mut step = (area.sqrt() as u32).max(2);
    loop {
        let (nx, ny) = ((bx / step).max(1), (by / step).max(1));
        if nx as usize * ny as usize * bytes <= STAND_BYTES {
            unsafe {
                out.write(Shape {
                    level: levels - 1,
                    count: 1,
                    width: nx * bw,
                    height: ny * bh,
                    step,
                    nx,
                    ny,
                })
            };
            return 1;
        }
        step += 1;
    }
}

impl Registration {
    fn with_view(&self, flag: u8) -> bool {
        self.has_view != 0 && (self.descriptor.flags & flag) != 0
    }
    fn layers(&self) -> (u32, u32) {
        if self.with_view(2) {
            (self.descriptor.layer.into(), self.descriptor.layers.into())
        } else {
            (0, 0)
        }
    }
    fn target(&self) -> i32 {
        if self.with_view(8) {
            self.descriptor.target.into()
        } else {
            self.texture.d.target
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_stand_layers(
    reg: &Registration,
    start: *mut u32,
    n: *mut u32,
    tt: *mut usize,
    texture_type: extern "C" fn(i32, i32) -> usize,
) -> i32 {
    let d = &reg.texture.d;
    let (depth, base) = match d.target {
        1 | 7 => (1, 2),
        4 => (d.depth.max(1), 3),
        _ => return 0,
    };
    let (first, count) = reg.layers();
    unsafe { start.write(first) };
    if first >= depth {
        return 0;
    }
    let kind = if reg.with_view(8) {
        texture_type(reg.target(), base)
    } else {
        base as usize
    };
    let layers = if kind == 2 {
        1
    } else if count == 0 {
        depth - first
    } else {
        count
    };
    unsafe {
        tt.write(kind);
        n.write(layers)
    };
    (matches!(kind, 2 | 3) && layers <= 8 && layers <= depth - first).into()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_stand_span(
    t: &Texture,
    y: u32,
    level: u32,
    lo: *mut u64,
    hi: *mut u64,
) -> i32 {
    let offset = unsafe { nvn_tex_level_offset(&t.d, level) };
    let stride = t.layout.layer_size;
    let start = u64::from(y).wrapping_mul(stride).wrapping_add(offset);
    let end = u64::from(y.wrapping_add(1))
        .wrapping_mul(stride)
        .min(t.layout.size);
    unsafe {
        lo.write(start);
        hi.write(end)
    }
    (end > start && end - start <= GATHER).into()
}

unsafe extern "C-unwind" {
    fn feo_stand_upload(
        dst: Arg,
        w: u32,
        h: u32,
        level: u32,
        y: u32,
        data: *const u8,
        pitch: usize,
        n: usize,
    );
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_stand_fill(
    t: &Texture,
    s: &Shape,
    start: u32,
    layers: u32,
    dst: Arg,
    sum: *mut u64,
    gather: &mut *mut u8,
    unmapped: &mut u64,
) -> i32 {
    let Some(fmt) = g_nvn_fmt_lut
        .get(t.d.format as usize)
        .filter(|f| f.bpb != 0)
    else {
        return 0;
    };
    let mut pixels = [MaybeUninit::<u8>::uninit(); STAND_BYTES];
    let data = pixels.as_mut_ptr().cast::<u8>();
    let mut hash = 1469598103934665603u64;
    let sparse = !t.pool.is_null() && unsafe { nvn_sparse_pool(t.pool) } != 0;
    for y in 0..layers {
        let slice = start + y;
        let mut src = t.mem;
        let mut at = 0;
        if sparse {
            let mut end = 0;
            unsafe {
                if feo_stand_span(t, slice, s.level, &mut at, &mut end) == 0 {
                    return 0;
                }
                if gather.is_null() {
                    *gather = realloc(ptr::null_mut(), GATHER as usize).cast();
                    if gather.is_null() {
                        return 0;
                    }
                }
                if nvn_sparse_copy(t.pool, *gather, (src as u64).wrapping_add(at), end - at) != 0 {
                    *unmapped = unmapped.wrapping_add(1);
                    return 0;
                }
                src = *gather;
            }
        }
        for k in 0..s.count {
            let w = (s.width >> k).max(1);
            let h = (s.height >> k).max(1);
            let pitch = w.div_ceil(fmt.bw.into()) as usize * usize::from(fmt.bpb);
            let bytes = pitch * h.div_ceil(fmt.bh.into()) as usize;
            if bytes > STAND_BYTES {
                return 0;
            }
            unsafe {
                // The pick routine adds a whole-storage offset. Keep the
                // rebased pointer opaque until it reaches the gathered bytes.
                let rc = if s.step != 0 {
                    nvn_deswizzle_pick(
                        &t.d,
                        s.level,
                        slice,
                        src.wrapping_sub(at as usize),
                        s.step,
                        data,
                        s.nx,
                        s.ny,
                    )
                } else {
                    nvn_deswizzle_from(&t.d, s.level + k, slice, src, at, data, pitch)
                };
                if rc != 0 {
                    return 0;
                }
                if !dst.is_null() {
                    feo_stand_upload(dst, w, h, k, y, data, pitch, bytes)
                }
                if !sum.is_null() {
                    for &byte in slice::from_raw_parts(data, bytes) {
                        hash = (hash ^ u64::from(byte)).wrapping_mul(1099511628211);
                    }
                }
            }
        }
    }
    if !sum.is_null() {
        unsafe { sum.write(hash) }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_pool_query(
    r: &Registration,
    row: *mut [u32; 6],
    samples: unsafe extern "C-unwind" fn(u32) -> u32,
) {
    if r.ok == 0 || r.gone != 0 {
        return;
    }
    let d = &r.texture.d;
    let (base, count) = if r.with_view(1) {
        (
            u32::from(r.descriptor.level),
            u32::from(r.descriptor.levels),
        )
    } else {
        (0, 0)
    };
    if base >= d.levels {
        return;
    }
    let levels = if count != 0 {
        (d.levels - base).min(count)
    } else {
        d.levels - base
    };
    let extent = |v: u32| (v >> base.min(31)).max(1);
    let (w, mut h, mut depth, mut mip) = (extent(d.width), extent(d.height), 1, 3);
    match r.target() {
        2 => {
            depth = extent(d.depth);
            mip = 7
        }
        0 | 10 => {
            h = 1;
            mip = 1
        }
        target @ (3 | 4 | 6 | 9) => {
            let total = r.texture.layout.layers.max(1);
            let (mut first, mut n) = r.layers();
            let unit = if target == 9 { 6 } else { 1 };
            // Non-multiple-of-six cube counts describe whole cubes.
            if unit == 6 && !n.is_multiple_of(6) {
                first *= 6;
                n *= 6
            }
            if first >= total {
                return;
            }
            let layers = if n == 0 {
                total - first
            } else {
                n.min(total - first)
            } / unit;
            if layers == 0 {
                return;
            }
            if target == 3 {
                h = layers;
                mip = 1
            } else {
                depth = layers
            }
        }
        _ => {}
    }
    let count = if d.samples > 1 {
        unsafe { samples(d.samples as u32) }
    } else {
        1
    };
    unsafe { row.write([w, h, depth, levels, count, mip]) }
}

// Merge GPU use marks by section. The CPU clears only the bits that it
// has already folded into both the global and the per-type bitmap.
const WORDS: usize = 32768;
const TYPES: usize = 10;
type Touch = Option<unsafe extern "C" fn(*const u64, usize)>;
struct Ghosts {
    local: [u64; 64],
    count: usize,
    extended: Vec<u64>,
    call: Touch,
}
impl Ghosts {
    fn new(call: Touch) -> Self {
        Self {
            local: [0; 64],
            count: 0,
            extended: Vec::new(),
            call,
        }
    }
    unsafe fn stamp(
        &mut self,
        regs: *mut Registration,
        n: usize,
        now: u32,
        i: usize,
        mut bits: u32,
    ) {
        while bits != 0 {
            let index = i * 32 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if index >= n {
                break;
            }
            let r = unsafe { &mut *regs.add(index) };
            r.used = now;
            if self.call.is_none() || r.ok == 0 || r.retired == 0 || r.texture.serial == 0 {
                continue;
            }
            if self.count < self.local.len() {
                self.local[self.count] = r.texture.serial;
            } else {
                if self.extended.is_empty() {
                    if self
                        .extended
                        .try_reserve_exact(self.local.len() * 2)
                        .is_err()
                    {
                        continue;
                    }
                    self.extended.extend_from_slice(&self.local);
                }
                if self.extended.try_reserve(1).is_err() {
                    continue;
                }
                self.extended.push(r.texture.serial);
            }
            self.count += 1;
        }
    }
    unsafe fn flush(&self) {
        if let Some(call) = self.call
            && self.count != 0
        {
            let list = if self.extended.is_empty() {
                self.local.as_ptr()
            } else {
                self.extended.as_ptr()
            };
            unsafe { call(list, self.count) }
        }
    }
}

#[repr(C)]
struct SeenOps {
    note: unsafe extern "C-unwind" fn(i32),
    first: unsafe extern "C-unwind" fn(i32, u64),
    live: unsafe extern "C-unwind" fn(&Texture) -> i32,
    made: unsafe extern "C-unwind" fn(&Texture) -> i32,
    storage: unsafe extern "C-unwind" fn(&Texture) -> i32,
    warm: unsafe extern "C-unwind" fn(u64),
    resolve: unsafe extern "C-unwind" fn(i32, *mut u32),
}

// Mark newly observed words in a 4 KiB bitmap. A second pass can now
// distinguish first reads in constant time, even when a whole scene streams
// at once. Keep callback-visible status in host memory across resolutions.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_pool_scan(
    ops: &SeenOps,
    read: *const AtomicU64,
    done: *mut u32,
    todo: *mut u32,
    typed: *mut u32,
    any: *mut i32,
    regs: *mut Registration,
    n: i32,
    time: u32,
    frame: u64,
    requested: *mut u64,
    forked: *mut u32,
    touch: Touch,
) {
    let words = (n as usize / 32 + 1).min(WORDS);
    let mut fresh = [0u64; WORDS / 64];
    let mut ghosts = Ghosts::new(touch);
    unsafe {
        // Each section starts at a 128 KiB boundary. Read 64 IDs at a
        // time and skip both halves immediately when a pair is empty.
        for s in 0..TYPES {
            for j in 0..words.div_ceil(2) {
                let pair = (*read.add(s * (WORDS / 2) + j)).load(Ordering::Relaxed);
                if pair == 0 {
                    continue;
                }
                for (half, bits) in [pair as u32, (pair >> 32) as u32].into_iter().enumerate() {
                    let i = j * 2 + half;
                    if i >= words || bits == 0 {
                        continue;
                    }
                    let section = typed.add(s * WORDS + i);
                    let new_type = bits & !*section;
                    let mut first = bits & !*done.add(i);
                    if new_type != 0 {
                        *section |= new_type
                    }
                    if new_type | first != 0 {
                        *todo.add(i) |= new_type | first;
                        *any = 1;
                    }
                    if first != 0 {
                        *done.add(i) |= first;
                        fresh[i / 64] |= 1u64 << (i % 64);
                        while first != 0 {
                            let id = (i * 32 + first.trailing_zeros() as usize) as i32;
                            (ops.note)(id);
                            (ops.first)(id, frame);
                            first &= first - 1;
                        }
                    }
                    ghosts.stamp(regs, n as usize, time, i, bits);
                }
            }
        }
        if *any != 0 {
            let mut blocked = false;
            'walk: for i in 0..words {
                let word = todo.add(i);
                let mut bits = *word;
                while bits != 0 {
                    let index = i * 32 + bits.trailing_zeros() as usize;
                    let bit = 1u32 << bits.trailing_zeros();
                    bits &= bits - 1;
                    if index >= n as usize {
                        *word &= !bit;
                        continue;
                    }
                    let r = &*regs.add(index);
                    let t = &r.texture;
                    if r.ok == 0 || r.gone != 0 || (r.view.is_null() && (ops.live)(t) == 0) {
                        *word &= !bit;
                        continue;
                    }
                    if r.view.is_null() && (ops.made)(t) == 0 {
                        if t.d.flags & 8 != 0 && t.serial != 0 && (ops.storage)(t) == 0 {
                            *word &= !bit;
                            continue;
                        }
                        if fresh[i / 64] & (1u64 << (i % 64)) != 0 {
                            (ops.warm)(1)
                        }
                        if *requested >= 128 << 20 {
                            blocked = true;
                            break 'walk;
                        }
                        *requested = (*requested).wrapping_add(t.layout.size.max(1));
                    }
                    *word &= !bit;
                    (ops.resolve)(index as i32, forked);
                }
            }
            if !blocked {
                *any = 0
            }
        }
        ghosts.flush();
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pool_seen(
    now: u32,
    clear: i32,
    marks: *const AtomicU32,
    done: &[u32; WORDS],
    typed: &[[u32; WORDS]; TYPES],
    regs: *mut Registration,
    n: i32,
    touch: Option<unsafe extern "C" fn(*const u64, usize)>,
) {
    let used = (n as usize / 32 + 1).min(WORDS);
    let mut ghosts = Ghosts::new(touch);
    for (s, section) in typed.iter().enumerate() {
        for i in 0..used {
            let word = unsafe { &*marks.add(s * WORDS + i) };
            let initial = word.load(Ordering::Relaxed);
            if initial == 0 {
                continue;
            }
            unsafe { ghosts.stamp(regs, n as usize, now, i, initial) };
            if clear != 0 {
                let mask = initial & done[i] & section[i];
                if mask != 0 {
                    word.fetch_and(!mask, Ordering::SeqCst);
                }
            }
        }
    }
    unsafe { ghosts.flush() }
}

// Query metadata is a separate snapshot. Its two spare buffers must not
// displace ready spares from the main texture and image tables. Each live
// buffer carries one owned reference from the ARC allocation bridge, later
// consumed by the renderer's deferred release queue.
#[repr(C)]
#[derive(Default)]
struct QueryBuffer {
    object: *mut c_void,
    data: *mut u32,
    length: usize,
    fence: u64,
}
#[repr(C)]
struct Query {
    current: QueryBuffer,
    spares: [QueryBuffer; 2],
    generation: u64,
    base: i32,
    ids: *mut i32,
    capacity: usize,
}

unsafe extern "C-unwind" {
    fn feo_query_new(length: usize, data: *mut *mut u32) -> *mut c_void;
    fn feo_query_release(object: *mut c_void);
}
impl Query {
    unsafe fn take(&mut self, bytes: usize, done: &AtomicU64) -> QueryBuffer {
        let length = bytes.next_multiple_of(65536);
        let completed = done.load(Ordering::SeqCst);
        for slot in &mut self.spares {
            if slot.length == length && slot.fence <= completed {
                return std::mem::take(slot);
            }
        }
        let mut data = ptr::null_mut();
        let object = unsafe { feo_query_new(length, &mut data) };
        if object.is_null() {
            unsafe {
                dm_log(
                    c"[dm] [nvn-mtl] FATAL cannot allocate %zu bytes for texture query metadata"
                        .as_ptr(),
                    bytes,
                )
            };
            std::process::abort();
        }
        QueryBuffer {
            object,
            data,
            length,
            fence: 0,
        }
    }
    unsafe fn install(&mut self, next: QueryBuffer, fence: &AtomicU64) {
        let mut old = std::mem::replace(&mut self.current, next);
        if old.object.is_null() {
            return;
        }
        if old.length == self.current.length {
            let slot = if self.spares[0].object.is_null() {
                0
            } else if self.spares[1].object.is_null() {
                1
            } else {
                usize::from(self.spares[1].fence < self.spares[0].fence)
            };
            old.fence = fence.load(Ordering::SeqCst).wrapping_add(1);
            std::mem::swap(&mut self.spares[slot], &mut old);
        }
        if !old.object.is_null() {
            unsafe { feo_query_release(old.object) }
        }
    }
    // Collect the change list before allocating. An overwritten note or a
    // memory-pool registration invalidates the entire incremental plan.
    unsafe fn changes(
        &mut self,
        gen_id: u64,
        read: unsafe extern "C" fn(u64, *mut i32, *mut i32) -> i32,
    ) -> Option<usize> {
        if gen_id.wrapping_sub(self.generation) >= 32768 {
            return None;
        }
        let mut n = 0;
        for g in self.generation.wrapping_add(1)..=gen_id {
            let (mut id, mut kind) = (0, 0);
            if unsafe { read(g, &mut id, &mut kind) } == 0 || kind == 2 {
                return None;
            }
            if kind == 0 {
                if n == self.capacity {
                    self.capacity = (self.capacity * 2).max(64);
                    unsafe { grow(&mut self.ids, self.capacity, c"the texture query patch") };
                }
                unsafe { self.ids.add(n).write(id) };
                n += 1;
            }
        }
        Some(n)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_query_table(
    q: &mut Query,
    base: i32,
    regs: *const Registration,
    total: i32,
    gen_id: u64,
    done: &AtomicU64,
    fence: &AtomicU64,
    read: unsafe extern "C" fn(u64, *mut i32, *mut i32) -> i32,
    samples: unsafe extern "C-unwind" fn(u32) -> u32,
) -> *mut c_void {
    let same = !q.current.object.is_null() && base == q.base;
    if same && q.generation == gen_id {
        return q.current.object;
    }
    let count = feo_pool_len(total - base, 1 << 20) as usize;
    let bytes = (1 + 6 * (count + 1)) * 4;
    unsafe {
        if same
            && *q.current.data == count as u32
            && let Some(n) = q.changes(gen_id, read)
        {
            let mut changed = None;
            let mut data = q.current.data;
            for k in 0..n {
                let id = *q.ids.add(k);
                let idx = id.wrapping_sub(base) as usize;
                if idx >= count {
                    continue;
                }
                let mut row = [0; 6];
                if (0..total).contains(&id) {
                    feo_pool_query(&*regs.add(id as usize), &mut row, samples)
                }
                let off = 1 + idx * 6;
                if *data.add(off).cast::<[u32; 6]>() == row {
                    continue;
                }
                if changed.is_none() {
                    let next = q.take(bytes, done);
                    ptr::copy_nonoverlapping(data, next.data, bytes / 4);
                    data = next.data;
                    changed = Some(next);
                }
                data.add(off).cast::<[u32; 6]>().write(row);
            }
            if let Some(next) = changed {
                q.install(next, fence)
            }
        } else {
            let next = q.take(bytes, done);
            next.data.write_bytes(0, bytes / 4);
            *next.data = count as u32;
            for i in 0..count.min((total - base).max(0) as usize) {
                let id = base + i as i32;
                if id >= 0 {
                    feo_pool_query(
                        &*regs.add(id as usize),
                        next.data.add(1 + i * 6).cast(),
                        samples,
                    )
                }
            }
            q.install(next, fence);
        }
    }
    q.generation = gen_id;
    q.base = base;
    q.current.object
}

// Pressure probes only refresh the eviction floor after *all* marked
// submissions in a frame have completed. A partially skipped frame never
// certifies the unread entries.
#[repr(C)]
#[derive(Clone, Copy)]
struct Pending {
    fence: u64,
    frame: u64,
    time: u32,
}
#[repr(C)]
struct Probe {
    pending: [Pending; 16],
    head: u32,
    count: u32,
    frame: u64,
    fence: u64,
    last_skip: u64,
    time: u32,
    open: i32,
    on: i32,
    skip: i32,
    submitted: i32,
    completed: u32,
}
const _: () = {
    assert!(size_of::<Probe>() == 440 && size_of::<Query>() == 128);
    assert!(size_of::<View>() == 16 && size_of::<Shape>() == 28);
};
impl Probe {
    fn pop(&mut self) {
        self.head = (self.head + 1) % 16;
        self.count -= 1;
    }
    fn drain(&mut self, skipped: &mut i32, done: &AtomicU64) {
        let done = done.load(Ordering::Acquire);
        while self.count != 0 {
            let p = self.pending[self.head as usize];
            if p.fence > done {
                break;
            }
            self.completed = self.completed.max(p.time);
            if p.frame > self.last_skip {
                *skipped = 0
            }
            self.pop();
        }
    }
    fn roll(&mut self, skipped: &mut i32, done: &AtomicU64, frame: u64) {
        if self.open == 0 || frame == self.frame {
            return;
        }
        if self.on != 0 && self.skip == 0 && self.fence != 0 && self.time != 0 {
            self.drain(skipped, done);
            if self.count == 16 {
                self.pop()
            }
            self.pending[((self.head + self.count) % 16) as usize] = Pending {
                fence: self.fence,
                frame: self.frame,
                time: self.time,
            };
            self.count += 1;
        }
        self.open = 0;
        self.on = 0;
        self.skip = 0;
        self.fence = 0;
        self.time = 0;
        self.submitted = 0;
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_probe_commit(
    p: &mut Probe,
    skipped: &mut i32,
    done: &AtomicU64,
    frame: &AtomicU64,
    fence: u64,
) {
    if p.open != 0 && p.submitted != 0 {
        p.fence = fence;
        p.submitted = 0;
    }
    p.roll(skipped, done, frame.load(Ordering::SeqCst));
}

#[unsafe(no_mangle)]
extern "C" fn feo_probe_sync(
    p: &mut Probe,
    skipped: &mut i32,
    done: &AtomicU64,
    frame: &AtomicU64,
) {
    p.roll(skipped, done, frame.load(Ordering::SeqCst));
    p.drain(skipped, done);
}

#[unsafe(no_mangle)]
extern "C" fn feo_probe_idle(p: &Probe, skipped: i32, now: u32, critical: i32) -> u32 {
    let idle = if critical != 0 { 2 } else { 5 };
    if skipped == 0 {
        return idle;
    }
    if p.completed == 0 || now < p.completed {
        return 30;
    }
    idle.max((now - p.completed).wrapping_add(2))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_probe_mark(
    p: &mut Probe,
    skipped: &mut i32,
    done: &AtomicU64,
    frame: u64,
    time: u32,
    pressure: i32,
    until: &AtomicU64,
    probe: u64,
    precompile: i32,
    recording: i32,
    ghosts: unsafe extern "C" fn() -> i32,
) -> i32 {
    let on = pressure != 0
        || frame <= until.load(Ordering::Relaxed)
        || (probe != 0 && frame <= probe)
        || frame.is_multiple_of(if unsafe { ghosts() } != 0 { 8 } else { 30 });
    if precompile == 0 {
        if recording != 0 {
            p.roll(skipped, done, frame);
            if p.open == 0 {
                p.open = 1;
                p.frame = frame;
                p.time = time;
            }
            if on {
                p.on = 1;
                p.submitted = 1
            } else {
                p.skip = 1
            }
        }
        if !on {
            *skipped = 1;
            p.last_skip = frame
        }
    }
    (!on).into()
}

#[unsafe(no_mangle)]
extern "C" fn feo_probe_tick(
    p: &Probe,
    skipped: &mut i32,
    done: &AtomicU64,
    frame: &AtomicU64,
    fence: &AtomicU64,
    now: u32,
    last: u32,
    probe: &mut u64,
    waiting: &mut u64,
) -> i32 {
    if now.wrapping_sub(last) < 10 {
        return 0;
    }
    if *skipped != 0 && *probe == 0 && (p.completed == 0 || now.wrapping_sub(p.completed) >= 15) {
        *probe = frame.load(Ordering::SeqCst).wrapping_add(1);
        *waiting = 0;
        return 0;
    }
    if *probe != 0 {
        if frame.load(Ordering::SeqCst) <= *probe {
            return 0;
        }
        if *waiting == 0 {
            *waiting = fence.load(Ordering::SeqCst)
        }
        if done.load(Ordering::SeqCst) < *waiting {
            return 0;
        }
        *probe = 0;
        *waiting = 0;
        *skipped = 0;
    }
    1
}
