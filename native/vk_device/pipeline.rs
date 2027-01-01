// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Materialize the pipeline plans on Metal. All transient objects are
//! autoreleased within this build. Only fully owned references are stored in
//! the pipeline, even on partial failure. A refused build still returns a
//! tracked Vulkan handle with no executable pipeline.
use super::*;
use crate::{
    vk_pipeline::{
        Compute, DssEntry, Graphics, Pipeline, RasterPlan, Spec, VertexPlan, feo_vk_pipe_constant,
        feo_vk_pipe_dss, feo_vk_pipe_dual, feo_vk_pipe_match, feo_vk_pipe_primitive,
        feo_vk_pipe_raster, feo_vk_pipe_vertex, feo_vk_pipe_views,
    },
    vk_shader::{Module, feo_vk_shader_entry},
    vk_table::{ShaderInfo, TessLayout},
};

const VERTEX: u32 = 1;
const TESS_CONTROL: u32 = 2;
const TESS_EVAL: u32 = 4;
const GEOMETRY: u32 = 8;
const FRAGMENT: u32 = 16;
const COMPUTE: u32 = 32;
const TRIANGLES: u32 = 3;
const PATCHES: u32 = 10;

#[repr(C)]
struct Stage {
    ty: u32,
    next: Data,
    flags: u32,
    kind: u32,
    module: *mut Module,
    name: Text,
    spec: *const Spec,
}
#[repr(C)]
struct Tessellation {
    ty: u32,
    next: Data,
    flags: u32,
    points: u32,
}
const _: () = {
    assert!(size_of::<Stage>() == 48 && std::mem::offset_of!(Stage, module) == 24);
    assert!(std::mem::offset_of!(Tessellation, points) == 20);
};

unsafe extern "C-unwind" {
    fn feo_vk_shader_library(runtime: Data, shader: *const ShaderInfo, dual: i32) -> Id;
    fn feo_vk_ab_init(p: *mut Pipeline, stage: i32, function: Id, shader: Data) -> i32;
}
unsafe extern "C" {
    fn feo_vk_ab_free(p: *mut Pipeline);
    fn feo_vk_argbuf_ok(info: Data, tier: usize) -> i32;
    fn feo_vk_dsl_put(layout: Id);
    fn strlcat(dst: *mut c_char, src: Text, size: usize) -> usize;
    fn strlcpy(dst: *mut c_char, src: Text, size: usize) -> usize;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_pipe_alloc(bytes: usize) -> Id {
    unsafe { allocate(bytes) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pipe_init() {
    unsafe { init() }
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_vk_pipe_track(ptr: *mut Pipeline) {
    lifetime::track(ptr.cast(), lifetime::Kind::Pipeline);
}
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_vk_pipe_untrack(ptr: *mut Pipeline) -> i32 {
    untrack(ptr.cast())
}
#[unsafe(no_mangle)]
pub(super) unsafe extern "C-unwind" fn feo_vk_pipe_release(ptr: *mut Pipeline) {
    unsafe {
        let p = &mut *ptr;
        for value in [p.pso, p.dss, p.cpso, p.dss_dyn] {
            release(value);
        }
        feo_vk_ab_free(p);
        release(p.control);
        for value in p.capture {
            release(value);
        }
        for &set in p.sets.iter().take(p.nset as usize) {
            feo_vk_dsl_put(set.cast_mut().cast());
        }
        if p.nviewport > 1 {
            free(p.vp.cast());
            free(p.sc.cast());
        }
        free(ptr.cast());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_pipe_diagnostic(kind: u32, keys: *const u8, a: u32, b: u32) {
    unsafe {
        match kind {
            0 => warn_once!("primitive topology %d not implemented", a),
            1 => warn_once!(
                "dynamic state %d not implemented (the imports have no matching set function)",
                a
            ),
            2 => log!("[RED] vertex attribute %u format %d not mapped", a, b),
            3 => log!("[RED] vertex binding %u over 13", a),
            4 => log!(
                "[RED] pipeline %s has no free Metal buffer slot for vertex input %u",
                keys,
                a
            ),
            5 => warn_once!("pipeline uses subpass %u", a),
            6 => warn_once!(
                "dynamic rendering multiview (viewMask %#x) not implemented",
                a
            ),
            7 => warn_once!(
                "dynamic rendering pipeline with %u color attachments (limit 8)",
                a
            ),
            8 => log!(
                "[RED] pipeline %s has unsupported viewport/scissor counts %u/%u",
                keys,
                a,
                b
            ),
            _ => {}
        }
    }
}

unsafe fn stencil(s: &[u32; 7]) -> Id {
    unsafe {
        let d = temporary(c"MTLStencilDescriptor");
        msg!(d, "setStencilCompareFunction:" => (), s[3] as usize => usize);
        msg!(d, "setStencilFailureOperation:" => (), s[0] as usize => usize);
        msg!(d, "setDepthFailureOperation:" => (), s[2] as usize => usize);
        msg!(d, "setDepthStencilPassOperation:" => (), s[1] as usize => usize);
        msg!(d, "setReadMask:" => (), s[4] => u32);
        msg!(d, "setWriteMask:" => (), s[5] => u32);
        d
    }
}

unsafe fn depth_state(depth: Option<(usize, bool)>, faces: Option<(&[u32; 7], &[u32; 7])>) -> Id {
    unsafe {
        let dd = temporary(c"MTLDepthStencilDescriptor");
        if let Some((compare, write)) = depth {
            msg!(dd, "setDepthCompareFunction:" => (), compare => usize);
            msg!(dd, "setDepthWriteEnabled:" => (), write => bool);
        }
        if let Some((front, back)) = faces {
            msg!(dd, "setFrontFaceStencil:" => (), stencil(front) => Id);
            msg!(dd, "setBackFaceStencil:" => (), stencil(back) => Id);
        }
        msg!(device(), "newDepthStencilStateWithDescriptor:" => Id, dd => Id)
    }
}

// Only accessed by the serialized queue replay path and after queue drain.
pub(super) static mut CACHE: [DssEntry; 256] = [const {
    DssEntry {
        used: 0,
        key: [0; 16],
        state: null_mut(),
    }
}; 256];
pub(crate) unsafe fn dss_get(key: Id) -> Id {
    unsafe {
        let k = &*key.cast::<[u8; 16]>();
        if k[0] == 0 && k[3] == 0 {
            return dss_off();
        }
        let cache = &raw mut CACHE;
        let table = &mut *cache;
        let mut slot = 0;
        let hit = feo_vk_pipe_dss(k, table, &mut slot) != 0;
        let entry = &mut table[slot as usize];
        if hit {
            return entry.state;
        }
        let face = |i: usize| {
            [
                k[i].into(),
                k[i + 1].into(),
                k[i + 2].into(),
                k[i + 3].into(),
                k[i + 4].into(),
                k[i + 5].into(),
                0,
            ]
        };
        let (front, back) = (face(4), face(10));
        let state = depth_state(
            (k[0] != 0).then_some((k[2] as usize, k[1] != 0)),
            (k[3] != 0).then_some((&front, &back)),
        );
        release(entry.state);
        *entry = DssEntry {
            used: 1,
            key: *k,
            state,
        };
        state
    }
}
pub(super) unsafe fn teardown() {
    unsafe {
        let cache = &raw mut CACHE;
        for entry in &mut *cache {
            release(entry.state);
            *entry = DssEntry {
                used: 0,
                key: [0; 16],
                state: null_mut(),
            };
        }
    }
}

/// Metal function constants are indexed by SPIR-V SpecId. Unspecified
/// constants retain the defaults supplied by the translation.
unsafe fn specialize(mut lib: Id, function: Id, spec: *const Spec) -> Id {
    unsafe {
        if function.is_null() {
            return null_mut();
        }
        let dict = msg!(function, "functionConstantsDictionary" => Id);
        if msg!(dict, "count" => usize) == 0 {
            return function;
        }
        if lib.is_null() {
            lib = shaders::library();
        }
        let values = temporary(c"MTLFunctionConstantValues");
        if let Some(s) = spec.as_ref() {
            let constants = msg!(dict, "allValues" => Id);
            for j in 0..msg!(constants, "count" => usize) {
                let entry = index(constants, j);
                let id = msg!(entry, "index" => usize);
                for i in 0..s.count {
                    let mut word = 0;
                    if feo_vk_pipe_constant(s, i, id, &mut word) == 0 {
                        continue;
                    }
                    let ty = msg!(entry, "type" => usize);
                    let boolean = word != 0;
                    let ptr: Data = match ty {
                        53 => (&raw const boolean).cast(), // MTLDataTypeBool, converted from VkBool32
                        29 | 33 | 3 => (&raw const word).cast(), // int, uint, float
                        _ => {
                            warn_once!("specialization constant of Metal type %lu not handled", ty);
                            continue;
                        }
                    };
                    msg!(
                        values,
                        "setConstantValue:type:atIndex:" => (),
                        ptr => Data,
                        ty => usize,
                        id => usize,
                    );
                }
            }
        }
        let name = msg!(function, "name" => Id);
        let mut error = null_mut();
        let result = msg!(
            lib,
            "newFunctionWithName:constantValues:error:" => Id,
            name => Id,
            values => Id,
            &mut error => *mut Id,
        );
        if result.is_null() {
            log!(
                "[RED] shader %s with its specialization constants: %s",
                text(name),
                description(error)
            );
        }
        autorelease(result)
    }
}

impl Stage {
    unsafe fn key(&self) -> *const u8 {
        unsafe { (&raw const (*self.module).key).cast() }
    }
    unsafe fn info(&self) -> *const ShaderInfo {
        unsafe {
            let info = (*self.module).info;
            if info.is_null() || (*info).entry[0] == 0 {
                return info;
            }
            feo_vk_shader_entry(
                self.module,
                shaders::table(),
                shaders::count(),
                self.name,
                self.kind,
            )
        }
    }
    unsafe fn library(&self, info: *const ShaderInfo) -> Id {
        unsafe {
            let rt = (*self.module).runtime;
            if rt.is_null() {
                shaders::library()
            } else {
                feo_vk_shader_library(rt, info, 0)
            }
        }
    }
    unsafe fn variant(&self, info: *const ShaderInfo, suffix: &str) -> Id {
        unsafe {
            let key = if !info.is_null() && (*info).entry[0] != 0 {
                (*info).metal.as_ptr()
            } else {
                self.key()
            };
            autorelease(shaders::named(shaders::library(), key, suffix))
        }
    }
    unsafe fn function(&self, info: *const ShaderInfo) -> Id {
        unsafe {
            if !info.is_null() && (*info).entry[0] != 0 {
                autorelease(shaders::named(
                    self.library(info),
                    (*info).metal.as_ptr(),
                    "",
                ))
            } else {
                (*self.module).function
            }
        }
    }
    unsafe fn fragment(&self, info: *const ShaderInfo, dual: bool) -> Id {
        static DUAL: Mutex<()> = Mutex::new(());
        unsafe {
            let original = self.function(info);
            let mut lib = self.library(info);
            let m = self.module;
            let variant = if !dual {
                null_mut()
            } else if !(*m).runtime.is_null() {
                let dual_lib = feo_vk_shader_library((*m).runtime, info, 1);
                if dual_lib.is_null() {
                    null_mut()
                } else {
                    let key = if (*info).entry[0] != 0 {
                        (*info).metal.as_ptr()
                    } else {
                        (*info).key.as_ptr()
                    };
                    let function = autorelease(shaders::named(dual_lib, key, "_d"));
                    if !function.is_null() {
                        lib = dual_lib;
                    }
                    function
                }
            } else if !info.is_null() && (*info).entry[0] != 0 {
                self.variant(info, "_d")
            } else if !original.is_null() {
                // More than one pipeline build can reference this module.
                let _guard = DUAL.lock().unwrap();
                if (*m).tried_dual == 0 {
                    (*m).tried_dual = 1;
                    (*m).dual = shaders::named(shaders::library(), self.key(), "_d");
                }
                (*m).dual
            } else {
                null_mut()
            };
            specialize(
                lib,
                if variant.is_null() { original } else { variant },
                self.spec,
            )
        }
    }
}

unsafe fn args_allowed(info: Data) -> bool {
    unsafe { feo_vk_argbuf_ok(info, ARGUMENT_TIER.load(Acquire)) != 0 }
}
unsafe fn vertex_descriptor(plan: &VertexPlan) -> Id {
    unsafe {
        let vd = msg!(class(c"MTLVertexDescriptor"), "vertexDescriptor" => Id);
        let attrs = msg!(vd, "attributes" => Id);
        let layouts = msg!(vd, "layouts" => Id);
        for (i, (a, l)) in plan.attributes.iter().zip(&plan.layouts).enumerate() {
            if a.format != 0 {
                let attr = index(attrs, i);
                msg!(attr, "setFormat:" => (), a.format as usize => usize);
                msg!(attr, "setOffset:" => (), a.offset as usize => usize);
            }
            if a.slot != 0 {
                msg!(index(attrs, i), "setBufferIndex:" => (), a.slot as usize => usize);
            }
            if l.stride != 0 {
                let layout = index(layouts, i);
                msg!(layout, "setStride:" => (), l.stride => usize);
                msg!(layout, "setStepFunction:" => (), l.step => usize);
                msg!(layout, "setStepRate:" => (), usize::from(l.step != 0) => usize);
            }
        }
        vd
    }
}

unsafe fn capture(p: &mut Pipeline, vd: Id, vertex: Id, label: &CStr) -> bool {
    unsafe {
        let cd = temporary(c"MTLComputePipelineDescriptor");
        msg!(cd, "setComputeFunction:" => (), vertex => Id);
        let input =
            msg!(class(c"MTLStageInputOutputDescriptor"), "stageInputOutputDescriptor" => Id);
        msg!(input, "setIndexBufferIndex:" => (), 30 => usize);
        let old_attrs = msg!(vd, "attributes" => Id);
        let attrs = msg!(input, "attributes" => Id);
        for i in 0..31 {
            let a = index(old_attrs, i);
            let fmt = msg!(a, "format" => usize);
            if fmt == 0 {
                continue;
            }
            // FloatRGB9E5 is the last vertex format shared by compute.
            if fmt > 55 {
                return false;
            }
            let dst = index(attrs, i);
            msg!(dst, "setFormat:" => (), fmt => usize);
            msg!(dst, "setOffset:" => (), msg!(a, "offset" => usize) => usize);
            msg!(dst, "setBufferIndex:" => (), msg!(a, "bufferIndex" => usize) => usize);
        }
        let old_layouts = msg!(vd, "layouts" => Id);
        let layouts = msg!(input, "layouts" => Id);
        for (i, &slot) in p.vb_slot.iter().enumerate() {
            if p.vb_mask & (1 << i) == 0 {
                continue;
            }
            let old = index(old_layouts, slot.into());
            let layout = index(layouts, slot.into());
            msg!(layout, "setStride:" => (), msg!(old, "stride" => usize) => usize);
            msg!(layout, "setStepRate:" => (), msg!(old, "stepRate" => usize) => usize);
            // Map per-vertex and per-instance stepping to thread X and Y.
            let step = match msg!(old, "stepFunction" => usize) {
                0 => 0,
                2 => 6,
                _ => 5,
            };
            msg!(layout, "setStepFunction:" => (), step => usize);
        }
        for i in 0..3 {
            if i != 0 {
                msg!(input, "setIndexType:" => (), i - 1 => usize);
                for (j, &slot) in p.vb_slot.iter().enumerate() {
                    if p.vb_mask & (1 << j) == 0 {
                        continue;
                    }
                    let layout = index(layouts, slot.into());
                    if msg!(layout, "stepFunction" => usize) == 5 {
                        msg!(layout, "setStepFunction:" => (), 7 => usize);
                    }
                }
            }
            msg!(cd, "setStageInputDescriptor:" => (), input => Id);
            let mut err = null_mut();
            p.capture[i] = msg!(device(), "newComputePipelineStateWithDescriptor:options:reflection:error:" => Id,
                cd => Id, 0 => usize, null_mut() => *mut Id, &mut err => *mut Id);
            if p.capture[i].is_null() {
                log!(
                    "[RED] %s vertex pipeline %s: %s",
                    label.as_ptr(),
                    (*p.vs.cast::<ShaderInfo>()).key.as_ptr(),
                    description(err)
                );
                return false;
            }
        }
        true
    }
}

fn layouts_match(a: &TessLayout, b: &TessLayout) -> bool {
    // Both modules assert the layout of the engine's tess_layout record.
    unsafe { feo_vk_pipe_match(&*(&raw const *a).cast(), &*(&raw const *b).cast()) != 0 }
}
unsafe fn tessellate(
    p: &mut Pipeline,
    pd: Id,
    vd: Id,
    stages: [Option<&Stage>; 3],
    points: u32,
) -> bool {
    unsafe {
        let [Some(vs), Some(cs), Some(es)] = stages else {
            return false;
        };
        if !(1..=32).contains(&points) || p.eds & 4 != 0 {
            return false;
        }
        p.tc = cs.info().cast();
        p.te = es.info().cast();
        let (Some(v), Some(c), Some(e)) = (
            p.vs.cast::<ShaderInfo>().as_ref(),
            p.tc.cast::<ShaderInfo>().as_ref(),
            p.te.cast::<ShaderInfo>().as_ref(),
        ) else {
            return false;
        };
        if v.tess_input.stride == 0
            || c.tess_points == 0
            || e.tess_points != 0
            || c.tess_domain != e.tess_domain
            || !layouts_match(&v.tess_input, &c.tess_input)
            || !layouts_match(&c.tess_control, &e.tess_control)
            || !layouts_match(&c.tess_patch, &e.tess_patch)
        {
            return false;
        }
        let vertex = vs.variant(v, "_tv");
        let control = cs.function(c);
        let eval = es.variant(e, &format!("_te{}", c.tess_points));
        let vertex = specialize(vs.library(v), vertex, vs.spec);
        let control = specialize(cs.library(c), control, cs.spec);
        let eval = specialize(es.library(e), eval, es.spec);
        if vertex.is_null()
            || control.is_null()
            || eval.is_null()
            || !args_allowed(p.tc)
            || !args_allowed(p.te)
        {
            return false;
        }
        let mut err = null_mut();
        p.control = msg!(
            device(),
            "newComputePipelineStateWithFunction:error:" => Id,
            control => Id,
            &mut err => *mut Id,
        );
        if p.control.is_null() {
            log!(
                "[RED] tessellation control pipeline %s: %s",
                c.key.as_ptr(),
                description(err)
            );
            return false;
        }
        if !capture(p, vd, vertex, c"tessellation") {
            return false;
        }
        msg!(pd, "setVertexFunction:" => (), eval => Id);
        msg!(pd, "setTessellationPartitionMode:" => (), c.tess_partition as usize => usize);
        // Evaluation flips clip-space Y, so reverse generated winding.
        msg!(pd, "setTessellationOutputWindingOrder:" => (), usize::from(c.tess_winding == 1) => usize);
        msg!(pd, "setMaxTessellationFactor:" => (), 64 => usize);
        msg!(pd, "setTessellationFactorStepFunction:" => (), 1 => usize);
        p.input_points = points;
        feo_vk_ab_init(p, 3, vertex, p.vs) != 0
            && feo_vk_ab_init(p, 4, control, p.tc) != 0
            && feo_vk_ab_init(p, 5, eval, p.te) != 0
    }
}

unsafe fn rasterize(p: &mut Pipeline, ci: &Graphics, pd: Id, topology: u32) {
    unsafe {
        let mut state: RasterPlan = std::mem::zeroed();
        feo_vk_pipe_raster(p, ci, topology, &mut state);
        if state.topology != 0 {
            msg!(pd, "setInputPrimitiveTopology:" => (), state.topology as usize => usize);
        }
        if p.fan != 0 {
            crate::vk_host::FAN_PIPES.fetch_add(1, SeqCst);
        }
        if state.discard != 0 {
            msg!(pd, "setRasterizationEnabled:" => (), false => bool);
        }
        msg!(pd, "setRasterSampleCount:" => (), state.samples as usize => usize);
        msg!(pd, "setAlphaToCoverageEnabled:" => (), state.coverage != 0 => bool);
        let colors = msg!(pd, "colorAttachments" => Id);
        for (i, c) in state.colors.iter().enumerate() {
            if c.active == 0 {
                continue;
            }
            let ca = index(colors, i);
            msg!(ca, "setPixelFormat:" => (), c.pixel as usize => usize);
            if c.mask != u32::MAX {
                msg!(ca, "setWriteMask:" => (), c.mask as usize => usize);
            }
            if c.blend == 0 {
                continue;
            }
            msg!(ca, "setBlendingEnabled:" => (), true => bool);
            msg!(ca, "setSourceRGBBlendFactor:" => (), c.src as usize => usize);
            msg!(ca, "setDestinationRGBBlendFactor:" => (), c.dst as usize => usize);
            msg!(ca, "setRgbBlendOperation:" => (), c.op as usize => usize);
            msg!(ca, "setSourceAlphaBlendFactor:" => (), c.src_a as usize => usize);
            msg!(ca, "setDestinationAlphaBlendFactor:" => (), c.dst_a as usize => usize);
            msg!(ca, "setAlphaBlendOperation:" => (), c.op_a as usize => usize);
        }
        if p.has_depth != 0 {
            msg!(pd, "setDepthAttachmentPixelFormat:" => (), state.depth as usize => usize);
        }
        if p.has_stencil != 0 {
            msg!(pd, "setStencilAttachmentPixelFormat:" => (), state.stencil as usize => usize);
        }
        p.dss = if (p.has_depth != 0 || p.has_stencil != 0) && !ci.depth.is_null() {
            let depth = (p.has_depth != 0 && p.test != 0).then_some((p.compare, p.write != 0));
            let faces = (p.has_stencil != 0 && p.stencil != 0).then_some((&p.front, &p.back));
            depth_state(depth, faces)
        } else {
            retain(dss_off())
        };
    }
}

unsafe fn mesh_pipeline(pd: Id, mesh: Id, error: *mut Id) -> Id {
    unsafe {
        let mpd = temporary(c"MTLMeshRenderPipelineDescriptor");
        msg!(mpd, "setMeshFunction:" => (), mesh => Id);
        let fs = if msg!(pd, "isRasterizationEnabled" => bool) {
            msg!(pd, "fragmentFunction" => Id)
        } else {
            null_mut()
        };
        msg!(mpd, "setFragmentFunction:" => (), fs => Id);
        msg!(mpd, "setRasterSampleCount:" => (), msg!(pd, "rasterSampleCount" => usize) => usize);
        msg!(mpd, "setAlphaToCoverageEnabled:" => (), msg!(pd, "isAlphaToCoverageEnabled" => bool) => bool);
        msg!(mpd, "setAlphaToOneEnabled:" => (), msg!(pd, "isAlphaToOneEnabled" => bool) => bool);
        let old = msg!(pd, "colorAttachments" => Id);
        let new = msg!(mpd, "colorAttachments" => Id);
        for i in 0..8 {
            msg!(new, "setObject:atIndexedSubscript:" => (), index(old, i) => Id, i => usize);
        }
        msg!(mpd, "setDepthAttachmentPixelFormat:" => (), msg!(pd, "depthAttachmentPixelFormat" => usize) => usize);
        msg!(mpd, "setStencilAttachmentPixelFormat:" => (), msg!(pd, "stencilAttachmentPixelFormat" => usize) => usize);
        msg!(
            device(),
            "newRenderPipelineStateWithMeshDescriptor:options:reflection:error:" => Id,
            mpd => Id,
            0 => usize,
            null_mut() => *mut Id,
            error => *mut Id,
        )
    }
}

unsafe fn graphics(p: &mut Pipeline, ci: &Graphics) {
    unsafe {
        let pd = temporary(c"MTLRenderPipelineDescriptor");
        let dual = feo_vk_pipe_dual(ci.blend) != 0;
        let topology = ci.assembly.as_ref().map_or(TRIANGLES, |a| a.topology);
        let tess = topology == PATCHES;
        let mut lacking = false;
        let mut geom_vp = 0;
        let mut geometry = None;
        let mut stages = [None; 3];
        let records = if ci.count == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(ci.stages.cast::<Stage>(), ci.count as usize)
        };
        for stage in records.iter().filter(|s| s.kind == GEOMETRY) {
            if let Some(info) = stage.info().as_ref() {
                if info.geom_vp != 0 {
                    geom_vp = info.geom_vp;
                } else if info.geom_in != 0 && !tess {
                    geometry = Some(stage);
                }
            }
        }
        let geom = geometry.is_some();
        let mut keys = [0i8; 64];
        for (i, stage) in records.iter().enumerate() {
            match stage.kind {
                VERTEX => {
                    stages[0] = Some(stage);
                    let si = stage.info();
                    let mut function = stage.function(si);
                    if geom_vp != 0 {
                        function = if !function.is_null()
                            && topology == TRIANGLES
                            && feo_vk_viewports() > 1
                        {
                            stage.variant(si, &format!("_vp{}", geom_vp - 1))
                        } else {
                            null_mut()
                        };
                        if function.is_null() {
                            log!(
                                "[RED] geometry viewport lowering unavailable for vertex shader %s at location %d (topology %d)",
                                stage.key(),
                                geom_vp - 1,
                                topology
                            );
                        }
                    }
                    let function = specialize(stage.library(si), function, stage.spec);
                    msg!(pd, "setVertexFunction:" => (), function => Id);
                    p.vs = si.cast();
                }
                FRAGMENT => {
                    let si = stage.info();
                    let function = stage.fragment(si, dual);
                    msg!(pd, "setFragmentFunction:" => (), function => Id);
                    p.fs = si.cast();
                    lacking |= msg!(pd, "fragmentFunction" => Id).is_null();
                }
                TESS_CONTROL if tess => stages[1] = Some(stage),
                TESS_EVAL if tess => stages[2] = Some(stage),
                GEOMETRY if geom => p.gs = stage.info().cast(),
                GEOMETRY if geom_vp != 0 => {}
                _ => {
                    warn_once!("shader stage %#x not implemented", stage.kind);
                    lacking |= tess;
                }
            }
            if i != 0 {
                strlcat(keys.as_mut_ptr(), c" ".as_ptr(), keys.len());
            }
            strlcat(keys.as_mut_ptr(), stage.key().cast(), keys.len());
        }
        strlcpy(p.keys.as_mut_ptr().cast(), keys.as_ptr(), p.keys.len());
        if msg!(pd, "vertexFunction" => Id).is_null() {
            log!(
                "[RED] pipeline has no usable vertex shader (%s)",
                keys.as_ptr()
            );
            return;
        }
        // Requested, missing fragment functions must never silently turn a
        // color pipeline into a successful depth-only pipeline.
        if lacking {
            olog!("pipeline %s not built: a stage is missing", keys.as_ptr());
            return;
        }
        if !args_allowed(p.vs) || !args_allowed(p.fs) {
            return;
        }
        let mut vertex: VertexPlan = std::mem::zeroed();
        let vs_info = p.vs.cast::<ShaderInfo>().as_ref();
        let (res, count) = vs_info.map_or((null(), 0), |s| (s.res.cast_const().cast(), s.nres));
        if feo_vk_pipe_vertex(p, ci, i32::from(tess || geom), res, count, &mut vertex) == 0 {
            return;
        }
        let vd = vertex_descriptor(&vertex);
        let mut geom_vertex = null_mut();
        let mut mesh = null_mut();
        if tess {
            let points = ci
                .tess
                .cast::<Tessellation>()
                .as_ref()
                .map_or(0, |t| t.points);
            if !tessellate(p, pd, vd, stages, points) {
                log!(
                    "[RED] tessellation pipeline %s: stages or patch layouts not supported",
                    keys.as_ptr()
                );
                return;
            }
            p.prim = 3;
        } else if let Some(gs) = geometry {
            let parts = stages[0]
                .zip(vs_info)
                .zip(p.gs.cast::<ShaderInfo>().as_ref());
            let Some(((vs, v), g)) = parts.filter(|((_, v), g)| {
                v.geom_vtx.stride != 0 && g.geom_in != 0 && args_allowed(p.gs)
            }) else {
                log!(
                    "[RED] geometry pipeline %s: vertex capture or geometry mesh shader unavailable",
                    keys.as_ptr()
                );
                return;
            };
            geom_vertex = specialize(vs.library(v), vs.variant(v, "_tv"), vs.spec);
            mesh = specialize(gs.library(g), gs.function(g), gs.spec);
            if geom_vertex.is_null() || mesh.is_null() || !capture(p, vd, geom_vertex, c"geometry")
            {
                log!(
                    "[RED] geometry pipeline %s: capture or mesh function unavailable",
                    keys.as_ptr()
                );
                return;
            }
            p.prim = feo_vk_pipe_primitive(topology, &mut p.fan);
            p.geom = 1;
        } else {
            msg!(pd, "setVertexDescriptor:" => (), vd => Id);
            p.prim = feo_vk_pipe_primitive(topology, &mut p.fan);
        }
        rasterize(p, ci, pd, topology);
        if feo_vk_pipe_views(p, ci.viewport, vertex.dynamic, feo_vk_viewports()) == 0 {
            return;
        }
        let mut err = null_mut();
        p.pso = if geom {
            mesh_pipeline(pd, mesh, &mut err)
        } else {
            msg!(device(), "newRenderPipelineStateWithDescriptor:error:" => Id, pd => Id, &mut err => *mut Id)
        };
        if p.pso.is_null() {
            static FAILURES: AtomicUsize = AtomicUsize::new(0);
            if FAILURES.fetch_add(1, Relaxed) < 20 {
                log!(
                    "[RED] cannot build the pipeline (%s): %s",
                    keys.as_ptr(),
                    description(err)
                );
            }
            return;
        }
        let ready = if geom {
            feo_vk_ab_init(p, 3, geom_vertex, p.vs) != 0 && feo_vk_ab_init(p, 6, mesh, p.gs) != 0
        } else {
            tess || feo_vk_ab_init(p, 0, msg!(pd, "vertexFunction" => Id), p.vs) != 0
        };
        if !ready || feo_vk_ab_init(p, 1, msg!(pd, "fragmentFunction" => Id), p.fs) == 0 {
            release(std::mem::replace(&mut p.pso, null_mut()));
            feo_vk_ab_free(p);
            log!(
                "[RED] graphics pipeline %s refused: argument-buffer initialization failed",
                keys.as_ptr()
            );
            return;
        }
        N_PSO.fetch_add(1, SeqCst);
        if geom_vp != 0 {
            olog!(
                "geometry viewport pipeline %s uses location %d and %u viewport(s)",
                keys.as_ptr(),
                geom_vp - 1,
                p.nviewport
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pipe_graphics(p: *mut Pipeline, ci: &Graphics) -> *mut Pipeline {
    pool(|| unsafe { graphics(&mut *p, ci) });
    p
}

unsafe fn compute(p: &mut Pipeline, stage: &Stage) {
    unsafe {
        let key = stage.key();
        strlcpy(p.keys.as_mut_ptr().cast(), key.cast(), p.keys.len());
        let info = stage.info();
        let function = stage.function(info);
        let Some(si) = info
            .as_ref()
            .filter(|s| stage.kind == COMPUTE && !function.is_null() && s.comp != 0)
        else {
            log!(
                "[RED] compute pipeline: shader %s is not a compute shader of the library",
                key
            );
            return;
        };
        p.cs = info.cast();
        p.workgroup = si.wg.map(usize::from);
        if !args_allowed(p.cs) {
            let tier = if ARGUMENT_TIER.load(Acquire) == 1 {
                c"Tier2"
            } else {
                c"Tier1"
            };
            log!(
                "[RED] compute pipeline %s refused: argument buffers require Metal Tier2 (device %s)",
                key,
                tier.as_ptr()
            );
            return;
        }
        let function = specialize(stage.library(info), function, stage.spec);
        let mut err = null_mut();
        if !function.is_null() {
            p.cpso = msg!(
                device(),
                "newComputePipelineStateWithFunction:error:" => Id,
                function => Id,
                &mut err => *mut Id,
            );
        }
        if p.cpso.is_null() {
            let reason = if err.is_null() {
                c"no function".as_ptr()
            } else {
                description(err)
            };
            log!(
                "[RED] cannot build the compute pipeline (%s): %s",
                key,
                reason
            );
            return;
        }
        // Reducing the group size would change gl_LocalInvocationID.
        let [w, h, d] = p.workgroup;
        let limit = msg!(p.cpso, "maxTotalThreadsPerThreadgroup" => usize);
        if w * h * d > limit {
            log!(
                "[RED] compute pipeline %s refused: local size %lux%lux%lu exceeds the %lu threads per threadgroup Metal allows",
                key,
                w,
                h,
                d,
                limit
            );
            release(std::mem::replace(&mut p.cpso, null_mut()));
            return;
        }
        if feo_vk_ab_init(p, 2, function, p.cs) == 0 {
            release(std::mem::replace(&mut p.cpso, null_mut()));
            feo_vk_ab_free(p);
            log!(
                "[RED] compute pipeline %s refused: argument-buffer initialization failed",
                key
            );
            return;
        }
        N_PSO.fetch_add(1, SeqCst);
        olog!(
            "compute pipeline %s, local size %lux%lux%lu",
            key,
            w,
            h,
            limit
        );
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_pipe_compute(p: *mut Pipeline, ci: &Compute) -> *mut Pipeline {
    pool(|| unsafe {
        compute(&mut *p, &*(&raw const ci.stage).cast::<Stage>());
    });
    p
}
