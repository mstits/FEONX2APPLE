// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL draw keys, Metal descriptor values and dynamic encoder state. The GL
//! guard owns these views for the duration of a call. Object references and
//! pipeline cache lifetimes remain entirely in the Metal bridge.
use std::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of},
    slice,
};

const COLORS: usize = 8;
const SLOTS: usize = 16;

#[repr(C)]
struct Stencil {
    function: u32,
    operations: [u32; 3],
    reference: i32,
    mask: u32,
    write_mask: u32,
}

// Read-only prefix of gl_state. The opaque ranges include C padding and
// object bindings that must never be read as initialized bytes.
#[repr(C)]
struct Raster {
    bindings_and_clear_color: MaybeUninit<[u8; 11656]>,
    blend_color: [f32; 4],
    clear_depth: f64,
    clear_stencil: i32,
    masks: [u8; COLORS],
    default_read: u8,
    default_draw: u32,
    depth_write: u8,
    depth: u8,
    blend: u8,
    cull: u8,
    scissor: u8,
    stencil: u8,
    offset_fill: u8,
    offset_line: u8,
    lines: u8,
    srgb: u8,
    clip: [u8; 8],
    origin: u32,
    clip_depth: u32,
    depth_function: u32,
    cull_face: u32,
    front: u32,
    factors: [u32; 4],
    equations: [u32; 2],
    sample_mask_on: u8,
    sample_mask: u32,
    restart: u8,
    restart_fixed: u8,
    restart_index: u32,
    faces: [Stencil; 2],
    viewport: [i32; 4],
    scissor_box: [i32; 4],
    bias: [f32; 2],
    point_size: f32,
    depth_range: [f32; 2],
}

#[repr(C)]
struct Pass {
    framebuffer: u32,
    generation: u64,
    open: i32,
    visibility: i32,
    width: u32,
    height: u32,
    colors: [usize; COLORS],
    depth: usize,
    stencil: usize,
}

#[repr(C)]
struct Input {
    name: MaybeUninit<[u8; 48]>,
    slot: u8,
    ty: u8,
}

#[repr(C)]
struct Attribute {
    enabled: u8,
    size: u8,
    normalized: u8,
    binding: u8,
    ty: u32,
    relative: u32,
}

#[repr(C)]
struct Binding {
    buffer: MaybeUninit<[u8; 16]>,
    stride: i32,
    divisor: u8,
    client: u8,
    offset: u64,
}

#[repr(C)]
struct VertexArray {
    attrs: [Attribute; SLOTS],
    bindings: [Binding; SLOTS],
}

// Every byte of each key participates in the pinned memcmp cache lookup.
#[repr(C)]
#[derive(Default)]
struct Key {
    formats: [u32; SLOTS],
    strides: [u16; SLOTS],
    divisors: [u8; SLOTS],
    colors: [u32; COLORS],
    depth: u32,
    stencil: u32,
    masks: [u8; COLORS],
    blend: u8,
    factors: [u8; 4],
    equations: [u8; 2],
    reserved: u8,
}

const _: () = {
    assert!(offset_of!(Raster, masks) == 11684 && offset_of!(Raster, depth_write) == 11700);
    assert!(offset_of!(Raster, faces) == 11780 && offset_of!(Raster, viewport) == 11836);
    assert!(offset_of!(Raster, depth_range) == 11880 && size_of::<Raster>() == 11888);
    assert!(size_of::<Pass>() == 112 && offset_of!(Pass, colors) == 32);
    assert!(size_of::<Input>() == 50 && size_of::<Attribute>() == 12);
    assert!(size_of::<Binding>() == 32 && offset_of!(VertexArray, bindings) == 192);
    assert!(size_of::<Key>() == 168 && offset_of!(Key, colors) == 112);
};

// Metal scalar byte/short/half formats are separate from the vector ranges.
fn vertex_format(a: &Attribute) -> u32 {
    let normalized = a.normalized != 0;
    let (scalar, pair) = match (a.ty, normalized) {
        (0x1400, false) => (46, 4), // GL_BYTE
        (0x1400, true) => (48, 10),
        (0x1401, false) => (45, 1), // GL_UNSIGNED_BYTE
        (0x1401, true) => (47, 7),
        (0x1402, false) => (50, 16), // GL_SHORT
        (0x1402, true) => (52, 22),
        (0x1403, false) => (49, 13), // GL_UNSIGNED_SHORT
        (0x1403, true) => (51, 19),
        (0x1404, _) => (32, 33),                    // GL_INT
        (0x1405, _) => (36, 37),                    // GL_UNSIGNED_INT
        (0x1406, _) => (28, 29),                    // GL_FLOAT
        (0x140b, _) => (53, 25),                    // GL_HALF_FLOAT
        (0x8d9f, true) if a.size == 4 => return 40, // GL_INT_2_10_10_10_REV
        (0x8368, true) if a.size == 4 => return 41, // GL_UNSIGNED_INT_2_10_10_10_REV
        _ => return 0,
    };
    if a.size < 2 {
        scalar
    } else {
        pair + u32::from(a.size.min(4) - 2)
    }
}

fn factor_code(gl: u32) -> u8 {
    match gl {
        0 | 1 => gl as u8,
        0x300..=0x308 => (gl - 0x300 + 2) as u8,
        0x8001..=0x8004 => (gl - 0x8001 + 11) as u8,
        _ => 15,
    }
}

fn blend_operation(gl: u32) -> u8 {
    match gl {
        0x800a => 1, // subtract
        0x800b => 2, // reverse subtract
        0x8007 => 3, // min
        0x8008 => 4, // max
        _ => 0,      // add
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_encoder_key(
    dst: *mut Key,
    state: &Raster,
    pass: &Pass,
    vao: &VertexArray,
    mapping: &[i8; SLOTS],
    attrs: *const Input,
    count: i32,
    fixed: i32,
) -> i32 {
    let mut key = Key::default();
    // The linked shader owns count entries. A shader with no inputs can
    // supply a null pointer, so only borrow a nonempty list.
    let inputs = if count > 0 {
        unsafe { slice::from_raw_parts(attrs, count as usize) }
    } else {
        &[]
    };
    for input in inputs {
        let slot = usize::from(input.slot);
        let Some(&index) = mapping.get(slot) else {
            return 0;
        };
        let Some(a) = vao.attrs.get(index as usize) else {
            return 0;
        };
        if a.enabled == 0 {
            continue;
        }
        let binding = if a.binding == 0 {
            index as usize
        } else {
            usize::from(a.binding - 1)
        };
        let Some(b) = vao.bindings.get(binding) else {
            return 0;
        };
        key.formats[slot] = vertex_format(a);
        key.strides[slot] = if fixed != 0 && b.client != 0 && (1..=65532).contains(&b.stride) {
            ((b.stride + 3) & !3) as u16
        } else {
            b.stride as u16
        };
        if b.stride != 0 {
            key.divisors[slot] = b.divisor;
        }
    }
    for (i, format) in pass.colors.iter().copied().enumerate() {
        if format != 0 {
            key.colors[i] = format as u32;
            key.masks[i] = state.masks[i];
            key.blend = state.blend;
        }
    }
    key.depth = pass.depth as u32;
    key.stencil = pass.stencil as u32;
    if key.blend != 0 {
        key.factors = state.factors.map(factor_code);
        key.equations = state.equations.map(blend_operation);
    }
    unsafe { dst.write(key) };
    1
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_encoder_mask(mask: u32) -> usize {
    // GL stores RGBA from low to high. Metal stores them from high to low.
    (mask.reverse_bits() >> 28) as usize
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_encoder_uint(format: usize) -> i32 {
    matches!(format, 23 | 103 | 123) as i32 // R16Uint, RG32Uint, RGBA32Uint
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Layout {
    format: u32,
    stride: u16,
    step: u8,
    rate: u8,
}

#[repr(C)]
struct Pipeline {
    layouts: [Layout; SLOTS],
    masks: [u8; COLORS],
    blend: [u8; COLORS],
    factors: [u8; 4],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_encoder_pipeline(key: &Key, fragment: i32, dst: *mut Pipeline) {
    let layouts = std::array::from_fn(|i| {
        let format = key.formats[i];
        let stride = key.strides[i];
        let rate = key.divisors[i];
        if format == 0 || stride == 0 {
            // Disabled arrays supply one float4. Zero-stride arrays keep
            // their own format but fetch one constant element too.
            Layout {
                format: if format == 0 { 31 } else { format },
                stride: 16,
                step: 0,
                rate: 0,
            }
        } else {
            Layout {
                format,
                stride,
                step: if rate == 0 { 1 } else { 2 },
                rate,
            }
        }
    });
    let masks = if fragment != 0 {
        key.masks.map(|m| feo_gl_encoder_mask(u32::from(m)) as u8)
    } else {
        [0; COLORS]
    };
    let blend = key
        .colors
        .map(|pf| (key.blend != 0 && feo_gl_encoder_uint(pf as usize) == 0) as u8);
    // GL's destination alpha and color pairs are reversed in Metal. The
    // unmapped code decodes to GL_ONE before selecting the Metal factor.
    let factors = key.factors.map(|v| match v {
        6 | 7 => v + 2,
        8 | 9 => v - 2,
        15.. => 1,
        _ => v,
    });
    unsafe {
        dst.write(Pipeline {
            layouts,
            masks,
            blend,
            factors,
        })
    };
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Face {
    function: u32,
    operations: [u32; 3],
    mask: u32,
    write_mask: u32,
}

#[repr(C)]
#[derive(Default)]
struct DepthKey {
    depth: u8,
    write: u8,
    stencil: u8,
    reserved: u8,
    function: u32,
    faces: [Face; 2],
}

fn depth_key(s: &Raster, pass: &Pass) -> DepthKey {
    let depth = s.depth != 0 && pass.depth != 0;
    let stencil = s.stencil != 0 && pass.stencil != 0;
    let mut key = DepthKey {
        depth: depth as u8,
        write: (depth && s.depth_write != 0) as u8,
        stencil: stencil as u8,
        // Depth function participates even on a pass with no depth target.
        function: if s.depth != 0 { s.depth_function } else { 0 },
        ..DepthKey::default()
    };
    if stencil {
        key.faces = s.faces.each_ref().map(|f| Face {
            function: f.function,
            operations: f.operations,
            mask: f.mask & 255,
            write_mask: f.write_mask & 255,
        });
    }
    key
}

fn stencil_op(gl: u32) -> u32 {
    match gl {
        0 => 1,
        0x1e01..=0x1e03 => gl - 0x1e01 + 2, // replace, increment/decrement clamp
        0x150a => 5,                        // invert
        0x8507 | 0x8508 => gl - 0x8507 + 6, // increment/decrement wrap
        _ => 0,                             // keep
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_encoder_depth(key: &mut DepthKey) {
    // Translate only a cache miss, on a copy of the GL key.
    key.function = key.function.wrapping_sub(0x200);
    for face in &mut key.faces {
        face.function = face.function.wrapping_sub(0x200);
        face.operations = face.operations.map(stencil_op);
    }
}

#[repr(C)]
struct Encoder {
    pipeline: *mut c_void,
    depth_stencil: *mut c_void,
    cull: i32,
    winding: i32,
    fill: i32,
    upper: i32,
    viewport: [i32; 4],
    scissor: [i32; 4],
    references: [i32; 2],
    bias: [f32; 2],
    depth_range: [f32; 2],
    blend_color: [f32; 4],
}

#[repr(C)]
struct Changes {
    viewport: [f64; 6],
    scissor: [usize; 4],
    depth: DepthKey,
}

const _: () = {
    assert!(size_of::<Pipeline>() == 148 && size_of::<Layout>() == 8);
    assert!(size_of::<DepthKey>() == 56 && offset_of!(DepthKey, function) == 4);
    assert!(size_of::<Encoder>() == 104 && offset_of!(Encoder, bias) == 72);
    assert!(size_of::<Changes>() == 136 && offset_of!(Changes, depth) == 80);
};

const VIEWPORT: u32 = 1;
const SCISSOR: u32 = 2;
const CULL: u32 = 4;
const WINDING: u32 = 8;
const FILL: u32 = 16;
const BIAS: u32 = 32;
const STENCIL: u32 = 64;
const BLEND: u32 = 128;
const BOTH_FACES: u32 = 256;

fn clip_axis(start: i32, length: i32, extent: i32) -> (i32, i32) {
    let lower = start.max(0).min(extent);
    let upper = start.wrapping_add(length).min(extent);
    (lower, upper.saturating_sub(lower).max(0))
}

fn scissor(s: &Raster, p: &Pass) -> [i32; 4] {
    let (width, height) = (p.width as i32, p.height as i32);
    if s.scissor == 0 {
        [0, 0, width, height]
    } else {
        let [x, y, w, h] = s.scissor_box;
        let (x, w) = clip_axis(x, w, width);
        let (y, h) = clip_axis(y, h, height);
        [x, y, w, h]
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_encoder_changes(
    s: &Raster,
    p: &Pass,
    e: &mut Encoder,
    out: *mut Changes,
) -> u32 {
    let mut flags = 0;
    let [width, height] = [p.width as i32, p.height as i32];
    let mut vp = s.viewport;
    if vp[2] == 0 && vp[3] == 0 {
        vp[2] = width;
        vp[3] = height;
    }
    let upper = s.origin == 0x8ca2; // GL_UPPER_LEFT
    if e.viewport != vp || e.upper != upper as i32 || e.depth_range != s.depth_range {
        e.viewport = vp;
        e.upper = upper as i32;
        e.depth_range = s.depth_range;
        let [x, y, w, h] = vp;
        let (origin_y, height) = if upper {
            (y, h)
        } else {
            (y.wrapping_add(h), h.wrapping_neg())
        };
        let viewport = [
            x as f64,
            origin_y as f64,
            w as f64,
            height as f64,
            s.depth_range[0] as f64,
            s.depth_range[1] as f64,
        ];
        // The bridge reads only fields selected by the returned change mask.
        unsafe { (&raw mut (*out).viewport).write(viewport) };
        flags |= VIEWPORT;
    }
    let sc = scissor(s, p);
    if e.scissor != sc {
        e.scissor = sc;
        unsafe { (&raw mut (*out).scissor).write(sc.map(|v| v as usize)) };
        flags |= SCISSOR;
    }
    let cull = match (s.cull != 0, s.cull_face) {
        (true, 0x404) => 1,
        (true, 0x405) => 2,
        (true, 0x408) => {
            flags |= BOTH_FACES;
            0
        }
        _ => 0,
    };
    // Inverting viewport Y reverses GL's winding.
    let winding = ((s.front == 0x900) != upper) as i32;
    for (previous, value, bit) in [
        (&mut e.cull, cull, CULL),
        (&mut e.winding, winding, WINDING),
        (&mut e.fill, i32::from(s.lines), FILL),
    ] {
        if *previous != value {
            *previous = value;
            flags |= bit;
        }
    }
    let offset = if s.lines != 0 {
        s.offset_line
    } else {
        s.offset_fill
    };
    let bias = if offset != 0 { s.bias } else { [0.; 2] };
    if e.bias != bias {
        e.bias = bias;
        flags |= BIAS;
    }
    if s.stencil != 0 {
        let refs = s.faces.each_ref().map(|f| f.reference & 255);
        if e.references != refs {
            e.references = refs;
            flags |= STENCIL;
        }
    }
    if s.blend != 0
        && s.factors.iter().any(|&v| factor_code(v) >= 11)
        && e.blend_color != s.blend_color
    {
        e.blend_color = s.blend_color;
        flags |= BLEND;
    }
    unsafe { (&raw mut (*out).depth).write(depth_key(s, p)) };
    flags
}

const DEPTH_BIT: u32 = 0x100;
const STENCIL_BIT: u32 = 0x400;
const COLOR_BIT: u32 = 0x4000;

#[repr(C)]
struct ClearQuad {
    pipeline: u64,
    depth_key: u32,
    depth: u8,
    stencil: u8,
    scissor: [usize; 4],
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_encoder_quad(s: &Raster, p: &Pass, bits: u32, mask: u32) -> ClearQuad {
    let depth = bits & DEPTH_BIT != 0 && p.depth != 0;
    let stencil = bits & STENCIL_BIT != 0 && p.stencil != 0;
    let write = if stencil {
        s.faces[0].write_mask & 255
    } else {
        0
    };
    ClearQuad {
        pipeline: p.colors[0] as u64
            | (p.depth as u64) << 16
            | (p.stencil as u64) << 32
            | u64::from(mask) << 48,
        depth_key: u32::from(depth) << 10 | u32::from(stencil) << 9 | write,
        depth: depth as u8,
        stencil: stencil as u8,
        scissor: scissor(s, p).map(|v| v as usize),
    }
}

#[repr(C)]
struct Pending {
    bits: u32,
    colors: u8,
    color: [[f32; 4]; COLORS],
    depth: f64,
    stencil: i32,
    framebuffer: u32,
}

#[repr(C)]
struct Clear {
    bits: u32,
    colors: u8,
    action: u8,
}

const _: () = {
    assert!(size_of::<ClearQuad>() == 48 && offset_of!(ClearQuad, scissor) == 16);
    assert!(size_of::<Pending>() == 152 && offset_of!(Pending, depth) == 136);
    assert!(size_of::<Clear>() == 8);
};

// An unmasked full clear becomes a load action. A single-output quad is
// possible only when no draw output above zero is active, even when the
// caller requested just one attachment.
#[unsafe(no_mangle)]
extern "C" fn feo_gl_encoder_clear(
    s: &Raster,
    width: u32,
    height: u32,
    mask: u32,
    requested: u8,
    active: u8,
) -> Clear {
    let [x, y, w, h] = s.scissor_box;
    let mut full = s.scissor == 0
        || (x <= 0
            && y <= 0
            && x.wrapping_add(w) >= width as i32
            && y.wrapping_add(h) >= height as i32);
    let mut bits = mask & (DEPTH_BIT | STENCIL_BIT);
    if s.depth_write == 0 {
        bits &= !DEPTH_BIT;
    }
    if bits & STENCIL_BIT != 0 && s.faces[0].write_mask & 255 != 255 {
        full = false;
    }
    let mut colors = requested & active;
    for (i, &channels) in s.masks.iter().enumerate() {
        if colors & (1 << i) != 0 {
            match channels {
                0 => colors &= !(1 << i),
                15 => {}
                _ => full = false,
            }
        }
    }
    let action = if bits == 0 && colors == 0 {
        0
    } else if full {
        1
    } else if active <= 1 {
        2
    } else {
        3
    };
    Clear {
        bits,
        colors,
        action,
    }
}

// The bridge first flushes a different framebuffer and ends any open pass.
// Merging afterward avoids keeping a Rust borrow across those callbacks.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_encoder_merge(
    dst: &mut Pending,
    s: &Raster,
    framebuffer: u32,
    clear: Clear,
    color: *const [f32; 4],
) {
    dst.framebuffer = framebuffer;
    dst.bits |= clear.bits;
    dst.colors |= clear.colors;
    if clear.bits & DEPTH_BIT != 0 {
        dst.depth = s.clear_depth;
    }
    if clear.bits & STENCIL_BIT != 0 {
        dst.stencil = s.clear_stencil;
    }
    if clear.colors != 0 {
        dst.bits |= COLOR_BIT;
        let rgba = unsafe { color.read_unaligned() };
        for (i, target) in dst.color.iter_mut().enumerate() {
            if clear.colors & (1 << i) != 0 {
                *target = rgba;
            }
        }
    }
}
