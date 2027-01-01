// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Metal replay's render-target identity, pass continuation and level grouping.
// The caller holds replay ownership of all snapshots and records. Only the
// renderer touches the live texture registry, under its own lock.
use crate::layout::{TexDesc, TexLayout};
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
};

unsafe extern "C" {
    fn feo_rt_policy(which: u32) -> i32;
    fn feo_rt_samples(n: u32) -> u32;
    fn feo_rg_texture_ok(handle: u64, target: *const Texture) -> i32;
    fn nvn_sparse_ranges_overlap(a: u64, na: u64, b: u64, nb: u64) -> i32;
    fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
    fn nvn_sparse_read_alias(lo: u64, hi: u64) -> i32;
    fn mtl_pool_span(addr: u64, lo: *mut u64, hi: *mut u64) -> i32;
    fn malloc(n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

#[repr(C)]
#[derive(Default)]
struct Texture {
    magic: u32,
    desc: TexDesc,
    mode: [u8; 4],
    layout: TexLayout,
    mem: *const u8,
    owner: [u64; 3],
    serial: u64,
}

const LEVELS: u8 = 1;
const LAYERS: u8 = 2;
const FORMAT: u8 = 4;
const TARGET: u8 = 8;
const SWIZZLE: u8 = 16;
const DEPTH_MODE: u8 = 32;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct View {
    flags: u8,
    target: u8,
    base: u8,
    levels: u8,
    format: u16,
    layer: u16,
    layers: u16,
    swizzle: [u8; 4],
    reserved: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Targets {
    n: i32,
    _padding: [u8; 4],
    color: [*const Texture; 8],
    views: [View; 8],
    active: [u8; 8],
    depth: *const Texture,
    depth_view: View,
    depth_active: u8,
    _tail: [u8; 7],
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, layout) == 48);
    assert!(offset_of!(Texture, mem) == 88 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<View>() == 16 && offset_of!(View, swizzle) == 10);
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
};

impl View {
    fn level(self) -> u8 {
        if self.flags & LEVELS != 0 {
            self.base
        } else {
            0
        }
    }
    fn slice(self) -> u16 {
        if self.flags & LAYERS != 0 {
            self.layer
        } else {
            0
        }
    }
    fn same(self, other: Self) -> bool {
        let f = self.flags;
        (f ^ other.flags) & 63 == 0
            && (f & LEVELS == 0 || (self.base, self.levels) == (other.base, other.levels))
            && (f & LAYERS == 0 || (self.layer, self.layers) == (other.layer, other.layers))
            && (f & FORMAT == 0 || self.format == other.format)
            && (f & TARGET == 0 || self.target == other.target)
            && (f & SWIZZLE == 0 || self.swizzle == other.swizzle)
            && (f & DEPTH_MODE == 0 || self.flags == other.flags)
    }

    // A view naming its texture's own format has no format override.
    fn layer_view(mut self, t: &Texture, volume: bool) -> Option<Self> {
        if self.flags & FORMAT != 0 && i32::from(self.format) == t.desc.format {
            self.flags &= !FORMAT;
        }
        if self.flags & (LAYERS | FORMAT) != LAYERS
            || self.flags & TARGET != 0 && self.target != 1 && !(volume && self.target == 2)
        {
            return None;
        }
        self.layer = 0;
        Some(self)
    }
}

impl Targets {
    fn count(&self) -> usize {
        self.n.clamp(0, 8) as usize
    }
    fn colors(&self) -> usize {
        let mut n = self.count();
        while n > 0 && self.color[n - 1].is_null() {
            n -= 1;
        }
        n
    }
    fn packed(&self) -> Option<usize> {
        let n = self.colors();
        self.color[..n].iter().all(|t| !t.is_null()).then_some(n)
    }
    fn view(&self, k: usize) -> View {
        if k == 8 {
            if self.depth_active != 0 {
                return self.depth_view;
            }
        } else if self.active[k] != 0 {
            return self.views[k];
        }
        View::default()
    }
    fn texture(&self, k: usize) -> Option<&Texture> {
        // Snapshots are retained as long as the command buffer being scanned.
        unsafe { (if k == 8 { self.depth } else { self.color[k] }).as_ref() }
    }
    fn same_slot(&self, i: usize, j: usize) -> bool {
        let (Some(a), Some(b)) = (self.texture(i), self.texture(j)) else {
            return false;
        };
        if a.serial != b.serial {
            return false;
        }
        let (x, y) = (self.view(i), self.view(j));
        x.level() == y.level() && x.slice() == y.slice()
    }
    fn format(&self, i: usize) -> Option<i32> {
        let t = self.texture(i)?;
        let v = self.view(i);
        Some(if v.flags & FORMAT != 0 {
            i32::from(v.format)
        } else {
            t.desc.format
        })
    }
    fn duplicate(&self, i: usize) -> bool {
        !self.color[i].is_null() && (0..i).any(|j| self.same_slot(i, j))
    }

    // One owner per (serial, level, slice). On a subsequent draw preserve
    // that owner unless only omitted siblings are written. Select and omit
    // in a single walk, without rebuilding the duplicate groups.
    fn omit(&self, prefer: u8, current: Option<u8>) -> u8 {
        let mut seen = 0u8;
        let mut omit = 0;
        let n = self.count();
        for i in 0..n {
            if seen & (1 << i) != 0 || self.color[i].is_null() {
                continue;
            }
            let mut group = 1u8 << i;
            for j in i + 1..n {
                if self.same_slot(i, j) {
                    group |= 1 << j;
                }
            }
            if group.is_power_of_two() {
                continue;
            }
            seen |= group;
            let mut owners = group & prefer;
            if let Some(previous) = current {
                let active = group & !previous;
                if owners == 0 || active & owners != 0 {
                    owners = active;
                }
            }
            if owners == 0 {
                owners = group;
            }
            omit |= group & !(1u8 << owners.trailing_zeros());
        }
        omit
    }

    // In subset mode the caller has already checked the number of slots.
    // The pass dump reports the first mismatch, including inactive holes.
    fn difference(&self, b: &Self, n: usize, drop_depth: bool) -> *const c_char {
        let depth = if drop_depth { None } else { self.texture(8) };
        if depth.map(|t| t.serial) != b.texture(8).map(|t| t.serial) {
            return c"depth".as_ptr();
        }
        if depth.is_some() && !self.view(8).same(b.view(8)) {
            return c"dview".as_ptr();
        }
        for i in 0..n {
            let x = self.texture(i);
            if x.map(|t| t.serial) != b.texture(i).map(|t| t.serial) {
                return c"color".as_ptr();
            }
            if x.is_some() && !self.view(i).same(b.view(i)) {
                return c"cview".as_ptr();
            }
        }
        ptr::null()
    }
    fn slice(&self, b: &Self) -> Option<i32> {
        if !self.depth.is_null() || !b.depth.is_null() {
            return None;
        }
        let n = self.packed()?;
        if n == 0 || b.packed()? != n || (n > 1 && unsafe { feo_rt_policy(2) } == 0) {
            return None;
        }
        for i in 0..n {
            for j in 0..i {
                if unsafe { tex_storage_overlap(self.color[j], self.color[i]) } != 0 {
                    return None;
                }
            }
            let x = self.texture(i)?;
            let y = b.texture(i)?;
            if x.serial != y.serial
                || self.active[i] == 0
                || b.active[i] == 0
                || self.views[i].layer != self.views[0].layer
                || b.views[i].layer != b.views[0].layer
            {
                return None;
            }
            let volume = x.desc.target == 2;
            if !self.views[i]
                .layer_view(x, volume)?
                .same(b.views[i].layer_view(y, volume)?)
            {
                return None;
            }
        }
        Some(i32::from(b.views[0].layer))
    }
    fn group_level(&self, b: &Self) -> Option<u8> {
        if !self.depth.is_null() || !b.depth.is_null() || self.colors() != 1 || b.colors() != 1 {
            return None;
        }
        let x = self.texture(0)?;
        let y = b.texture(0)?;
        if x.serial != y.serial || x.desc.target == 2 || self.active[0] == 0 || b.active[0] == 0 {
            return None;
        }
        let mut a = self.views[0].layer_view(x, false)?;
        let mut v = b.views[0].layer_view(y, false)?;
        let level = v.level();
        for view in [&mut a, &mut v] {
            if view.flags & LEVELS == 0 {
                view.flags |= LEVELS;
                view.levels = 1;
            }
            view.base = 0;
        }
        a.same(v).then_some(level)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rt_slot_same(t: *const Targets, i: i32, j: i32) -> i32 {
    i32::from(unsafe { (*t).same_slot(i as usize, j as usize) })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rt_slot_same_fmt(t: *const Targets, i: i32, j: i32) -> i32 {
    let t = unsafe { &*t };
    i32::from(
        t.format(i as usize)
            .is_some_and(|a| Some(a) == t.format(j as usize)),
    )
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rt_dup_slot(t: *const Targets, i: i32) -> i32 {
    i32::from(unsafe { (*t).duplicate(i as usize) })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rt_dup_omit(t: *const Targets, prefer: u8) -> u8 {
    unsafe { (*t).omit(prefer, None) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rt_dup_next_omit(t: *const Targets, old: u8, want: u8) -> u8 {
    if old & want == 0 {
        old
    } else {
        unsafe { (*t).omit(want, Some(old)) }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rt_clears(
    t: *const Targets,
    omit: u8,
    pending: *mut u8,
    colors: *mut [u64; 4],
    bars: *mut u64,
) {
    let t = unsafe { &*t };
    for i in 0..t.count() {
        unsafe {
            if omit & (1 << i) == 0 || *pending.add(i) == 0 {
                continue;
            }
            for j in 0..t.count() {
                if omit & (1 << j) != 0 || !t.same_slot(i, j) {
                    continue;
                }
                if *pending.add(j) == 0 || *bars.add(i) >= *bars.add(j) {
                    *pending.add(j) = 1;
                    *colors.add(j) = *colors.add(i);
                    *bars.add(j) = *bars.add(i);
                }
                *pending.add(i) = 0;
                *bars.add(i) = 0;
                break;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rt_ncolor(t: *const Targets) -> i32 {
    unsafe { (*t).colors() as i32 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn sm_nc(t: *const Targets) -> i32 {
    unsafe { (*t).packed().map_or(-1, |n| n as i32) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rt_sub(
    t: *const Targets,
    k: i32,
    ser: *mut u64,
    level: *mut i32,
    layer: *mut i32,
) {
    let t = unsafe { &*t };
    let k = k as usize;
    let v = t.view(k);
    unsafe {
        *ser = t.texture(k).map_or(0, |s| s.serial);
        *level = i32::from(v.level());
        *layer = i32::from(v.slice());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rt_compare(
    a: *const Targets,
    b: *const Targets,
    diff: *mut *const c_char,
    subset: i32,
) -> i32 {
    let (a, b) = unsafe { (&*a, &*b) };
    let (na, nb) = (a.colors(), b.colors());
    let mut drop_depth = false;
    if subset != 0 {
        drop_depth = unsafe { feo_rt_policy(0) } != 0 && !a.depth.is_null() && b.depth.is_null();
        if nb == 0
            || nb > na
            || nb < na && unsafe { feo_rt_policy(1) } == 0
            || nb == na && !drop_depth
        {
            return 0;
        }
        // Truncating a at b's length can expose another trailing hole.
        if a.color[nb - 1].is_null() {
            unsafe {
                *diff = c"n".as_ptr();
            }
            return 0;
        }
    } else if na != nb {
        unsafe {
            *diff = c"n".as_ptr();
        }
        return 0;
    }
    let why = a.difference(b, nb, drop_depth);
    unsafe {
        *diff = why;
    }
    i32::from(why.is_null())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rt_bounds(t: *const Targets, w: usize, h: usize, samples: u32) -> i32 {
    let t = unsafe { &*t };
    let (mut bw, mut bh, mut bs) = (u32::MAX, u32::MAX, 0);
    for i in (0..t.colors()).chain([8]) {
        let Some(x) = t.texture(i) else {
            continue;
        };
        let d = &x.desc;
        if i != 8 && (t.duplicate(i) || (0x41..=0x50).contains(&d.format)) {
            continue;
        }
        let level = u32::from(t.view(i).level());
        let extent = |v: u32| v.checked_shr(level).unwrap_or(0).max(1);
        bw = bw.min(extent(d.width));
        bh = bh.min(if matches!(d.target, 0 | 3) {
            1
        } else {
            extent(d.height)
        });
        bs = if d.samples > 1 {
            unsafe { feo_rt_samples(d.samples as u32) }
        } else {
            1
        };
    }
    i32::from(bs != 0 && bw as usize == w && bh as usize == h && bs == samples)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sm_rt_slice(a: *const Targets, b: *const Targets, slice: *mut i32) -> i32 {
    if let Some(layer) = unsafe { (*a).slice(&*b) } {
        unsafe {
            *slice = layer;
        }
        return 1;
    }
    0
}

fn overlaps(a: &Texture, b: &Texture, sparse: bool) -> bool {
    if a.serial == b.serial {
        return true;
    }
    let (x, y) = (a.mem as u64, b.mem as u64);
    if x == 0 || y == 0 {
        return false;
    }
    let (nx, ny) = (a.layout.size, b.layout.size);
    nx == 0
        || ny == 0
        || nx > u64::MAX - x
        || ny > u64::MAX - y
        || (x < y + ny && y < x + nx)
        || sparse && unsafe { nvn_sparse_ranges_overlap(x, nx, y, ny) } != 0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_storage_overlap(a: *const Texture, b: *const Texture) -> i32 {
    let (Some(x), Some(y)) = (unsafe { a.as_ref() }, unsafe { b.as_ref() }) else {
        return 0;
    };
    i32::from(overlaps(x, y, true))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_storage_overlap_direct(a: *const Texture, b: *const Texture) -> i32 {
    let (Some(x), Some(y)) = (unsafe { a.as_ref() }, unsafe { b.as_ref() }) else {
        return 0;
    };
    i32::from(overlaps(x, y, false))
}

// Canonical replay records, after compact commands have been expanded.
const JUMP: u32 = 1;
const UPDATE: u32 = 7;
const SET_RT: u32 = 8;
const VIEWPORTS: u32 = 11;
const PROGRAM: u32 = 14;
const STATE: u32 = 15;
const VBUF: u32 = 18;
const UBO: u32 = 19;
const TEX: u32 = 21;
const SAMP: u32 = 22;
const STENCIL: u32 = 23;
const DRAW: u32 = 25;
const INDEXED: u32 = 26;
const BARRIER: u32 = 28;
const SWIZZLES: u32 = 46;
const TEX1: u32 = 47;
const SMALL_UBO: u32 = 49;
const VBUF1: u32 = 50;
const PUSH: u32 = 53;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    op: u32,
    size: u32,
}

#[derive(Clone, Copy)]
struct Record {
    p: *const u8,
    h: Header,
}

impl Record {
    // Headers are native-endian, including for a record reached by a jump.
    unsafe fn read(p: *const u8) -> Self {
        Self {
            p,
            h: unsafe { p.cast::<Header>().read_unaligned() },
        }
    }

    fn args(self) -> *const u8 {
        self.p.wrapping_add(8)
    }
    fn next(self) -> *const u8 {
        self.p.wrapping_add(self.h.size as usize)
    }
    fn get<T: Copy>(self, off: usize) -> T {
        // Offsets below are in the fixed prefix of each canonical payload.
        unsafe { self.args().add(off).cast::<T>().read_unaligned() }
    }

    // Exact set of slots replaced by the command. Short single-binding
    // and full array records that write the same slots compare equal.
    fn signature(self) -> u64 {
        let op = self.h.op;
        let pair = |kind: u32, a: u16, b: u16| {
            (u64::from(kind) << 32) | (u64::from(a) << 16) | u64::from(b)
        };
        match op {
            VIEWPORTS | SWIZZLES | VBUF | UBO => pair(op, self.get(0), self.get(4)),
            SMALL_UBO => pair(UBO, self.get(0), self.get(2)),
            VBUF1 => pair(VBUF, self.get(0), 1),
            STATE => pair(
                op,
                self.get(0),
                if self.get::<u32>(0) == 0 {
                    self.get::<u16>(4) & 7
                } else {
                    0
                },
            ),
            STENCIL => pair(op, self.get(16), self.get(0)),
            TEX | TEX1 | SAMP => {
                let kind = if op == TEX1 { TEX } else { op };
                let n = if op == TEX1 { 1 } else { self.get::<u8>(8) };
                (u64::from(kind) << 32)
                    | (u64::from(self.get::<u8>(0)) << 24)
                    | (u64::from(self.get::<u16>(4)) << 8)
                    | u64::from(n)
            }
            PUSH => {
                (u64::from(op) << 32)
                    | (u64::from(self.get::<u16>(0) != 0) << 31)
                    | (u64::from(self.get::<u16>(2)) << 15)
                    | u64::from(self.get::<u16>(4))
            }
            _ => u64::from(op) << 32,
        }
    }

    fn direct(self) -> bool {
        let indexed = self.h.op == INDEXED;
        if !indexed {
            let prim = if self.h.size >= 12 {
                self.get::<u32>(0)
            } else {
                let mut bytes = [0; 4];
                let len = self.h.size.saturating_sub(8) as usize;
                unsafe { ptr::copy_nonoverlapping(self.args(), bytes.as_mut_ptr(), len) };
                u32::from_ne_bytes(bytes)
            };
            if matches!(prim, 0x40 | 0x41) {
                return false;
            }
        }
        // Direct draws may end before the indirect/count words. Missing
        // trailing bytes mean zero, as in draw_rec and draw_idx_rec.
        let start = if indexed { 40 } else { 32 };
        let n = self.h.size.saturating_sub(start).min(16);
        n == 0
            || unsafe { core::slice::from_raw_parts(self.p.add(start as usize), n as usize) }
                .iter()
                .all(|&v| v == 0)
    }

    fn allowed(self, program: *const c_void, t: *const Texture) -> bool {
        match self.h.op {
            BARRIER => self.get::<u32>(0) == 0,
            PROGRAM => {
                !program.is_null()
                    && self.get::<*const c_void>(0) == program
                    && self.get::<u32>(8) & !0x1c == 3
            }
            TEX1 => unsafe { feo_rg_texture_ok(u64::from(self.get::<u32>(8)), t) != 0 },
            TEX => {
                let n = self.get::<i32>(8);
                self.get::<u64>(16) == 0
                    && (0..=32).contains(&n)
                    && (0..n as usize)
                        .all(|i| unsafe { feo_rg_texture_ok(self.get(24 + 8 * i), t) != 0 })
            }
            DRAW | INDEXED => self.direct(),
            SET_RT
            | VIEWPORTS..=13
            | STATE..=UBO
            | SAMP..=24
            | 33
            | 40
            | SWIZZLES
            | 48..=VBUF1
            | 52
            | PUSH
            | 59
            | 64 => true,
            _ => false,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sm_scan(
    mut p: *const u8,
    rt: *const Targets,
    mut layer: i32,
    lo: *mut i32,
    hi: *mut i32,
    mask: *mut u64,
) -> i32 {
    let mut switches = 0;
    let (mut min, mut max) = (layer, layer);
    let mut seen = 1u64.checked_shl(layer as u32).unwrap_or(0);
    for _ in 0..4096 {
        if p.is_null() {
            break;
        }
        let rec = unsafe { Record::read(p) };
        match rec.h.op {
            JUMP => {
                p = rec.get(0);
                continue;
            }
            SET_RT => {
                let Some(next) = (unsafe { (*rt).slice(&*rec.args().cast::<Targets>()) }) else {
                    break;
                };
                if next >= 64 {
                    break;
                }
                if next != layer {
                    switches += 1;
                    layer = next;
                    min = min.min(next);
                    max = max.max(next);
                    seen |= 1 << next;
                }
            }
            BARRIER => {
                if rec.get::<u32>(0) != 0 {
                    break;
                }
            }
            UPDATE => {
                if unsafe { feo_rt_policy(3) } == 0 {
                    break;
                }
            }
            VIEWPORTS..=INDEXED
            | 29
            | 30
            | 32
            | 33
            | 35
            | 40
            | SWIZZLES..=VBUF1
            | 52
            | PUSH
            | 58
            | 59
            | 64 => (),
            _ => break,
        }
        p = rec.next();
    }
    unsafe {
        *lo = min;
        *hi = max;
        *mask = seen;
    }
    switches
}

const BUFFERS: usize = 32;
const MAX_SEGMENTS: usize = 192;
const MAX_OPS: usize = 64;

struct Span {
    start: *const u8,
    len: usize,
}
struct Segment {
    first: usize,
    end: usize,
    level: u8,
}
struct Plan {
    spans: Vec<Span>,
    segments: Vec<Segment>,
    levels: [u8; 17],
    nlevels: usize,
    tail: usize,
    end: *const u8,
    bytes: usize,
}

impl Plan {
    // Keep one signature vector and coalesce contiguous bytes within a
    // segment. A jump always starts a new span. Neither commands nor their
    // payloads are copied until the entire proposed ordering is known.
    unsafe fn build(mut p: *const u8, rt: &Targets, program: *const c_void) -> Option<Self> {
        let first_level = rt.group_level(rt)?;
        let mut spans: Vec<Span> = Vec::new();
        let mut segments: Vec<Segment> = Vec::new();
        let mut levels = [first_level; 17];
        let mut nlevels = 1;
        let mut previous = [0; MAX_OPS];
        let mut width = 0;
        let mut count = 0;
        let mut mismatch = false;
        let mut level = None;
        let mut changes = 0;
        let mut bytes = 16;
        let mut first = 0;
        let mut split = true;
        let mut end = ptr::null();
        for _ in 0..8192 {
            if p.is_null() {
                return None;
            }
            let rec = unsafe { Record::read(p) };
            let op = rec.h.op;
            if op == JUMP {
                p = rec.get(0);
                split = true;
                continue;
            }
            if !rec.allowed(program, rt.color[0]) || count == MAX_OPS {
                end = p;
                break;
            }
            if op == SET_RT {
                let Some(lv) = rt.group_level(unsafe { &*rec.args().cast::<Targets>() }) else {
                    end = p;
                    break;
                };
                if level.replace(lv).is_some() {
                    return None;
                }
            }
            let size = rec.h.size as usize;
            if split {
                spans.try_reserve(1).ok()?;
                spans.push(Span {
                    start: p,
                    len: size,
                });
                split = false;
            } else {
                spans.last_mut()?.len += size;
            }
            bytes += size;
            let sig = rec.signature();
            if segments.is_empty() {
                previous[count] = sig;
            } else {
                mismatch |= previous[count] != sig;
            }
            count += 1;
            if matches!(op, DRAW | INDEXED) {
                let lv = level.take()?;
                if segments.is_empty() {
                    width = count;
                }
                if mismatch || count != width || segments.len() == MAX_SEGMENTS {
                    return None;
                }
                if !levels[..nlevels].contains(&lv) {
                    *levels.get_mut(nlevels)? = lv;
                    nlevels += 1;
                }
                if segments.last().is_some_and(|s| s.level != lv) {
                    changes += 1;
                }
                segments.try_reserve(1).ok()?;
                segments.push(Segment {
                    first,
                    end: spans.len(),
                    level: lv,
                });
                split = true;
                first = spans.len();
                count = 0;
            }
            p = rec.next();
        }
        if level.is_some() || end.is_null() || segments.len() < 4 || changes < 2 {
            return None;
        }
        let last = segments.last()?.level;
        if last == first_level {
            return None;
        }
        // Keep the final original draw last. The ungrouped tail must see
        // exactly its original predecessor's state.
        let i = levels[..nlevels].iter().position(|&lv| lv == last)?;
        levels[i..nlevels].rotate_left(1);
        Some(Self {
            spans,
            segments,
            levels,
            nlevels,
            tail: first,
            end,
            bytes,
        })
    }

    unsafe fn write(&self, mut out: *mut u8) {
        let mut copy = |spans: &[Span]| {
            for s in spans {
                unsafe {
                    ptr::copy_nonoverlapping(s.start, out, s.len);
                    out = out.add(s.len);
                }
            }
        };
        for &lv in &self.levels[..self.nlevels] {
            for s in &self.segments {
                if s.level == lv {
                    copy(&self.spans[s.first..s.end]);
                }
            }
        }
        copy(&self.spans[self.tail..]);
        unsafe {
            out.cast::<Header>()
                .write_unaligned(Header { op: JUMP, size: 16 });
            out.add(8).cast::<*const u8>().write_unaligned(self.end);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rg_contains(
    p: *const u8,
    buffers: *const *mut u8,
    caps: *const usize,
) -> i32 {
    for i in 0..BUFFERS {
        let base = unsafe { *buffers.add(i) };
        if !base.is_null() && p.addr().wrapping_sub(base.addr()) < unsafe { *caps.add(i) } {
            return 1;
        }
    }
    0
}

// Reuse the driver's malloc-owned ring so existing reset and teardown
// stay authoritative. The renderer commits the redirect only after finding
// a pipeline for the merged pass.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rg_plan(
    p: *const u8,
    rt: *const Targets,
    program: *const c_void,
    buffers: *mut *mut u8,
    caps: *mut usize,
    next: *mut i32,
    nseg: *mut i32,
    nlevel: *mut i32,
) -> *const u8 {
    let Some(plan) = (unsafe { Plan::build(p, &*rt, program) }) else {
        return ptr::null();
    };
    unsafe {
        let slot = (*next as usize) % BUFFERS;
        *next = (*next).wrapping_add(1);
        let buffer = &mut *buffers.add(slot);
        let cap = &mut *caps.add(slot);
        if *cap < plan.bytes {
            free((*buffer).cast());
            *buffer = malloc(plan.bytes).cast();
            *cap = if buffer.is_null() { 0 } else { plan.bytes };
        }
        if !buffer.is_null() {
            plan.write(*buffer);
            *nseg = plan.segments.len() as i32;
            *nlevel = plan.nlevels as i32;
        }
        *buffer
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Range {
    lo: u64,
    hi: u64,
}
impl Range {
    fn contains(self, a: u64) -> bool {
        self.lo <= a && a < self.hi
    }
}

#[repr(C)]
struct PoolCache {
    direct: [Range; 64],
    recent: [Range; 4],
    generation: u64,
    n: u32,
    next: u32,
}
const _: () = assert!(size_of::<PoolCache>() == 1104);

// Small direct-mapped address cache, backed by the last four pool spans.
// Invalidation drops both indexes but retains the round-robin position.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_dsr_pool(
    cache: *mut PoolCache,
    generation: u64,
    addr: u64,
    lo: *mut u64,
    hi: *mut u64,
) -> i32 {
    let cache = unsafe { &mut *cache };
    if cache.generation != generation {
        cache.direct.fill(Range::default());
        cache.n = 0;
        cache.generation = generation;
    }
    let entry = &mut cache.direct[(addr as usize >> 22) & 63];
    if !entry.contains(addr) {
        if let Some(hit) = cache.recent[..cache.n as usize]
            .iter()
            .find(|r| r.contains(addr))
        {
            *entry = *hit;
        } else {
            if unsafe { mtl_pool_span(addr, lo, hi) == 0 || *hi <= *lo } {
                return 0;
            }
            *entry = unsafe { Range { lo: *lo, hi: *hi } };
            let slot = if cache.n < 4 {
                cache.n += 1;
                cache.n - 1
            } else {
                let i = cache.next;
                cache.next = i.wrapping_add(1);
                i & 3
            };
            cache.recent[slot as usize] = *entry;
            return 1;
        }
    }
    unsafe {
        *lo = entry.lo;
        *hi = entry.hi;
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dsr_range_hits_rt(
    lo: u64,
    hi: u64,
    n: i32,
    starts: *const u64,
    ends: *const u64,
    min: u64,
    max: u64,
    has_mem: i32,
    bad: i32,
    write_alias: u16,
    read_alias: u16,
) -> i32 {
    if lo == 0 || hi <= lo {
        return 1;
    }
    if bad == 0 && write_alias == 0 && read_alias == 0 && (has_mem == 0 || hi <= min || lo >= max) {
        return 0;
    }
    for j in (0..n).chain([8]) {
        if unsafe { lo < *ends.add(j as usize) && *starts.add(j as usize) < hi } {
            return 1;
        }
    }
    i32::from(
        (read_alias != 0 && unsafe { nvn_sparse_alias(lo, hi) } != 0)
            || (write_alias != 0 && unsafe { nvn_sparse_read_alias(lo, hi) } != 0),
    )
}

// Contiguous fixed-function portion of the renderer's state. The command
// stores only the selected kind's bytes after the 32-bit tag. In particular,
// the blend and depth objects start at an unaligned address.
#[repr(C)]
struct FixedState {
    blend: [u64; 8],
    color: u32,
    channel: u32,
    multisample: [u8; 10],
    polygon: u32,
    depth: u64,
}
const _: () = {
    assert!(size_of::<FixedState>() == 96);
    assert!(offset_of!(FixedState, polygon) == 84);
};

fn replace<T: Eq>(dst: &mut T, value: T) -> bool {
    if *dst == value {
        return false;
    }
    *dst = value;
    true
}

// Return which cache needs invalidating (pipeline, polygon encoder, depth).
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_state_bind(payload: *const u8, state: *mut FixedState) -> i32 {
    unsafe {
        let s = &mut *state;
        let data = payload.add(4);
        match payload.cast::<u32>().read_unaligned() {
            0 => {
                // The low three bits select the target. The high 17 bits are padding.
                let blend = data.cast::<u64>().read_unaligned() & ((1 << 47) - 1);
                i32::from(replace(&mut s.blend[(blend & 7) as usize], blend))
            }
            1 => i32::from(replace(&mut s.color, data.cast::<u32>().read_unaligned())),
            2 => i32::from(replace(&mut s.channel, data.cast::<u32>().read_unaligned())),
            3 => i32::from(replace(
                &mut s.multisample,
                data.cast::<[u8; 10]>().read_unaligned(),
            )),
            4 => 2 * i32::from(replace(&mut s.polygon, data.cast::<u32>().read_unaligned())),
            5 => 3 * i32::from(replace(&mut s.depth, data.cast::<u64>().read_unaligned())),
            _ => 0,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_state_vertices(
    payload: *const u32,
    dest: *mut u32,
    count: *mut i32,
    dirty_strides: *mut u32,
) -> i32 {
    // A vertex attribute is one word, a stream is a stride/divisor pair.
    // An update to a divisor alone leaves the vertex buffer table intact.
    unsafe {
        let stream = !dirty_strides.is_null();
        let n = (payload.add(1).read() as i32).clamp(0, if stream { 16 } else { 32 });
        let words = (n as usize) << usize::from(stream);
        let src = core::slice::from_raw_parts(payload.add(2), words);
        let dst = core::slice::from_raw_parts_mut(dest, words);
        if *count == n && src == dst {
            return 0;
        }
        if stream {
            let mut mask = 0;
            for i in 0..n as usize {
                mask |= u32::from(dst[2 * i] != src[2 * i]) << i;
            }
            *dirty_strides |= mask;
        }
        dst.copy_from_slice(src);
        *count = n;
    }
    1
}
