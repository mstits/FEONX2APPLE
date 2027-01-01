// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Render-pass lookahead for the Metal replay thread. The renderer owns the
//! command stream and its objects through each synchronous call. Scans never
//! allocate, touch encoder state or replace the live graphics program.
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null, null_mut},
};

type Id = *mut c_void;
type Flag = unsafe extern "C" fn() -> i32;
type Compare = unsafe extern "C" fn(*const Targets, *const Targets) -> i32;
type Programs = [*const Program; 5];
type Bind = unsafe extern "C" fn(*mut Programs, *const ProgramBind);
type Splits = unsafe extern "C" fn(*const Programs) -> i32;
type Target = unsafe extern "C" fn(*const Targets, i32, i32) -> i32;
type Skip = unsafe extern "C" fn(*const u8, *const c_void) -> i32;

#[repr(C)]
struct Program {
    header: MaybeUninit<[u8; 104]>,
    serial: u64,
}

#[repr(C)]
struct ProgramBind {
    program: *const Program,
    stages: u32,
}

#[repr(C)]
struct Texture {
    magic: u32,
    target: i32,
    format: i32,
    flags: u32,
    samples: i32,
    storage: MaybeUninit<[u8; 100]>,
    serial: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct View {
    flags: u8,
    target: u8,
    base: u8,
    count: u8,
    format: u16,
    first: u16,
    layers: u16,
    swizzle: MaybeUninit<[u8; 6]>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Targets {
    count: i32,
    colors: [*const Texture; 8],
    views: [View; 8],
    active: [u8; 8],
    depth: *const Texture,
    depth_view: View,
    has_depth: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Extent {
    width: usize,
    height: usize,
}

#[repr(C)]
struct Area {
    scissor: [i32; 4],
    viewport: [f32; 4],
    has_scissor: i32,
    has_viewport: i32,
    mode: i32,
    wide: i32,
}

#[repr(C)]
struct DrawState {
    programs: Programs,
    channels: u32,
    color: u32,
    depth: u64,
    bounds: [u32; 3],
    discard: i32,
}

#[repr(C)]
struct Cursor {
    next: *const u8,
    returns: [*const u8; 8],
    depth: i32,
    handle: i32,
    bad: i32,
    multi: i32,
}

#[repr(C)]
struct Stream {
    cursor: *mut Cursor,
    rest: *const u64,
    count: i32,
    unbind: i32,
    defer: i32,
    cont: i32,
    subset: i32,
}

#[repr(C)]
struct Scan {
    live: *mut Targets,
    superset: *const Targets,
    subset: *const i32,
    slice: *const i32,
    low: *const i32,
    high: *const i32,
    face: *const i32,
    blocked: *const i32,
    lazy: *const i32,
    sampled: *mut i32,
    next: *const *const u8,
    returns: *const *const u8,
    depth: *const i32,
    rest: *const *const u64,
    count: *const i32,
    diff: *mut *const c_char,
    programs: *const Programs,
    cont: Flag,
    unbind: Flag,
    sub: Flag,
    depth_on: Flag,
    defer: Flag,
    mode: Flag,
    narrow: Flag,
    same: Compare,
    prefix: Compare,
    leads: Compare,
    layer: unsafe extern "C" fn(*const Targets, *const Targets, *mut i32) -> i32,
    colors: unsafe extern "C" fn(*const Targets) -> i32,
    duplicate: unsafe extern "C" fn(*const Targets, i32) -> i32,
    size: unsafe extern "C" fn(*const Texture, u32, *mut u32, *mut u32, *mut u32),
    format: unsafe extern "C" fn(i32, *mut u32, *mut u8) -> i32,
    overlap: unsafe extern "C" fn(*const Texture, *const Texture) -> i32,
    pending: unsafe extern "C" fn(*const Texture) -> i32,
    lookup: unsafe extern "C" fn(u64, Id) -> Id,
    stages: unsafe extern "C" fn(Id) -> u8,
    shader: unsafe extern "C" fn(Id, i32) -> Id,
    split: unsafe extern "C" fn(Id, i32, i32, i32) -> i32,
    writes: unsafe extern "C" fn(Id) -> i32,
    samples: unsafe extern "C" fn(Id) -> i32,
    mask: unsafe extern "C" fn(Id, Id, *const DrawState, u32) -> u32,
    skip: Skip,
    logic: Flag,
    sibling: unsafe extern "C" fn(*const Targets, i32, i32) -> i32,
    compatible: unsafe extern "C" fn(*const Targets, i32, i32) -> i32,
    used: unsafe extern "C" fn(Id, Id, u32) -> u32,
    dimensions: unsafe extern "C" fn(*mut usize, *mut usize),
}

const _: () = {
    assert!(size_of::<Scan>() == 376 && size_of::<Program>() == 112);
    assert!(size_of::<Cursor>() == 88 && size_of::<Stream>() == 40);
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
    assert!(size_of::<Area>() == 48 && size_of::<View>() == 16);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<DrawState>() == 72 && offset_of!(DrawState, depth) == 48);
};

unsafe extern "C" {
    #[link_name = "feo_scan_api"]
    static API: Scan;
    fn feo_pass_far(area: *const Area, target: Extent, viewport: i32) -> Extent;
    fn feo_pass_area(
        scan: *mut Stream,
        area: *mut Area,
        target: Extent,
        extent: *mut Extent,
        matches: Target,
    ) -> i32;
    fn feo_pass_depth(
        scan: *mut Stream,
        stages: *mut Programs,
        writes: i32,
        bind: Bind,
        splits: Splits,
        matches: unsafe extern "C" fn(*const Targets, i32) -> i32,
    ) -> *const Targets;
    fn feo_pass_confirm(
        scan: *mut Stream,
        stages: *mut Programs,
        bind: Bind,
        splits: Splits,
    ) -> i32;
    fn feo_pass_unused(
        scan: *mut Stream,
        state: *mut DrawState,
        mask: u32,
        used: u32,
        cache: Id,
        bind: Bind,
        draws: unsafe extern "C" fn(*const DrawState, u32, Id) -> u32,
        matches: Target,
        skip: Skip,
    ) -> u32;
}

impl Cursor {
    unsafe fn current() -> Option<Self> {
        unsafe {
            let depth = *API.depth;
            let next = *API.next;
            if next.is_null() || !(0..=8).contains(&depth) {
                return None;
            }
            let mut returns = [null(); 8];
            ptr::copy_nonoverlapping(API.returns, returns.as_mut_ptr(), depth as usize);
            Some(Self {
                next,
                returns,
                depth,
                handle: 0,
                bad: 0,
                multi: 1,
            })
        }
    }

    unsafe fn stream(&mut self, unbind: i32, defer: i32, cont: i32, subset: i32) -> Stream {
        unsafe {
            Stream {
                cursor: self,
                rest: *API.rest,
                count: *API.count,
                unbind,
                defer,
                cont,
                subset,
            }
        }
    }
}

unsafe extern "C" fn area_target(t: *const Targets, cont: i32, sub: i32) -> i32 {
    unsafe {
        let current = if *API.subset != 0 {
            API.superset
        } else {
            API.live.cast_const()
        };
        if cont != 0 && ((API.same)(current, t) != 0 || (sub != 0 && (API.prefix)(current, t) != 0))
        {
            return 1;
        }
        let mut layer = 0;
        (*API.slice != 0
            && (API.layer)(API.live, t, &mut layer) != 0
            && (*API.low..=*API.high).contains(&layer)) as i32
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_scan_area(
    area: &mut Area,
    size: Extent,
    primitive: i32,
    width: &mut usize,
    height: &mut usize,
) -> i32 {
    unsafe {
        let tri = area.mode == 2 && area.wide == 0 && (4..=8).contains(&primitive);
        let mut far = feo_pass_far(area, size, tri as i32);
        if far.width.wrapping_mul(far.height).wrapping_mul(2) > size.width.wrapping_mul(size.height)
        {
            return 0;
        }
        if *API.face == 0
            && let Some(mut cursor) = Cursor::current()
        {
            let cont = (API.cont)();
            let unbind = cont != 0 && (API.unbind)() != 0;
            let sub = cont != 0
                && ((API.sub)() != 0 || (API.depth_on)() != 0)
                && *API.slice == 0
                && *API.blocked == 0;
            let mut stream = cursor.stream(unbind as i32, (API.defer)(), cont, sub as i32);
            let saved = *API.diff;
            let ok = feo_pass_area(&mut stream, area, size, &mut far, area_target);
            *API.diff = saved;
            if ok == 0 {
                return 0;
            }
        }
        *width = far.width;
        *height = far.height;
        1
    }
}

unsafe fn program(p: *const Program, cache: Id) -> Id {
    if p.is_null() {
        return null_mut();
    }
    unsafe {
        let serial = (*p).serial;
        if serial == 0 {
            return null_mut();
        }
        // Cache slots hold strong pointers. Only the ARC callback writes them.
        let slot = if cache.is_null() {
            null_mut()
        } else {
            let index = serial.wrapping_mul(11400714819323198485) >> 60;
            cache.byte_add(index as usize * 16)
        };
        (API.lookup)(serial, slot)
    }
}

unsafe extern "C" fn bind(stages: *mut Programs, command: *const ProgramBind) {
    unsafe {
        let p = (*command).program;
        let bits = (*command).stages;
        // Host slots 3 and 4 also carry task and mesh shaders.
        let mut set = (bits & 31) | (bits & 0xc0) >> 3;
        if !p.is_null() && set & 1 != 0 {
            let object = program(p, null_mut());
            if !object.is_null() {
                let present = (API.stages)(object);
                if present & 0x1e != 0 && present & 0xc1 == 0 {
                    set &= !1;
                }
            }
        }
        while set != 0 {
            (*stages)[set.trailing_zeros() as usize] = p;
            set &= set - 1;
        }
    }
}

unsafe fn split_stages(stages: Option<&Programs>, current: Id) -> i32 {
    unsafe {
        let mode = (API.mode)();
        let narrow = (API.narrow)();
        let mut prev = null();
        let mut object = current;
        for i in 0..5 {
            if let Some(stages) = stages {
                let p = stages[i];
                if p.is_null() {
                    continue;
                }
                if p != prev {
                    object = program(p, null_mut());
                    if object.is_null() {
                        return 1;
                    }
                    prev = p;
                }
            }
            let shader = (API.shader)(object, i as i32);
            if !shader.is_null() && (API.split)(shader, i as i32, mode, narrow) != 0 {
                return 1;
            }
        }
        0
    }
}

unsafe extern "C" fn splits(stages: *const Programs) -> i32 {
    unsafe {
        if (*stages)[0].is_null() && (*stages)[4].is_null() {
            return 1;
        }
        split_stages(Some(&*stages), null_mut())
    }
}

unsafe extern "C" fn depth_target(t: *const Targets, sub: i32) -> i32 {
    unsafe {
        let current = API.live;
        if (API.same)(current, t) != 0 {
            return 0;
        }
        if (*t).depth.is_null() {
            return -1;
        }
        let n = (API.colors)(t);
        let count = (API.colors)(current);
        if !(1..=8).contains(&n) || n > count || (n < count && sub == 0) {
            return -1;
        }
        let mut cx = *current;
        let mut rx = *t;
        cx.count = n;
        cx.colors[n as usize..].fill(null());
        cx.active[n as usize..].fill(0);
        rx.depth = null();
        rx.has_depth = 0;
        if (API.same)(&cx, &rx) != 0 { 1 } else { -1 }
    }
}

#[derive(Default, PartialEq)]
struct Shape {
    width: u32,
    height: u32,
    samples: i32,
}

unsafe fn shape(tex: *const Texture, active: u8, view: &View) -> Shape {
    let level = if active != 0 && view.flags & 1 != 0 {
        view.base as u32
    } else {
        0
    };
    let (mut width, mut height) = (0, 0);
    unsafe {
        (API.size)(tex, level, &mut width, &mut height, null_mut());
        Shape {
            width,
            height,
            samples: (*tex).samples.max(1),
        }
    }
}

unsafe fn color_shape(t: &Targets, n: usize) -> Option<Shape> {
    let mut result = Shape::default();
    for i in 0..n {
        let tex = t.colors[i];
        unsafe {
            if tex.is_null()
                || (API.duplicate)(t, i as i32) != 0
                || matches!((*tex).format,0x31..=0x36|0x41..=0x50)
            {
                return None;
            }
            let dims = shape(tex, t.active[i], &t.views[i]);
            if result.width == 0 || result.width > dims.width {
                result.width = dims.width;
            }
            if result.height == 0 || result.height > dims.height {
                result.height = dims.height;
            }
            result.samples = dims.samples;
        }
    }
    (result.width != 0 && result.height != 0).then_some(result)
}

unsafe fn depth_valid(t: &Targets, color: &Shape, colors: &[*const Texture]) -> bool {
    let d = t.depth;
    let view = &t.depth_view;
    let active = t.has_depth != 0;
    unsafe {
        if d.is_null()
            || (*d).magic != u32::from_le_bytes(*b"TEX\0")
            || (*d).serial == 0
            || (0x41..=0x50).contains(&(*d).format)
            || (*d).target == 2
            || (active && view.flags & 2 != 0 && view.layers > 1)
        {
            return false;
        }
        let format = if active && view.flags & 4 != 0 {
            view.format as i32
        } else {
            (*d).format
        };
        let mut pixel = 0;
        (API.format)(format, &mut pixel, null_mut()) != 0
            && matches!(pixel, 250 | 252 | 253 | 260 | 261)
            && shape(d, t.has_depth, view) == *color
            && !colors
                .iter()
                .any(|&c| !c.is_null() && (API.overlap)(d, c) != 0)
            && (*API.lazy == 0 || (API.pending)(d) == 0)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_scan_depth(current: Id, out: *mut Targets) -> i32 {
    unsafe {
        if split_stages(None, current) != 0 {
            return 0;
        }
        let live = API.live;
        let count = (API.colors)(live);
        if !(1..=8).contains(&count) || !(*live).depth.is_null() {
            return 0;
        }
        let count = count as usize;
        let Some(color) = color_shape(&*live, count) else {
            return 0;
        };
        let Some(mut cursor) = Cursor::current() else {
            return 0;
        };
        let mut stages = *API.programs;
        let writes = (API.writes)(current);
        let mut stream = cursor.stream((API.unbind)(), (API.defer)(), 1, (API.sub)());
        let saved = *API.diff;
        let found = feo_pass_depth(&mut stream, &mut stages, writes, bind, splits, depth_target);
        *API.diff = saved;
        if found.is_null()
            || !depth_valid(&*found, &color, &(&(*live).colors)[..count])
            || feo_pass_confirm(&mut stream, &mut stages, bind, splits) == 0
        {
            return 0;
        }

        // Check feedback against only the candidate depth attachment.
        // Restore all target state before making the result visible.
        let mut candidate: Targets = core::mem::zeroed();
        candidate.depth = (*found).depth;
        candidate.has_depth = (*found).has_depth;
        candidate.depth_view = (*found).depth_view;
        if sampled(current, candidate) {
            return 0;
        }
        *out = Targets {
            depth: candidate.depth,
            has_depth: candidate.has_depth,
            depth_view: candidate.depth_view,
            ..*live
        };
        1
    }
}

unsafe extern "C" fn draw_mask(state: *const DrawState, mask: u32, cache: Id) -> u32 {
    unsafe {
        let stages = &(*state).programs;
        if stages[2..].iter().any(|p| !p.is_null()) {
            return mask;
        }
        if stages[0].is_null() {
            return 0;
        }
        let vertex = program(stages[0], cache);
        if vertex.is_null() {
            return mask;
        }
        let vs = (API.shader)(vertex, 0);
        if vs.is_null() {
            return 0;
        }
        let fs = if stages[1].is_null() {
            null_mut()
        } else {
            let frag = if (*stages[0]).serial == (*stages[1]).serial {
                vertex
            } else {
                program(stages[1], cache)
            };
            if frag.is_null() {
                return mask;
            }
            (API.shader)(frag, 1)
        };
        (API.mask)(vs, fs, state, mask)
    }
}

unsafe extern "C" fn load_target(t: *const Targets, cont: i32, sub: i32) -> i32 {
    unsafe {
        if cont == 0 {
            0
        } else if (API.same)(API.live, t) != 0 {
            1
        } else if sub != 0 && (API.leads)(API.live, t) != 0 {
            2
        } else {
            0
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_scan_unused(state: *mut DrawState, mask: u32, cache: Id) -> u32 {
    unsafe {
        let used = draw_mask(state, mask, cache);
        if used == mask {
            return 0;
        }
        let Some(mut cursor) = Cursor::current() else {
            return 0;
        };
        let mut stream = cursor.stream(
            (API.unbind)(),
            0,
            (API.cont)(),
            i32::from((API.sub)() != 0 || (API.depth_on)() != 0),
        );
        let saved = *API.diff;
        let unused = feo_pass_unused(
            &mut stream,
            state,
            mask,
            used,
            cache,
            bind,
            draw_mask,
            load_target,
            API.skip,
        );
        *API.diff = saved;
        unused
    }
}

// Waiting clears may cross state changes, draws, reports and operations
// that independently resolve their conflicting textures. Gaps are texture
// copies/clears, upscaling, waits and acceleration structure operations.
#[unsafe(no_mangle)]
extern "C" fn lc_keeps(op: u32) -> i32 {
    matches!(op,1..=30 | 32..=33 | 35..=37 | 39..=50 | 52..=53 | 55 | 58..=59 | 64..=65) as i32
}

unsafe fn sampled(program: Id, targets: Targets) -> bool {
    unsafe {
        let saved = API.live.replace(targets);
        *API.sampled = 2;
        let hit = (API.samples)(program);
        *API.sampled = 0;
        API.live.write(saved);
        hit != 0
    }
}

/// Check whether a draw can continue a pass whose attachments are a superset
/// of the current binding. Only extra attachments participate in this query.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_scan_extra(
    program: Id,
    fragment: i32,
    known: i32,
    writes: u32,
) -> *const c_char {
    unsafe {
        let n = (API.colors)(API.live).clamp(0, 8) as usize;
        let colors = (API.colors)(API.superset) > n as i32;
        let depth = (*API.live).depth.is_null() && !(*API.superset).depth.is_null();
        if colors && fragment != 0 {
            if known == 0 || writes >> n != 0 {
                return c"writes past the game's targets".as_ptr();
            }
            if (API.logic)() != 0 {
                return c"uses a logic operation".as_ptr();
            }
        }
        if colors || depth {
            let mut only_extra = *API.superset;
            only_extra.colors[..n].fill(null());
            if !depth {
                only_extra.depth = null();
                only_extra.has_depth = 0;
            }
            if sampled(program, only_extra) {
                return c"reads one of the pass's other targets".as_ptr();
            }
        }
        null()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_scan_has_depth(open: i32, attached: i32, bound: i32) -> i32 {
    unsafe {
        let t = &*API.live;
        if t.depth.is_null() {
            return 0;
        }
        if open != 0 {
            return (attached != 0) as i32;
        }
        if bound == 0 {
            return 0;
        }
        let format = if t.has_depth != 0 && t.depth_view.flags & 4 != 0 {
            t.depth_view.format as i32
        } else {
            (*t.depth).format
        };
        let mut pixel = 0;
        ((API.format)(format, &mut pixel, null_mut()) != 0 && matches!(pixel, 250 | 252 | 260))
            as i32
    }
}

// A pending clear cannot migrate to an alias using a different pixel format.
// Only the first attached sibling is the owner.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_scan_conflict(omit: u8, clears: &[u8; 8]) -> i32 {
    unsafe {
        let n = (*API.live).count.clamp(0, 8) as usize;
        for (i, &clear) in clears[..n].iter().enumerate() {
            if clear == 0 || (omit >> i) & 1 == 0 {
                continue;
            }
            for j in 0..n {
                if (omit >> j) & 1 == 0 && (API.sibling)(API.live, i as i32, j as i32) != 0 {
                    if (API.compatible)(API.live, i as i32, j as i32) == 0 {
                        return 1;
                    }
                    break;
                }
            }
        }
        0
    }
}

// Attachments opened with DontCare must be reloaded if a subsequent draw
// in the same pass uses them. The mask has eight colors plus depth/stencil.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_scan_load(program: Id, mut omit: u32, conservative: i32) -> u32 {
    unsafe {
        if *API.subset != 0 {
            let t = &*API.live;
            let mut active = if t.depth.is_null() { 0 } else { 0x300 };
            for (i, c) in t.colors[..t.count.clamp(0, 8) as usize].iter().enumerate() {
                active |= (!c.is_null() as u32) << i;
            }
            omit &= active;
        }
        if omit == 0
            || conservative != 0
            || program.is_null()
            || (2..5).any(|s| !(API.shader)(program, s).is_null())
        {
            return omit;
        }
        (API.used)((API.shader)(program, 0), (API.shader)(program, 1), omit)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_scan_empty(sc: &[i32; 4], w: *mut usize, h: *mut usize) -> i32 {
    let [x, y, width, height] = sc.map(i64::from);
    let (right, bottom) = (x + width, y + height);
    if x <= 0 && y <= 0 && right > 0 && bottom > 0 {
        return 0;
    }
    unsafe {
        w.write(0);
        h.write(0);
        (API.dimensions)(w, h);
        (right.min(*w as i64) <= x.max(0) || bottom.min(*h as i64) <= y.max(0)) as i32
    }
}
