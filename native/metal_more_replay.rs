// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Finish a Metal draw after PSO selection. The submission thread owns the
//! encoder and its state cache. Driver calls can mutate this state, including
//! the shader write flags, so the bridge borrows the globals via raw pointers.

use crate::metal_library::{Id, objc_msgSend, sel_registerName, send};
use core::{
    ffi::{CStr, c_char},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};
use std::sync::OnceLock;

type Input = *const i32;
type Predicate = unsafe extern "C-unwind" fn() -> i32;
type Encode = unsafe extern "C-unwind" fn(Id);
type Text = *const c_char;

#[repr(C)]
struct Request {
    vertex: Id,
    vs: Id,
    key: Text,
    restart: Id,
    map: *const u8,
    range: [u64; 3],
    pool: u64,
    used: u32,
    bias: u32,
    mask: u32,
    replay: i32,
    split: i32,
    stage: i32,
    checked: u8,
    clamp: u8,
    far: u8,
    bounds: u8,
    discard: u8,
    depth_clamp: u8,
    cull: u8,
    front: u8,
    mode: u8,
    offset: u8,
    depth_test: u8,
    depth_write: u8,
}

#[repr(C)]
struct Slot {
    buffer: Id,
    index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect(usize, usize, usize, usize);

#[repr(C)]
struct Dynamic {
    ok: u32,
    refs: [u32; 2],
    viewport: [f64; 6],
    scissor: Rect,
    cull: i32,
    wind: i32,
    fill: i32,
    clip: i32,
    far: i32,
    origin: i32,
    queue_origin: i32,
    clamp: u8,
    bias: [f32; 3],
    blend: [f32; 4],
    bounds: [f32; 2],
}

#[repr(C)]
struct Raster {
    width: usize,
    height: usize,
    area_width: usize,
    area_height: usize,
    need: u32,
    origin: i32,
    queue_origin: i32,
    far: i32,
    clamp: u8,
    wide: u8,
    discard: u8,
    depth_clamp: u8,
    cull: u8,
    front: u8,
    mode: u8,
    offset: u8,
}

#[repr(C)]
struct Stages {
    program: Id,
    extra: [Id; 3],
}

#[repr(C)]
struct Render {
    pso: *mut Id,
    dss: *mut Id,
    current: *mut Id,
    ds_pass: *mut u64,
    ds_dirty: *mut i32,
    dynamic: *mut Dynamic,
    dirty: *mut u32,
    slice: Input,
    lo: Input,
    layer: Input,
    applied: *mut i32,
    width: *const usize,
    height: *const usize,
    aw: *const usize,
    ah: *const usize,
    origin: Input,
    wide: Input,
    mesh: Input,
    geometry: Input,
    pv: Input,
    pull: Input,
    faces: Input,
    merged: Input,
    vrange: *const Id,
    hybrid: *const AtomicU64,
    counting: Input,
    need: Input,
    attached: Input,
    visibility: *mut i32,
    used: *mut u32,
    slot: *mut i32,
    pass: *mut u64,
    serial: *const u64,
    buffer: *const Id,
    slots: *mut *mut Slot,
    len: *mut i32,
    cap: *mut i32,
    unseen: *mut u64,
    draws: *mut u64,
    barrier: *mut u64,
    fb: *const u64,
    labels: *mut i32,
    key: *mut c_char,
    force: *mut i32,
    writes: *mut u16,
    omit: *const u8,
    depth: *const Id,
    hd: Input,
    hs: Input,
    dx: *mut u32,
    dy: *mut u32,
    sx: *mut u32,
    sy: *mut u32,
    late: Input,
    vdraws: *mut i32,
    geo: *const Id,
    indirect: *const u64,
    indices: *const u64,
    bytes: *const u64,
    args: *const u64,
    count: *const u32,
    base: *const u32,
    diagnostic: unsafe extern "C-unwind" fn(Id, i32, i32),
    state: unsafe extern "C-unwind" fn(i32) -> Id,
    far: unsafe extern "C-unwind" fn(usize, usize, i32, *mut usize, *mut usize),
    replay: Predicate,
    origin_ll: Predicate,
    label: Predicate,
    dump: Predicate,
    stencil: Predicate,
    raster: unsafe extern "C-unwind" fn(Id, *const Raster, *mut Dynamic, Id) -> i32,
    api: Id,
    bind_pull: unsafe extern "C-unwind" fn(Id, Id, Id, Id),
    bind_vertex: unsafe extern "C-unwind" fn(Id, Id, u32, u64, i32, Id, Id, u32) -> i32,
    convert: unsafe extern "C-unwind" fn(Id, Id, i32, Id, Id),
    stages: unsafe extern "C-unwind" fn(Id) -> Stages,
    bind: unsafe extern "C-unwind" fn(
        Id,
        Id,
        *const Stages,
        Id,
        Id,
        Id,
        u8,
        u8,
        *const u8,
        i32,
    ) -> Id,
    log: unsafe extern "C-unwind" fn(Id, Id, Id, i32, Rect, usize, usize),
    note: unsafe extern "C-unwind" fn(Id, usize, Rect, i32),
    merge: Encode,
    end: unsafe extern "C-unwind" fn(),
    task: Encode,
    mesh_draw: Encode,
    pv_draw: Encode,
    line: Encode,
    issue: unsafe extern "C-unwind" fn(Id, usize, i32, Id, Id, Id, u64, u64, u64, i32),
    mark: unsafe extern "C-unwind" fn(Id, Id, i32, u32, usize, i32, Id, Id, Id, u64, u64, u64, Id),
    attachments: unsafe extern "C" fn(Id, u32),
    writes_note: unsafe extern "C" fn(Id),
    order: unsafe extern "C" fn(Id),
}

const _: () = {
    assert!(size_of::<Render>() == 90 * 8 && size_of::<Request>() == 112);
    assert!(size_of::<Slot>() == 16 && size_of::<Stages>() == 32);
    assert!(size_of::<Dynamic>() == 168 && size_of::<Raster>() == 56);
    assert!(core::mem::offset_of!(Dynamic, scissor) == 64);
};

unsafe extern "C" {
    static feo_more_render: Render;
    fn getenv(key: Text) -> *mut c_char;
    fn objc_retain(obj: Id) -> Id;
    fn feo_res_resize(data: Id, size: usize, reason: Text) -> Id;
}
unsafe extern "C-unwind" {
    fn enc_r_pso(encoder: Id, pipeline: Id);
    fn enc_r_dss(encoder: Id, state: Id);
    fn enc_r_visibility(encoder: Id, mode: u64, offset: u64);
    fn enc_r_draw_indirect(encoder: Id, primitive: u64, address: u64);
    fn enc_r_draw_indexed(
        encoder: Id,
        primitive: u64,
        count: u64,
        ty: u64,
        gpu: u64,
        len: u64,
        instances: u64,
        vertex: i64,
        base: u64,
    );
    fn enc_r_draw_indexed_indirect(
        encoder: Id,
        primitive: u64,
        ty: u64,
        gpu: u64,
        len: u64,
        indirect: u64,
    );
    fn fsp_encode(encoder: Id, primitive: u64, draw: Id, indexed: Id);
}

// The optional fragment-key diagnostic accepts up to eight 23-byte prefixes.
// Keep its allocation and parsing out of the normal draw path.
fn depth_overrides() -> &'static [Vec<u8>] {
    static PREFIXES: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    PREFIXES.get_or_init(|| unsafe {
        let raw = getenv(c"DM_NVN_DEPTHOVR".as_ptr());
        if raw.is_null() || *raw == 0 {
            return Vec::new();
        }
        let s = CStr::from_ptr(raw).to_bytes();
        s.strip_suffix(b",")
            .unwrap_or(s)
            .split(|&b| b == b',')
            .take(8)
            .map(|p| p[..p.len().min(23)].to_vec())
            .collect()
    })
}

struct Draw<'a> {
    driver: &'a Render,
    request: &'a Request,
    encoder: Id,
    program: Id,
    array: Id,
    indexed: Id,
}

impl Draw<'_> {
    #[inline]
    unsafe fn pipeline(&self, ps: Id) {
        unsafe {
            let a = self.driver;
            if ps != *a.pso {
                enc_r_pso(self.encoder, ps);
                *a.pso = ps;
            }
            if *a.slice != 0 && *a.applied != *a.layer {
                let mapping = [0u32, (*a.layer).wrapping_sub(*a.lo) as u32];
                send!(self.encoder,c"setVertexAmplificationCount:viewMappings:",usize=>1,*const u32=>mapping.as_ptr();());
                *a.applied = *a.layer;
            }
            let keys = depth_overrides();
            if !keys.is_empty() || *a.ds_dirty != 0 || *a.ds_pass != *a.serial {
                let key = self.request.key;
                let override_depth = !keys.is_empty()
                    && !key.is_null()
                    && keys
                        .iter()
                        .any(|prefix| CStr::from_ptr(key).to_bytes().starts_with(prefix));
                *a.current = (a.state)(override_depth.into());
                *a.ds_pass = *a.serial;
                *a.ds_dirty = 0;
            }
            if *a.current != *a.dss {
                enc_r_dss(self.encoder, *a.current);
                *a.dss = *a.current;
            }
        }
    }

    #[inline]
    unsafe fn dynamic(&self, width: usize, height: usize) -> bool {
        const ALL: u32 = 1023;
        const VIEWPORT: u32 = 2;
        const WIND: u32 = 16;
        const BIAS_CLIP: u32 = 64 | 128;
        const LINE_DIRTY: u32 = 8 | 32 | BIAS_CLIP;
        unsafe {
            let (a, d) = (self.driver, self.request);
            let state = a.dynamic;
            let origin = (a.origin_ll)();
            let mut need = *a.dirty | (!(*state).ok & ALL);
            if d.far as i32 != (*state).far || d.clamp != (*state).clamp {
                need |= BIAS_CLIP;
            }
            if origin != (*state).origin {
                need |= VIEWPORT;
            }
            if *a.origin != (*state).queue_origin {
                need |= WIND;
            }
            if *a.wide != 0 || d.bounds != 0 || (a.replay)() == 0 {
                need = ALL;
            }
            if need == 0 {
                return true;
            }
            let raster = Raster {
                width,
                height,
                area_width: *a.aw,
                area_height: *a.ah,
                need,
                origin,
                queue_origin: *a.origin,
                far: d.far.into(),
                clamp: d.clamp,
                wide: (*a.wide != 0).into(),
                discard: d.discard,
                depth_clamp: d.depth_clamp,
                cull: d.cull,
                front: d.front,
                mode: d.mode,
                offset: d.offset,
            };
            let skip = (a.raster)(self.encoder, &raster, state, a.api);
            if skip != 0 {
                if matches!(skip, 1 | 2) {
                    (a.diagnostic)(self.program, skip, 0);
                }
                return false;
            }
            if *a.wide == 0 && d.bounds == 0 && (a.replay)() != 0 {
                *a.dirty = 0;
            } else if *a.wide != 0 {
                *a.dirty |= LINE_DIRTY;
            }
            true
        }
    }

    #[inline]
    unsafe fn bind(&self, ps: Id) -> Id {
        unsafe {
            let (a, d) = (self.driver, self.request);
            if *a.pull != 0 {
                (a.bind_pull)(self.encoder, d.vertex, self.array, self.indexed);
                let hybrid = *a.geometry == 0 && *a.pv == 0 && *a.wide == 0;
                (*a.hybrid).fetch_add(u64::from(hybrid), Ordering::SeqCst);
            } else if *a.mesh == 0 && *a.pv == 0 {
                let range = *a.vrange;
                let (array, indexed) = if range.is_null() {
                    (self.array, self.indexed)
                } else {
                    (range, ptr::null_mut())
                };
                let bad = (a.bind_vertex)(
                    self.encoder,
                    d.vertex,
                    d.used,
                    d.pool,
                    d.replay,
                    array,
                    indexed,
                    d.bias,
                );
                if bad >= 0 {
                    (a.diagnostic)(self.program, 3, bad);
                    return ptr::null_mut();
                }
                if !d.vs.is_null() {
                    (a.convert)(self.encoder, d.vs, d.discard.into(), array, indexed);
                }
            }
            let stages = (a.stages)(self.program);
            (a.bind)(
                self.encoder,
                self.program,
                &stages,
                self.array,
                self.indexed,
                ps,
                d.checked,
                d.clamp,
                d.map,
                d.stage,
            )
        }
    }

    #[cold]
    unsafe fn visibility(&self) {
        unsafe {
            let a = self.driver;
            if *a.need == 0 {
                let n = *a.unseen;
                *a.unseen = n.wrapping_add(1);
                if n == 0 {
                    (a.diagnostic)(self.program, 7, 0);
                }
                if *a.visibility != 0 {
                    enc_r_visibility(self.encoder, 0, 0);
                    *a.visibility = 0;
                }
                return;
            }
            // The split encoder counts only the last active face.
            if *a.faces != 0 {
                return;
            }
            if *a.attached == 0 {
                (a.diagnostic)(self.program, 5, 0);
                return;
            }
            if *a.slot < 0 || *a.pass != *a.serial {
                if *a.used >= 8192 {
                    (a.diagnostic)(self.program, 6, 0);
                } else {
                    let index = *a.used;
                    *a.used += 1;
                    *a.slot = index as i32;
                    *a.pass = *a.serial;
                    if *a.len == *a.cap {
                        *a.cap = if *a.cap == 0 { 64 } else { *a.cap * 2 };
                        *a.slots = feo_res_resize(
                            (*a.slots).cast(),
                            *a.cap as usize * size_of::<Slot>(),
                            c"the visibility slots".as_ptr(),
                        )
                        .cast();
                    }
                    // The report path releases the retained visibility buffer.
                    (*a.slots).add(*a.len as usize).write(Slot {
                        buffer: objc_retain(*a.buffer),
                        index,
                    });
                    *a.len += 1;
                }
            }
            if *a.slot >= 0 && *a.visibility != *a.slot + 1 {
                enc_r_visibility(self.encoder, 2, *a.slot as u64 * 8);
                *a.visibility = *a.slot + 1;
            }
        }
    }

    #[inline]
    unsafe fn attachments(&self, prim: i32, width: usize, height: usize) {
        unsafe {
            let (a, d) = (self.driver, self.request);
            (a.attachments)(self.program, d.mask);
            *a.writes |= ((d.mask as u8 & !*a.omit) as u16) << 2;
            if d.discard != 0 || (*a.depth).is_null() {
                return;
            }
            let depth = *a.hd != 0 && d.depth_test != 0 && d.depth_write != 0;
            let stencil = *a.hs != 0 && (a.stencil)() != 0;
            if !depth && !stencil {
                return;
            }
            *a.writes |= u16::from(depth) | (u16::from(stencil) << 1);
            let mut x = 0;
            let mut y = 0;
            let viewport = d.mode == 2 && *a.wide == 0 && matches!(prim, 4..=8);
            (a.far)(width, height, viewport.into(), &mut x, &mut y);
            if depth {
                *a.dx = (*a.dx).max(x as u32);
                *a.dy = (*a.dy).max(y as u32);
            }
            if stencil {
                *a.sx = (*a.sx).max(x as u32);
                *a.sy = (*a.sy).max(y as u32);
            }
        }
    }

    #[inline]
    unsafe fn issue(&self, prim: i32, mp: usize, ps: Id) {
        unsafe {
            let (a, d, en) = (self.driver, self.request, self.encoder);
            if *a.faces != 0 {
                fsp_encode(en, mp as u64, self.array, self.indexed);
                if *a.merged != 0 {
                    (a.merge)(en);
                }
                (a.end)();
            } else if *a.mesh != 0 {
                (a.task)(en);
            } else if *a.geometry != 0 {
                (a.mesh_draw)(en);
            } else if *a.pv != 0 {
                (a.pv_draw)(en);
            } else if *a.wide != 0 {
                (a.line)(en);
            } else if !(*a.geo).is_null() {
                if *a.indirect != 0 {
                    enc_r_draw_indirect(en, mp as u64, *a.indirect);
                } else if *a.count != 0 {
                    enc_r_draw_indexed(
                        en,
                        mp as u64,
                        (*a.count).into(),
                        1,
                        *a.indices,
                        *a.bytes,
                        1,
                        0,
                        (*a.base).into(),
                    );
                } else {
                    enc_r_draw_indexed_indirect(en, mp as u64, 1, *a.indices, *a.bytes, *a.args);
                }
            } else {
                let [out, gpu, bytes] = d.range;
                (a.issue)(
                    en,
                    mp,
                    prim,
                    self.array,
                    self.indexed,
                    d.restart,
                    out,
                    gpu,
                    bytes,
                    (d.split == 0).into(),
                );
                // Split draws must not chain across marks.
                if d.split != 0 {
                    (a.mark)(
                        en,
                        self.program,
                        *a.pull,
                        d.bias,
                        mp,
                        prim,
                        self.array,
                        self.indexed,
                        d.restart,
                        out,
                        gpu,
                        bytes,
                        ps,
                    );
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_more_draw(
    request: *const Request,
    encoder: Id,
    program: Id,
    pipeline: Id,
    array: Id,
    indexed: Id,
    writes: *const i8,
) {
    unsafe {
        let (a, d) = (&feo_more_render, &*request);
        let draw = Draw {
            driver: a,
            request: d,
            encoder,
            program,
            array,
            indexed,
        };
        draw.pipeline(pipeline);
        let (width, height) = (*a.width, *a.height);
        if !draw.dynamic(width, height) {
            return;
        }
        let ps = draw.bind(pipeline);
        if ps.is_null() {
            return;
        }
        let prim = if !array.is_null() { array } else { indexed }
            .cast::<i32>()
            .read();
        let mp = if *a.wide != 0 {
            3
        } else {
            match prim {
                0 => 0,
                1 => 1,
                3 => 2,
                4 | 6..=8 => 3,
                5 => 4,
                _ => {
                    (a.diagnostic)(program, 4, prim);
                    return;
                }
            }
        };
        if *a.counting != 0 {
            draw.visibility();
        }
        *a.draws = (*a.draws).wrapping_add(1);
        *a.barrier = *a.fb;
        if (a.label)() != 0 {
            let n = *a.labels;
            *a.labels = n.wrapping_add(1);
            if n == 0 && !d.key.is_null() {
                ptr::copy_nonoverlapping(d.key, a.key, 8);
                *a.key.add(8) = 0;
            }
        }
        if (a.dump)() != 0 {
            (a.log)(
                program,
                array,
                indexed,
                prim,
                (*a.dynamic).scissor,
                width,
                height,
            );
        }
        *a.force = 0;
        draw.attachments(prim, width, height);
        (a.note)(program, mp, (*a.dynamic).scissor, *a.mesh);
        if *writes != 1 {
            (a.writes_note)(program);
        }
        if *a.late == 0 {
            (a.order)(program);
        }
        *a.vdraws |= if *a.mesh != 0 || *a.geometry != 0 || *a.pv != 0 {
            2
        } else {
            1
        };
        draw.issue(prim, mp, ps);
    }
}
