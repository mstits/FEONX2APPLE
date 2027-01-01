// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL raster state and queries for the current EGL context. The Objective-C
//! entries serialize access, select the context and handle render-pass changes.
//! They pass the active gl_state by reference. None of its pointers are chased.
use std::{ffi::c_void, mem::offset_of};

const UNITS: usize = 96;
const UBOS: usize = 72;
const COLORS: usize = 8;
const CLIP: usize = 8;
const INVALID_ENUM: u32 = 0x500;
const INVALID_VALUE: u32 = 0x501;
const SHADER_BINARY_FORMATS: u32 = 0x8df8;
const SRGB: u32 = 0x8db9;
const TEXTURE_2D: u32 = 0xde1;
const ALPHA_TEST: u32 = 0xbc0;
const COLOR_TABLE: u32 = 0x80d0;
const FRONT: u32 = 0x404;
const BACK: u32 = 0x405;
const BOTH: u32 = 0x408;

#[repr(C)]
struct Binding {
    name: u32,
    object: *mut c_void,
}

#[repr(C)]
struct Unit {
    image: Binding,
    cube: Binding,
    volume: Binding,
    array: Binding,
    buffer: Binding,
    sampler: Binding,
}

#[repr(C)]
struct BufferRange {
    buffer: Binding,
    offset: isize,
    size: isize,
}

#[repr(C)]
struct Stencil {
    function: u32,
    fail: u32,
    depth_fail: u32,
    pass: u32,
    reference: i32,
    mask: u32,
    write_mask: u32,
}

// Kept in lockstep with the pinned gl_state layout by assertions on both sides.
// The transfer fields here share storage with the pixel conversion module.
#[repr(C)]
struct State {
    array_buffer: Binding,
    uniform_buffer: Binding,
    texture_buffer: Binding,
    pack_buffer: Binding,
    unpack_buffer: Binding,
    renderbuffer: Binding,
    draw_fb: u32,
    read_fb: u32,
    program: u32,
    vao: u32,
    unit: i32,
    ubo: [BufferRange; UBOS],
    units: [Unit; UNITS],
    clear_color: [f32; 4],
    blend_color: [f32; 4],
    clear_depth: f64,
    clear_stencil: i32,
    color_mask: [u8; COLORS],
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
    clip: [u8; CLIP],
    clip_origin: u32,
    clip_depth: u32,
    depth_function: u32,
    cull_face: u32,
    front: u32,
    blend_factors: [u32; 4],
    equations: [u32; 2],
    sample_mask_on: u8,
    sample_mask: u32,
    restart: u8,
    restart_fixed: u8,
    restart_index: u32,
    faces: [Stencil; 2],
    viewport: [i32; 4],
    scissor_box: [i32; 4],
    polygon_offset: [f32; 2],
    point_size: f32,
    depth_range: [f32; 2],
    attributes: [[f32; 4]; 16],
    unpack_alignment: i32,
    unpack_row: i32,
    unpack_skip_rows: i32,
    unpack_skip_pixels: i32,
    pack_alignment: i32,
    unpack_swap: i32,
    palette: [u32; 256],
    palette_size: i32,
    color_table: i32,
    index_shift: i32,
    index_offset: i32,
    swap_interval: i32,
}

const _: () = {
    assert!(size_of::<State>() == 13216);
    assert!(offset_of!(State, draw_fb) == 96);
    assert!(offset_of!(State, ubo) == 120);
    assert!(offset_of!(State, units) == 2424);
    assert!(offset_of!(State, clear_color) == 11640);
    assert!(offset_of!(State, color_mask) == 11684);
    assert!(offset_of!(State, depth_write) == 11700);
    assert!(offset_of!(State, clip_origin) == 11720);
    assert!(offset_of!(State, sample_mask) == 11768);
    assert!(offset_of!(State, restart_index) == 11776);
    assert!(offset_of!(State, faces) == 11780);
    assert!(offset_of!(State, viewport) == 11836);
    assert!(offset_of!(State, attributes) == 11888);
    assert!(offset_of!(State, unpack_alignment) == 12144);
    assert!(offset_of!(State, swap_interval) == 13208);
};

impl State {
    fn flag(&self, cap: u32) -> Option<u8> {
        Some(match cap {
            0x3000..=0x3007 => self.clip[cap as usize - 0x3000],
            0xb71 => self.depth,
            0xbe2 => self.blend,
            0xb44 => self.cull,
            0xc11 => self.scissor,
            0xb90 => self.stencil,
            0x8e51 => self.sample_mask_on,
            0x8f9d => self.restart,
            0x8d69 => self.restart_fixed,
            0x8037 => self.offset_fill,
            0x2a02 => self.offset_line,
            SRGB => self.srgb,
            _ => return None,
        })
    }

    fn texture_bit(&self) -> u32 {
        1_u32.checked_shl(self.unit as u32).unwrap_or_default()
    }
}

// 1 requests the unsupported-capability diagnostic. 2 requests an sRGB pass
// boundary. The bridge must finish pending work under the old sRGB setting.
#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_enable(
    s: &mut State,
    cap: u32,
    enable: i32,
    tex2d: &mut u32,
    alpha: &mut u8,
) -> i32 {
    let on = u8::from(enable != 0);
    match cap {
        0x3000..=0x3007 => s.clip[cap as usize - 0x3000] = on,
        0xb71 => s.depth = on,
        0xbe2 => s.blend = on,
        0xb44 => s.cull = on,
        0xc11 => s.scissor = on,
        0xb90 => s.stencil = on,
        0x8e51 => s.sample_mask_on = on,
        0x8f9d => s.restart = on,
        0x8d69 => s.restart_fixed = on,
        0x8037 => s.offset_fill = on,
        0x2a02 => s.offset_line = on,
        COLOR_TABLE => s.color_table = i32::from(on),
        TEXTURE_2D if on != 0 => *tex2d |= s.texture_bit(),
        TEXTURE_2D => *tex2d &= !s.texture_bit(),
        ALPHA_TEST => *alpha = on,
        SRGB => return 2 * i32::from(s.srgb != on),
        // Unsupported fixed-function lights, fog, generators, material and
        // normalization are already off. Same for sample alpha to coverage.
        0xb50 | 0xb60 | 0x4000..=0x4007 | 0xc60..=0xc63 | 0xb57 | 0xba1 | 0x809e if on == 0 => {}
        // Metal has no corresponding switches for these capabilities.
        0x809d | 0x8642 | 0x884f | 0x864f | 0xb20 | 0xbd0 | 0x92e0 | 0x8242 => {}
        _ => return 1,
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_enabled(s: &State, cap: u32, tex2d: u32, alpha: u8) -> i32 {
    match cap {
        COLOR_TABLE => i32::from(s.color_table != 0),
        TEXTURE_2D => i32::from(tex2d & s.texture_bit() != 0),
        ALPHA_TEST => i32::from(alpha),
        _ => s.flag(cap).map_or(-1, i32::from),
    }
}

macro_rules! setter {
    ($name:ident, $field:ident, $($arg:ident : $ty:ty),+ => $value:expr) => {
        #[unsafe(no_mangle)]
        extern "C" fn $name(s: &mut State, $($arg: $ty),+) {
            s.$field = $value;
        }
    };
}
setter!(feo_gl_raster_clear_color, clear_color, r:f32, g:f32, b:f32, a:f32 => [r,g,b,a]);
setter!(feo_gl_raster_clear_depth, clear_depth, d:f64 => d.clamp(0.0, 1.0));
setter!(feo_gl_raster_clear_stencil, clear_stencil, x:i32 => x);
setter!(feo_gl_raster_range, depth_range, n:f64, f:f64 => [n.clamp(0.0, 1.0) as f32, f.clamp(0.0, 1.0) as f32]);
setter!(feo_gl_raster_restart, restart_index, x:u32 => x);
setter!(feo_gl_raster_depth_mask, depth_write, m:u32 => u8::from(m as u8 != 0));
setter!(feo_gl_raster_blend, blend_factors, sc:u32, dc:u32, sa:u32, da:u32 => [sc, dc, sa, da]);
setter!(feo_gl_raster_equation, equations, c:u32, a:u32 => [c,a]);
setter!(feo_gl_raster_color, blend_color, r:f32, g:f32, b:f32, a:f32 => [r,g,b,a]);
setter!(feo_gl_raster_cull, cull_face, m:u32 => m);
setter!(feo_gl_raster_point, point_size, size:f32 => size);
setter!(feo_gl_raster_offset, polygon_offset, factor:f32, units:f32 => [factor,units]);
setter!(feo_gl_raster_viewport, viewport, x:i32, y:i32, w:i32, h:i32 => [x,y,w,h]);
setter!(feo_gl_raster_scissor, scissor_box, x:i32, y:i32, w:i32, h:i32 => [x,y,w,h]);

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_depth_function(s: &mut State, f: u32) {
    if (0x200..=0x207).contains(&f) {
        s.depth_function = f;
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_front(s: &mut State, m: u32) {
    if matches!(m, 0x900 | 0x901) {
        s.front = m;
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_mask(
    s: &mut State,
    indexed: i32,
    index: u32,
    r: u32,
    g: u32,
    b: u32,
    a: u32,
) -> u32 {
    // Switch callers do not extend the narrow GLboolean arguments.
    let mask = [r, g, b, a]
        .iter()
        .enumerate()
        .fold(0, |bits, (i, &v)| bits | (u8::from(v as u8 != 0) << i));
    if indexed == 0 {
        s.color_mask.fill(mask);
    } else if let Some(slot) = s.color_mask.get_mut(index as usize) {
        *slot = mask;
    } else {
        return INVALID_VALUE;
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_sample_mask(s: &mut State, index: u32, mask: u32) -> u32 {
    if index != 0 {
        return INVALID_VALUE;
    }
    s.sample_mask = mask;
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_clip(s: &mut State, origin: u32, depth: u32) -> u32 {
    if !matches!(origin, 0x8ca1 | 0x8ca2) || !matches!(depth, 0x935e | 0x935f) {
        return INVALID_ENUM;
    }
    s.clip_origin = origin;
    s.clip_depth = depth;
    0
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_polygon(s: &mut State, mode: u32) -> i32 {
    if !matches!(mode, 0x1b01 | 0x1b02) {
        return 0;
    }
    s.lines = u8::from(mode == 0x1b01);
    1
}

fn stencil(s: &mut State, face: u32, mut apply: impl FnMut(&mut Stencil)) -> i32 {
    match face {
        FRONT => apply(&mut s.faces[0]),
        BACK => apply(&mut s.faces[1]),
        BOTH => s.faces.iter_mut().for_each(apply),
        _ => return 1,
    }
    0
}

// Return both errors, in order, for a bad selector and comparison function.
// Only the first sticks in the GL flag. Both count toward the diagnostic limit.
#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_stencil_func(
    s: &mut State,
    face: u32,
    f: u32,
    reference: i32,
    mask: u32,
) -> i32 {
    let valid = (0x200..=0x207).contains(&f);
    let bad_face = stencil(s, face, |st| {
        if valid {
            st.function = f;
            st.reference = reference;
            st.mask = mask;
        }
    });
    bad_face | (i32::from(!valid) << 1)
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_stencil_op(
    s: &mut State,
    face: u32,
    fail: u32,
    depth_fail: u32,
    pass: u32,
) -> i32 {
    stencil(s, face, |st| {
        st.fail = fail;
        st.depth_fail = depth_fail;
        st.pass = pass;
    })
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_raster_stencil_mask(s: &mut State, face: u32, mask: u32) -> i32 {
    stencil(s, face, |st| st.write_mask = mask)
}

// Query results can point into guest memory. Do not form Rust references to
// that memory or touch it for empty lists, errors and unhandled selectors.
// SAFETY: the GL entry guarantees space for the selector's number of elements.
unsafe fn put<T, const N: usize>(out: *mut T, values: [T; N]) -> i32 {
    unsafe { out.cast::<[T; N]>().write_unaligned(values) }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_raster_integer(s: &State, p: u32, out: *mut i32) -> i32 {
    let unit = || s.units.get(s.unit as usize);
    let [front, back] = &s.faces;
    let value = match p {
        SHADER_BINARY_FORMATS => return 1,
        0x8dfa | 0x91b0 | 0x8e59 => 1,
        0x8df9 | 0x821e | 0x80a8 | 0x80a9 => 0,
        0xd32 => CLIP as u32,
        0x8f9e => s.restart_index,
        0xd33 | 0x84e8 | 0x851c => 16384,
        0x8073 | 0x88ff => 2048,
        0x8c2c => unit().map_or(0, |u| u.buffer.name),
        0xd3a => return unsafe { put(out, [16384; 2]) },
        0x80e8 | 0x80e9 => 1_048_576,
        0x8cdf | 0x8824 => COLORS as u32,
        // Vertex attributes/bindings, vertex texture units and anisotropy.
        0x8869 | 0x82da | 0x8b4c | 0x84ff => 16,
        0x82d9 => 2047,
        0x8872 => 32,
        0x8871 | 0x8d57 => 8,
        0x8a2f => UBOS as u32,
        0x8a30 => 65536,
        0x8a34 => 256,
        0x8b4d => UNITS as u32,
        // Desktop component and ES vector limits.
        0x8b49 | 0x8b4a => 4096,
        0x8b4b => 124,
        0x8dfb | 0x8dfd => 1024,
        0x8dfc => 31,
        0xba2 => return unsafe { put(out, s.viewport) },
        0xc10 => return unsafe { put(out, s.scissor_box) },
        0xb45 => s.cull_face,
        0xb46 => s.front,
        0x935c => s.clip_origin,
        0x935d => s.clip_depth,
        0x80c9 | 0xbe1 => s.blend_factors[0],
        0x80c8 | 0xbe0 => s.blend_factors[1],
        0x80cb => s.blend_factors[2],
        0x80ca => s.blend_factors[3],
        0x8009 => s.equations[0],
        0x883d => s.equations[1],
        0xb74 => s.depth_function,
        0xb92 => front.function,
        0x8800 => back.function,
        0xb93 => front.mask,
        0x8ca4 => back.mask,
        0xb94 => front.fail,
        0x8801 => back.fail,
        0xb95 => front.depth_fail,
        0x8802 => back.depth_fail,
        0xb96 => front.pass,
        0x8803 => back.pass,
        0xb98 => front.write_mask,
        0x8ca5 => back.write_mask,
        0x8ca6 => s.draw_fb,
        0x8caa => s.read_fb,
        0x8ca7 => s.renderbuffer.name,
        0x8b8d => s.program,
        0x8894 => s.array_buffer.name,
        0x8a28 => s.uniform_buffer.name,
        0x88ed => s.pack_buffer.name,
        0x88ef => s.unpack_buffer.name,
        0x85b5 => s.vao,
        0x8069 => unit().map_or(0, |u| u.image.name),
        0x8514 => unit().map_or(0, |u| u.cube.name),
        0x806a => unit().map_or(0, |u| u.volume.name),
        0x8c1d => unit().map_or(0, |u| u.array.name),
        0x84e0 => 0x84c0u32.wrapping_add(s.unit as u32),
        0xcf2 => s.unpack_row as u32,
        0xcf3 => s.unpack_skip_rows as u32,
        0xcf4 => s.unpack_skip_pixels as u32,
        0xcf5 => s.unpack_alignment as u32,
        0xd05 => s.pack_alignment as u32,
        // Context, framebuffer, VAO and device-dependent limits use the bridge.
        _ => return 0,
    };
    unsafe { put(out, [value as i32]) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_raster_indexed(
    s: &State,
    target: u32,
    index: u32,
    out: *mut i32,
) -> u32 {
    if !(0x8a28..=0x8a2a).contains(&target) {
        return INVALID_ENUM;
    }
    let Some(slot) = s.ubo.get(index as usize) else {
        return INVALID_VALUE;
    };
    let value = match target {
        0x8a28 => slot.buffer.name as i32,
        0x8a29 => slot.offset as i32,
        _ => slot.size as i32,
    };
    unsafe { put(out, [value]) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_raster_boolean(s: &State, p: u32, out: *mut u8) -> i32 {
    let value = match p {
        SHADER_BINARY_FORMATS => return 1,
        0xb72 => s.depth_write,
        0xc23 => {
            return unsafe {
                put(
                    out,
                    std::array::from_fn::<_, 4, _>(|i| (s.color_mask[0] >> i) & 1),
                )
            };
        }
        _ => match s.flag(p) {
            Some(v) => v,
            None => return 0,
        },
    };
    unsafe { put(out, [value]) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_raster_float(s: &State, p: u32, out: *mut f32) -> i32 {
    unsafe {
        match p {
            SHADER_BINARY_FORMATS => 1,
            0x8df9 => put(out, [0.0]),
            0xb70 => put(out, s.depth_range),
            0x84fd => put(out, [15.0]),
            0x84ff => put(out, [16.0]),
            0xba2 => put(out, s.viewport.map(|x| x as f32)),
            0xb11 => put(out, [s.point_size]),
            0x8005 => put(out, s.blend_color),
            0xb12 | 0x846d => put(out, [1.0, 511.0]),
            _ => 0,
        }
    }
}

// Metadata of one framebuffer attachment. The framebuffer module reads sample
// counts and the pending base level of the requested cube face. No object is
// retained and framebuffer checks never force allocation of a pending texture.
#[repr(C)]
#[derive(Default)]
pub(crate) struct Attachment {
    pub(crate) kind: i32,
    pub(crate) format: i32,
    pub(crate) level: i32,
    pub(crate) face: i32,
    pub(crate) target: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) levels: i32,
    pub(crate) storage_levels: i32,
    pub(crate) defined: u32,
    pub(crate) samples: u32,
    pub(crate) made: u8,
    pub(crate) allocated: u8,
    pub(crate) pending: u8,
    pub(crate) color: u8,
}

const _: () = {
    assert!(size_of::<Attachment>() == 52);
    assert!(offset_of!(Attachment, made) == 48);
};

const DEPTH16: i32 = 17;
const DEPTH32: i32 = 18;
const DEPTH_STENCIL: i32 = 19;
const STENCIL8: i32 = 20;

impl Attachment {
    fn texture_complete(&self) -> bool {
        const VOLUME: u32 = 0x806f;
        const CUBE: u32 = 0x8513;
        const ARRAY: u32 = 0x8c1a;
        if !(0..16).contains(&self.level) || self.face < 0 {
            return false;
        }
        let level = self.level as u32;
        let layer = self.face as u32;
        let size = match self.target {
            TEXTURE_2D if layer == 0 => self.width.max(self.height),
            CUBE if layer < 6 => self.width,
            ARRAY if layer < self.depth => self.width.max(self.height),
            VOLUME if self.depth != 0 && layer < (self.depth >> level).max(1) => {
                self.width.max(self.height).max(self.depth)
            }
            _ => return false,
        };
        if self.made != 0 && self.allocated == 0 {
            return false;
        }
        let full = u32::BITS - size.leading_zeros();
        if self.storage_levels != 0 {
            level < (self.storage_levels as u32).min(full)
        } else if self.made != 0 {
            self.level < self.levels
        } else if level >= full {
            false
        } else if level == 0 {
            self.defined & 1 != 0 || (self.target == CUBE && self.pending != 0)
        } else {
            let required = (1 << (level + 1)) - 1;
            self.defined & required == required
        }
    }

    fn complete(&self, slot: usize) -> bool {
        if self.width == 0 || self.height == 0 || self.format < 0 {
            return false;
        }
        let valid = match self.kind {
            1 => self.texture_complete(),
            2 => self.allocated != 0,
            _ => false,
        };
        valid
            && match slot {
                COLORS => matches!(self.format, DEPTH16 | DEPTH32 | DEPTH_STENCIL),
                i if i > COLORS => matches!(self.format, DEPTH_STENCIL | STENCIL8),
                // Luminance and alpha depend on a sampling-only swizzle.
                _ => self.color != 0 && !(5..=7).contains(&self.format),
            }
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_gl_raster_framebuffer(
    attachments: &[Attachment; COLORS + 2],
    same: i32,
) -> u32 {
    let mut samples = None;
    for (slot, a) in attachments.iter().enumerate() {
        if a.kind == 0 {
            continue;
        }
        if !a.complete(slot) {
            return 0x8cd6; // INCOMPLETE_ATTACHMENT
        }
        if samples.is_some_and(|s| s != 0 && s != a.samples) {
            return 0x8d56; // INCOMPLETE_MULTISAMPLE
        }
        samples = Some(a.samples);
    }
    if samples.is_none() {
        return 0x8cd7; // INCOMPLETE_MISSING_ATTACHMENT
    }
    let depth = &attachments[COLORS];
    let stencil = &attachments[COLORS + 1];
    if same == 0
        && depth.kind != 0
        && stencil.kind != 0
        && (depth.format == DEPTH_STENCIL || stencil.format == DEPTH_STENCIL)
    {
        return 0x8cdd; // UNSUPPORTED
    }
    0x8cd5 // COMPLETE
}

// Draw table entries are one-based. Zero denotes GL_NONE.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_gl_raster_color_index(fb: u32, buffer: u32) -> i32 {
    match (fb, buffer) {
        (_, 0) => 0,
        (0, FRONT | BACK | 0x400 | 0x402) => 1,
        (0, _) => -1,
        (_, 0x8ce0..=0x8ce7) => (buffer - 0x8ce0 + 1) as i32,
        _ => -1,
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_gl_raster_draw_buffers(
    fb: u32,
    n: i32,
    buffers: *const u32,
    draw: &mut [u8; COLORS],
) -> u32 {
    if n as usize > COLORS {
        return INVALID_VALUE;
    }
    let mut used = 0u32;
    for (i, slot) in draw[..n as usize].iter_mut().enumerate() {
        // SAFETY: glDrawBuffers supplies n GLenum values, possibly unaligned.
        let buffer = unsafe { buffers.add(i).read_unaligned() };
        let index = feo_gl_raster_color_index(fb, buffer);
        if index < 0 || (index != 0 && ((fb == 0 && i != 0) || used & (1 << index) != 0)) {
            return 0x502; // INVALID_OPERATION
        }
        *slot = index as u8;
        used |= 1 << index;
    }
    0
}
