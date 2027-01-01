// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Build render descriptors and select compatible vertex/fragment entry
//! points before handing them to Metal's classic and Metal 4 compilers.
use core::ffi::c_void;

#[repr(C)]
struct Key {
    shaders: [*const c_void; 2],
    colors: [u32; 8],
    depth: u32,
    stencil: u32,
    samples: u32,
    enabled: u32,
    channels: u32,
    coverage: u32,
    bindings: [core::mem::MaybeUninit<u8>; 264],
    marker: *const c_void,
    alpha: u32,
    logic: u32,
    high: [u32; 16],
    flags: [u8; 3],
    icb: u8,
    early_read_only: u8,
    pool: u8,
    sparse: u8,
    bias: u8,
}
const _: () = {
    assert!(size_of::<Key>() == 424 && core::mem::offset_of!(Key, marker) == 336);
    assert!(core::mem::offset_of!(Key, bias) == 423);
};

impl Key {
    fn targets(&self) -> u32 {
        self.colors
            .iter()
            .enumerate()
            .fold(0, |mask, (i, &f)| mask | (u32::from(f != 0) << i))
    }
    fn early(&self, merged: i32, readonly: u8) -> bool {
        merged == 0
            && self.coverage == 0
            && self.alpha == 0
            && self.logic == 0
            && (self.depth != 0 || self.stencil != 0)
            && (readonly == 0 || self.early_read_only != 0)
    }
}

fn prefixes(input: &[u8]) -> Vec<Vec<u8>> {
    let mut all = Vec::new();
    let mut rest = input;
    while !rest.is_empty() && all.len() < 6 {
        let n = rest.iter().position(|&c| c == b',').unwrap_or(rest.len());
        all.push(rest[..n.min(23)].to_vec());
        if n == rest.len() {
            break;
        }
        rest = &rest[n + 1..];
    }
    all
}

#[derive(Default)]
struct Factors {
    count: u8,
    second: bool,
}
impl Factors {
    fn add(&mut self, i: usize, source1: bool) -> bool {
        self.count += 1;
        self.second |= source1;
        (i != 0 && source1) || (self.second && self.count > 1)
    }
}

#[cfg(feo_host_msl)]
mod host {
    use super::*;
    use crate::metal_library::{
        Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
    };
    use core::{
        ffi::{CStr, c_char},
        ptr::null_mut,
    };
    use std::{ffi::CString, sync::OnceLock};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Color {
        mask: u8,
        enabled: u8,
        factors: [u8; 4],
        operations: [u8; 2],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Slot {
        stride: usize,
        offset: u32,
        rate: u32,
        format: u8,
        buffer: u8,
        step: u8,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Shader {
        base: Id,
        early: Id,
        tf: Id,
        geo: Id,
        discard: Id,
        key: *const c_char,
        attributes: *const c_void,
        count: i32,
        output: u32,
        colors: u32,
        mapping: u32,
        mesh: u8,
        layer: u8,
        alpha: u8,
        logic: u8,
        dual: u8,
        depth: u8,
        early_read_only: u8,
        prim_id: u8,
        color_known: u8,
        map_known: u8,
    }

    type Format = unsafe extern "C" fn(usize, i32, i32) -> usize;
    type Warning = unsafe extern "C" fn(i32, u32, u32, u32);

    #[repr(C)]
    struct Hooks {
        tf: *const c_void,
        geo: *const c_void,
        discard: *const c_void,
        amp: *const c_void,
        face: *const c_void,
        fields: unsafe extern "C" fn(Id) -> Shader,
        shadow: unsafe extern "C" fn(Id) -> Id,
        highlight: unsafe extern "C" fn(Id) -> Id,
        warning: unsafe extern "C" fn(i32, Id, *const Key, u32),
        classes: unsafe extern "C" fn(*const Key, Id, *mut u32) -> i32,
        reads: unsafe extern "C" fn(*const Key, i32) -> i32,
        metal4: unsafe extern "C" fn() -> i32,
        typed: unsafe extern "C" fn(Id, u32, i32, i32, i32, i32, u32) -> Id,
        alpha: unsafe extern "C" fn(Id, Id) -> Id,
        logic: unsafe extern "C" fn(Id, Id, u32) -> Id,
        bias_fs: unsafe extern "C" fn(u8) -> Id,
        bias_vs: unsafe extern "C" fn(Id, i32) -> Id,
        input: unsafe extern "C" fn(Id, *const Key, i32) -> i32,
        colors: unsafe extern "C" fn(*const Key, i32, i32, u32, u32, i32, i32, *mut Color),
        vertices:
            unsafe extern "C" fn(*const Key, *const c_void, i32, i32, *mut Slot, Format, Warning),
        format: Format,
        vertex_warning: Warning,
    }

    const _: () = {
        assert!(size_of::<Shader>() == 88 && size_of::<Hooks>() == 176);
        assert!(size_of::<Color>() == 8 && size_of::<Slot>() == 24);
    };

    struct Highlight {
        prefixes: Vec<Vec<u8>>,
        library: Owned,
    }
    // SAFETY: the initialized library is immutable and Metal allows function
    // creation on multiple pipeline workers. The cache holds its +1 for life.
    unsafe impl Send for Highlight {}
    unsafe impl Sync for Highlight {}

    unsafe fn highlight(h: &Hooks, d: Id, key: *const c_char) {
        static CACHE: OnceLock<Highlight> = OnceLock::new();
        let cache=CACHE.get_or_init(||{
            let input=std::env::var_os("DM_NVN_HILITE").unwrap_or_default();
            let prefixes=prefixes(input.as_encoded_bytes());
            let library=if prefixes.is_empty(){null_mut()}else{
                use std::fmt::Write;
                let mut source=String::from("#include <metal_stdlib>\nusing namespace metal;\nstruct O { float4 c0 [[color(0)]]; float4 c1 [[color(1)]]; float4 c2 [[color(2)]]; };\n");
                for (i,rgb) in ["1,0,1","0,1,0","0,1,1","1,1,0","0,0,1","1,1,1"].iter().enumerate(){
                    let c=format!("float4({rgb},1)");
                    writeln!(&mut source,"fragment O hl{i}() {{ return {{{c},{c},{c}}}; }}").unwrap();
                }
                unsafe {(h.highlight)(string(&CString::new(source).unwrap()))}
            };
            Highlight{prefixes,library:Owned(library)}
        });
        if cache.library.0.is_null() {
            return;
        }
        let key = unsafe { CStr::from_ptr(key) }.to_bytes();
        if let Some(i) = cache.prefixes.iter().position(|s| key.starts_with(s)) {
            unsafe {
                let name = string(&CString::new(format!("hl{i}")).unwrap());
                let function = Owned(send!(cache.library.0,c"newFunctionWithName:",Id=>name;Id));
                send!(d,c"setFragmentFunction:",Id=>function.0;());
            }
        }
    }

    unsafe fn at(array: Id, index: usize) -> Id {
        unsafe { send!(array,c"objectAtIndexedSubscript:",usize=>index;Id) }
    }

    // Guard all non-specialized build paths. A Source1 factor on any slot
    // above zero, or together with MRT, aborts in Metal's validator.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_src1_mrt(d: Id) -> i32 {
        unsafe {
            if d.is_null() || !send!(d,c"isRasterizationEnabled";bool) {
                return 0;
            }
            let mut factors = Factors::default();
            let attachments = send!(d,c"colorAttachments";Id);
            for i in 0..8 {
                let c = at(attachments, i);
                if c.is_null() || send!(c,c"pixelFormat";usize) == 0 {
                    continue;
                }
                let src1 = send!(c,c"isBlendingEnabled";bool)
                    && ((15..=18).contains(&send!(c,c"sourceRGBBlendFactor";usize))
                        || (15..=18).contains(&send!(c,c"destinationRGBBlendFactor";usize))
                        || (15..=18).contains(&send!(c,c"sourceAlphaBlendFactor";usize))
                        || (15..=18).contains(&send!(c,c"destinationAlphaBlendFactor";usize)));
                if factors.add(i, src1) {
                    return 1;
                }
            }
            0
        }
    }

    unsafe fn color_state(d: Id, k: &Key, colors: &[Color; 8]) {
        unsafe {
            let attachments = send!(d,c"colorAttachments";Id);
            for (i, v) in colors.iter().enumerate() {
                if k.colors[i] == 0 {
                    continue;
                }
                let c = at(attachments, i);
                send!(c,c"setPixelFormat:",usize=>k.colors[i] as usize;());
                send!(c,c"setWriteMask:",usize=>v.mask as usize;());
                if v.enabled == 0 {
                    continue;
                }
                send!(c,c"setBlendingEnabled:",bool=>true;());
                send!(c,c"setSourceRGBBlendFactor:",usize=>v.factors[0] as usize;());
                send!(c,c"setDestinationRGBBlendFactor:",usize=>v.factors[1] as usize;());
                send!(c,c"setSourceAlphaBlendFactor:",usize=>v.factors[2] as usize;());
                send!(c,c"setDestinationAlphaBlendFactor:",usize=>v.factors[3] as usize;());
                send!(c,c"setRgbBlendOperation:",usize=>v.operations[0] as usize;());
                send!(c,c"setAlphaBlendOperation:",usize=>v.operations[1] as usize;());
            }
            send!(d,c"setDepthAttachmentPixelFormat:",usize=>k.depth as usize;());
            send!(d,c"setStencilAttachmentPixelFormat:",usize=>k.stencil as usize;());
            if k.icb != 0 {
                send!(d,c"setSupportIndirectCommandBuffers:",bool=>true;());
            }
        }
    }

    unsafe fn vertex_state(d: Id, h: &Hooks, k: &Key, vs: Id, v: &Shader, capture: bool) {
        unsafe {
            if v.layer != 0 && k.marker != h.geo {
                let topology = match v.output {
                    1 => 1,
                    6 => 2,
                    _ => 3,
                };
                send!(d,c"setInputPrimitiveTopology:",usize=>topology;());
            }
            if k.marker == h.amp || k.marker == h.face {
                send!(d,c"setMaxVertexAmplificationCount:",usize=>2;());
            }
            if k.marker == h.face {
                send!(d,c"setLabel:",Id=>string(c"built whole, colour map inherited");());
            }
            if capture {
                let f = if k.marker == h.geo {
                    v.geo
                } else if k.marker == h.tf {
                    v.tf
                } else {
                    v.discard
                };
                send!(d,c"setVertexFunction:",Id=>f;());
            }
            let vd = send!(objc_getClass(c"MTLVertexDescriptor".as_ptr()),c"vertexDescriptor";Id);
            let mode = (h.input)(vs, k, i32::from(capture));
            let shadow = mode & 1;
            let bias = if k.bias != 0 {
                (h.bias_vs)(vs, shadow)
            } else {
                null_mut()
            };
            // vin_on can lazily populate vfn. Read the shadow after it returns.
            let alternate = if shadow != 0 {
                (h.shadow)(vs)
            } else {
                null_mut()
            };
            if !bias.is_null() || shadow != 0 {
                send!(d,c"setVertexFunction:",Id=>if bias.is_null(){alternate}else{bias};());
            }
            let mut slots = [Slot::default(); 31];
            (h.vertices)(
                k,
                v.attributes,
                v.count,
                mode,
                slots.as_mut_ptr(),
                h.format,
                h.vertex_warning,
            );
            let attrs = send!(vd,c"attributes";Id);
            let layouts = send!(vd,c"layouts";Id);
            for (i, s) in slots.iter().enumerate() {
                if s.format != 0 {
                    let a = at(attrs, i);
                    send!(a,c"setFormat:",usize=>s.format as usize;());
                    send!(a,c"setOffset:",usize=>s.offset as usize;());
                    send!(a,c"setBufferIndex:",usize=>s.buffer as usize;());
                }
                if s.stride != 0 {
                    let l = at(layouts, i);
                    send!(l,c"setStride:",usize=>s.stride;());
                    send!(l,c"setStepFunction:",usize=>s.step as usize;());
                    send!(l,c"setStepRate:",usize=>s.rate as usize;());
                }
            }
            send!(d,c"setVertexDescriptor:",Id=>vd;());
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_m3_descriptor(
        h: *const Hooks,
        key: *const Key,
        vs: Id,
        fs: Id,
        fragment: Id,
        merged: i32,
    ) -> Id {
        unsafe {
            let (h, k) = (&*h, &*key);
            let (fs, fragment) = if k.bias == 0 {
                (fs, fragment)
            } else {
                (null_mut(), (h.bias_fs)(k.bias))
            };
            let v = if vs.is_null() {
                Shader::default()
            } else {
                (h.fields)(vs)
            };
            let f = if fs.is_null() {
                Shader::default()
            } else {
                (h.fields)(fs)
            };
            let d = send!(objc_getClass(c"MTLRenderPipelineDescriptor".as_ptr()),c"new";Id);
            send!(d,c"setVertexFunction:",Id=>if v.mesh!=2 {v.base}else{null_mut()};());
            send!(d,c"setFragmentFunction:",Id=>if fragment.is_null(){f.base}else{fragment};());
            if !fs.is_null() {
                highlight(h, d, f.key);
            }
            let targets = k.targets();
            let original =
                !fs.is_null() && fragment.is_null() && send!(d,c"fragmentFunction";Id) == f.base;
            let dual = original
                && k.logic == 0
                && f.color_known != 0
                && f.colors & 2 != 0
                && (h.reads)(k, merged) != 0;
            let mut typed = false;
            let mut typed_alpha = false;
            let mut dual_fn = false;
            if original {
                let mut class = 0;
                let need = !dual && (h.classes)(k, fs, &mut class) != 0;
                let logic = k.logic != 0 && f.logic != 0;
                let second = dual && f.dual != 0;
                let no_depth = k.depth == 0 && f.depth != 0 && (h.metal4)() == 0;
                if need || logic || second || no_depth {
                    let alpha = k.alpha != 0 && f.alpha != 0;
                    let func = (h.typed)(
                        fs,
                        class,
                        alpha.into(),
                        logic.into(),
                        second.into(),
                        no_depth.into(),
                        targets,
                    );
                    if !func.is_null() {
                        send!(d,c"setFragmentFunction:",Id=>func;());
                        typed = true;
                        typed_alpha = alpha;
                        dual_fn = second;
                    } else if need && !second {
                        (h.warning)(152, fs, k, class);
                    }
                }
            }
            if dual && !dual_fn {
                (h.warning)(201, fs, k, 0);
            }
            if !fs.is_null() && k.alpha != 0 && !typed_alpha {
                if fragment.is_null() {
                    let af = (h.alpha)(fs, send!(d,c"fragmentFunction";Id));
                    if !af.is_null() {
                        send!(d,c"setFragmentFunction:",Id=>af;());
                    }
                } else {
                    (h.warning)(129, fs, k, 0);
                }
            }
            if !fs.is_null() && k.logic != 0 && !typed {
                if fragment.is_null() {
                    let lf = (h.logic)(fs, send!(d,c"fragmentFunction";Id), targets);
                    if !lf.is_null() {
                        send!(d,c"setFragmentFunction:",Id=>lf;());
                    }
                } else {
                    (h.warning)(136, fs, k, 0);
                }
            }
            let capture = !vs.is_null() && [h.tf, h.geo, h.discard].contains(&k.marker);
            if capture {
                send!(d,c"setFragmentFunction:",Id=>null_mut();());
                send!(d,c"setRasterizationEnabled:",bool=>false;());
            }
            if !f.early.is_null()
                && fragment.is_null()
                && send!(d,c"fragmentFunction";Id) == f.base
                && k.early(merged, f.early_read_only)
            {
                send!(d,c"setFragmentFunction:",Id=>f.early;());
            }
            send!(d,c"setRasterSampleCount:",usize=>k.samples.max(1) as usize;());
            send!(d,c"setAlphaToCoverageEnabled:",bool=>k.coverage!=0;());
            if f.prim_id != 0 {
                send!(d,c"setLabel:",Id=>string(c"built whole");());
            }
            let mut colors = [Color::default(); 8];
            let base = !fs.is_null() && fragment.is_null();
            (h.colors)(
                k,
                merged,
                i32::from(base && f.color_known != 0),
                f.colors,
                if base && f.map_known != 0 {
                    f.mapping
                } else {
                    u32::MAX
                },
                dual.into(),
                dual_fn.into(),
                colors.as_mut_ptr(),
            );
            color_state(d, k, &colors);
            if !vs.is_null() {
                vertex_state(d, h, k, vs, &v, capture);
            }
            d
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_masks_and_early_depth_gates() {
        for mask in 0..1024u32 {
            let mut key = unsafe { core::mem::zeroed::<Key>() };
            for (i, format) in key.colors.iter_mut().enumerate() {
                *format = if mask & (1 << i) != 0 { 70 } else { 0 };
            }
            key.depth = mask & 1;
            key.stencil = mask & 2;
            key.alpha = mask & 4;
            key.logic = mask & 8;
            key.coverage = mask & 16;
            key.early_read_only = (mask & 32) as u8;
            assert_eq!(key.targets(), mask & 255);
            assert_eq!(
                key.early(0, 1),
                mask & 32 != 0 && mask & 28 == 0 && mask & 3 != 0
            );
            assert!(!key.early(1, 0));
            let mut factors = Factors::default();
            let mut invalid = false;
            let source = (mask >> 5) as usize % 8;
            for i in 0..8 {
                if mask & (1 << i) != 0 {
                    invalid |= factors.add(i, i == source);
                }
            }
            assert_eq!(
                invalid,
                mask & (1 << source) != 0 && (source != 0 || (mask & 255).count_ones() > 1)
            );
        }
    }

    #[test]
    fn highlight_keys_follow_the_six_shader_limit() {
        assert!(prefixes(b"").is_empty());
        let p = prefixes(b"abc,,abcdefghijklmnopqrstuvwxyz,foo,bar,baz,skip,");
        assert_eq!(p.len(), 6);
        assert!(p[1].is_empty());
        assert_eq!(p[2], b"abcdefghijklmnopqrstuvw");
        assert_eq!(p[5], b"baz");
    }
}
