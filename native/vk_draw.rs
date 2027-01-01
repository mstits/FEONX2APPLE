// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan draw replay on arm64 Metal. The submission lock serializes all
//! accesses to rs_t, the pipeline caches and the shared capture buffer.
//! Encoder and state objects are borrowed only until a transition. The host
//! bridge owns every strong assignment, including encoder replacement.
use std::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of, size_of},
    ptr::{self, null, null_mut},
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering::Relaxed},
};

type Id = *mut c_void;
type Data = *const c_void;
type Stencil = [u32; 7];
type Rect = [u32; 4];
type Key = [u8; 16];

const VERT: i32 = 0;
const FRAG: i32 = 1;
const TESS_VERT: i32 = 3;
const TESS_CTRL: i32 = 4;
const TESS_EVAL: i32 = 5;
const GEOM: i32 = 6;
const CULL: u32 = 1;
const WIND: u32 = 1 << 1;
const PRIM: u32 = 1 << 2;
const VP_COUNT: u32 = 1 << 3;
const SC_COUNT: u32 = 1 << 4;
const STRIDE: u32 = 1 << 5;
const DTEST: u32 = 1 << 6;
const DWRITE: u32 = 1 << 7;
const DCMP: u32 = 1 << 8;
const DB_ENABLE: u32 = 1 << 9;
const STEST: u32 = 1 << 10;
const SOP: u32 = 1 << 11;
const DSS_MASK: u32 = DTEST | DWRITE | DCMP | STEST | SOP;
const VP_MAX: usize = 16;

#[repr(C)]
#[derive(Clone, Copy)]
struct Viewport([f64; 6]);
#[repr(C)]
#[derive(Clone, Copy)]
struct Scissor([usize; 4]);
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Size(pub(crate) usize, pub(crate) usize, pub(crate) usize);
#[repr(C)]
struct Region(Size, Size);
#[repr(C)]
pub(crate) struct Buffer {
    pub(crate) size: u64,
    pub(crate) usage: u32,
    pub(crate) memory: Id,
    pub(crate) offset: usize,
}
#[repr(C)]
struct TessLayout {
    stride: u32,
    signature: [u8; 17],
}
#[repr(C)]
struct Geometry {
    stride: u32,
    position: u32,
    locations: [u32; 32],
}
#[repr(C)]
pub(crate) struct Shader {
    metadata: MaybeUninit<[u64; 15]>,
    domain: u32,
    points: u32,
    partition: u32,
    winding: u32,
    input: TessLayout,
    control: TessLayout,
    patch: TessLayout,
    geom_in: u8,
    geom_out: u8,
    invocations: u8,
    max_vertices: u16,
    max_prims: u16,
    geometry: Geometry,
}

#[repr(C)]
pub(crate) struct Pipe {
    pso: Id,
    pub(crate) dss: Id,
    vs: *const Shader,
    fs: *const Shader,
    vb_mask: u32,
    slots: [u8; 14],
    strides: [u32; 14],
    pub(crate) cpso: Id,
    pub(crate) cs: *const Shader,
    pub(crate) workgroup: Size,
    capture: [Id; 3],
    control: Id,
    tc: *const Shader,
    te: *const Shader,
    gs: *const Shader,
    pub(crate) input_points: u32,
    pub(crate) geom: u8,
    layout: MaybeUninit<[u64; 17]>,
    prim: usize,
    cull: usize,
    cull_both: i32,
    wind: usize,
    fill: usize,
    clip: usize,
    fan: i32,
    restart: i32,
    bias: i32,
    dyn_bias: i32,
    dyn_blend: i32,
    constant: f32,
    slope: f32,
    clamp: f32,
    blend: [f32; 4],
    refs: [u32; 2],
    db_ok: i32,
    db_enabled: i32,
    dyn_db: i32,
    db_kind: i32,
    bounds: [f32; 2],
    stores: i32,
    pub(crate) keys: [c_char; 64],
    pub(crate) told: i32,
    view_count: u32,
    eds: u32,
    vp0: Viewport,
    vp: *const Viewport,
    sc0: Rect,
    sc: *const Rect,
    argument_buffers: MaybeUninit<[[u8; 104]; 14]>,
    counts: [i32; 7],
    logic: u32,
    has_depth: i32,
    has_stencil: i32,
    dtest: i32,
    dwrite: i32,
    dcmp: usize,
    dyn_sref: i32,
    dyn_smask: i32,
    stencil: i32,
    faces: [Stencil; 2],
    dss_dyn: Id,
}

#[repr(C)]
pub(crate) struct Replay {
    pub(crate) cb: Id,
    pub(crate) re: Id,
    pub(crate) be: Id,
    pub(crate) ce: Id,
    pub(crate) command: Id,
    pub(crate) command_end: Id,
    pub(crate) fan_out: Id,
    pub(crate) fan_jobs: Id,
    pub(crate) fan_counts: [u32; 3],
    fan_from: Id,
    fan_to: Id,
    pub(crate) pipe: *mut Pipe,
    pub(crate) applied: *mut Pipe,
    pub(crate) compute: *mut Pipe,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) layers: u32,
    pub(crate) cur_dss: Id,
    sets: MaybeUninit<[[u8; 80]; 16]>,
    vb: [*const Buffer; 14],
    offsets: [usize; 14],
    strides: [usize; 14],
    stride_mask: u32,
    pub(crate) ib: *const Buffer,
    pub(crate) ib_offset: usize,
    pub(crate) index_type: usize,
    pub(crate) index_size: u32,
    vp: [[f32; 6]; VP_MAX],
    sc: [Rect; VP_MAX],
    have_vp: u32,
    have_sc: u32,
    vp_n: u32,
    sc_n: u32,
    pub(crate) vp_dirty: i32,
    pub(crate) sc_dirty: i32,
    push: MaybeUninit<[[u8; 256]; 7]>,
    pub(crate) query: Id,
    pub(crate) rpd: Id,
    pub(crate) formats: [Id; 8],
    pub(crate) stores: [usize; 10],
    pub(crate) cut: i32,
    pub(crate) area: Rect,
    pub(crate) resolves: [Id; 8],
    pub(crate) held: i32,
    pub(crate) joined: i32,
    pub(crate) join_check: i32,
    pub(crate) stored: i32,
    roots: [Id; 10],
    root_count: u32,
    pub(crate) active_query: Id,
    pub(crate) query_first: u32,
    sdyn: [[u32; 2]; 3],
    sdyn_set: [i32; 3],
    s_dirty: i32,
    blend: [f32; 4],
    bias: [f32; 3],
    db: [f32; 2],
    db_cur: [f32; 2],
    have_blend: i32,
    have_bias: i32,
    have_db: i32,
    pub(crate) db_live: i32,
    d_dirty: i32,
    cull: u32,
    wind: usize,
    dyn_prim: usize,
    dyn_fan: i32,
    dtest: i32,
    dwrite: i32,
    db_enabled: i32,
    stest: i32,
    dcmp: usize,
    sop: [Stencil; 2],
    have_cull: i32,
    have_wind: i32,
    have_prim: i32,
    have_dtest: i32,
    have_dwrite: i32,
    have_dcmp: i32,
    have_db_enable: i32,
    have_stest: i32,
    have_sop: [i32; 2],
    eds_dirty: i32,
    pub(crate) enc_id: u64,
    pub(crate) vb_dirty: u32,
    pub(crate) res_dirty: u32,
    pub(crate) pc_dirty: u32,
    pub(crate) enc_cull: i32,
    pub(crate) enc_wind: i32,
    pub(crate) enc_fill: i32,
    pub(crate) enc_clip: i32,
}

const _: () = {
    assert!(size_of::<Replay>() == 4920 && offset_of!(Replay, pipe) == 96);
    assert!(offset_of!(Replay, vb) == 1424 && offset_of!(Replay, ib) == 1768);
    assert!(offset_of!(Replay, vp) == 1796 && offset_of!(Replay, vp_dirty) == 2452);
    assert!(offset_of!(Replay, rpd) == 4264 && offset_of!(Replay, joined) == 4508);
    assert!(offset_of!(Replay, sdyn) == 4620 && offset_of!(Replay, cull) == 4724);
    assert!(offset_of!(Replay, sop) == 4776 && offset_of!(Replay, vb_dirty) == 4888);
    assert!(size_of::<Pipe>() == 2232 && offset_of!(Pipe, capture) == 152);
    assert!(offset_of!(Pipe, input_points) == 208 && offset_of!(Pipe, layout) == 216);
    assert!(offset_of!(Pipe, prim) == 352 && offset_of!(Pipe, eds) == 556);
    assert!(offset_of!(Pipe, vp0) == 560 && offset_of!(Pipe, faces) == 2164);
    assert!(size_of::<Shader>() == 352 && offset_of!(Shader, domain) == 120);
    assert!(offset_of!(Shader, geometry) == 216 && size_of::<Buffer>() == 32);
    assert!(size_of::<Viewport>() == 48 && size_of::<Scissor>() == 32);
    assert!(size_of::<Region>() == 48 && size_of::<Size>() == 24);
};

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn mtl_depth_bounds_hw() -> i32;
    fn feo_vk_viewports() -> u32;
    fn feo_vk_mem_buf(memory: Id) -> Id;
    fn feo_vk_pass_pipe_stores(p: Id) -> i32;
    fn feo_vk_draw_count(skipped: i32);
}

unsafe extern "C-unwind" {
    fn feo_vk_pass_samples_target(s: Id, p: Id) -> i32;
    fn feo_vk_bind_res(s: Id, p: Id, shader: Data, stage: i32);
    fn feo_vk_bind_args(s: Id, p: Id, shader: Data, stage: i32) -> i32;
    fn feo_vk_bind_push(s: Id, p: Id, shader: Data, stage: i32);
    fn feo_vk_draw_resume(s: *mut Replay, split: i32);
    fn feo_vk_draw_dss(s: *mut Replay, key: *const Key);
    fn feo_vk_draw_capture(s: *mut Replay);
    fn feo_vk_draw_end_compute(s: *mut Replay);
    fn feo_vk_draw_limit() -> usize;
    fn feo_vk_draw_scratch(bytes: usize) -> Id;
}

// Metal borrows all arguments synchronously. Each call site supplies the SDK
// signature, including struct-by-value and float arguments on Apple silicon.
// Selectors are process-wide and immutable. Avoid repeated name registration.
macro_rules! send {
    ($encoder:expr, $name:literal $(, $ty:ty => $value:expr)* ; $ret:ty) => {{
        static SELECTOR: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
        let mut sel = SELECTOR.load(Relaxed);
        if sel.is_null() {
            sel = sel_registerName($name.as_ptr());
            SELECTOR.store(sel, Relaxed);
        }
        let call: unsafe extern "C-unwind" fn(Id, Id $(, $ty)*) -> $ret =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        call($encoder, sel $(, $value)*)
    }};
}
macro_rules! warn_once {
    ($format:literal $(, $value:expr)*) => {{
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Relaxed) {
            dm_log($format.as_ptr() $(, $value)*);
        }
    }};
}

fn scissor([x, y, width, height]: Rect, w: u32, h: u32) -> Scissor {
    fn axis(offset: u32, extent: u32, limit: u32) -> (usize, usize) {
        let origin = i64::from(offset as i32);
        let end = (origin + i64::from(extent)).clamp(0, i64::from(limit));
        let begin = origin.clamp(0, end);
        (begin as usize, (end - begin) as usize)
    }
    let (x, width) = axis(x, width, w);
    let (y, height) = axis(y, height, h);
    Scissor([x, y, width, height])
}

fn primitive(s: &Replay, p: &Pipe) -> (usize, i32) {
    if p.eds & PRIM != 0 && s.have_prim != 0 {
        (s.dyn_prim, s.dyn_fan)
    } else {
        (p.prim, p.fan)
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_draw_prim(s: &Replay, fan: *mut i32) -> usize {
    unsafe {
        let (prim, value) = primitive(s, &*s.pipe);
        fan.write(value);
        prim
    }
}

// Keep large temporary arrays off the common path where state is unchanged.
// Counts are validated when building a pipeline or recording a command.
#[inline(never)]
unsafe fn apply_views(s: &mut Replay, p: &Pipe) {
    unsafe {
        let max = feo_vk_viewports();
        let count = |flag, n: u32| {
            if p.eds & flag != 0 && n != 0 {
                n.min(max) as usize
            } else {
                p.view_count as usize
            }
        };
        if s.vp_dirty != 0 {
            let n = count(VP_COUNT, s.vp_n);
            let mut views = [const { MaybeUninit::<Viewport>::uninit() }; VP_MAX];
            let ptr = if !p.vp.is_null() {
                p.vp
            } else {
                let full = Viewport([0., 0., f64::from(s.width), f64::from(s.height), 0., 1.]);
                for (i, view) in views[..n].iter_mut().enumerate() {
                    view.write(if s.have_vp & (1 << i) != 0 {
                        Viewport(s.vp[i].map(f64::from))
                    } else {
                        full
                    });
                }
                views.as_ptr().cast()
            };
            if n == 1 {
                send!(s.re, c"setViewport:", Viewport => *ptr; ());
            } else {
                send!(s.re, c"setViewports:count:", *const Viewport => ptr, usize => n; ());
            }
            s.vp_dirty = 0;
        }
        if s.sc_dirty != 0 {
            let n = count(SC_COUNT, s.sc_n);
            let mut rects = [const { MaybeUninit::<Scissor>::uninit() }; VP_MAX];
            for (i, rect) in rects[..n].iter_mut().enumerate() {
                let input = if !p.sc.is_null() {
                    *p.sc.add(i)
                } else if s.have_sc & (1 << i) != 0 {
                    s.sc[i]
                } else {
                    [0, 0, s.width, s.height]
                };
                rect.write(scissor(input, s.width, s.height));
            }
            if n == 1 {
                send!(s.re, c"setScissorRect:", Scissor => rects[0].assume_init(); ());
            } else {
                send!(s.re, c"setScissorRects:count:", *const Scissor => rects.as_ptr().cast(), usize => n; ());
            }
            s.sc_dirty = 0;
        }
    }
}

// Match nvn_dbnd.h, including NaNs, empty intervals and normalization of -0.
fn depth_bounds(s: &Replay, p: &Pipe) -> (i32, [f32; 2]) {
    let enabled = if p.eds & DB_ENABLE != 0 {
        s.have_db_enable != 0 && s.db_enabled != 0
    } else {
        p.db_enabled != 0
    };
    let off = (0, [0., 1.]);
    if !enabled || p.db_ok == 0 {
        return off;
    }
    if p.dyn_db == 0 {
        return (p.db_kind, p.bounds);
    }
    if s.have_db == 0 {
        return off;
    }
    let [lo, hi] = s.db;
    if lo <= hi && lo <= 1. && hi >= 0. {
        let range = [
            if lo > 0. { lo } else { 0. },
            if hi > 0. { hi.min(1.) } else { 0. },
        ];
        (i32::from(range != off.1), range)
    } else {
        (2, off.1)
    }
}

fn depth_stencil(s: &Replay, p: &Pipe) -> Key {
    let mut key = [0; 16];
    let dynamic = |bit, available| p.eds & bit != 0 && available != 0;
    let test = if dynamic(DTEST, s.have_dtest) {
        s.dtest
    } else {
        p.dtest
    };
    if p.has_depth != 0 && test != 0 {
        let write = if dynamic(DWRITE, s.have_dwrite) {
            s.dwrite
        } else {
            p.dwrite
        };
        let cmp = if dynamic(DCMP, s.have_dcmp) {
            s.dcmp
        } else {
            p.dcmp
        };
        key[..3].copy_from_slice(&[1, u8::from(write != 0), cmp as u8]);
    }
    let stencil = if dynamic(STEST, s.have_stest) {
        s.stest
    } else {
        p.stencil
    };
    if p.has_stencil != 0 && stencil != 0 {
        key[3] = 1;
        for (i, dst) in key[4..].as_chunks_mut::<6>().0.iter_mut().enumerate() {
            let face = &p.faces[i];
            let ops = if dynamic(SOP, s.have_sop[i]) {
                &s.sop[i]
            } else {
                face
            };
            for (d, &v) in dst[..4].iter_mut().zip(ops) {
                *d = v as u8;
            }
            for mask in 0..2 {
                let value = if p.dyn_smask & (1 << mask) != 0 && s.sdyn_set[mask] != 0 {
                    s.sdyn[mask][i]
                } else {
                    face[4 + mask]
                };
                dst[4 + mask] = value as u8;
            }
        }
    }
    key
}

unsafe fn blend(re: Id, [r, g, b, a]: [f32; 4]) {
    unsafe {
        send!(re, c"setBlendColorRed:green:blue:alpha:", f32 => r, f32 => g, f32 => b, f32 => a; ());
    }
}
unsafe fn bias(re: Id, [constant, clamp, slope]: [f32; 3]) {
    unsafe {
        send!(re, c"setDepthBias:slopeScale:clamp:", f32 => constant, f32 => slope, f32 => clamp; ());
    }
}
unsafe fn stencil_ref(re: Id, [front, back]: [u32; 2]) {
    unsafe {
        send!(re, c"setStencilFrontReferenceValue:backReferenceValue:", u32 => front, u32 => back; ());
    }
}

unsafe fn apply_pipeline(s: &mut Replay, p: &Pipe) {
    unsafe {
        let re = s.re;
        send!(re, c"setRenderPipelineState:", Id => p.pso; ());
        if p.dyn_smask == 0 && p.eds & DSS_MASK == 0 {
            feo_vk_draw_dss(s, null());
        }
        if s.enc_fill != p.fill as i32 {
            send!(re, c"setTriangleFillMode:", usize => p.fill; ());
            s.enc_fill = p.fill as i32;
        }
        if s.enc_clip != p.clip as i32 {
            send!(re, c"setDepthClipMode:", usize => p.clip; ());
            s.enc_clip = p.clip as i32;
        }
        bias(
            re,
            if p.bias != 0 {
                [p.constant, p.clamp, p.slope]
            } else {
                [0.; 3]
            },
        );
        blend(re, p.blend);
        s.d_dirty = 1;
        s.s_dirty = 1;
        s.eds_dirty = 1;
        if p.dyn_sref == 0 {
            stencil_ref(re, p.refs);
        }
        let old = s.applied.as_ref();
        if let Some(o) = old.filter(|o| {
            o.view_count == p.view_count && (o.eds ^ p.eds) & (VP_COUNT | SC_COUNT) == 0
        }) {
            // Viewport equality is bitwise, including signed zero and NaN payloads.
            if o.vp != p.vp
                && (o.vp.is_null()
                    || p.vp.is_null()
                    || std::slice::from_raw_parts(o.vp.cast::<u64>(), p.view_count as usize * 6)
                        != std::slice::from_raw_parts(
                            p.vp.cast::<u64>(),
                            p.view_count as usize * 6,
                        ))
            {
                s.vp_dirty = 1;
            }
            if !o.sc.is_null() || !p.sc.is_null() {
                s.sc_dirty = 1;
            }
        } else {
            s.vp_dirty = 1;
            s.sc_dirty = 1;
        }
        s.res_dirty = u32::MAX;
        s.pc_dirty = u32::MAX;
        if old.is_none_or(|o| {
            o.vb_mask != p.vb_mask
                || (o.eds ^ p.eds) & STRIDE != 0
                || o.slots != p.slots
                || (p.eds & STRIDE != 0 && o.strides != p.strides)
        }) {
            s.vb_dirty = 0x3fff;
        }
    }
}

unsafe fn dynamic_state(s: &mut Replay, p: &Pipe, db: (i32, [f32; 2])) {
    unsafe {
        let re = s.re;
        if s.eds_dirty != 0 {
            let cull = if p.eds & CULL != 0 && s.have_cull != 0 {
                match s.cull {
                    1 | 2 => s.cull as usize,
                    _ => 0,
                }
            } else {
                p.cull
            };
            let wind = if p.eds & WIND != 0 && s.have_wind != 0 {
                s.wind
            } else {
                p.wind
            };
            if s.enc_cull != cull as i32 {
                send!(re, c"setCullMode:", usize => cull; ());
                s.enc_cull = cull as i32;
            }
            if s.enc_wind != wind as i32 {
                send!(re, c"setFrontFacingWinding:", usize => wind; ());
                s.enc_wind = wind as i32;
            }
            s.eds_dirty = 0;
        }
        if s.d_dirty != 0 {
            if p.dyn_blend != 0 && s.have_blend != 0 {
                blend(re, s.blend);
            }
            if p.dyn_bias != 0 && p.bias != 0 && s.have_bias != 0 {
                bias(re, s.bias);
            }
            s.d_dirty = 0;
        }
        if db.0 == 1 && mtl_depth_bounds_hw() != 0 {
            if s.db_live == 0 || db.1 != s.db_cur {
                send!(re, c"setDepthTestMinBound:maxBound:", f32 => db.1[0], f32 => db.1[1]; ());
                s.db_cur = db.1;
                s.db_live = 1;
            }
        } else if s.db_live != 0 {
            send!(re, c"setDepthTestMinBound:maxBound:", f32 => 0., f32 => 1.; ());
            s.db_live = 0;
        }
        if s.s_dirty != 0 {
            if p.dyn_sref != 0 {
                stencil_ref(
                    re,
                    if s.sdyn_set[2] != 0 {
                        s.sdyn[2]
                    } else {
                        p.refs
                    },
                );
            }
            if p.dyn_smask != 0 || p.eds & DSS_MASK != 0 {
                let key = depth_stencil(s, p);
                feo_vk_draw_dss(s, &key);
            }
            s.s_dirty = 0;
        }
        if s.vp_dirty != 0 || s.sc_dirty != 0 {
            apply_views(s, p);
        }
    }
}

unsafe fn bind_vertices<const CAPTURE: bool>(s: &Replay, p: &Pipe, mut mask: u32) -> bool {
    unsafe {
        while mask != 0 {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let Some(b) = s.vb[i].as_ref().filter(|b| !b.memory.is_null()) else {
                warn_once!(c"[dm] [vk] [RED] vertex buffer %u not bound", i as u32);
                return false;
            };
            let buffer = feo_vk_mem_buf(b.memory);
            let offset = b.offset.wrapping_add(s.offsets[i]);
            let slot = p.slots[i] as usize;
            if p.eds & STRIDE != 0 {
                let stride = if s.stride_mask & (1 << i) != 0 {
                    s.strides[i]
                } else {
                    p.strides[i] as usize
                };
                if CAPTURE {
                    send!(s.ce, c"setBuffer:offset:attributeStride:atIndex:", Id => buffer, usize => offset, usize => stride, usize => slot; ());
                } else {
                    send!(s.re, c"setVertexBuffer:offset:attributeStride:atIndex:", Id => buffer, usize => offset, usize => stride, usize => slot; ());
                }
            } else if CAPTURE {
                send!(s.ce, c"setBuffer:offset:atIndex:", Id => buffer, usize => offset, usize => slot; ());
            } else {
                send!(s.re, c"setVertexBuffer:offset:atIndex:", Id => buffer, usize => offset, usize => slot; ());
            }
        }
    }
    true
}

unsafe fn report_logic(op: u32) {
    static DRAWS: AtomicU64 = AtomicU64::new(0);
    let previous = DRAWS.fetch_add(1, Relaxed);
    if previous == 0 {
        unsafe {
            dm_log(c"[dm] [vk] [RED] logic op %d not implemented: the pipeline draws with its shader's colour".as_ptr(), op as i32)
        };
    }
    let n = previous.wrapping_add(1);
    if n.is_multiple_of(1000) {
        unsafe { dm_log(c"[dm] [vk] logic op draws so far: %llu".as_ptr(), n) };
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C-unwind" fn feo_vk_pre_draw(s: &mut Replay) -> i32 {
    unsafe {
        if s.re.is_null() && s.cut != 0 {
            feo_vk_draw_resume(s, 0);
        }
        if s.re.is_null() {
            warn_once!(c"[dm] [vk] [RED] draw outside a render pass");
            return 0;
        }
        let pipe = s.pipe;
        if pipe.is_null() {
            return 0;
        }
        if (*pipe).pso.is_null() {
            feo_vk_draw_count(1);
            if (*pipe).told == 0 {
                (*pipe).told = 1;
                let keys = &(*pipe).keys;
                let name = if keys[0] != 0 {
                    keys.as_ptr()
                } else {
                    c"(none)".as_ptr()
                };
                dm_log(
                    c"[dm] [vk] [RED] draws skipped: the pipeline of shaders %s was not built"
                        .as_ptr(),
                    name,
                );
            }
            return 0;
        }
        let p = &*pipe;
        if p.logic != 0 {
            report_logic(p.logic);
        }
        let both = if p.eds & CULL != 0 && s.have_cull != 0 {
            s.cull == 3
        } else {
            p.cull_both != 0
        };
        let (stage, shader, triangles) = if p.geom != 0 {
            (GEOM, p.gs, (*p.gs).geom_out == 3)
        } else {
            let triangles = matches!(primitive(s, p).0, 3 | 4);
            if p.input_points != 0 {
                (TESS_EVAL, p.te, triangles)
            } else {
                (VERT, p.vs, triangles)
            }
        };
        if both && triangles {
            return 0;
        }
        let bounds = depth_bounds(s, p);
        if bounds.0 == 2 && mtl_depth_bounds_hw() != 0 {
            return 0;
        }
        let stages = [(stage, shader.cast()), (FRAG, p.fs.cast())];
        let active = (1 << stage) | (1 << FRAG);
        // A joined pass must split before a target read or shader write.
        if s.joined != 0 && (s.join_check != 0 || s.applied != pipe || s.res_dirty & active != 0) {
            s.join_check = 0;
            if feo_vk_pass_pipe_stores(pipe.cast()) != 0
                || feo_vk_pass_samples_target(ptr::from_mut(s).cast(), pipe.cast()) != 0
            {
                feo_vk_draw_resume(s, 1);
                if s.re.is_null() {
                    return 0;
                }
            }
        }
        if s.applied != pipe {
            apply_pipeline(s, &*pipe);
            s.stored |= feo_vk_pass_pipe_stores(pipe.cast());
            s.applied = pipe;
        }
        dynamic_state(s, &*pipe, bounds);
        // Argument encoding may modify the pipeline. Keep no borrowed pipeline
        // reference live across these callbacks.
        if (s.res_dirty | s.pc_dirty) & active != 0 {
            for (st, si) in stages {
                if s.res_dirty & (1 << st) != 0 {
                    feo_vk_bind_res(ptr::from_mut(s).cast(), pipe.cast(), si, st);
                    if feo_vk_bind_args(ptr::from_mut(s).cast(), pipe.cast(), si, st) == 0 {
                        return 0;
                    }
                    s.res_dirty &= !(1 << st);
                }
            }
            for (st, si) in stages {
                if s.pc_dirty & (1 << st) != 0 {
                    feo_vk_bind_push(ptr::from_mut(s).cast(), pipe.cast(), si, st);
                    s.pc_dirty &= !(1 << st);
                }
            }
        }
        if stage == VERT {
            let need = (*pipe).vb_mask & s.vb_dirty;
            if need != 0 {
                if !bind_vertices::<false>(s, &*pipe, need) {
                    return 0;
                }
                s.vb_dirty &= !need;
            }
        }
        1
    }
}

#[derive(Clone, Copy)]
struct Draw {
    count: u32,
    instances: u32,
    first: u32,
    base: i32,
    first_instance: u32,
    indexed: bool,
}

impl Draw {
    unsafe fn supported(self, s: &Replay) -> bool {
        !s.rpd.is_null()
            && (!self.indexed
                || (matches!(s.index_size, 2 | 4)
                    && unsafe { s.ib.as_ref().is_some_and(|b| !b.memory.is_null()) }))
    }
}

unsafe fn capture_bind(s: &mut Replay, shader: *const Shader, stage: i32) -> bool {
    unsafe {
        let p = s.pipe.cast();
        feo_vk_bind_res(ptr::from_mut(s).cast(), p, shader.cast(), stage);
        feo_vk_bind_push(ptr::from_mut(s).cast(), p, shader.cast(), stage);
        if feo_vk_bind_args(ptr::from_mut(s).cast(), p, shader.cast(), stage) == 0 {
            feo_vk_draw_end_compute(s);
            return false;
        }
    }
    true
}

unsafe fn compute_buffer(encoder: Id, buffer: Id, offset: usize, slot: usize) {
    unsafe {
        send!(encoder, c"setBuffer:offset:atIndex:", Id => buffer, usize => offset, usize => slot; ());
    }
}

// Both tessellation and mesh shaders consume a captured vertex stream.
// Validate every input before cutting the render encoder.
unsafe fn capture_vertices(s: &mut Replay, draw: Draw, scratch: Id) -> bool {
    unsafe {
        let p = s.pipe;
        let mask = (*p).vb_mask;
        let mut remaining = mask;
        while remaining != 0 {
            let i = remaining.trailing_zeros() as usize;
            remaining &= remaining - 1;
            if s.vb[i].as_ref().is_none_or(|b| b.memory.is_null()) {
                warn_once!(
                    c"[dm] [vk] [RED] vertex capture buffer %u not bound",
                    i as u32
                );
                return false;
            }
        }
        feo_vk_draw_capture(s);
        let ce = s.ce;
        if ce.is_null() {
            warn_once!(c"[dm] [vk] [RED] cannot create vertex capture compute encoder");
            return false;
        }
        let variant = if draw.indexed {
            s.index_size as usize / 2
        } else {
            0
        };
        let pipeline = (*p).capture[variant];
        send!(ce, c"setComputePipelineState:", Id => pipeline; ());
        if !capture_bind(s, (*p).vs, TESS_VERT) {
            return false;
        }
        compute_buffer(ce, scratch, 0, 28);
        if !bind_vertices::<true>(s, &*p, mask) {
            feo_vk_draw_end_compute(s);
            return false;
        }
        let origin = if draw.indexed {
            let ib = &*s.ib;
            let offset = ib
                .offset
                .wrapping_add(s.ib_offset)
                .wrapping_add(draw.first as usize * s.index_size as usize);
            compute_buffer(ce, feo_vk_mem_buf(ib.memory), offset, 30);
            draw.base as usize
        } else {
            draw.first as usize
        };
        let grid = Size(draw.count as usize, draw.instances as usize, 1);
        let region = Region(Size(origin, draw.first_instance as usize, 0), grid);
        send!(ce, c"setStageInRegion:", Region => region; ());
        let width = send!(pipeline, c"threadExecutionWidth"; usize);
        send!(ce, c"dispatchThreads:threadsPerThreadgroup:", Size => grid, Size => Size(width, 1, 1); ());
        true
    }
}

fn aligned(bytes: usize) -> usize {
    bytes.wrapping_add(255) & !255
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C-unwind" fn feo_vk_tess_draw(
    s: &mut Replay,
    count: u32,
    instances: u32,
    first: u32,
    base: i32,
    first_instance: u32,
    indexed: i32,
) {
    unsafe {
        let p = s.pipe;
        if count == 0 || instances == 0 || (*p).pso.is_null() {
            return;
        }
        let mut draw = Draw {
            count,
            instances,
            first,
            base,
            first_instance,
            indexed: indexed != 0,
        };
        if !draw.supported(s) {
            warn_once!(
                c"[dm] [vk] [RED] tessellation draw has no render pass or supported index buffer"
            );
            return;
        }
        let points = (*p).input_points;
        let per_instance = count / points;
        if per_instance == 0 {
            return;
        }
        // Drop incomplete trailing patches separately for each instance.
        draw.count = per_instance * points;
        let patches = per_instance as usize * instances as usize;
        if patches > (u32::MAX / 32) as usize {
            warn_once!(c"[dm] [vk] [RED] tessellation patch count exceeds supported draw size");
            return;
        }
        let tc = &*(*p).tc;
        let output = tc.points as usize;
        // Metadata fields and the validated patch count bound all four ranges.
        // Each capture/control output begins on a separate 256-byte boundary.
        let vertices = aligned(patches * points as usize * (*(*p).vs).input.stride as usize);
        let varyings = vertices + aligned(patches * output * tc.control.stride as usize);
        let factors = varyings + aligned(patches * tc.patch.stride as usize);
        let bytes = factors + aligned(patches * if tc.domain == 3 { 8 } else { 12 });
        if bytes > feo_vk_draw_limit() {
            warn_once!(c"[dm] [vk] [RED] tessellation scratch exceeds Metal buffer limits");
            return;
        }
        let scratch = feo_vk_draw_scratch(bytes);
        if scratch.is_null() {
            warn_once!(c"[dm] [vk] [RED] cannot allocate tessellation scratch");
            return;
        }
        if !capture_vertices(s, draw, scratch) {
            return;
        }
        let ce = s.ce;
        send!(ce, c"memoryBarrierWithScope:", usize => 1; ());
        send!(ce, c"setComputePipelineState:", Id => (*p).control; ());
        if !capture_bind(s, (*p).tc, TESS_CTRL) {
            return;
        }
        let params = [points, patches as u32];
        send!(ce, c"setBytes:length:atIndex:", Data => params.as_ptr().cast(), usize => size_of_val(&params), usize => 29; ());
        for (slot, offset) in [(22, 0), (28, vertices), (27, varyings), (26, factors)] {
            compute_buffer(ce, scratch, offset, slot);
        }
        send!(ce, c"dispatchThreadgroups:threadsPerThreadgroup:", Size => Size(patches, 1, 1), Size => Size(output, 1, 1); ());
        feo_vk_draw_end_compute(s);
        if feo_vk_pre_draw(s) == 0 {
            return;
        }
        let re = s.re;
        for (slot, offset) in [(22, vertices), (20, varyings), (26, factors)] {
            send!(re, c"setVertexBuffer:offset:atIndex:", Id => scratch, usize => offset, usize => slot; ());
        }
        send!(re, c"setTessellationFactorBuffer:offset:instanceStride:", Id => scratch, usize => factors, usize => 0; ());
        send!(re, c"drawPatches:patchStart:patchCount:patchIndexBuffer:patchIndexBufferOffset:instanceCount:baseInstance:",
            usize => output, usize => 0, usize => patches, Id => null_mut(), usize => 0, usize => 1, usize => 0; ());
        feo_vk_draw_count(0);
    }
}

#[repr(C)]
struct GeometryParams {
    primitives: u32,
    vertices_per_instance: u32,
    primitives_per_instance: u32,
    topology: u32,
    stride_words: u32,
    position: u32,
    locations: [u32; 32],
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C-unwind" fn feo_vk_geom_draw(
    s: &mut Replay,
    count: u32,
    instances: u32,
    first: u32,
    base: i32,
    first_instance: u32,
    indexed: i32,
) {
    unsafe {
        if count == 0 || instances == 0 {
            return;
        }
        let p = &*s.pipe;
        if p.pso.is_null() {
            feo_vk_pre_draw(s);
            return;
        }
        let draw = Draw {
            count,
            instances,
            first,
            base,
            first_instance,
            indexed: indexed != 0,
        };
        if !draw.supported(s) {
            warn_once!(
                c"[dm] [vk] [RED] geometry draw has no render pass or supported index buffer"
            );
            return;
        }
        let (kind, fan) = primitive(s, p);
        if fan != 0 {
            warn_once!(
                c"[dm] [vk] [RED] geometry shader with triangle fan topology not implemented"
            );
            return;
        }
        let gs = &*p.gs;
        let per_instance = match (gs.geom_in, kind) {
            (1, 0) => count,
            (2, 1) => count / 2,
            (2, 2) => count.saturating_sub(1),
            (3, 3) => count / 3,
            (3, 4) => count.saturating_sub(2),
            _ => {
                warn_once!(
                    c"[dm] [vk] [RED] geometry shader input primitive %u mismatches topology %lu",
                    u32::from(gs.geom_in),
                    kind
                );
                return;
            }
        };
        if per_instance == 0 {
            return;
        }
        let prims = per_instance as usize * instances as usize;
        let groups = prims.saturating_mul(gs.invocations as usize);
        if prims > u32::MAX as usize || groups > u32::MAX as usize {
            warn_once!(c"[dm] [vk] [RED] geometry draw primitive count exceeds supported size");
            return;
        }
        let vertex = &(*p.vs).geometry;
        let need = count as usize * instances as usize * vertex.stride as usize;
        if need > feo_vk_draw_limit() {
            warn_once!(c"[dm] [vk] [RED] geometry capture scratch exceeds Metal buffer limits");
            return;
        }
        let scratch = feo_vk_draw_scratch(aligned(need));
        if scratch.is_null() {
            warn_once!(c"[dm] [vk] [RED] cannot allocate geometry capture scratch");
            return;
        }
        if !capture_vertices(s, draw, scratch) {
            return;
        }
        feo_vk_draw_end_compute(s);
        if feo_vk_pre_draw(s) == 0 {
            return;
        }
        let params = GeometryParams {
            primitives: prims as u32,
            vertices_per_instance: count,
            primitives_per_instance: per_instance,
            topology: kind as u32,
            stride_words: vertex.stride / 4,
            position: vertex.position,
            locations: vertex.locations,
        };
        send!(s.re, c"setMeshBuffer:offset:atIndex:", Id => scratch, usize => 0, usize => 28; ());
        send!(s.re, c"setMeshBytes:length:atIndex:", Data => ptr::from_ref(&params).cast(), usize => size_of_val(&params), usize => 29; ());
        let one = Size(1, 1, 1);
        send!(s.re, c"drawMeshThreadgroups:threadsPerObjectThreadgroup:threadsPerMeshThreadgroup:",
            Size => Size(groups, 1, 1), Size => one, Size => one; ());
        feo_vk_draw_count(0);
    }
}
