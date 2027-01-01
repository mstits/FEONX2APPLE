// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Project Metal 4 pipeline descriptors into the dictionaries consumed by the
//! offline compiler. The caller supplies an autorelease pool for one export.
//! Intermediate Foundation objects are borrowed until then. The completed
//! dictionary crosses back to ARC at +1, as do the resolved function names
//! crossing the other way.
use std::{
    ffi::{CStr, c_char, c_void},
    sync::OnceLock,
};

type Id = *mut c_void;
type Name = &'static CStr;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
}
unsafe extern "C-unwind" {
    fn feo_late_export_function(export: Id, function: Id) -> Id;
}

// All message signatures are fixed. In particular, BOOL results occupy
// one byte on arm64, whereas NSUInteger and Metal enums occupy eight.
macro_rules! send {
    ($receiver:expr, $sel:literal $(, $ty:ty => $arg:expr)*; $ret:ty) => {{
        static SELECTOR: OnceLock<usize> = OnceLock::new();
        let sel=*SELECTOR.get_or_init(||unsafe {sel_registerName($sel.as_ptr()) as usize}) as Id;
        let send: unsafe extern "C-unwind" fn(Id,Id $(,$ty)*) -> $ret =
            unsafe {std::mem::transmute(objc_msgSend as unsafe extern "C" fn())};
        let obj=$receiver;
        unsafe {send(obj,sel $(,$arg)*)}
    }};
}
macro_rules! class {
    ($name:literal) => {{
        static CLASS: OnceLock<usize> = OnceLock::new();
        *CLASS.get_or_init(|| unsafe { objc_getClass($name.as_ptr()) as usize }) as Id
    }};
}

fn text(value: Name) -> Id {
    send!(class!(c"NSString"), c"stringWithUTF8String:", *const c_char => value.as_ptr(); Id)
}
fn number(n: usize) -> Id {
    send!(class!(c"NSNumber"), c"numberWithUnsignedLongLong:", u64 => n as u64; Id)
}
fn boolean(n: bool) -> Id {
    send!(class!(c"NSNumber"), c"numberWithBool:", bool => n; Id)
}

#[derive(Clone, Copy)]
struct Fields(Id);
impl Fields {
    fn new() -> Self {
        Self(send!(class!(c"NSMutableDictionary"), c"dictionary";Id))
    }
    fn put(self, key: Name, value: Id) {
        let key = text(key);
        send!(self.0,c"setObject:forKey:",Id=>value,Id=>key;());
    }
    fn name(self, key: Name, value: Name) {
        self.put(key, text(value));
    }
    fn nondefault(self, key: Name, value: usize, default: usize) {
        if value != default {
            self.put(key, number(value));
        }
    }
    fn flag(self, key: Name, enabled: bool) {
        if enabled {
            self.put(key, boolean(true));
        }
    }
    fn function(self, ctx: Id, fd: Id, key: Name, required: bool) -> Option<()> {
        if fd.is_null() {
            return (!required).then_some(());
        }
        let name = unsafe { feo_late_export_function(ctx, fd) };
        if name.is_null() {
            return None;
        }
        self.put(key, name);
        unsafe { objc_release(name) };
        Some(())
    }
}

// A hole before the last occupied slot must be an empty dictionary. A
// trailing run of holes must disappear, even if it occupies the entire row.
fn slots<const N: usize>(out: Fields, key: Name, items: [Option<Fields>; N]) {
    if let Some(last) = items.iter().rposition(Option::is_some) {
        let arr = send!(class!(c"NSMutableArray"),c"arrayWithCapacity:",usize=>last+1;Id);
        for item in &items[..=last] {
            let field = item.unwrap_or_else(Fields::new);
            send!(arr,c"addObject:",Id=>field.0;());
        }
        out.put(key, arr);
    }
}

fn vertex_format(v: usize) -> Option<Name> {
    const FORMATS: [Name; 43] = [
        c"Invalid",
        c"UChar2",
        c"UChar3",
        c"UChar4",
        c"Char2",
        c"Char3",
        c"Char4",
        c"UChar2Normalized",
        c"UChar3Normalized",
        c"UChar4Normalized",
        c"Char2Normalized",
        c"Char3Normalized",
        c"Char4Normalized",
        c"UShort2",
        c"UShort3",
        c"UShort4",
        c"Short2",
        c"Short3",
        c"Short4",
        c"UShort2Normalized",
        c"UShort3Normalized",
        c"UShort4Normalized",
        c"Short2Normalized",
        c"Short3Normalized",
        c"Short4Normalized",
        c"Half2",
        c"Half3",
        c"Half4",
        c"Float",
        c"Float2",
        c"Float3",
        c"Float4",
        c"Int",
        c"Int2",
        c"Int3",
        c"Int4",
        c"UInt",
        c"UInt2",
        c"UInt3",
        c"UInt4",
        c"Int1010102Normalized",
        c"UInt1010102Normalized",
        c"UChar4Normalized_BGRA",
    ];
    const SCALARS: [Name; 10] = [
        c"UChar",
        c"Char",
        c"UCharNormalized",
        c"CharNormalized",
        c"UShort",
        c"Short",
        c"UShortNormalized",
        c"ShortNormalized",
        c"Half",
        c"FloatRG11B10",
    ];
    match v {
        0..=42 => Some(FORMATS[v]),
        45..=54 => Some(SCALARS[v - 45]),
        _ => None,
    }
}
fn pixel_format(v: usize) -> Option<Name> {
    Some(match v {
        0 => c"Invalid",
        1 => c"A8Unorm",
        10 => c"R8Unorm",
        11 => c"R8Unorm_sRGB",
        12 => c"R8Snorm",
        13 => c"R8Uint",
        14 => c"R8Sint",
        20 => c"R16Unorm",
        22 => c"R16Snorm",
        23 => c"R16Uint",
        24 => c"R16Sint",
        25 => c"R16Float",
        30 => c"RG8Unorm",
        31 => c"RG8Unorm_sRGB",
        32 => c"RG8Snorm",
        33 => c"RG8Uint",
        34 => c"RG8Sint",
        40 => c"B5G6R5Unorm",
        41 => c"A1BGR5Unorm",
        42 => c"ABGR4Unorm",
        43 => c"BGR5A1Unorm",
        53 => c"R32Uint",
        54 => c"R32Sint",
        55 => c"R32Float",
        60 => c"RG16Unorm",
        62 => c"RG16Snorm",
        63 => c"RG16Uint",
        64 => c"RG16Sint",
        65 => c"RG16Float",
        70 => c"RGBA8Unorm",
        71 => c"RGBA8Unorm_sRGB",
        72 => c"RGBA8Snorm",
        73 => c"RGBA8Uint",
        74 => c"RGBA8Sint",
        80 => c"BGRA8Unorm",
        81 => c"BGRA8Unorm_sRGB",
        90 => c"RGB10A2Unorm",
        91 => c"RGB10A2Uint",
        92 => c"RG11B10Float",
        93 => c"RGB9E5Float",
        94 => c"BGR10A2Unorm",
        103 => c"RG32Uint",
        104 => c"RG32Sint",
        105 => c"RG32Float",
        110 => c"RGBA16Unorm",
        112 => c"RGBA16Snorm",
        113 => c"RGBA16Uint",
        114 => c"RGBA16Sint",
        115 => c"RGBA16Float",
        123 => c"RGBA32Uint",
        124 => c"RGBA32Sint",
        125 => c"RGBA32Float",
        263 => c"Unspecialized",
        552 => c"BGRA10_XR",
        553 => c"BGRA10_XR_sRGB",
        554 => c"BGR10_XR",
        555 => c"BGR10_XR_sRGB",
        _ => return None,
    })
}

fn mask(v: usize) -> Name {
    const MASKS: [Name; 16] = [
        c"None",
        c"Alpha",
        c"Blue",
        c"Blue Alpha",
        c"Green",
        c"Green Alpha",
        c"Green Blue",
        c"Green Blue Alpha",
        c"Red",
        c"Red Alpha",
        c"Red Blue",
        c"Red Blue Alpha",
        c"Red Green",
        c"Red Green Alpha",
        c"Red Green Blue",
        c"Red Green Blue Alpha",
    ];
    match v {
        16 => c"Unspecialized",
        15 => c"All",
        _ => MASKS[v & 15],
    }
}
const STEPS: [Name; 5] = [
    c"Constant",
    c"PerVertex",
    c"PerInstance",
    c"PerPatch",
    c"PerPatchControlPoint",
];
const TOPOLOGIES: [Name; 4] = [c"Unspecified", c"Point", c"Line", c"Triangle"];
const FACTORS: [Name; 20] = [
    c"Zero",
    c"One",
    c"SourceColor",
    c"OneMinusSourceColor",
    c"SourceAlpha",
    c"OneMinusSourceAlpha",
    c"DestinationColor",
    c"OneMinusDestinationColor",
    c"DestinationAlpha",
    c"OneMinusDestinationAlpha",
    c"SourceAlphaSaturated",
    c"BlendColor",
    c"OneMinusBlendColor",
    c"BlendAlpha",
    c"OneMinusBlendAlpha",
    c"Source1Color",
    c"OneMinusSource1Color",
    c"Source1Alpha",
    c"OneMinusSource1Alpha",
    c"Unspecialized",
];
const OPERATIONS: [Name; 6] = [
    c"Add",
    c"Subtract",
    c"ReverseSubtract",
    c"Min",
    c"Max",
    c"Unspecialized",
];
const BLEND_KEYS: [Name; 6] = [
    c"source_rgb_blend_factor",
    c"destination_rgb_blend_factor",
    c"rgb_blend_operation",
    c"source_alpha_blend_factor",
    c"destination_alpha_blend_factor",
    c"alpha_blend_operation",
];

fn colors(out: Fields, array: Id) -> Option<()> {
    let mut list = [None; 8];
    for (idx, slot) in list.iter_mut().enumerate() {
        let a = send!(array,c"objectAtIndexedSubscript:",usize=>idx;Id);
        let pixel = send!(a,c"pixelFormat";usize);
        if pixel == 0 {
            continue;
        }
        let fields = Fields::new();
        fields.name(c"pixel_format", pixel_format(pixel)?);
        if pixel == 263 {
            for key in [c"write_mask", c"blending_state"]
                .into_iter()
                .chain(BLEND_KEYS)
            {
                fields.name(key, c"Unspecialized");
            }
        } else {
            fields.name(c"write_mask", mask(send!(a,c"writeMask";usize)));
            match send!(a,c"blendingState";usize) {
                1 => {
                    fields.name(c"blending_state", c"Enabled");
                    let values = [
                        FACTORS.get(send!(a,c"sourceRGBBlendFactor";usize))?,
                        FACTORS.get(send!(a,c"destinationRGBBlendFactor";usize))?,
                        OPERATIONS.get(send!(a,c"rgbBlendOperation";usize))?,
                        FACTORS.get(send!(a,c"sourceAlphaBlendFactor";usize))?,
                        FACTORS.get(send!(a,c"destinationAlphaBlendFactor";usize))?,
                        OPERATIONS.get(send!(a,c"alphaBlendOperation";usize))?,
                    ];
                    for (key, value) in BLEND_KEYS.into_iter().zip(values) {
                        fields.name(key, value);
                    }
                }
                2 => fields.name(c"blending_state", c"Unspecialized"),
                _ => (),
            }
        }
        *slot = Some(fields);
    }
    slots(out, c"color_attachments", list);
    Some(())
}

fn vertex(out: Fields, descriptor: Id) -> Option<()> {
    if descriptor.is_null() {
        return Some(());
    }
    let attrs = send!(descriptor,c"attributes";Id);
    let layouts = send!(descriptor,c"layouts";Id);
    let mut attributes = [None; 31];
    let mut buffers = [None; 31];
    for i in 0..31 {
        let a = send!(attrs,c"objectAtIndexedSubscript:",usize=>i;Id);
        let format = send!(a,c"format";usize);
        if format != 0 {
            let fields = Fields::new();
            fields.name(c"format", vertex_format(format)?);
            fields.nondefault(c"offset", send!(a,c"offset";usize), 0);
            fields.nondefault(c"buffer_index", send!(a,c"bufferIndex";usize), 0);
            attributes[i] = Some(fields);
        }
        let l = send!(layouts,c"objectAtIndexedSubscript:",usize=>i;Id);
        let stride = send!(l,c"stride";usize);
        let step = send!(l,c"stepFunction";usize);
        let rate = send!(l,c"stepRate";usize);
        if stride != 0 || step != 1 || rate != 1 {
            let fields = Fields::new();
            fields.nondefault(c"stride", stride, 0);
            if step != 1 {
                fields.name(c"step_function", STEPS.get(step)?);
            }
            fields.nondefault(c"step_rate", rate, 1);
            buffers[i] = Some(fields);
        }
    }
    if attributes.iter().chain(&buffers).any(Option::is_some) {
        let fields = Fields::new();
        slots(fields, c"attributes", attributes);
        slots(fields, c"layouts", buffers);
        out.put(c"vertex_descriptor", fields.0);
    }
    Some(())
}

fn project(ctx: Id, d: Id, kind: i32) -> Option<Fields> {
    let out = Fields::new();
    match kind {
        0 => {
            out.function(
                ctx,
                send!(d,c"vertexFunctionDescriptor";Id),
                c"vertex_function_descriptor",
                true,
            )?;
            out.function(
                ctx,
                send!(d,c"fragmentFunctionDescriptor";Id),
                c"fragment_function_descriptor",
                false,
            )?;
            vertex(out, send!(d,c"vertexDescriptor";Id))?;
            let topology = send!(d,c"inputPrimitiveTopology";usize);
            if topology != 0 {
                out.name(c"input_primitive_topology", TOPOLOGIES.get(topology)?);
            }
        }
        1 => {
            out.function(
                ctx,
                send!(d,c"meshFunctionDescriptor";Id),
                c"mesh_function_descriptor",
                true,
            )?;
            out.function(
                ctx,
                send!(d,c"objectFunctionDescriptor";Id),
                c"object_function_descriptor",
                false,
            )?;
            out.function(
                ctx,
                send!(d,c"fragmentFunctionDescriptor";Id),
                c"fragment_function_descriptor",
                false,
            )?;
            out.nondefault(
                c"max_total_threads_per_object_threadgroup",
                send!(d,c"maxTotalThreadsPerObjectThreadgroup";usize),
                0,
            );
            out.nondefault(
                c"max_total_threads_per_mesh_threadgroup",
                send!(d,c"maxTotalThreadsPerMeshThreadgroup";usize),
                0,
            );
            out.nondefault(
                c"payload_memory_length",
                send!(d,c"payloadMemoryLength";usize),
                0,
            );
            out.nondefault(
                c"max_total_threadgroups_per_mesh_grid",
                send!(d,c"maxTotalThreadgroupsPerMeshGrid";usize),
                0,
            );
            out.flag(
                c"object_threadgroup_size_is_multiple_of_thread_execution_width",
                send!(d,c"objectThreadgroupSizeIsMultipleOfThreadExecutionWidth";bool),
            );
            out.flag(
                c"mesh_threadgroup_size_is_multiple_of_thread_execution_width",
                send!(d,c"meshThreadgroupSizeIsMultipleOfThreadExecutionWidth";bool),
            );
        }
        2 => {
            out.function(
                ctx,
                send!(d,c"computeFunctionDescriptor";Id),
                c"compute_function_descriptor",
                true,
            )?;
            out.nondefault(
                c"max_total_threads_per_threadgroup",
                send!(d,c"maxTotalThreadsPerThreadgroup";usize),
                0,
            );
            out.flag(
                c"threadgroup_size_is_multiple_of_thread_execution_width",
                send!(d,c"threadGroupSizeIsMultipleOfThreadExecutionWidth";bool),
            );
            return Some(out);
        }
        _ => return None,
    }
    let amplification = send!(d,c"maxVertexAmplificationCount";usize);
    if amplification > 1 {
        out.put(c"max_vertex_amplification_count", number(amplification));
    }
    if !send!(d,c"isRasterizationEnabled";bool) {
        out.put(c"rasterization_enabled", boolean(false));
    }
    if send!(d,c"alphaToCoverageState";usize) == 1 {
        out.name(c"alpha_to_coverage_state", c"Enabled");
    }
    if send!(d,c"alphaToOneState";usize) == 1 {
        out.name(c"alpha_to_one_state", c"Enabled");
    }
    let samples = send!(d,c"rasterSampleCount";usize);
    if samples > 1 {
        out.put(c"raster_sample_count", number(samples));
    }
    if send!(d,c"colorAttachmentMappingState";usize) == 1 {
        out.name(c"color_attachment_mapping_state", c"Inherited");
    }
    colors(out, send!(d,c"colorAttachments";Id))?;
    Some(out)
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_late_export(ctx: Id, d: Id, kind: i32) -> Id {
    // The ARC bridge validates the runtime class before choosing kind.
    match project(ctx, d, kind) {
        Some(fields) => unsafe { objc_retain(fields.0) },
        None => std::ptr::null_mut(),
    }
}
