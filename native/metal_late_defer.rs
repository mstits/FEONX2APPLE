// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Deferred render-target clears and the read/write sets used to decide
//! whether a compute dispatch can run before the draws in a render pass.
//!
//! The replay thread exclusively owns the queue. Its slots are self-referential:
//! always rebase the attachment pointers after copying a slot. Encoder calls
//! may reenter replay, so finish each mutation before invoking the renderer and
//! never carry a reference into live state or a queue slot across that call.
use core::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of},
    ptr,
};

type Opaque<const N: usize> = [MaybeUninit<u8>; N];
#[repr(C)]
struct Texture {
    magic: u32,
    target: i32,
    format: i32,
    flags: u32,
    dimensions: Opaque<8>,
    height: u32,
    depth: u32,
    options: Opaque<16>,
    size: u64,
    layout: Opaque<32>,
    mem: *const u8,
    owner: Opaque<24>,
    serial: u64,
}
#[repr(C)]
struct View {
    flags: u8,
    target: u8,
    level: u8,
    levels: u8,
    format: u16,
    layer: u16,
    layers: u16,
    rest: Opaque<6>,
}
#[repr(C)]
struct Targets {
    n: i32,
    colors: [*const Texture; 8],
    views: [View; 8],
    active: [u8; 8],
    depth: *const Texture,
    dview: View,
    dactive: u8,
}

type Color = MaybeUninit<[f64; 4]>;
#[repr(C)]
struct Live {
    rt: Targets,
    has_rt: i32,
    clear: [u8; 8],
    colors: [Color; 8],
    bars: [u64; 8],
    depth: u8,
    stencil: u8,
    z: MaybeUninit<f64>,
    s: MaybeUninit<u32>,
    scissor: Opaque<20>,
    prefer: u8,
}
#[repr(C)]
struct Group {
    rt: Targets,
    textures: [MaybeUninit<Texture>; 9],
    clear: [u8; 8],
    colors: [Color; 8],
    bars: [u64; 8],
    depth: u8,
    stencil: u8,
    z: MaybeUninit<f64>,
    s: MaybeUninit<u32>,
    bar: u64,
}

#[repr(C)]
struct Queue {
    groups: *mut Group,
    count: *mut i32,
    live: *mut Live,
    barrier: *const u64,
    taken: *mut u64,
}
unsafe fn textures_overlap(a: *const Texture, b: *const Texture) -> i32 {
    unsafe { tex_storage_overlap(a.cast(), b.cast()) }
}

unsafe extern "C" {
    static feo_lc_queue: Queue;
    fn rt_dup_omit(t: *const Targets, prefer: u8) -> u8;
    // Both encoders pass the same tex_t ABI using different field views.
    fn tex_storage_overlap(a: *const c_void, b: *const c_void) -> i32;
    fn nvn_sparse_ranges_overlap(a: u64, na: u64, b: u64, nb: u64) -> i32;
    fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
    fn mtl_pool_span(addr: u64, lo: *mut u64, hi: *mut u64) -> i32;
}
unsafe extern "C-unwind" {
    fn feo_lc_encode(g: *const Group);
    fn feo_lc_cached(serial: u64, depth: i32) -> *const core::ffi::c_void;
    fn feo_lc_storage(t: *const Texture) -> i32;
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
    assert!(
        size_of::<Group>() == 1752
            && offset_of!(Group, clear) == 1392
            && offset_of!(Group, bar) == 1744
    );
    assert!(
        size_of::<Live>() == 624
            && offset_of!(Live, clear) == 244
            && offset_of!(Live, prefer) == 616
    );
};

fn layers(t: &Texture, v: Option<&View>, level: u32, start: u32) -> u32 {
    let all = match t.target {
        2 => t.depth.wrapping_shr(level),
        4 | 9 => t.depth,
        8 => 6,
        3 => t.height,
        _ => 1,
    };
    let available = all.saturating_sub(start).max(1);
    if let Some(v) = v
        && v.flags & 2 != 0
        && v.layers != 0
    {
        return available.min(u32::from(v.layers));
    }
    available
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rt_view_layers(
    t: *const Texture,
    v: *const View,
    active: i32,
    level: i32,
    start: i32,
) -> u32 {
    unsafe {
        layers(
            &*t,
            if active != 0 { v.as_ref() } else { None },
            level as u32,
            start as u32,
        )
    }
}

struct Attachment<'a> {
    texture: &'a Texture,
    level: u32,
    start: u32,
    count: u32,
    format: i32,
}
impl Targets {
    fn count(&self) -> usize {
        self.n.clamp(0, 8) as usize
    }
    fn texture(&self, k: usize) -> *const Texture {
        if k == 8 { self.depth } else { self.colors[k] }
    }
    fn view(&self, k: usize) -> Option<&View> {
        if k == 8 {
            (self.dactive != 0).then_some(&self.dview)
        } else {
            (self.active[k] != 0).then_some(&self.views[k])
        }
    }
    fn slot(&self, k: usize) -> Option<Attachment<'_>> {
        let texture = unsafe { self.texture(k).as_ref() }?;
        let view = self.view(k);
        let mut level = 0;
        let mut start = 0;
        let mut format = texture.format;
        if let Some(v) = view {
            if v.flags & 1 != 0 {
                level = v.level.into();
            }
            if v.flags & 2 != 0 {
                start = v.layer.into();
            }
            if v.flags & 4 != 0 {
                format = v.format.into();
            }
        }
        Some(Attachment {
            texture,
            level,
            start,
            format,
            count: layers(texture, view, level, start),
        })
    }
}
impl Attachment<'_> {
    fn same_base(&self, b: &Self) -> bool {
        self.texture.serial != 0
            && self.texture.serial == b.texture.serial
            && self.level == b.level
            && self.start == b.start
    }
    fn same(&self, b: &Self) -> bool {
        self.same_base(b) && self.format == b.format && self.count == b.count
    }
    fn overlaps(&self, b: &Self) -> bool {
        if self.texture.serial != 0 && self.texture.serial == b.texture.serial {
            self.level == b.level
                && self.start < b.start.wrapping_add(b.count)
                && b.start < self.start.wrapping_add(self.count)
        } else {
            unsafe { textures_overlap(self.texture, b.texture) != 0 }
        }
    }
}
impl Group {
    fn ds(&self) -> bool {
        self.depth != 0 || self.stencil != 0
    }
    fn active(&self, k: usize) -> bool {
        if k == 8 {
            self.ds()
        } else {
            self.clear[k] != 0
        }
    }
    fn any(&self) -> bool {
        self.ds() || self.clear != [0; 8]
    }
    fn color_bar(&self, i: usize) -> u64 {
        if self.bars[i] != 0 {
            self.bars[i]
        } else {
            self.bar.wrapping_add(1)
        }
    }
    // Rebase in the final storage location, preserving provenance of pointers
    // to the owned texture copies even across a queue compaction.
    unsafe fn rebase(p: *mut Self) {
        unsafe {
            for i in 0..8 {
                (*p).rt.colors[i] = if (*p).clear[i] != 0 {
                    (&raw const (*p).textures[i]).cast()
                } else {
                    ptr::null()
                };
            }
            (*p).rt.depth = if (*p).ds() {
                (&raw const (*p).textures[8]).cast()
            } else {
                ptr::null()
            };
        }
    }
}

#[repr(C)]
struct DepthCache {
    owner: Opaque<8>,
    z: f64,
    s: u32,
    z_valid: u8,
    s_valid: u8,
    z_dirty: [u32; 2],
    s_dirty: [u32; 2],
}
#[repr(C, align(8))]
struct ColorCache {
    owner: Opaque<8>,
    rgba: [u64; 4],
    valid: u8,
}
const _: () = {
    assert!(size_of::<DepthCache>() == 40 && offset_of!(DepthCache, z_dirty) == 24);
    assert!(size_of::<ColorCache>() == 48 && offset_of!(ColorCache, valid) == 40);
};

// Cache entries describe whole, unaliased textures. Ignore level/layer
// counts as in replay, but reject a different origin, format or target.
// Color equality is bitwise (including signed zero), depth equality numeric.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_lc_clean(g: *const Group) -> i32 {
    let g = unsafe { &*g };
    for k in [8].into_iter().chain(0..8) {
        if !g.active(k) {
            continue;
        }
        let Some(t) = (unsafe { g.rt.texture(k).as_ref() }) else {
            return 0;
        };
        if let Some(v) = g.rt.view(k)
            && (v.flags & 1 != 0 && v.level != 0
                || v.flags & 2 != 0 && v.layer != 0
                || v.flags & 4 != 0 && i32::from(v.format) != t.format
                || v.flags & 8 != 0 && i32::from(v.target) != t.target)
        {
            return 0;
        }
        unsafe {
            let entry = feo_lc_cached(t.serial, i32::from(k == 8));
            if entry.is_null() {
                return 0;
            }
            if k == 8 {
                let cache = &*entry.cast::<DepthCache>();
                if g.depth != 0
                    && (cache.z_valid == 0
                        || cache.z != g.z.assume_init()
                        || cache.z_dirty != [0; 2])
                {
                    return 0;
                }
                if g.stencil != 0
                    && (cache.s_valid == 0
                        || cache.s != g.s.assume_init()
                        || cache.s_dirty != [0; 2])
                {
                    return 0;
                }
            } else {
                let cache = &*entry.cast::<ColorCache>();
                if cache.valid == 0 || cache.rgba != g.colors[k].assume_init().map(f64::to_bits) {
                    return 0;
                }
            }
        }
    }
    1
}

fn queue() -> &'static Queue {
    unsafe { &feo_lc_queue }
}
impl Queue {
    fn len(&self) -> usize {
        unsafe { *self.count as usize }
    }
    fn slot(&self, i: usize) -> *mut Group {
        unsafe { self.groups.add(i) }
    }
    fn compact(&self) {
        let mut out = 0;
        unsafe {
            for i in 0..self.len() {
                let src = self.slot(i);
                if !(*src).any() {
                    continue;
                }
                let dst = self.slot(out);
                if i != out {
                    ptr::copy_nonoverlapping(src, dst, 1);
                }
                Group::rebase(dst);
                out += 1;
            }
            *self.count = out as i32;
        }
    }
    fn land(&self) {
        let n = self.len();
        unsafe {
            *self.count = 0;
            for i in 0..n {
                let mut copy = MaybeUninit::uninit();
                ptr::copy_nonoverlapping(self.slot(i), copy.as_mut_ptr(), 1);
                Group::rebase(copy.as_mut_ptr());
                feo_lc_encode(copy.as_ptr());
            }
        }
    }
    fn split(&self, i: usize, mask: u16) {
        let src = self.slot(i);
        let mut copy = MaybeUninit::<Group>::uninit();
        let selected = copy.as_mut_ptr();
        unsafe {
            ptr::copy_nonoverlapping(src, selected, 1);
            for k in 0..8 {
                let remove = if mask & (1 << k) != 0 { src } else { selected };
                (*remove).clear[k] = 0;
            }
            let remove = if mask & 256 != 0 { src } else { selected };
            (*remove).depth = 0;
            (*remove).stencil = 0;
            Group::rebase(selected);
            Group::rebase(src);
            feo_lc_encode(selected);
        }
    }

    // A read-only conflict probe returns at the first hit. A resolving
    // operation lands exactly the matching subset, in submission order.
    fn filter(&self, probe: bool, mut hit: impl FnMut(&Group, usize) -> bool) -> bool {
        let mut changed = false;
        let mut i = 0;
        while i < self.len() {
            let g = unsafe { &*self.slot(i) };
            let mut mask = 0;
            for k in 0..9 {
                if g.active(k) && hit(g, k) {
                    if probe {
                        return true;
                    }
                    mask |= 1 << k;
                }
            }
            if mask != 0 {
                self.split(i, mask);
                changed = true;
            }
            i += 1;
        }
        if changed {
            self.compact();
        }
        changed
    }
    fn before_bar(&self, probe: bool) -> bool {
        self.filter(probe, |g, k| {
            let b = if k == 8 {
                g.bar
            } else {
                g.color_bar(k).wrapping_sub(1)
            };
            b != unsafe { *self.barrier }
        })
    }
    fn texture(&self, t: *const Texture, probe: bool) -> bool {
        !t.is_null()
            && self.filter(probe, |g, k| unsafe {
                textures_overlap(g.rt.texture(k), t) != 0
            })
    }
    fn storage(&self, probe: bool, range: Option<(u64, u64)>) -> bool {
        self.filter(probe, |g, k| {
            let Some(t) = (unsafe { g.rt.texture(k).as_ref() }) else {
                return false;
            };
            // The hoist probe considers only storage/GSB targets. Actual
            // storage consumers must also observe linear textures.
            if unsafe { feo_lc_storage(t) } == 0 && (probe || t.flags & 0x50 == 0) {
                return false;
            }
            let Some((lo, hi)) = range else { return true };
            let base = t.mem as u64;
            base == 0
                || t.size == 0
                || (lo < base.wrapping_add(t.size) && base < hi)
                || unsafe { nvn_sparse_ranges_overlap(base, t.size, lo, hi - lo) != 0 }
        })
    }
    fn range(&self, lo: u64, hi: u64) {
        if hi > lo {
            self.storage(false, Some((lo, hi)));
        }
    }

    fn push(&self) {
        let live = self.live;
        unsafe {
            if (*live).depth == 0 && (*live).stencil == 0 && (*live).clear == [0; 8] {
                return;
            }
            if self.len() >= 64 {
                self.split(0, 511);
                self.compact();
            }
            let mut scratch = MaybeUninit::<Group>::zeroed();
            let new = scratch.as_mut_ptr();
            ptr::copy_nonoverlapping(&raw const (*live).rt, &raw mut (*new).rt, 1);
            (*new).colors = (*live).colors;
            (*new).z = (*live).z;
            (*new).s = (*live).s;
            let bar = *self.barrier;
            (*new).bar = bar;
            for k in 0..8 {
                if (*live).clear[k] == 0 {
                    continue;
                }
                let t = (*live).rt.colors[k];
                if !t.is_null() {
                    ptr::copy_nonoverlapping(t, (*new).textures[k].as_mut_ptr(), 1);
                    (*new).clear[k] = (*live).clear[k];
                    let b = (*live).bars[k];
                    (*new).bars[k] = if b == 0 { bar.wrapping_add(1) } else { b };
                    (*new).bar = (*new).bar.min((*new).bars[k].wrapping_sub(1));
                }
            }
            if ((*live).depth != 0 || (*live).stencil != 0) && !(*live).rt.depth.is_null() {
                ptr::copy_nonoverlapping((*live).rt.depth, (*new).textures[8].as_mut_ptr(), 1);
                (*new).depth = (*live).depth;
                (*new).stencil = (*live).stencil;
            }
            (*live).clear = [0; 8];
            (*live).bars = [0; 8];
            (*live).depth = 0;
            (*live).stencil = 0;
            if !(*new).any() {
                return;
            }
            Group::rebase(new);
            self.overwrite(&*new);
            let dst = self.slot(self.len());
            ptr::copy_nonoverlapping(new, dst, 1);
            Group::rebase(dst);
            *self.count += 1;
        }
    }

    // A complete overwrite supersedes a pending clear even through another
    // attachment format. Partial overlaps and storage aliases must land first.
    fn overwrite(&self, new: &Group) {
        let mut changed = false;
        let mut i = 0;
        while i < self.len() {
            let old = self.slot(i);
            let mut land = 0;
            unsafe {
                for k in 0..9 {
                    if !(*old).active(k) {
                        continue;
                    }
                    let Some(a) = (*old).rt.slot(k) else { continue };
                    let mut overlap = false;
                    let mut covered = false;
                    for j in 0..9 {
                        if !new.active(j) {
                            continue;
                        }
                        let Some(b) = new.rt.slot(j) else { continue };
                        if (j == 8) == (k == 8) && a.same_base(&b) && b.count >= a.count {
                            covered = true;
                            break;
                        }
                        // An overlap still permits a later slot to cover this
                        // clear. Avoid repeated sparse lookups once known.
                        if !overlap {
                            overlap = a.overlaps(&b);
                        }
                    }
                    if covered {
                        if k == 8 {
                            if new.depth != 0 {
                                (*old).depth = 0;
                            }
                            if new.stencil != 0 {
                                (*old).stencil = 0;
                            }
                        } else {
                            (*old).clear[k] = 0;
                        }
                        changed = true;
                    }
                    if overlap && (*old).active(k) {
                        land |= 1 << k;
                    }
                }
            }
            if land != 0 {
                self.split(i, land);
                changed = true;
            }
            i += 1;
        }
        if changed {
            self.compact();
        }
    }

    fn take(&self, mask: u8) {
        let r = self.live;
        unsafe {
            let allowed = mask & !rt_dup_omit(&raw const (*r).rt, (*r).prefer);
            let mut changed = false;
            for i in (0..self.len()).rev() {
                let g = self.slot(i);
                for k in 0..9 {
                    if !(*g).active(k) {
                        continue;
                    }
                    let Some(a) = (*g).rt.slot(k) else { continue };
                    if k == 8 {
                        if !(*r).rt.slot(8).is_some_and(|b| a.same(&b)) {
                            continue;
                        }
                        if (*g).depth != 0 && (*r).depth == 0 {
                            (*r).depth = 1;
                            (*r).z = (*g).z;
                        }
                        if (*g).stencil != 0 && (*r).stencil == 0 {
                            (*r).stencil = 1;
                            (*r).s = (*g).s;
                        }
                        (*g).depth = 0;
                        (*g).stencil = 0;
                    } else {
                        let Some(j) = (0..(*r).rt.count()).find(|&j| {
                            allowed & (1 << j) != 0
                                && (*r).rt.slot(j).is_some_and(|b| {
                                    !(0x41..=0x50).contains(&b.texture.format) && a.same(&b)
                                })
                        }) else {
                            continue;
                        };
                        if (*r).clear[j] == 0 {
                            (*r).clear[j] = 1;
                            (*r).colors[j] = (*g).colors[k];
                            (*r).bars[j] = (*g).color_bar(k);
                        }
                        (*g).clear[k] = 0;
                    }
                    *self.taken = (*self.taken).wrapping_add(1);
                    changed = true;
                }
            }
            let landed = self.filter(false, |g, k| {
                let Some(a) = g.rt.slot(k) else { return false };
                let rt = &(*r).rt;
                (0..rt.count())
                    .chain([8])
                    .any(|j| rt.slot(j).is_some_and(|b| a.overlaps(&b)))
            });
            if changed && !landed {
                self.compact();
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_lc_compact() {
    queue().compact()
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_lc_land() {
    queue().land()
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_lc_push() {
    queue().push()
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_lc_texture(t: *const Texture, probe: i32) -> i32 {
    i32::from(queue().texture(t, probe != 0))
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_lc_range(lo: u64, hi: u64) {
    queue().range(lo, hi)
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_lc_storage_all() {
    queue().storage(false, None);
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_lc_take(mask: u8) {
    queue().take(mask)
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_lc_open(channels: u32, deferred: i32) {
    let q = queue();
    let mut mask = 255;
    if deferred != 0 {
        mask = 0;
        for k in 0..8 {
            if channels >> (k * 4) & 15 != 0 {
                mask |= 1 << k
            }
        }
    }
    q.take(mask);
    if deferred != 0 {
        q.before_bar(false);
    }
}

// NVN resource kinds from nvn_refl.h. Keep shader objects and their ARC
// lifetime in the caller, borrowing only the reflected bindings for this scan.
const CBUF: u8 = 1;
const TEX: u8 = 3;
const IMG: u8 = 4;
const TBUF: u8 = 5;
const SBUFP: u8 = 6;
const UBOP: u8 = 12;
const TEXU: u8 = 13;
const SBUFU: u8 = 16;
const TEXD: u8 = 17;
const TEXA: u8 = 19;
const TEXP: u8 = 22;
const TEXH: u8 = 24;
const GMEM: u8 = 28;
const IMGU: u8 = 30;
const TBUFU: u8 = 31;
const SBUFQ: u8 = 33;
const IMGP: u8 = 43;
const IMGQ: u8 = 45;
const BUFFER_TEXTURE: u8 = 9;
#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    texture_type: u8,
    pixel: u8,
    reg: u16,
    aid: u16,
    offset: u16,
    n: u16,
    extra: Opaque<16>,
}
#[repr(C)]
struct Buffer {
    stage: i32,
    index: i32,
    addr: u64,
    size: u64,
}
#[repr(C)]
struct Stage {
    bindings: *const Binding,
    uniform: *const Buffer,
    storage: *const Buffer,
    count: i32,
    slot: i32,
    stage: i32,
    read_only: u32,
    unknown: i32,
    dynamic: i32,
}

const _: () = {
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, offset) == 8);
    assert!(size_of::<Stage>() == 48 && size_of::<Buffer>() == 24);
};

unsafe extern "C-unwind" {
    fn feo_lc_fetch(st: i32, stage: i32, b: *const Binding, k: i32, t: *mut Texture) -> i32;
    fn feo_lc_hits(st: i32, b: *const Binding, hits: *mut Texture) -> i32;
    fn feo_lc_address(st: i32, b: *const Binding) -> u64;
}

impl Stage {
    fn bindings(&self) -> &[Binding] {
        if self.count <= 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.bindings, self.count as usize) }
        }
    }
    fn buffer(&self, b: &Binding) -> Option<&Buffer> {
        if b.reg >= 16 {
            return None;
        }
        let base = if b.kind == SBUFP {
            self.storage
        } else {
            self.uniform
        };
        unsafe { base.add(b.reg as usize).as_ref() }
    }
    // Resolve an address supplied by a direct slot, push constants or a
    // uniform. A bound address without a known upper bound needs a broad flush.
    fn resolve_buffer(&self, q: &Queue, b: &Binding) -> bool {
        let addr = match b.kind {
            SBUFP => {
                let Some(u) = self.buffer(b) else {
                    return false;
                };
                if u.addr == 0 {
                    return false;
                }
                if u.size != 0 {
                    q.range(u.addr, u.addr.wrapping_add(u.size));
                    return false;
                }
                u.addr
            }
            SBUFU if b.n != 0 || b.reg >= 16 => return true,
            SBUFU if self.buffer(b).is_some_and(|u| u.addr == 0) => return false,
            _ => unsafe { feo_lc_address(self.slot, b) },
        };
        if addr == 0 {
            return false;
        }
        let (mut lo, mut hi) = (0, 0);
        if unsafe { mtl_pool_span(addr, &mut lo, &mut hi) } != 0 && hi > addr {
            q.range(addr, hi);
            false
        } else {
            true
        }
    }
    // Probe is side-effect free. During pass opening, unknown reads are
    // deferred until writable attachments have claimed matching load actions.
    fn resolve(&self, probe: bool, defer: bool) -> bool {
        let q = queue();
        if q.len() == 0 || self.stage >= 6 {
            return false;
        }
        let mut unknown = self.unknown != 0;
        let before = probe && q.before_bar(true);
        if before && unknown {
            return true;
        }
        let mut image = false;
        let mut storage = false;
        for b in self.bindings() {
            if q.len() == 0 {
                break;
            }
            match b.kind {
                TEXD | TEXA | TEXP | TBUFU | TEXH if probe || b.kind != TEXH => {
                    if before {
                        return true;
                    }
                    unknown = true;
                }
                TEXH => {
                    // Collect under the registry lock and land after unlocking.
                    let mut hits = [const { MaybeUninit::<Texture>::uninit() }; 16];
                    let n = unsafe { feo_lc_hits(self.slot, b, hits.as_mut_ptr().cast()) };
                    if !(0..=16).contains(&n) {
                        q.land();
                        return false;
                    }
                    for t in hits.iter().take(n as usize) {
                        if q.len() == 0 {
                            break;
                        }
                        q.texture(t.as_ptr(), false);
                    }
                }
                IMGP if b.texture_type != BUFFER_TEXTURE => {
                    if probe {
                        return true;
                    }
                    image = true;
                }
                GMEM | IMGP | SBUFP | SBUFQ | SBUFU => {
                    if probe {
                        if q.storage(true, None) {
                            return true;
                        }
                    } else {
                        storage |= matches!(b.kind, GMEM | IMGP) || self.resolve_buffer(q, b);
                    }
                }
                TEXU | IMGU | IMGQ | TEX | IMG | TBUF => {
                    let n = if matches!(b.kind, TEXU | IMGU) {
                        b.n.max(1)
                    } else {
                        1
                    };
                    for i in 0..n {
                        if q.len() == 0 {
                            break;
                        }
                        let mut t = MaybeUninit::uninit();
                        if unsafe {
                            feo_lc_fetch(self.slot, self.stage, b, i.into(), t.as_mut_ptr())
                        } > 0
                            && q.texture(t.as_ptr(), probe)
                            && probe
                        {
                            return true;
                        }
                    }
                }
                _ => (),
            }
        }
        if image {
            q.land();
            return false;
        }
        if unknown && !defer && !probe {
            q.before_bar(false);
        }
        if storage {
            q.storage(false, None);
        }
        unknown && defer && !probe
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_lc_resolve(s: *const Stage, probe: i32, defer: i32) -> i32 {
    i32::from(unsafe { (*s).resolve(probe != 0, defer != 0) })
}

// Compute may move before earlier draws only when every draw's reads
// and the dispatch's writes can be bounded, and do not intersect.
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Range {
    lo: u64,
    hi: u64,
}
impl Range {
    fn checked(addr: u64, size: u64) -> Option<Self> {
        let hi = addr.checked_add(size)?;
        if size == 0 || unsafe { nvn_sparse_alias(addr, hi) } != 0 {
            return None;
        }
        Some(Self { lo: addr, hi })
    }
    fn hits(self, other: Self) -> bool {
        self.lo < other.hi && other.lo < self.hi
    }
    fn hits_target(addr: u64, size: u64) -> bool {
        if addr == 0 {
            return false;
        }
        let Some(access) = Self::checked(addr, size) else {
            return true;
        };
        let r = unsafe { &(*queue().live).rt };
        for k in (0..r.count()).chain([8]) {
            if let Some(t) = unsafe { r.texture(k).as_ref() }
                && !t.mem.is_null()
                && Self::checked(t.mem as u64, t.size).is_none_or(|target| access.hits(target))
            {
                return true;
            }
        }
        false
    }
}

struct Ranges<'a> {
    base: *mut Range,
    count: &'a mut i32,
}
impl Ranges<'_> {
    fn add(&mut self, addr: u64, size: u64, read: bool) -> bool {
        if addr == 0 {
            return true;
        }
        let n = *self.count as usize;
        if read {
            // Look for common first-draw and recent per-emitter ranges.
            let candidate = Range {
                lo: addr,
                hi: addr.wrapping_add(size),
            };
            let items = unsafe { core::slice::from_raw_parts(self.base, n) };
            let head = n.min(32);
            if items[..head].contains(&candidate)
                || items[head.max(n.saturating_sub(32))..].contains(&candidate)
            {
                return true;
            }
        }
        if n >= 1024 {
            return false;
        }
        let Some(r) = Range::checked(addr, size) else {
            return false;
        };
        unsafe {
            self.base.add(n).write(r);
        }
        *self.count += 1;
        true
    }
    // Specialize reads and writes so the binding loop has no mode branch.
    fn shader<const COMPUTE: bool>(&mut self, sh: &Stage, depth: &mut i32) -> bool {
        if sh.dynamic != 0 {
            return false;
        }
        for b in sh.bindings() {
            match b.kind {
                SBUFP | CBUF | UBOP => {
                    let Some(u) = sh.buffer(b) else {
                        if COMPUTE || b.kind == SBUFP {
                            return false;
                        }
                        continue;
                    };
                    if COMPUTE {
                        if Range::hits_target(u.addr, u.size)
                            || (b.kind == SBUFP && !self.add(u.addr, u.size, false))
                        {
                            return false;
                        }
                    } else if (b.kind == SBUFP && b.write != 0 && sh.read_only >> b.reg & 1 == 0)
                        || !self.add(u.addr, u.size, true)
                    {
                        return false;
                    }
                }
                TEX | TBUF => {
                    if !COMPUTE && b.kind == TBUF {
                        return false;
                    }
                    let mut copy = MaybeUninit::uninit();
                    match unsafe { feo_lc_fetch(sh.slot, sh.slot, b, 0, copy.as_mut_ptr()) } {
                        0 => continue,
                        1 => (),
                        _ => return false,
                    }
                    let t = unsafe { copy.assume_init_ref() };
                    if COMPUTE {
                        let rt = unsafe { &(*queue().live).rt };
                        for &color in &rt.colors[..rt.count()] {
                            if unsafe { textures_overlap(t, color) } != 0 {
                                return false;
                            }
                        }
                        if unsafe { textures_overlap(t, rt.depth) } != 0 {
                            *depth = 1;
                        }
                    } else if !self.add(t.mem as u64, t.size, true) {
                        return false;
                    }
                }
                SBUFU | SBUFQ | IMG | IMGU | IMGQ | IMGP | TEXU | TEXD | TEXA | GMEM => {
                    return false;
                }
                _ => (),
            }
        }
        true
    }
}

#[repr(C)]
struct Stream {
    addr: u64,
    size: u64,
}
#[repr(C)]
struct Draw {
    fields: Opaque<24>,
    ind: u64,
    multi: u64,
}
#[repr(C)]
struct Indexed {
    fields: Opaque<8>,
    count: i32,
    rest: Opaque<12>,
    indices: u64,
    ind: u64,
    multi: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_csh_draw(
    stages: *const Stage,
    streams: *const Stream,
    arrays: *const Draw,
    indexed: *const Indexed,
    base: *mut Range,
    count: *mut i32,
) -> i32 {
    let (draw, idx) = unsafe { (arrays.as_ref(), indexed.as_ref()) };
    if draw.is_some_and(|d| d.multi != 0) || idx.is_some_and(|d| d.multi != 0 || d.ind != 0) {
        return 0;
    }
    let mut reads = Ranges {
        base,
        count: unsafe { &mut *count },
    };
    for stream in unsafe { core::slice::from_raw_parts(streams, 16) } {
        if stream.size != 0 && !reads.add(stream.addr, stream.size, true) {
            return 0;
        }
    }
    if let Some(d) = idx
        && !reads.add(d.indices, d.count.max(0) as u64 * 4 + 16, true)
    {
        return 0;
    }
    if !reads.add(draw.map_or(0, |d| d.ind), 32, true) {
        return 0;
    }
    for sh in unsafe { core::slice::from_raw_parts(stages, 2) } {
        if !reads.shader::<false>(sh, &mut 0) {
            return 0;
        }
    }
    1
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_csh_compute(
    stage: *const Stage,
    base: *mut Range,
    count: *mut i32,
    depth: *mut i32,
) -> i32 {
    unsafe {
        i32::from(
            Ranges {
                base,
                count: &mut *count,
            }
            .shader::<true>(&*stage, &mut *depth),
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn csh_hit(a: *const Range, na: i32, b: *const Range, nb: i32) -> i32 {
    if na <= 0 || nb <= 0 {
        return 0;
    }
    unsafe {
        let reads = core::slice::from_raw_parts(b, nb as usize);
        i32::from(
            core::slice::from_raw_parts(a, na as usize)
                .iter()
                .any(|a| reads.iter().any(|&b| a.hits(b))),
        )
    }
}
