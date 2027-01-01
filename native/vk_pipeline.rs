// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan pipeline lifetime and state translation. Pipeline builds run on the
//! host stack. The Metal bridge owns the reference fields in each build.
//! Input pointers and array counts follow the corresponding Vulkan PFN contracts.
#![allow(non_snake_case)]
use std::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of, size_of},
    ptr::{self, null},
    sync::atomic::{AtomicI32, Ordering},
};

type Handle = *mut c_void;
type Data = *const c_void;
type Set = *const AtomicI32; // refs is first in VkDescriptorSetLayout_T
type Rect = [u32; 4];
type Stencil = [u32; 7];

unsafe extern "C" {
    fn free(p: Handle);
    fn feo_vk_pipe_alloc(n: usize) -> Handle;
    fn feo_vk_pipe_diagnostic(what: u32, keys: *const u8, a: u32, b: u32);
    fn feo_vk_fmt_of(format: u32) -> Data;
    fn feo_vk_fmt_has_depth(f: Data) -> i32;
    fn feo_vk_fmt_has_stencil(f: Data) -> i32;
}

// vk_device owns the Metal references and tracks the live pipeline handles.
unsafe extern "C-unwind" {
    fn feo_vk_pipe_init();
    fn feo_vk_pipe_graphics(p: *mut Pipeline, ci: *const Graphics) -> *mut Pipeline;
    fn feo_vk_pipe_compute(p: *mut Pipeline, ci: *const Compute) -> *mut Pipeline;
    fn feo_vk_pipe_track(p: *mut Pipeline);
    fn feo_vk_pipe_untrack(p: *mut Pipeline) -> i32;
    fn feo_vk_pipe_release(p: *mut Pipeline);
}

// Metal caches its own binaries. The Vulkan cache is an empty, live handle.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreatePipelineCache(_: Handle, _: Data, _: Data, out: *mut Handle) -> i32 {
    unsafe { out.write(feo_vk_pipe_alloc(size_of::<i32>())) };
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyPipelineCache(_: Handle, cache: Handle, _: Data) {
    unsafe { free(cache) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPipelineCacheData(
    _: Handle,
    _: Handle,
    n: *mut usize,
    _: Handle,
) -> i32 {
    unsafe { n.write(0) };
    0
}
#[unsafe(no_mangle)]
extern "C" fn h_vkMergePipelineCaches(_: Handle, _: Handle, _: u32, _: Data) -> i32 {
    0
}

#[repr(C)]
struct Layout {
    count: u32,
    pc_size: u32,
    sets: [Set; 8],
    compat: [u64; 8],
}
#[repr(C)]
pub(crate) struct Viewport([f64; 6]);

// Match replay storage, including the argument caches owned by vk_bind.
// Only newly allocated, unpublished pipelines are mutated while planning.
#[repr(C)]
pub(crate) struct Pipeline {
    pub(crate) pso: Handle,
    pub(crate) dss: Handle,
    pub(crate) vs: Data,
    pub(crate) fs: Data,
    pub(crate) vb_mask: u32,
    pub(crate) vb_slot: [u8; 14],
    vb_stride: [u32; 14],
    pub(crate) cpso: Handle,
    pub(crate) cs: Data,
    pub(crate) workgroup: [usize; 3],
    pub(crate) capture: [Handle; 3],
    pub(crate) control: Handle,
    pub(crate) tc: Data,
    pub(crate) te: Data,
    pub(crate) gs: Data,
    pub(crate) input_points: u32,
    pub(crate) geom: u8,
    pc_size: u32,
    pub(crate) nset: u32,
    pub(crate) sets: [Set; 8],
    compat: [u64; 8],
    pub(crate) prim: usize,
    cull: usize,
    both: i32,
    wind: usize,
    fill: usize,
    clip: usize,
    pub(crate) fan: i32,
    restart: i32,
    bias: i32,
    dyn_bias: i32,
    dyn_blend: i32,
    constant: f32,
    slope: f32,
    clamp: f32,
    blend: [f32; 4],
    front_ref: u32,
    back_ref: u32,
    db_ok: i32,
    db_en: i32,
    dyn_db: i32,
    db_kind: i32,
    bounds: [f32; 2],
    stores: i32,
    pub(crate) keys: [u8; 64],
    told: i32,
    pub(crate) nviewport: u32,
    pub(crate) eds: u32,
    vp0: Viewport,
    pub(crate) vp: *mut Viewport,
    sc0: Rect,
    pub(crate) sc: *mut Rect,
    arg_buffers: MaybeUninit<[[u8; 104]; 14]>,
    counts: [i32; 7],
    logic: u32,
    pub(crate) has_depth: i32,
    pub(crate) has_stencil: i32,
    pub(crate) test: i32,
    pub(crate) write: i32,
    pub(crate) compare: usize,
    dyn_sref: i32,
    dyn_smask: i32,
    pub(crate) stencil: i32,
    pub(crate) front: Stencil,
    pub(crate) back: Stencil,
    pub(crate) dss_dyn: Handle,
}

#[repr(C)]
struct Header {
    ty: u32,
    next: *const Header,
}
#[repr(C)]
pub(crate) struct Graphics {
    header: Header,
    flags: u32,
    pub(crate) count: u32,
    pub(crate) stages: Data,
    vertex: *const VertexInput,
    pub(crate) assembly: *const Assembly,
    pub(crate) tess: Data,
    pub(crate) viewport: *const Views,
    raster: *const Raster,
    samples: *const Samples,
    pub(crate) depth: *const Depth,
    pub(crate) blend: *const Blend,
    dynamic: *const Dynamic,
    layout: *const Layout,
    pass: *const RenderPass,
    subpass: u32,
    base: Handle,
    index: i32,
}
#[repr(C)]
pub(crate) struct Compute {
    header: Header,
    flags: u32,
    pub(crate) stage: MaybeUninit<[u64; 6]>,
    layout: *const Layout,
    base: Handle,
    index: i32,
}

unsafe fn new_pipeline(layout: *const Layout) -> *mut Pipeline {
    unsafe {
        let p = feo_vk_pipe_alloc(size_of::<Pipeline>()).cast::<Pipeline>();
        if let Some(l) = layout.as_ref() {
            (*p).pc_size = l.pc_size;
            (*p).nset = l.count;
            (*p).compat = l.compat;
            // Pipeline layouts may be destroyed before their pipelines.
            for (i, &set) in l.sets.iter().take(l.count as usize).enumerate() {
                (*p).sets[i] = set;
                if let Some(refs) = set.as_ref() {
                    refs.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        p
    }
}

// Even a refused pipeline gets a tracked handle. Replay skips its draws or dispatches.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn h_vkCreateGraphicsPipelines(
    _: Handle,
    _: Handle,
    n: u32,
    infos: *const Graphics,
    _: Data,
    out: *mut *mut Pipeline,
) -> i32 {
    unsafe {
        feo_vk_pipe_init();
        for i in 0..n as usize {
            let ci = infos.add(i);
            let p = feo_vk_pipe_graphics(new_pipeline((*ci).layout), ci);
            out.add(i).write(p);
            feo_vk_pipe_track(p);
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn h_vkCreateComputePipelines(
    _: Handle,
    _: Handle,
    n: u32,
    infos: *const Compute,
    _: Data,
    out: *mut *mut Pipeline,
) -> i32 {
    unsafe {
        feo_vk_pipe_init();
        for i in 0..n as usize {
            let ci = infos.add(i);
            let p = feo_vk_pipe_compute(new_pipeline((*ci).layout), ci);
            out.add(i).write(p);
            feo_vk_pipe_track(p);
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn h_vkDestroyPipeline(_: Handle, p: *mut Pipeline, _: Data) {
    unsafe {
        if !p.is_null() && feo_vk_pipe_untrack(p) != 0 {
            feo_vk_pipe_release(p);
        }
    }
}

#[repr(C)]
pub(crate) struct Spec {
    pub(crate) count: u32,
    entries: *const Entry,
    size: usize,
    bytes: *const u8,
}
#[repr(C)]
struct Entry {
    id: u32,
    offset: u32,
    size: usize,
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_pipe_constant(
    spec: &Spec,
    i: u32,
    index: usize,
    value: *mut u32,
) -> i32 {
    unsafe {
        let e = &*spec.entries.add(i as usize);
        let offset = e.offset as usize;
        if e.id as usize != index || offset > spec.size || e.size > spec.size - offset {
            return 0;
        }
        let mut word = [0; 4];
        if e.size != 0 {
            ptr::copy_nonoverlapping(spec.bytes.add(offset), word.as_mut_ptr(), e.size.min(4));
        }
        value.write(u32::from_ne_bytes(word));
        1
    }
}

#[repr(C)]
pub(crate) struct TessLayout {
    stride: u32,
    signature: [u8; 17],
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_vk_pipe_match(a: &TessLayout, b: &TessLayout) -> i32 {
    fn signature(l: &TessLayout) -> &[u8] {
        let n = l.signature.iter().position(|&c| c == 0).unwrap_or(17);
        &l.signature[..n]
    }
    i32::from(a.stride == b.stride && signature(a) == signature(b))
}

// Replay serializes cache access. Probe eight consecutive slots and replace
// the original slot if all are occupied. The host retains the selected state.
#[repr(C)]
pub(crate) struct DssEntry {
    pub(crate) used: u8,
    pub(crate) key: [u8; 16],
    pub(crate) state: Handle,
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_pipe_dss(
    key: &[u8; 16],
    cache: &[DssEntry; 256],
    slot: *mut u32,
) -> i32 {
    let hash = key.iter().fold(2166136261u32, |h, &b| {
        (h ^ u32::from(b)).wrapping_mul(16777619)
    });
    let base = hash & 255;
    unsafe { slot.write(base) };
    for i in 0..8 {
        let idx = (base + i) & 255;
        let entry = &cache[idx as usize];
        if entry.used == 0 || entry.key == *key {
            unsafe { slot.write(idx) };
            return i32::from(entry.used != 0);
        }
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_pipe_cull(mode: u32) -> usize {
    match mode {
        1 | 2 => mode as usize,
        _ => 0,
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_pipe_primitive(topology: u32, fan: *mut i32) -> usize {
    unsafe { fan.write(i32::from(topology == 5)) };
    match topology {
        0..=4 => topology as usize,
        5 => 3,
        _ => {
            unsafe { feo_vk_pipe_diagnostic(0, null(), topology, 0) };
            3
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn feo_vk_pipe_viewport(v: &[f32; 6]) -> Viewport {
    Viewport(v.map(f64::from))
}

#[repr(C)]
struct Dynamic {
    header: Header,
    flags: u32,
    count: u32,
    states: *const u32,
}
const VIEW_COUNT: u32 = 1 << 3;
const SCISSOR_COUNT: u32 = 1 << 4;
const STRIDE: u32 = 1 << 5;
const BOUNDS_ENABLE: u32 = 1 << 9;
const DYN_VIEW: u32 = 1;
const DYN_SCISSOR: u32 = 2;

unsafe fn dynamic_states(p: &mut Pipeline, dy: &Dynamic) -> u32 {
    let mut flags = 0;
    for i in 0..dy.count as usize {
        match unsafe { *dy.states.add(i) } {
            0 => flags |= DYN_VIEW,
            1 => flags |= DYN_SCISSOR,
            2 => (), // line width
            3 => p.dyn_bias = 1,
            4 => p.dyn_blend = 1,
            5 => p.dyn_db = 1,
            6 => p.dyn_smask |= 1,
            7 => p.dyn_smask |= 2,
            8 => p.dyn_sref = 1,
            // The twelve EDS bits are in Vulkan enum order.
            s @ 1_000_267_000..=1_000_267_011 => p.eds |= 1 << (s - 1_000_267_000),
            s => unsafe { feo_vk_pipe_diagnostic(1, null(), s, 0) },
        }
    }
    flags
}

#[repr(C)]
pub(crate) struct Resource {
    kind: u8,
    set: u8,
    slot: u8,
    count: u16,
    binding: u16,
    arg_id: u16,
}
#[repr(C)]
struct VertexInput {
    header: Header,
    flags: u32,
    nbindings: u32,
    bindings: *const Binding,
    nattributes: u32,
    attributes: *const Attribute,
}
#[repr(C)]
struct Binding {
    binding: u32,
    stride: u32,
    rate: u32,
}
#[repr(C)]
struct Attribute {
    location: u32,
    binding: u32,
    format: u32,
    offset: u32,
}
#[repr(C)]
struct Format {
    vk: u32,
    pixel: usize,
    vertex: usize,
    bytes: u8,
    width: u8,
    height: u8,
    kind: u8,
    conversion: u8,
}
fn format(vk: u32) -> Option<&'static Format> {
    // vk_format.rs returns a pointer into its immutable format table.
    unsafe { feo_vk_fmt_of(vk).cast::<Format>().as_ref() }
}
#[repr(C)]
pub(crate) struct VertexAttr {
    pub(crate) format: u32,
    pub(crate) offset: u32,
    pub(crate) slot: u32,
}
#[repr(C)]
pub(crate) struct VertexLayout {
    pub(crate) stride: usize,
    pub(crate) step: usize,
}
#[repr(C)]
pub(crate) struct VertexPlan {
    pub(crate) attributes: [VertexAttr; 31],
    pub(crate) layouts: [VertexLayout; 31],
    pub(crate) dynamic: u32,
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_pipe_vertex(
    p: &mut Pipeline,
    ci: &Graphics,
    capture: i32,
    resources: *const Resource,
    nres: i32,
    plan: &mut VertexPlan,
) -> i32 {
    unsafe {
        if let Some(dy) = ci.dynamic.as_ref() {
            plan.dynamic = dynamic_states(p, dy);
        }
        let Some(vi) = ci.vertex.as_ref() else {
            return 1;
        };
        // Slot 31 is unavailable. Capture uses 28 for output and 30 for indices.
        let mut occupied = 1u32 << 31;
        if capture != 0 {
            occupied |= (1 << 28) | (1 << 30);
        }
        for i in 0..nres {
            let r = &*resources.add(i as usize);
            if r.slot >= 31 {
                continue;
            }
            let count = match r.kind {
                b'U' | b'B' | b'T' | b'S' | b'p' | b'q' | 0 => 1,
                b'u' | b'b' => u32::from(r.count).min(31 - u32::from(r.slot)),
                _ => 0,
            };
            occupied |= ((1u32 << count) - 1) << r.slot;
        }
        let mut used = 0u32;
        for i in 0..vi.nattributes as usize {
            let a = &*vi.attributes.add(i);
            let vf = format(a.format).map_or(0, |f| f.vertex);
            if vf == 0 || a.location >= 31 || a.binding >= 14 {
                feo_vk_pipe_diagnostic(2, null(), a.location, a.format);
                continue;
            }
            let attr = &mut plan.attributes[a.location as usize];
            attr.format = vf as u32;
            attr.offset = a.offset;
            used |= 1 << a.binding;
        }
        for i in 0..vi.nbindings as usize {
            let b = &*vi.bindings.add(i);
            if b.binding >= 14 {
                feo_vk_pipe_diagnostic(3, null(), b.binding, 0);
                continue;
            }
            if used & (1 << b.binding) == 0 {
                continue;
            }
            if occupied == u32::MAX {
                feo_vk_pipe_diagnostic(4, p.keys.as_ptr(), b.binding, 0);
                return 0;
            }
            let slot = 31 - occupied.leading_ones();
            occupied |= 1 << slot;
            p.vb_slot[b.binding as usize] = slot as u8;
            p.vb_stride[b.binding as usize] = b.stride;
            p.vb_mask |= 1 << b.binding;
            let stride = if p.eds & STRIDE != 0 {
                usize::MAX
            } else {
                b.stride as usize
            };
            plan.layouts[slot as usize] = if stride == 0 {
                VertexLayout {
                    stride: 16,
                    step: 0,
                }
            } else {
                VertexLayout {
                    stride,
                    step: 1 + usize::from(b.rate == 1),
                }
            };
        }
        for i in 0..vi.nattributes as usize {
            let a = &*vi.attributes.add(i);
            if a.location < 31 && a.binding < 14 {
                plan.attributes[a.location as usize].slot =
                    u32::from(p.vb_slot[a.binding as usize]);
            }
        }
    }
    1
}

#[repr(C)]
pub(crate) struct Assembly {
    header: Header,
    flags: u32,
    pub(crate) topology: u32,
    restart: u32,
}
#[repr(C)]
struct Raster {
    header: Header,
    flags: u32,
    depth_clamp: u32,
    discard: u32,
    polygon: u32,
    cull: u32,
    face: u32,
    bias: u32,
    constant: f32,
    clamp: f32,
    slope: f32,
    width: f32,
}
#[repr(C)]
struct Samples {
    header: Header,
    flags: u32,
    count: u32,
    shading: u32,
    minimum: f32,
    mask: Data,
    coverage: u32,
    one: u32,
}
#[repr(C)]
pub(crate) struct Depth {
    header: Header,
    flags: u32,
    test: u32,
    write: u32,
    compare: u32,
    bounds: u32,
    stencil: u32,
    front: Stencil,
    back: Stencil,
    lo: f32,
    hi: f32,
}
#[repr(C)]
pub(crate) struct Blend {
    header: Header,
    flags: u32,
    logic_enabled: u32,
    logic: u32,
    count: u32,
    attachments: *const Attachment,
    constants: [f32; 4],
}
#[repr(C)]
struct Attachment {
    enabled: u32,
    src: u32,
    dst: u32,
    op: u32,
    src_a: u32,
    dst_a: u32,
    op_a: u32,
    mask: u32,
}
#[repr(C)]
struct RenderPass {
    count: u32,
    n_colors: u32,
    attachments: [[u32; 5]; 16],
    colors: [i32; 8],
    resolves: [i32; 8],
    depth: i32,
}
#[repr(C)]
struct Rendering {
    header: Header,
    view_mask: u32,
    count: u32,
    colors: *const u32,
    depth: u32,
    stencil: u32,
}
#[repr(C)]
pub(crate) struct ColorPlan {
    pub(crate) active: u32,
    pub(crate) pixel: u32,
    pub(crate) mask: u32,
    pub(crate) blend: u32,
    pub(crate) src: u32,
    pub(crate) dst: u32,
    pub(crate) op: u32,
    pub(crate) src_a: u32,
    pub(crate) dst_a: u32,
    pub(crate) op_a: u32,
}
#[repr(C)]
pub(crate) struct RasterPlan {
    pub(crate) topology: u32,
    pub(crate) discard: u32,
    pub(crate) samples: u32,
    pub(crate) coverage: u32,
    pub(crate) depth: u32,
    pub(crate) stencil: u32,
    pub(crate) colors: [ColorPlan; 8],
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_pipe_dual(cb: *const Blend) -> i32 {
    if let Some(cb) = unsafe { cb.as_ref() } {
        for i in 0..cb.count as usize {
            let b = unsafe { &*cb.attachments.add(i) };
            if b.enabled != 0
                && [b.src, b.dst, b.src_a, b.dst_a]
                    .iter()
                    .any(|f| (15..=18).contains(f))
            {
                return 1;
            }
        }
    }
    0
}

fn factor(f: u32) -> u32 {
    const TO_METAL: [u32; 19] = [
        0, 1, 2, 3, 6, 7, 4, 5, 8, 9, 11, 12, 13, 14, 10, 15, 16, 17, 18,
    ];
    TO_METAL.get(f as usize).copied().unwrap_or(1)
}
fn color_plan(plan: &mut ColorPlan, vk: u32, attachment: Option<&Attachment>) {
    if vk == 0 {
        return;
    }
    let fmt = format(vk);
    plan.active = 1;
    plan.pixel = fmt.map_or(0, |f| f.pixel as u32);
    let Some(b) = attachment else {
        plan.mask = u32::MAX; // keep Metal's default
        return;
    };
    // RGB9E5 shares an exponent across RGB. Other masks reverse RGBA order.
    plan.mask = if plan.pixel == 93 {
        if b.mask & 7 != 0 { 15 } else { 0 }
    } else {
        b.mask.reverse_bits() >> 28
    };
    if b.enabled != 0 && fmt.is_some_and(|f| f.kind == 0) {
        plan.blend = 1;
        plan.src = factor(b.src);
        plan.dst = factor(b.dst);
        plan.op = b.op;
        plan.src_a = factor(b.src_a);
        plan.dst_a = factor(b.dst_a);
        plan.op_a = b.op_a;
    }
}

// Vulkan render passes share a depth/stencil attachment. Dynamic rendering can
// select them independently and passes its formats through the pNext chain.
unsafe fn formats(ci: &Graphics, colors: &mut [u32; 8]) -> (u32, u32) {
    unsafe {
        if let Some(rp) = ci.pass.as_ref() {
            let attachment = |i: i32| rp.attachments.get(i as usize).map_or(0, |a| a[0]);
            for (dst, &i) in colors.iter_mut().zip(&rp.colors).take(rp.n_colors as usize) {
                *dst = attachment(i);
            }
            let depth = attachment(rp.depth);
            return (depth, depth);
        }
        let mut next = ci.header.next;
        while let Some(header) = next.as_ref() {
            if header.ty == 1_000_044_002 {
                let ri = &*next.cast::<Rendering>();
                if ri.view_mask != 0 {
                    feo_vk_pipe_diagnostic(6, null(), ri.view_mask, 0);
                }
                if ri.count > 8 {
                    feo_vk_pipe_diagnostic(7, null(), ri.count, 0);
                }
                if !ri.colors.is_null() {
                    ptr::copy_nonoverlapping(
                        ri.colors,
                        colors.as_mut_ptr(),
                        ri.count.min(8) as usize,
                    );
                }
                return (ri.depth, ri.stencil);
            }
            next = header.next;
        }
    }
    (0, 0)
}

fn depth_state(p: &mut Pipeline, d: &Depth) {
    p.test = i32::from(d.test != 0);
    p.write = i32::from(d.write != 0);
    p.compare = d.compare as usize;
    p.stencil = i32::from(d.stencil != 0);
    p.front = d.front;
    p.back = d.back;
    p.front_ref = d.front[6];
    p.back_ref = d.back[6];
    if p.db_ok == 0 {
        return;
    }
    p.db_en = i32::from(d.bounds != 0);
    if p.dyn_db != 0 || (d.bounds == 0 && p.eds & BOUNDS_ENABLE == 0) {
        return;
    }
    // Match nvn_dbnd.h. A NaN or an empty interval rejects all samples;
    // normalize negative zero and disable bounds covering the entire range.
    p.bounds = [0., 1.];
    if d.lo <= d.hi && d.lo <= 1. && d.hi >= 0. {
        p.bounds[0] = if d.lo > 0. { d.lo } else { 0. };
        p.bounds[1] = if d.hi > 0. { d.hi.min(1.) } else { 0. };
        p.db_kind = i32::from(p.bounds != [0., 1.]);
    } else {
        p.db_kind = 2;
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_pipe_raster(
    p: &mut Pipeline,
    ci: &Graphics,
    topology: u32,
    plan: &mut RasterPlan,
) {
    unsafe {
        plan.topology = match topology {
            0 => 1,
            1 | 2 => 2,
            _ => 0,
        };
        p.restart = i32::from(ci.assembly.as_ref().is_some_and(|a| a.restart != 0));
        p.wind = 1;
        if let Some(r) = ci.raster.as_ref() {
            p.cull = feo_vk_pipe_cull(r.cull);
            p.both = i32::from(r.cull == 3);
            p.wind = usize::from(r.face != 1);
            p.fill = usize::from(r.polygon == 1);
            p.clip = usize::from(r.depth_clamp != 0);
            if r.bias != 0 {
                p.bias = 1;
                p.constant = r.constant;
                p.slope = r.slope;
                p.clamp = r.clamp;
            }
            plan.discard = r.discard;
        }
        plan.samples = 1;
        if let Some(ms) = ci.samples.as_ref() {
            plan.samples = ms.count.max(1);
            plan.coverage = ms.coverage;
        }
        if ci.subpass != 0 {
            feo_vk_pipe_diagnostic(5, null(), ci.subpass, 0);
        }
        let cb = ci.blend.as_ref();
        if let Some(b) = cb {
            if b.logic_enabled != 0 && b.logic != 3 {
                p.logic = b.logic;
            }
            p.blend = b.constants;
        }
        let mut colors = [0; 8];
        let (depth, stencil) = formats(ci, &mut colors);
        for (i, vk) in colors.into_iter().enumerate() {
            if vk == 0 {
                continue;
            }
            let attachment = cb
                .filter(|b| i < b.count as usize)
                .map(|b| &*b.attachments.add(i));
            color_plan(&mut plan.colors[i], vk, attachment);
        }
        let df = feo_vk_fmt_of(depth);
        let sf = if stencil == depth {
            df
        } else {
            feo_vk_fmt_of(stencil)
        };
        p.has_depth = feo_vk_fmt_has_depth(df);
        p.has_stencil = feo_vk_fmt_has_stencil(sf);
        if p.has_depth != 0 {
            plan.depth = (*df.cast::<Format>()).pixel as u32;
        }
        if p.has_stencil != 0 {
            plan.stencil = (*sf.cast::<Format>()).pixel as u32;
        }
        p.db_ok = i32::from(p.has_depth != 0 && plan.discard == 0);
        if p.dyn_db != 0 {
            p.bounds = [0., 1.];
        }
        if (p.has_depth != 0 || p.has_stencil != 0)
            && let Some(ds) = ci.depth.as_ref()
        {
            depth_state(p, ds);
        }
    }
}

#[repr(C)]
pub(crate) struct Views {
    header: Header,
    flags: u32,
    nviews: u32,
    views: *const [f32; 6],
    nrects: u32,
    rects: *const Rect,
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_pipe_views(
    p: &mut Pipeline,
    views: *const Views,
    dynamic: u32,
    limit: u32,
) -> i32 {
    unsafe {
        let Some(v) = views.as_ref() else {
            p.nviewport = 1;
            return 1;
        };
        let nv = if p.eds & VIEW_COUNT != 0 { 0 } else { v.nviews };
        let ns = if p.eds & SCISSOR_COUNT != 0 {
            0
        } else {
            v.nrects
        };
        if nv > limit || ns > limit || (nv != 0 && ns != 0 && nv != ns) {
            feo_vk_pipe_diagnostic(8, p.keys.as_ptr(), nv, ns);
            return 0;
        }
        p.nviewport = nv.max(ns).max(1);
        if nv != 0 && dynamic & DYN_VIEW == 0 && !v.views.is_null() {
            p.vp = if nv == 1 {
                &raw mut p.vp0
            } else {
                feo_vk_pipe_alloc(nv as usize * size_of::<Viewport>()).cast()
            };
            for i in 0..nv as usize {
                p.vp.add(i).write(feo_vk_pipe_viewport(&*v.views.add(i)));
            }
        }
        if ns != 0 && dynamic & DYN_SCISSOR == 0 && !v.rects.is_null() {
            p.sc = if ns == 1 {
                &raw mut p.sc0
            } else {
                feo_vk_pipe_alloc(ns as usize * size_of::<Rect>()).cast()
            };
            ptr::copy_nonoverlapping(v.rects, p.sc, ns as usize);
        }
    }
    1
}

const _: () = {
    assert!(size_of::<Pipeline>() == 2232 && offset_of!(Pipeline, vb_stride) == 52);
    assert!(offset_of!(Pipeline, cpso) == 112 && offset_of!(Pipeline, capture) == 152);
    assert!(offset_of!(Pipeline, geom) == 212 && offset_of!(Pipeline, dss_dyn) == 2224);
    assert!(offset_of!(Pipeline, pc_size) == 216 && offset_of!(Pipeline, prim) == 352);
    assert!(offset_of!(Pipeline, keys) == 484 && offset_of!(Pipeline, vp0) == 560);
    assert!(offset_of!(Pipeline, logic) == 2124 && offset_of!(Pipeline, front) == 2164);
    assert!(size_of::<Graphics>() == 144 && size_of::<Compute>() == 96);
    assert!(size_of::<VertexInput>() == 48 && size_of::<Assembly>() == 32);
    assert!(size_of::<Dynamic>() == 32 && size_of::<Raster>() == 64);
    assert!(size_of::<Blend>() == 56 && size_of::<Samples>() == 48);
    assert!(size_of::<Depth>() == 104 && size_of::<Views>() == 48);
    assert!(size_of::<Rendering>() == 40 && size_of::<Spec>() == 32);
    assert!(size_of::<Resource>() == 10 && size_of::<TessLayout>() == 24);
    assert!(size_of::<DssEntry>() == 32 && size_of::<Format>() == 32);
    assert!(size_of::<VertexPlan>() == 880 && size_of::<RasterPlan>() == 344);
};
