// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal texture ownership, uploads, framebuffer attachment and readback.
//!
//! Entry runs under the GL context lock. A named texture lives until the last
//! unit or framebuffer drops its reference. Pointers passed to the resource
//! planners never hold exclusive Rust borrows over callbacks into this module.

use super::*;

// All pointers in this immutable format table point to C string literals.
struct Formats([fmt_t; 52]);
unsafe impl Sync for Formats {}

const IDENTITY: [u8; 4] = [2, 3, 4, 5];
const fn pixel_format(pf: usize, bytes: u8, kind: u8, swz: [u8; 4], name: &'static CStr) -> fmt_t {
    let block = if kind == K_BLOCK { 4 } else { 1 };
    fmt_t {
        pf,
        bytes,
        bw: block,
        bh: block,
        kind,
        swz: u32::from_ne_bytes(swz),
        name: name.as_ptr(),
    }
}

// The format index is also used by gl_state, gl_transfer and gl_texture.
// Only luminance, alpha and opaque DXT1 override Metal's default swizzle.
static FORMATS: Formats = Formats([
    pixel_format(MTLPixelFormatRGBA8Unorm, 4, K_COL, IDENTITY, c"RGBA8"),
    pixel_format(MTLPixelFormatBGRA8Unorm, 4, K_COL, IDENTITY, c"BGRA8"),
    pixel_format(
        MTLPixelFormatRGBA8Unorm_sRGB,
        4,
        K_COL,
        IDENTITY,
        c"SRGB8_ALPHA8",
    ),
    pixel_format(MTLPixelFormatR8Unorm, 1, K_COL, IDENTITY, c"R8"),
    pixel_format(MTLPixelFormatRG8Unorm, 2, K_COL, IDENTITY, c"RG8"),
    pixel_format(MTLPixelFormatR8Unorm, 1, K_COL, [2, 2, 2, 1], c"LUMINANCE"),
    pixel_format(MTLPixelFormatR8Unorm, 1, K_COL, [0, 0, 0, 2], c"ALPHA"),
    pixel_format(
        MTLPixelFormatRG8Unorm,
        2,
        K_COL,
        [2, 2, 2, 3],
        c"LUMINANCE_ALPHA",
    ),
    pixel_format(MTLPixelFormatRGBA16Float, 8, K_COL, IDENTITY, c"RGBA16F"),
    pixel_format(MTLPixelFormatRGBA32Float, 16, K_COL, IDENTITY, c"RGBA32F"),
    pixel_format(MTLPixelFormatR16Float, 2, K_COL, IDENTITY, c"R16F"),
    pixel_format(MTLPixelFormatRG16Float, 4, K_COL, IDENTITY, c"RG16F"),
    pixel_format(MTLPixelFormatR32Float, 4, K_COL, IDENTITY, c"R32F"),
    pixel_format(MTLPixelFormatRG32Float, 8, K_COL, IDENTITY, c"RG32F"),
    pixel_format(
        MTLPixelFormatRG11B10Float,
        4,
        K_COL,
        IDENTITY,
        c"R11F_G11F_B10F",
    ),
    pixel_format(MTLPixelFormatRGB10A2Unorm, 4, K_COL, IDENTITY, c"RGB10_A2"),
    pixel_format(MTLPixelFormatRGBA16Unorm, 8, K_COL, IDENTITY, c"RGBA16"),
    pixel_format(MTLPixelFormatDepth16Unorm, 2, K_DEPTH, IDENTITY, c"DEPTH16"),
    pixel_format(
        MTLPixelFormatDepth32Float,
        4,
        K_DEPTH,
        IDENTITY,
        c"DEPTH24/32",
    ),
    pixel_format(
        MTLPixelFormatDepth32Float_Stencil8,
        8,
        K_DS,
        IDENTITY,
        c"DEPTH24_STENCIL8",
    ),
    pixel_format(MTLPixelFormatStencil8, 1, K_DS, IDENTITY, c"STENCIL8"),
    pixel_format(
        MTLPixelFormatBC1_RGBA,
        8,
        K_BLOCK,
        [2, 3, 4, 1],
        c"DXT1 RGB",
    ),
    pixel_format(MTLPixelFormatBC1_RGBA, 8, K_BLOCK, IDENTITY, c"DXT1"),
    pixel_format(MTLPixelFormatBC2_RGBA, 16, K_BLOCK, IDENTITY, c"DXT3"),
    pixel_format(MTLPixelFormatBC3_RGBA, 16, K_BLOCK, IDENTITY, c"DXT5"),
    pixel_format(
        MTLPixelFormatBC1_RGBA_sRGB,
        8,
        K_BLOCK,
        IDENTITY,
        c"DXT1 sRGB",
    ),
    pixel_format(
        MTLPixelFormatBC2_RGBA_sRGB,
        16,
        K_BLOCK,
        IDENTITY,
        c"DXT3 sRGB",
    ),
    pixel_format(
        MTLPixelFormatBC3_RGBA_sRGB,
        16,
        K_BLOCK,
        IDENTITY,
        c"DXT5 sRGB",
    ),
    pixel_format(MTLPixelFormatBC4_RUnorm, 8, K_BLOCK, IDENTITY, c"RGTC1"),
    pixel_format(
        MTLPixelFormatBC4_RSnorm,
        8,
        K_BLOCK,
        IDENTITY,
        c"RGTC1 signed",
    ),
    pixel_format(MTLPixelFormatBC5_RGUnorm, 16, K_BLOCK, IDENTITY, c"RGTC2"),
    pixel_format(
        MTLPixelFormatBC5_RGSnorm,
        16,
        K_BLOCK,
        IDENTITY,
        c"RGTC2 signed",
    ),
    pixel_format(MTLPixelFormatBC7_RGBAUnorm, 16, K_BLOCK, IDENTITY, c"BPTC"),
    pixel_format(
        MTLPixelFormatBC7_RGBAUnorm_sRGB,
        16,
        K_BLOCK,
        IDENTITY,
        c"BPTC sRGB",
    ),
    pixel_format(
        MTLPixelFormatBC6H_RGBFloat,
        16,
        K_BLOCK,
        IDENTITY,
        c"BPTC signed float",
    ),
    pixel_format(
        MTLPixelFormatBC6H_RGBUfloat,
        16,
        K_BLOCK,
        IDENTITY,
        c"BPTC unsigned float",
    ),
    pixel_format(MTLPixelFormatETC2_RGB8, 8, K_BLOCK, IDENTITY, c"ETC2 RGB8"),
    pixel_format(
        MTLPixelFormatETC2_RGB8_sRGB,
        8,
        K_BLOCK,
        IDENTITY,
        c"ETC2 sRGB8",
    ),
    pixel_format(
        MTLPixelFormatETC2_RGB8A1,
        8,
        K_BLOCK,
        IDENTITY,
        c"ETC2 RGB8A1",
    ),
    pixel_format(
        MTLPixelFormatETC2_RGB8A1_sRGB,
        8,
        K_BLOCK,
        IDENTITY,
        c"ETC2 sRGB8A1",
    ),
    pixel_format(MTLPixelFormatEAC_RGBA8, 16, K_BLOCK, IDENTITY, c"EAC RGBA8"),
    pixel_format(
        MTLPixelFormatEAC_RGBA8_sRGB,
        16,
        K_BLOCK,
        IDENTITY,
        c"EAC sRGBA8",
    ),
    pixel_format(MTLPixelFormatEAC_R11Unorm, 8, K_BLOCK, IDENTITY, c"EAC R11"),
    pixel_format(
        MTLPixelFormatEAC_R11Snorm,
        8,
        K_BLOCK,
        IDENTITY,
        c"EAC R11 signed",
    ),
    pixel_format(
        MTLPixelFormatEAC_RG11Unorm,
        16,
        K_BLOCK,
        IDENTITY,
        c"EAC RG11",
    ),
    pixel_format(
        MTLPixelFormatEAC_RG11Snorm,
        16,
        K_BLOCK,
        IDENTITY,
        c"EAC RG11 signed",
    ),
    pixel_format(
        MTLPixelFormatASTC_4x4_LDR,
        16,
        K_BLOCK,
        IDENTITY,
        c"ASTC 4x4",
    ),
    pixel_format(
        MTLPixelFormatASTC_4x4_sRGB,
        16,
        K_BLOCK,
        IDENTITY,
        c"ASTC 4x4 sRGB",
    ),
    pixel_format(MTLPixelFormatR16Uint, 2, K_COL, IDENTITY, c"R16UI"),
    pixel_format(MTLPixelFormatRG32Uint, 8, K_COL, IDENTITY, c"RG32UI"),
    pixel_format(MTLPixelFormatRGBA32Uint, 16, K_COL, IDENTITY, c"RGBA32UI"),
    pixel_format(MTLPixelFormatRG16Unorm, 4, K_COL, IDENTITY, c"RG16"),
]);

fn fmt(f: i32) -> &'static fmt_t {
    &FORMATS.0[f as usize]
}

fn fmt_pitch(f: i32, w: u32) -> usize {
    let m = fmt(f);
    (w as usize).div_ceil(m.bw as usize) * m.bytes as usize
}

fn fmt_rows(f: i32, h: u32) -> usize {
    (h as usize).div_ceil(fmt(f).bh as usize)
}

fn image_desc(w: u32, h: u32, format: u32, ty: u32, f: i32, cv: i32) -> feo_gl_image {
    let m = fmt(f);
    feo_gl_image {
        w,
        h,
        format,
        r#type: ty,
        f,
        cv,
        bytes: m.bytes,
        bw: m.bw,
        bh: m.bh,
        kind: m.kind,
    }
}

unsafe extern "C" fn unpack_layout(w: u32, h: u32, format: u32, ty: u32, f: i32, cv: i32) -> usize {
    feo_gl_layout(&raw const S.transfer, image_desc(w, h, format, ty, f, cv))
}

unsafe extern "C" fn pixels_convert(
    src: *const c_void,
    w: u32,
    h: u32,
    format: u32,
    ty: u32,
    f: i32,
    cv: i32,
    pitch: *mut usize,
) -> Id {
    let dp = fmt_pitch(f, w);
    let Some(len) = dp
        .checked_mul(fmt_rows(f, h))
        .filter(|&n| n < isize::MAX as usize)
    else {
        die(c"[gl] texture upload too large".as_ptr());
    };
    let dst = zalloc(len + 1);
    *pitch = dp;
    if !src.is_null()
        && len != 0
        && feo_gl_pixels(
            &raw const S.transfer,
            image_desc(w, h, format, ty, f, cv),
            src,
            dst.cast(),
            len,
        ) == 0
    {
        gl_error(GL_INVALID_VALUE);
    }
    dst
}

unsafe extern "C" fn convert_pixel(
    f: i32,
    format: u32,
    ty: u32,
    data: *const c_void,
    out: *mut u8,
) -> u32 {
    feo_gl_pixel(f, format, ty, data, out, fmt(f).bytes as usize)
}

pub(super) unsafe extern "C" fn tex_init_params(t: *mut tex_t, target: u32) {
    (*t).target = target;
    (*t).sp = SAMP_P0;
    (*t).maxlv = 1000;
    (*t).smp_dirty = 1;
    (*t).fmt = -1;
    (*t).swz = std::array::from_fn(|i| GL_RED as i32 + i as i32);
}

unsafe extern "C" fn tex_swz(t: *const tex_t) -> u32 {
    feo_gl_sampler_swizzle(fmt((*t).fmt).swz, (*t).swz.as_ptr())
}

static mut g_sampler_keys: feo_gl_sampler_cache = unsafe { zeroed() };
static mut g_samp_cache: [Id; 256] = [null_mut(); 256];
static mut g_read_bc_pso: Id = null_mut();

pub(super) unsafe fn textures_teardown() {
    let slots = (&raw mut g_samp_cache).cast::<Id>();
    for i in 0..g_sampler_keys.count as usize {
        take(slots.add(i), null_mut());
    }
    g_sampler_keys.count = 0;
    take(&raw mut g_read_bc_pso, null_mut());
}

pub(super) unsafe extern "C" fn tex_sampler(t: *mut tex_t, so: *mut so_t) -> Id {
    let mut p: feo_gl_sampler_plan = zeroed();
    let bound = if so.is_null() {
        null()
    } else {
        &raw const (*so).sp
    };
    if feo_gl_sampler_select(
        &raw mut g_sampler_keys,
        &raw const (*t).sp,
        bound,
        (*t).target,
        (*t).levels,
        (*t).maxlv,
        (*t).smp_dirty,
        (!(*t).smp.is_null()) as i32,
        &mut p,
    ) == 0
    {
        return (*t).smp;
    }
    let sampler = if p.create == 0 {
        g_samp_cache[p.slot as usize]
    } else {
        let descriptor = Owned(send!(class(c"MTLSamplerDescriptor"),c"new";Id));
        let d = descriptor.0;
        send!(d,c"setSupportArgumentBuffers:",bool=>true;());
        send!(d,c"setMagFilter:",usize=>p.mag_filter as usize;());
        send!(d,c"setMinFilter:",usize=>p.min_filter as usize;());
        send!(d,c"setMipFilter:",usize=>p.mip_filter as usize;());
        send!(d,c"setLodMinClamp:",f32=>p.lo;());
        send!(d,c"setLodMaxClamp:",f32=>p.hi;());
        send!(d,c"setSAddressMode:",usize=>p.address[0] as usize;());
        send!(d,c"setTAddressMode:",usize=>p.address[1] as usize;());
        send!(d,c"setRAddressMode:",usize=>p.address[2] as usize;());
        send!(d,c"setBorderColor:",usize=>p.border as usize;());
        send!(d,c"setMaxAnisotropy:",usize=>p.anisotropy as usize;());
        send!(d,c"setLodBias:",f32=>p.bias;());
        if p.compare_enabled != 0 {
            send!(d,c"setCompareFunction:",usize=>p.compare_func as usize;());
        }
        let s = send!(g_dev,c"newSamplerStateWithDescriptor:",Id=>d;Id);
        if p.slot >= 0 {
            take(&raw mut g_samp_cache[p.slot as usize], s);
            s
        } else {
            red!("more than 256 distinct sampler parameter sets");
            autorelease(s)
        }
    };
    if p.attach != 0 {
        store(&raw mut (*t).smp, sampler);
        (*t).smp_dirty = 0;
    }
    sampler
}

pub(super) unsafe extern "C" fn tex_drop(t: *mut tex_t) {
    feo_gl_texture_drop(t);
    take(&raw mut (*t).tex, null_mut());
    take(&raw mut (*t).linear_rt, null_mut());
}

pub(super) unsafe extern "C" fn texture_buffer_attach(t: *mut tex_t, b: *mut buf_t) {
    if (*t).buffer != b {
        if !b.is_null() {
            (*b).refs += 1;
        }
        buf_release((*t).buffer);
        (*t).buffer = b;
    }
    take(&raw mut (*t).tex, null_mut());
}

pub(super) unsafe extern "C" fn tex_release(t: *mut tex_t) {
    if !t.is_null() {
        (*t).refs -= 1;
        if (*t).refs == 0 {
            texture_buffer_attach(t, null_mut());
            tex_drop(t);
            objc_release((*t).smp);
            free(t.cast());
        }
    }
}

pub(super) unsafe extern "C" fn rb_release(r: *mut rb_t) {
    if !r.is_null() {
        (*r).refs -= 1;
        if (*r).refs == 0 {
            objc_release((*r).tex);
            objc_release((*r).linear_rt);
            free(r.cast());
        }
    }
}

pub(super) unsafe extern "C" fn att_set(slot: *mut att_t, a: att_t) {
    // Retain first, including when replacing a view of the same object.
    match a.kind {
        1 if !a.tex.is_null() => (*a.tex).refs += 1,
        2 if !a.rb.is_null() => (*a.rb).refs += 1,
        _ => (),
    }
    match (*slot).kind {
        1 => tex_release((*slot).tex),
        2 => rb_release((*slot).rb),
        _ => (),
    }
    slot.write(a);
}

pub(super) unsafe extern "C" fn fb_release_attachments(f: *mut fb_t) {
    if !f.is_null() {
        for i in 0..NGL_COLORS {
            att_set(&raw mut (*f).col[i], zeroed());
        }
        att_set(&raw mut (*f).depth, zeroed());
        att_set(&raw mut (*f).stencil, zeroed());
    }
}

pub(super) unsafe extern "C" fn texture_buffer_limit() -> usize {
    (send!(g_dev,c"maxBufferLength";usize) / 16).min(1 << 28)
}

unsafe fn texture_buffer_view(b: Id, pf: usize, width: usize, elem: usize) -> Id {
    let alignment = send!(g_dev,c"minimumTextureBufferAlignmentForPixelFormat:",usize=>pf;usize);
    if alignment == 0 {
        return null_mut();
    }
    let pitch = (width * elem).next_multiple_of(alignment);
    let length = send!(b,c"length";usize);
    if pitch > length {
        red!(
            "buffer texture: %zu bytes of aligned storage required, has %zu",
            pitch,
            length
        );
        return null_mut();
    }
    let options = send!(b,c"resourceOptions";usize);
    let d = send!(class(c"MTLTextureDescriptor"),c"textureBufferDescriptorWithPixelFormat:width:resourceOptions:usage:",usize=>pf,usize=>width,usize=>options,usize=>MTLTextureUsageShaderRead;Id);
    send!(b,c"newTextureWithDescriptor:offset:bytesPerRow:",Id=>d,usize=>0,usize=>pitch;Id)
}

pub(super) unsafe extern "C" fn texture_buffer(t: *mut tex_t) -> Id {
    let b = if t.is_null() { null_mut() } else { (*t).buffer };
    if !b.is_null() && !(*b).mb.is_null() {
        let f = fmt((*t).fmt);
        let width = ((*b).size / f.bytes as usize).min(texture_buffer_limit());
        if width != 0 {
            // Encoded draws retain the old view, even when storage changes.
            let old = (*t).tex;
            if old.is_null()
                || send!(old,c"buffer";Id) != (*b).mb
                || send!(old,c"width";usize) != width
            {
                take(
                    &raw mut (*t).tex,
                    texture_buffer_view((*b).mb, f.pf, width, f.bytes as usize),
                );
            }
            if !(*t).tex.is_null() {
                (*b).r#use = g_serial;
                return (*t).tex;
            }
        }
    }
    if g_tbuf0.is_null() {
        let align = send!(g_dev,c"minimumTextureBufferAlignmentForPixelFormat:",usize=>MTLPixelFormatRGBA32Float;usize);
        if align == 0 {
            return null_mut();
        }
        let black = Owned(
            send!(g_dev,c"newBufferWithLength:options:",usize=>16usize.next_multiple_of(align),usize=>MTLResourceStorageModeShared;Id),
        );
        let data = send!(black.0,c"contents";*mut u8);
        if !data.is_null() {
            ptr::write_bytes(data, 0, send!(black.0,c"length";usize));
            data.cast::<f32>().add(3).write(1.0);
            g_tbuf0 = texture_buffer_view(black.0, MTLPixelFormatRGBA32Float, 1, 16);
        }
    }
    g_tbuf0
}

unsafe extern "C" fn tex_allocate(t: *mut tex_t, plan: *const feo_gl_texture_desc, rt: i32) -> i32 {
    let p = &*plan;
    let descriptor = Owned(send!(class(c"MTLTextureDescriptor"),c"new";Id));
    let d = descriptor.0;
    let f = fmt((*t).fmt);
    send!(d,c"setTextureType:",usize=>p.r#type as usize;());
    send!(d,c"setPixelFormat:",usize=>f.pf;());
    send!(d,c"setWidth:",usize=>(*t).w as usize;());
    send!(d,c"setHeight:",usize=>p.height as usize;());
    send!(d,c"setDepth:",usize=>p.depth as usize;());
    send!(d,c"setArrayLength:",usize=>p.layers as usize;());
    send!(d,c"setMipmapLevelCount:",usize=>p.levels as usize;());
    send!(d,c"setUsage:",usize=>p.usage as usize;());
    let storage = if p.is_private != 0 {
        MTLStorageModePrivate
    } else {
        MTLStorageModeShared
    };
    send!(d,c"setStorageMode:",usize=>storage;());
    if p.swizzled != 0 {
        send!(d,c"setSwizzle:",u32=>p.channels;());
        if rt != 0 {
            red!(
                "texture %ux%u %s with a swizzle is a framebuffer attachment (Metal renders into no swizzled texture)",
                (*t).w,
                (*t).h,
                f.name
            );
        }
    }
    take(&raw mut (*t).linear_rt, null_mut());
    let texture = send!(g_dev,c"newTextureWithDescriptor:",Id=>d;Id);
    take(&raw mut (*t).tex, texture);
    if texture.is_null() {
        log!(
            "[RED] texture %ux%u %s (%d levels) could not be made",
            (*t).w,
            (*t).h,
            f.name,
            p.levels
        );
    }
    (!texture.is_null()) as i32
}

pub(super) unsafe extern "C" fn tex_make(t: *mut tex_t, rt: i32) -> i32 {
    if (*t).made != 0 {
        return (!(*t).tex.is_null()) as i32;
    }
    let _pool = Pool::new();
    if feo_gl_texture_make(t, rt, FORMATS.0.as_ptr(), tex_swz, tex_allocate, tex_write) == 0 {
        return 0;
    }
    let suffix = if (*t).target == GL_TEXTURE_CUBE_MAP {
        c", cube"
    } else {
        c""
    };
    olog!(
        "texture %ux%u %s, %d levels%s",
        (*t).w,
        (*t).h,
        fmt((*t).fmt).name,
        (*t).levels,
        suffix.as_ptr()
    );
    1
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn dm_gl_retain_texture_2d(name: u32) -> Id {
    gl_enter();
    let t = tex_of(name);
    let result = if !t.is_null() && (*t).target == GL_TEXTURE_2D && tex_make(t, 0) != 0 {
        objc_retain((*t).tex)
    } else {
        null_mut()
    };
    gl_leave();
    result
}

fn plane(width: usize, height: usize) -> MTLSize {
    MTLSize {
        width,
        height,
        depth: 1,
    }
}

// Metal uses a separate slice for arrays and cubes, and an origin.z for volumes.
#[derive(Clone, Copy)]
struct TextureView {
    image: Id,
    slice: usize,
    level: usize,
    origin: MTLOrigin,
}

impl TextureView {
    fn at(image: Id, slice: usize, level: usize, x: usize, y: usize, z: usize) -> Self {
        Self {
            image,
            slice,
            level,
            origin: MTLOrigin { x, y, z },
        }
    }
    fn layer(image: Id, i: i32, p: copy_image_t, volume: i32) -> Self {
        let z = (p.z + i) as usize;
        let (slice, depth) = if volume != 0 { (0, z) } else { (z, 0) };
        Self::at(
            image,
            slice,
            p.level as usize,
            p.x as usize,
            p.y as usize,
            depth,
        )
    }
    unsafe fn copy_to(self, b: Id, size: MTLSize, to: Self) {
        send!(b,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
            Id=>self.image,usize=>self.slice,usize=>self.level,MTLOrigin=>self.origin,MTLSize=>size,
            Id=>to.image,usize=>to.slice,usize=>to.level,MTLOrigin=>to.origin;());
    }
    unsafe fn read(self, b: Id, size: MTLSize, to: BufferView) {
        send!(b,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:",
            Id=>self.image,usize=>self.slice,usize=>self.level,MTLOrigin=>self.origin,MTLSize=>size,
            Id=>to.buffer,usize=>to.offset,usize=>to.pitch,usize=>to.bytes;());
    }
    unsafe fn upload(self, b: Id, size: MTLSize, src: BufferView) {
        send!(b,c"copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
            Id=>src.buffer,usize=>src.offset,usize=>src.pitch,usize=>src.bytes,MTLSize=>size,
            Id=>self.image,usize=>self.slice,usize=>self.level,MTLOrigin=>self.origin;());
    }
}

#[derive(Clone, Copy)]
struct BufferView {
    buffer: Id,
    offset: usize,
    pitch: usize,
    bytes: usize,
}

unsafe fn upload_commands(current: bool, label: &CStr) -> Id {
    if current {
        pass_end();
        cb_get()
    } else {
        let cb = send!(g_q,c"commandBuffer";Id);
        send!(cb,c"setLabel:",Id=>ns(label);());
        cb
    }
}

unsafe fn finish_blit(b: Id) {
    send!(b,c"endEncoding";());
    g_n_blit.fetch_add(1, Ordering::Relaxed);
}

unsafe fn submit_upload(cb: Id) {
    if cb != g_cb {
        dm_gfx_enter();
        cb_commit_one(cb);
        dm_gfx_leave();
    }
}

unsafe extern "C" fn tex_write(
    t: *mut tex_t,
    face: i32,
    lv: i32,
    x: u32,
    y: u32,
    z: u32,
    w: u32,
    h: u32,
    data: *const c_void,
    pitch: usize,
) {
    g_n_up.fetch_add(1, Ordering::Relaxed);
    let Some(bytes) = pitch.checked_mul(fmt_rows((*t).fmt, h)) else {
        gl_error(GL_OUT_OF_MEMORY);
        return;
    };
    let dst = TextureView::at(
        (*t).tex,
        face as usize,
        lv as usize,
        x as usize,
        y as usize,
        z as usize,
    );
    let size = plane(w as usize, h as usize);
    if (*t).r#use <= g_done.load(Ordering::Acquire)
        && send!(dst.image,c"storageMode";usize) == MTLStorageModeShared
    {
        let region = MTLRegion {
            origin: dst.origin,
            size,
        };
        let image_bytes = if (*t).target == GL_TEXTURE_3D {
            bytes
        } else {
            0
        };
        send!(dst.image,c"replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",
              MTLRegion=>region,usize=>dst.level,usize=>dst.slice,*const c_void=>data,usize=>pitch,usize=>image_bytes;());
        return;
    }
    // Writes to an image in use by this frame must follow the active render pass.
    let mut offset = 0;
    let buffer = arena_alloc(bytes, &mut offset);
    let contents = send!(buffer,c"contents";*mut u8);
    if contents.is_null() {
        gl_error(GL_OUT_OF_MEMORY);
        return;
    }
    ptr::copy_nonoverlapping(data.cast::<u8>(), contents.add(offset), bytes);
    let cb = upload_commands((*t).r#use >= g_serial, c"gl upload");
    let b = send!(cb,c"blitCommandEncoder";Id);
    dst.upload(
        b,
        size,
        BufferView {
            buffer,
            offset,
            pitch,
            bytes,
        },
    );
    finish_blit(b);
    submit_upload(cb);
}

fn cube_face(target: u32) -> bool {
    (GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z).contains(&target)
}

unsafe extern "C" fn tex_image_bound(target: u32) -> *mut tex_t {
    if matches!(target, GL_TEXTURE_2D | GL_TEXTURE_2D_ARRAY | GL_TEXTURE_3D) || cube_face(target) {
        bound_tex(target)
    } else {
        null_mut()
    }
}

unsafe extern "C" fn tex_image(
    t: *mut tex_t,
    target: u32,
    level: i32,
    ifmt: i32,
    f: i32,
    w: u32,
    h: u32,
    d: u32,
    data: Id,
    pitch: usize,
) {
    let args = feo_gl_texture_level {
        target,
        level,
        ifmt,
        f,
        w,
        h,
        d,
        data,
        pitch,
    };
    match feo_gl_texture_image(
        t,
        &args,
        FORMATS.0.as_ptr(),
        tex_clear_flush,
        tex_drop,
        tex_write,
    ) {
        1 => red!(
            "glTexImage target %#x level %d with no texture bound",
            target,
            level
        ),
        2 => red!(
            "texture level %d in format %s, its level 0 in %s",
            level,
            fmt(f).name,
            fmt((*t).fmt).name
        ),
        3 => red!(
            "texture level %d given after the texture was made with %d levels: ignored",
            level,
            (*t).levels
        ),
        _ => (),
    }
}

// Names, bindings and sampler objects.
unsafe fn texture_objects() -> feo_gl_texture_objects {
    feo_gl_texture_objects {
        names: g_texs,
        count: g_ntexs,
        first: &raw mut S.units[0].t2d,
        stride: size_of::<feo_gl_texture_unit>(),
        assign: tex_bind_set,
        release: tex_release,
    }
}

pub(super) unsafe extern "C" fn h_glGenTextures(n: i32, out: *mut u32) {
    for i in 0..n {
        out.add(i as usize).write_unaligned(tex_new());
    }
}

pub(super) unsafe extern "C" fn h_glIsTexture(name: u32) -> u32 {
    let t = tex_of(name);
    (!t.is_null() && (*t).target != 0) as u32
}

pub(super) unsafe extern "C" fn h_glCreateTextures(target: u32, n: i32, out: *mut u32) {
    let rc = feo_gl_texture_create(target, n);
    if rc > 0 {
        gl_error(rc as u32);
        return;
    }
    if rc < 0 {
        red!("glCreateTextures target %#x not implemented", target);
        return;
    }
    for i in 0..n {
        let name = tex_new();
        out.add(i as usize).write_unaligned(name);
        tex_init_params(tex_of(name), target);
    }
}

pub(super) unsafe extern "C" fn h_glDeleteTextures(n: i32, names: *const u32) {
    feo_gl_texture_delete(texture_objects(), n, names, S.fb, S.read_fb, fb_detach_obj)
}

pub(super) unsafe extern "C" fn h_glActiveTexture(unit: u32) {
    if (GL_TEXTURE0..GL_TEXTURE0 + NUNITS as u32).contains(&unit) {
        S.unit = (unit - GL_TEXTURE0) as i32;
    }
}

pub(super) unsafe extern "C" fn h_glBindTexture(target: u32, name: u32) {
    match feo_gl_texture_bind(
        texture_objects(),
        S.unit as u32,
        target,
        name,
        tex_at,
        tex_init_params,
    ) {
        ..0 => red!("texture target %#x not implemented", target),
        0 => red!("glBindTexture of name %u", name),
        _ => (),
    }
}

unsafe extern "C" fn texture_bind_error(error: i32, target: u32, name: *const c_char) {
    if error != 0 {
        gl_error_at(error as u32, name);
    } else {
        red!("glBindTextures: texture target %#x not implemented", target);
    }
}

pub(super) unsafe extern "C" fn h_glBindTextures(first: u32, count: i32, names: *const u32) {
    feo_gl_texture_bind_many(
        texture_objects(),
        first,
        count,
        names,
        texture_bind_error,
        c"h_glBindTextures".as_ptr(),
    );
}

unsafe fn tex_buffer_set(t: *mut tex_t, internal: u32, name: u32) {
    let b = buf_of(name);
    let f = feo_gl_texture_buffer((!t.is_null()) as i32, internal, name, (!b.is_null()) as i32);
    if f < 0 {
        gl_error((-f) as u32);
        return;
    }
    texture_buffer_attach(t, b);
    (*t).fmt = f;
    (*t).ifmt = internal as i32;
}

pub(super) unsafe extern "C" fn h_glTexBuffer(target: u32, internal: u32, name: u32) {
    if target != GL_TEXTURE_BUFFER {
        gl_error(GL_INVALID_ENUM);
        return;
    }
    tex_buffer_set(bound_tex(target), internal, name);
}

pub(super) unsafe extern "C" fn h_glTextureBuffer(name: u32, internal: u32, buffer: u32) {
    let t = tex_of(name);
    if t.is_null() || (*t).target != GL_TEXTURE_BUFFER {
        gl_error(GL_INVALID_OPERATION);
        return;
    }
    tex_buffer_set(t, internal, buffer);
}

unsafe fn tex_param(t: *mut tex_t, p: u32, kind: u32, v: *const c_void, direct: Option<&CStr>) {
    if let Some(name) = direct
        && (t.is_null() || (*t).target == 0 || (*t).target == GL_TEXTURE_BUFFER)
    {
        gl_error_at(GL_INVALID_OPERATION, name.as_ptr());
        return;
    }
    if t.is_null() {
        return;
    }
    let view = feo_gl_sampler_texture {
        maxlv: &raw mut (*t).maxlv,
        swz: (*t).swz.as_mut_ptr(),
        dirty: &raw mut (*t).smp_dirty,
        generate: &raw mut (*t).gen_mip,
        made: (*t).made,
    };
    match feo_gl_sampler_param(&raw mut (*t).sp, &view, p, kind, v) {
        0 => red!("glTexParameter(%#x) not implemented", p),
        2 => red!("texture swizzle changed after the texture was made: ignored"),
        _ => (),
    }
}
pub(super) unsafe extern "C" fn h_glTexParameteri(target: u32, p: u32, v: i32) {
    tex_param(
        bound_tex(target),
        p,
        FEO_SAMP_I,
        (&raw const v).cast(),
        None,
    )
}
pub(super) unsafe extern "C" fn h_glTexParameterf(target: u32, p: u32, v: f32) {
    tex_param(
        bound_tex(target),
        p,
        FEO_SAMP_F,
        (&raw const v).cast(),
        None,
    )
}
pub(super) unsafe extern "C" fn h_glTexParameterfv(target: u32, p: u32, v: *const f32) {
    tex_param(bound_tex(target), p, FEO_SAMP_FV, v.cast(), None)
}
pub(super) unsafe extern "C" fn h_glTexParameteriv(target: u32, p: u32, v: *const i32) {
    tex_param(bound_tex(target), p, FEO_SAMP_IV, v.cast(), None)
}
pub(super) unsafe extern "C" fn h_glTextureParameteri(name: u32, p: u32, v: i32) {
    tex_param(
        tex_of(name),
        p,
        FEO_SAMP_I,
        (&raw const v).cast(),
        Some(c"h_glTextureParameteri"),
    )
}
pub(super) unsafe extern "C" fn h_glTextureParameterf(name: u32, p: u32, v: f32) {
    tex_param(
        tex_of(name),
        p,
        FEO_SAMP_F,
        (&raw const v).cast(),
        Some(c"h_glTextureParameterf"),
    )
}
pub(super) unsafe extern "C" fn h_glTextureParameterfv(name: u32, p: u32, v: *const f32) {
    tex_param(
        tex_of(name),
        p,
        FEO_SAMP_FV,
        v.cast(),
        Some(c"h_glTextureParameterfv"),
    )
}

unsafe fn sampler_objects() -> feo_gl_sampler_objects {
    feo_gl_sampler_objects {
        names: g_sos,
        count: g_nsos,
        first: &raw mut S.units[0].samp,
        stride: size_of::<feo_gl_texture_unit>(),
        assign: so_bind_set,
        release: so_release,
    }
}
pub(super) unsafe extern "C" fn h_glGenSamplers(n: i32, out: *mut u32) {
    for i in 0..n {
        out.add(i as usize).write_unaligned(so_new());
    }
}
pub(super) unsafe extern "C" fn h_glDeleteSamplers(n: i32, names: *const u32) {
    feo_gl_sampler_delete(sampler_objects(), n, names)
}
pub(super) unsafe extern "C" fn h_glIsSampler(name: u32) -> u32 {
    (!so_of(name).is_null()) as u32
}
pub(super) unsafe extern "C" fn h_glBindSampler(unit: u32, name: u32) {
    match feo_gl_sampler_bind(sampler_objects(), unit, name) {
        ..0 => red!(
            "glBindSampler on unit %u: the layer has %d",
            unit,
            NUNITS as i32
        ),
        0 => red!(
            "glBindSampler of sampler %u, which glGenSamplers did not give",
            name
        ),
        _ => (),
    }
}
unsafe fn so_param(name: u32, p: u32, kind: u32, v: *const c_void) {
    let o = so_of(name);
    if o.is_null() {
        red!(
            "glSamplerParameter on sampler %u, which glGenSamplers did not give",
            name
        );
        return;
    }
    if feo_gl_sampler_param(&raw mut (*o).sp, null(), p, kind, v) == 0 {
        red!("glSamplerParameter(%#x) not implemented", p);
    }
}
pub(super) unsafe extern "C" fn h_glSamplerParameteri(name: u32, p: u32, v: i32) {
    so_param(name, p, FEO_SAMP_I, (&raw const v).cast())
}
pub(super) unsafe extern "C" fn h_glSamplerParameterf(name: u32, p: u32, v: f32) {
    so_param(name, p, FEO_SAMP_F, (&raw const v).cast())
}
pub(super) unsafe extern "C" fn h_glSamplerParameterfv(name: u32, p: u32, v: *const f32) {
    so_param(name, p, FEO_SAMP_FV, v.cast())
}
pub(super) unsafe extern "C" fn h_glSamplerParameteriv(name: u32, p: u32, v: *const i32) {
    so_param(name, p, FEO_SAMP_IV, v.cast())
}

// With a pixel unpack buffer, a GL pointer is a byte offset. CPU reads wait
// for any preceding glReadPixels writes to the same buffer.
unsafe extern "C" fn unpack_resolve(p: *const c_void, need: usize, out: *mut *const c_void) -> i32 {
    let b = S.unpack_buf.obj;
    if b.is_null() {
        *out = p;
        return 1;
    }
    let offset = p as usize;
    if (*b).mb.is_null() || offset > (*b).size || need > (*b).size - offset {
        red!(
            "texture upload from pixel unpack buffer %u at %#lx (+%zu > %zu): outside it",
            S.unpack_buf.name,
            offset,
            need,
            (*b).size
        );
        gl_error(GL_INVALID_OPERATION);
        return 0;
    }
    if need != 0
        && (*b).write_use > g_done.load(Ordering::Acquire)
        && buf_wait_gpu(
            b,
            c"texture upload".as_ptr(),
            GL_PIXEL_UNPACK_BUFFER,
            offset as isize,
            need as isize,
        ) == 0
    {
        return 0;
    }
    let contents = send!((*b).mb,c"contents";*const u8);
    if contents.is_null() {
        gl_error(GL_INVALID_OPERATION);
        return 0;
    }
    *out = contents.add(offset).cast();
    1
}

unsafe extern "C" fn texture_warning(
    code: i32,
    ifmt: i32,
    format: u32,
    ty: u32,
    f: i32,
    w: i32,
    h: i32,
    size: i32,
    need: usize,
) {
    match code {
        0 => log!(
            "[RED] texture internal format %#x (format %#x, type %#x) not mapped",
            ifmt,
            format,
            ty
        ),
        1 => red!(
            "glTexImage3D internal format %#x (format %#x, type %#x) not mapped",
            ifmt,
            format,
            ty
        ),
        2 => red!(
            "glCompressedTexImage2D: %d bytes for %dx%d %s (%zu expected)",
            size,
            w,
            h,
            fmt(f).name,
            need
        ),
        3 => red!(
            "texture data of format %#x type %#x into %s not converted (zeros)",
            format,
            ty,
            fmt(f).name
        ),
        4 => red!(
            "texture data of format %#x type %#x into %s not converted (zeros)",
            format,
            ty,
            fmt(f).name
        ),
        5 => red!("colour-index texture data with GL_COLOR_TABLE disabled"),
        _ => (),
    }
}

const TEXTURE_OPS: feo_gl_texture_ops = feo_gl_texture_ops {
    formats: FORMATS.0.as_ptr(),
    named: tex_of,
    bound: bound_tex,
    image_bound: tex_image_bound,
    format: feo_gl_format,
    sub_format: feo_gl_sub_format,
    layout: unpack_layout,
    resolve: unpack_resolve,
    convert: pixels_convert,
    flush: tex_clear_flush,
    make: tex_make,
    write: tex_write,
    image: tex_image,
    mips: tex_generate_mipmap,
    warn: texture_warning,
};

fn image_dimensions(level: i32, w: i32, h: i32) -> bool {
    if !(0..MAXLV as i32).contains(&level) {
        return false;
    }
    let limit = 16384u32 >> level;
    (w as u32) <= limit && (h as u32) <= limit
}

unsafe fn report_error(err: u32) {
    if err != 0 {
        gl_error(err);
    }
}

// Split-stack calls first collect the arguments that the AAPCS64 caller
// passed beyond x7. Trailing scalars occupy eight-byte slots in the guest.
bigstack!(teximg_impl_bs,teximg_impl,arg:*const teximg_args);
unsafe extern "C" fn teximg_impl(a: *const teximg_args) {
    let _pool = Pool::new();
    report_error(feo_gl_texture_upload2(
        &TEXTURE_OPS,
        a,
        (!S.unpack_buf.obj.is_null()) as i32,
        S.transfer.color_table,
    ));
}

pub(super) unsafe extern "C" fn h_glTexImage2D(
    target: u32,
    level: i32,
    ifmt: i32,
    w: i32,
    h: i32,
    _border: i32,
    format: u32,
    ty: u32,
    pixels: *const c_void,
) {
    if !image_dimensions(level, w, h) {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    teximg_impl_bs(&teximg_args {
        target,
        level,
        ifmt,
        w,
        h,
        format,
        r#type: ty,
        pixels,
        ..zeroed()
    });
}

pub(super) unsafe extern "C" fn h_glTextureImage2DEXT(
    name: u32,
    target: u32,
    level: i32,
    ifmt: i32,
    w: i32,
    h: i32,
    border: i32,
    format: u32,
    ty: u64,
    pixels: *const c_void,
) {
    let object_target = if cube_face(target) {
        GL_TEXTURE_CUBE_MAP
    } else if target == GL_TEXTURE_2D {
        target
    } else {
        gl_error(GL_INVALID_ENUM);
        return;
    };
    if name == 0 || name > 1 << 20 {
        gl_error(GL_INVALID_OPERATION);
        return;
    }
    let mut t = tex_of(name);
    if t.is_null() {
        t = tex_at(name);
    }
    if (*t).target == 0 {
        tex_init_params(t, object_target);
    }
    if (*t).target != object_target || (*t).slevels != 0 {
        gl_error(GL_INVALID_OPERATION);
        return;
    }
    if !image_dimensions(level, w, h)
        || border != 0
        || (object_target == GL_TEXTURE_CUBE_MAP && w != h)
    {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    teximg_impl_bs(&teximg_args {
        target,
        level,
        ifmt,
        w,
        h,
        format,
        r#type: ty as u32,
        pixels,
        dsa: 1,
        tex_name: name,
        ..zeroed()
    });
}

pub(super) unsafe extern "C" fn h_glTexSubImage2D(
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    ty: u32,
    pixels: *const c_void,
) {
    teximg_impl_bs(&teximg_args {
        target,
        level,
        x,
        y,
        w,
        h,
        format,
        r#type: ty,
        pixels,
        sub: 1,
        ..zeroed()
    });
}
pub(super) unsafe extern "C" fn h_glTextureSubImage2D(
    name: u32,
    level: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    ty: u32,
    pixels: *const c_void,
) {
    teximg_impl_bs(&teximg_args {
        level,
        x,
        y,
        w,
        h,
        format,
        r#type: ty,
        pixels,
        sub: 1,
        dsa: 1,
        tex_name: name,
        ..zeroed()
    });
}
pub(super) unsafe extern "C" fn h_glCompressedTexImage2D(
    target: u32,
    level: i32,
    ifmt: u32,
    w: i32,
    h: i32,
    _border: i32,
    size: i32,
    data: *const c_void,
) {
    teximg_impl_bs(&teximg_args {
        target,
        level,
        ifmt: ifmt as i32,
        w,
        h,
        pixels: data,
        size,
        compressed: 1,
        ..zeroed()
    });
}

unsafe fn tex_storage(target: u32, levels: i32, ifmt: u32, w: i32, h: i32, d: i32) {
    let t = bound_tex(target);
    let f = feo_gl_format(ifmt as i32, 0, 0, &mut 0);
    if t.is_null() || f < 0 || levels <= 0 || w <= 0 || h <= 0 || d <= 0 {
        red!(
            "glTexStorage(%#x, %d levels, %#x, %dx%dx%d) not implemented",
            target,
            levels,
            ifmt,
            w,
            h,
            d
        );
        return;
    }
    feo_gl_texture_storage_set(t, levels, ifmt, f, w, h, d, tex_drop);
}

pub(super) unsafe extern "C" fn h_glTextureStorage2D(
    name: u32,
    levels: i32,
    ifmt: u32,
    w: i32,
    h: i32,
) {
    let t = tex_of(name);
    let (target, storage) = if t.is_null() {
        (0, 0)
    } else {
        ((*t).target, (*t).slevels)
    };
    let err = feo_gl_upload_storage(target, storage, levels, ifmt, w, h);
    if err != 0 {
        gl_error(err);
        return;
    }
    let f = feo_gl_format(ifmt as i32, 0, 0, &mut 0);
    if f < 0 {
        red!(
            "glTextureStorage2D(%#x, %d levels, %#x, %dx%d) not implemented",
            target,
            levels,
            ifmt,
            w,
            h
        );
        return;
    }
    feo_gl_texture_storage_set(t, levels, ifmt, f, w, h, 1, tex_drop);
}
pub(super) unsafe extern "C" fn h_glClearTexImage(
    name: u32,
    level: i32,
    format: u32,
    ty: u32,
    data: *const c_void,
) {
    let _pool = Pool::new();
    report_error(feo_gl_texture_clear(
        &TEXTURE_OPS,
        name,
        level,
        format,
        ty,
        data,
        g_pend_clear.bits,
        convert_pixel,
        clears_flush,
    ));
}
pub(super) unsafe extern "C" fn h_glTexStorage2D(
    target: u32,
    levels: i32,
    ifmt: u32,
    w: i32,
    h: i32,
) {
    tex_storage(target, levels, ifmt, w, h, 1)
}
pub(super) unsafe extern "C" fn h_glTexStorage3D(
    target: u32,
    levels: i32,
    ifmt: u32,
    w: i32,
    h: i32,
    d: i32,
) {
    tex_storage(target, levels, ifmt, w, h, d)
}

bigstack!(tex3d_impl_bs,tex3d_impl,arg:*const tex3d_args);
unsafe extern "C" fn tex3d_impl(a: *const tex3d_args) {
    let _pool = Pool::new();
    report_error(feo_gl_texture_upload3(
        &TEXTURE_OPS,
        a,
        (!S.unpack_buf.obj.is_null()) as i32,
    ))
}

pub(super) unsafe extern "C" fn h_glTexSubImage3D(
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
    d: i32,
    format: u64,
    ty: u64,
    pixels: *const c_void,
) {
    tex3d_impl_bs(&tex3d_args {
        target,
        level,
        ifmt: 0,
        x,
        y,
        z,
        w,
        h,
        d,
        format: format as u32,
        r#type: ty as u32,
        pixels,
        sub: 1,
    });
}

pub(super) unsafe extern "C" fn h_glTexImage3D(
    target: u32,
    level: i32,
    ifmt: i32,
    w: i32,
    h: i32,
    d: i32,
    border: i32,
    format: u32,
    ty: u64,
    pixels: *const c_void,
) {
    if !image_dimensions(level, w, h) || border != 0 || !(0..=2048).contains(&d) {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    tex3d_impl_bs(&tex3d_args {
        target,
        level,
        ifmt,
        x: 0,
        y: 0,
        z: 0,
        w,
        h,
        d,
        format,
        r#type: ty as u32,
        pixels,
        sub: 0,
    });
}

bigstack!(compressed_impl_bs,compressed_impl,arg:*const compressed_args);
unsafe extern "C" fn compressed_impl(a: *const compressed_args) {
    let _pool = Pool::new();
    let err = feo_gl_texture_compressed(&TEXTURE_OPS, a, (!S.unpack_buf.obj.is_null()) as i32);
    let sub = if (*a).sub != 0 { c"Sub" } else { c"" };
    match err {
        1 => red!(
            "glCompressedTex%sImage3D target %#x not implemented (2D arrays only)",
            sub.as_ptr(),
            (*a).target
        ),
        2 => red!(
            "glCompressedTex%sImage%dD format %#x not mapped",
            sub.as_ptr(),
            (*a).dims,
            (*a).format
        ),
        _ => report_error(err),
    }
}
pub(super) unsafe extern "C" fn h_glCompressedTexImage3D(
    target: u32,
    level: i32,
    format: u32,
    w: i32,
    h: i32,
    d: i32,
    border: i32,
    size: i32,
    data: *const c_void,
) {
    compressed_impl_bs(&compressed_args {
        target,
        format,
        level,
        border,
        w,
        h,
        d,
        size,
        data,
        dims: 3,
        ..zeroed()
    });
}
pub(super) unsafe extern "C" fn h_glCompressedTexSubImage3D(
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
    d: i32,
    format: u64,
    size: u64,
    data: *const c_void,
) {
    compressed_impl_bs(&compressed_args {
        target,
        format: format as u32,
        level,
        x,
        y,
        z,
        w,
        h,
        d,
        size: size as i32,
        data,
        sub: 1,
        dims: 3,
        ..zeroed()
    });
}
pub(super) unsafe extern "C" fn h_glCompressedTexSubImage2D(
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    size: i32,
    data: *const c_void,
) {
    compressed_impl_bs(&compressed_args {
        target,
        format,
        level,
        x,
        y,
        w,
        h,
        d: 1,
        size,
        data,
        sub: 1,
        dims: 2,
        ..zeroed()
    });
}
pub(super) unsafe extern "C" fn h_glCompressedTextureSubImage2D(
    name: u32,
    level: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    size: i32,
    data: *const c_void,
) {
    compressed_impl_bs(&compressed_args {
        format,
        level,
        x,
        y,
        w,
        h,
        d: 1,
        size,
        data,
        sub: 1,
        dims: 2,
        dsa: 1,
        tex_name: name,
        ..zeroed()
    });
}

unsafe extern "C" fn tex_generate_mipmap(t: *mut tex_t) {
    let mut slices = 0;
    let route = feo_gl_texture_mipmap(
        t,
        FORMATS.0.as_ptr(),
        &raw const g_serial,
        tex_clear_flush,
        tex_make,
        &mut slices,
    );
    if route < 0 {
        red!(
            "glGenerateMipmap of a %s texture not implemented",
            fmt((*t).fmt).name
        );
        return;
    }
    if route == 0 {
        return;
    }
    let cb = upload_commands(route == 2, c"gl mipmaps");
    let b = send!(cb,c"blitCommandEncoder";Id);
    if slices != 0 {
        // Retain the old level until the encoder has captured its backing store.
        let old = Owned(ptr::replace(&raw mut (*t).tex, null_mut()));
        let private = send!(old.0,c"storageMode";usize) == MTLStorageModePrivate;
        if feo_gl_texture_expand(t, private as i32, tex_make) == 0 {
            send!(b,c"endEncoding";());
            return;
        }
        send!(b,c"copyFromTexture:sourceSlice:sourceLevel:toTexture:destinationSlice:destinationLevel:sliceCount:levelCount:",
            Id=>old.0,usize=>0,usize=>0,Id=>(*t).tex,usize=>0,usize=>0,usize=>slices as usize,usize=>1;());
        (*t).r#gen = (*t).r#gen.wrapping_add(1);
    }
    if (*t).levels > 1 {
        send!(b,c"generateMipmapsForTexture:",Id=>(*t).tex;());
    }
    finish_blit(b);
    (*t).r#use = g_serial;
    submit_upload(cb);
}

pub(super) unsafe extern "C" fn h_glGenerateMipmap(target: u32) {
    let _pool = Pool::new();
    tex_generate_mipmap(bound_tex(target));
}
pub(super) unsafe extern "C" fn h_glGenerateTextureMipmap(name: u32) {
    let _pool = Pool::new();
    let t = tex_of(name);
    if t.is_null() || (*t).target == 0 || (*t).target == GL_TEXTURE_BUFFER {
        gl_error(GL_INVALID_OPERATION);
        return;
    }
    tex_generate_mipmap(t);
}

// Framebuffer attachments are shared with the render pass encoder.
pub(super) unsafe extern "C" fn h_glGenFramebuffers(n: i32, out: *mut u32) {
    feo_gl_fb_generate(&raw const fb_host, 0, n, out);
}
pub(super) unsafe extern "C" fn h_glCreateFramebuffers(n: i32, out: *mut u32) {
    report_error(feo_gl_fb_generate(&raw const fb_host, 1, n, out) as u32);
}
pub(super) unsafe extern "C" fn h_glDeleteFramebuffers(n: i32, f: *const u32) {
    feo_gl_fb_delete(&raw const fb_host, 0, n, f);
}
pub(super) unsafe extern "C" fn h_glBindFramebuffer(target: u32, f: u32) {
    if feo_gl_fb_bind(&raw const fb_host, target, f) == 0 {
        red!("glBindFramebuffer of name %u", f);
    }
}
pub(super) unsafe extern "C" fn h_glIsFramebuffer(f: u32) -> u32 {
    let fb = fb_of(f);
    (!fb.is_null() && (*fb).bound != 0) as u32
}

unsafe extern "C" fn fb_samples(a: *const att_t) -> u32 {
    let t = if (*a).kind == 1 {
        (*(*a).tex).tex
    } else {
        (*(*a).rb).tex
    };
    send!(t,c"sampleCount";usize) as u32
}

unsafe fn fb_status(fb: u32, target: u32, named: i32) -> u32 {
    let status = feo_gl_fb_status(fb, fb_of(fb), target, named, fb_samples);
    if status < 0 {
        gl_error((-status) as u32);
        return 0;
    }
    status as u32
}

pub(super) unsafe extern "C" fn h_glCheckFramebufferStatus(target: u32) -> u32 {
    let fb = if target == GL_READ_FRAMEBUFFER {
        S.read_fb
    } else {
        S.fb
    };
    fb_status(fb, target, 0)
}
pub(super) unsafe extern "C" fn h_glCheckNamedFramebufferStatus(fb: u32, target: u32) -> u32 {
    fb_status(fb, target, 1)
}

unsafe extern "C" fn fb_before_draw(fb: u32) {
    if g_pend_clear.fb == fb {
        clears_flush();
    }
    if P.open != 0 && P.fb == fb {
        pass_end();
    }
}

pub(super) unsafe extern "C" fn h_glDrawBuffers(n: i32, b: *const u32) {
    report_error(feo_gl_fb_draw(
        S.fb,
        fb_of(S.fb),
        &raw mut S.default_draw,
        n,
        b,
        fb_before_draw,
    ));
}
pub(super) unsafe extern "C" fn h_glDrawBuffer(b: u32) {
    h_glDrawBuffers(1, &b);
}
pub(super) unsafe extern "C" fn h_glReadBuffer(b: u32) {
    report_error(feo_gl_fb_read(S.read_fb, fb_of(S.read_fb), &raw mut S.default_read, b) as u32);
}

// Invalidate and discard are storage hints. This renderer uses store actions
// for every pass, so the contents stay valid for subsequent reads.
pub(super) unsafe extern "C" fn h_glInvalidateFramebuffer(_target: u32, _n: i32, _att: *const u32) {
}
pub(super) unsafe extern "C" fn h_glInvalidateSubFramebuffer(
    _target: u32,
    _n: i32,
    _att: *const u32,
    _x: i32,
    _y: i32,
    _w: i32,
    _h: i32,
) {
}
pub(super) unsafe extern "C" fn h_glInvalidateTexImage(_texture: u32, _level: i32) {}
pub(super) unsafe extern "C" fn h_glInvalidateTexSubImage(
    _texture: u32,
    _level: i32,
    _x: i32,
    _y: i32,
    _z: i32,
    _w: i32,
    _h: i32,
    _d: i32,
) {
}
pub(super) unsafe extern "C" fn h_glInvalidateBufferData(_buffer: u32) {}
pub(super) unsafe extern "C" fn h_glInvalidateBufferSubData(
    _buffer: u32,
    _off: isize,
    _len: isize,
) {
}
pub(super) unsafe extern "C" fn h_glDiscardFramebufferEXT(_target: u32, _n: i32, _att: *const u32) {
}

pub(super) unsafe extern "C" fn h_glGenRenderbuffers(n: i32, out: *mut u32) {
    feo_gl_fb_generate(&raw const fb_host, 2, n, out);
}
pub(super) unsafe extern "C" fn h_glDeleteRenderbuffers(n: i32, r: *const u32) {
    feo_gl_fb_delete(&raw const fb_host, 1, n, r);
}
pub(super) unsafe extern "C" fn h_glBindRenderbuffer(_target: u32, r: u32) {
    if feo_gl_rb_bind(&raw const fb_host, r) == 0 {
        red!("glBindRenderbuffer of name %u", r);
    }
}
pub(super) unsafe extern "C" fn h_glIsRenderbuffer(r: u32) -> u32 {
    let rb = rb_of(r);
    (!rb.is_null() && (*rb).bound != 0) as u32
}
pub(super) unsafe extern "C" fn h_glRenderbufferStorageMultisample(
    target: u32,
    samples: i32,
    ifmt: u32,
    w: i32,
    h: i32,
) {
    if samples > 1 {
        red!(
            "multisampled renderbuffer (%d samples): made with one sample",
            samples
        );
    }
    h_glRenderbufferStorage(target, ifmt, w, h);
}
pub(super) unsafe extern "C" fn h_glGetRenderbufferParameteriv(_target: u32, p: u32, v: *mut i32) {
    if feo_gl_rb_query(S.rb.obj, p, (!g_ctx_es.is_null()) as i32, v) == 0 {
        red!("glGetRenderbufferParameteriv(%#x) not implemented", p);
    }
}

pub(super) unsafe extern "C" fn h_glRenderbufferStorage(_target: u32, ifmt: u32, w: i32, h: i32) {
    let r = S.rb.obj;
    let f = feo_gl_format(ifmt as i32, GL_RGBA, GL_UNSIGNED_BYTE, &mut 0);
    if r.is_null() || f < 0 || w <= 0 || h <= 0 {
        red!(
            "glRenderbufferStorage(%#x, %dx%d) not implemented",
            ifmt,
            w,
            h
        );
        return;
    }
    let _pool = Pool::new();
    let td = send!(class(c"MTLTextureDescriptor"),c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
        usize=>fmt(f).pf,usize=>w as usize,usize=>h as usize,bool=>false;Id);
    send!(td,c"setUsage:",usize=>MTLTextureUsageRenderTarget|MTLTextureUsageShaderRead;());
    send!(td,c"setStorageMode:",usize=>MTLStorageModePrivate;());
    take(&raw mut (*r).linear_rt, null_mut());
    take(
        &raw mut (*r).tex,
        send!(g_dev,c"newTextureWithDescriptor:",Id=>td;Id),
    );
    (*r).fmt = f;
    (*r).ifmt = ifmt as i32;
    (*r).w = w as u32;
    (*r).h = h as u32;
    (*r).r#gen = (*r).r#gen.wrapping_add(1);
    olog!("renderbuffer %u: %dx%d %s", S.rb.name, w, h, fmt(f).name);
}

unsafe fn fb_attach_obj(target: u32, att: u32, op: u32, name: u32, level: i32, detail: i32) {
    match feo_gl_fb_attach(&raw const fb_host, target, att, op, name, level, detail) {
        -1 => red!("attachment to framebuffer 0 or to one never generated"),
        -2 => red!("framebuffer attachment %#x not implemented", att),
        0 => (),
        rc => {
            let function = if op == FB_NAMED && rc as u32 != GL_INVALID_ENUM {
                c"h_glNamedFramebufferTexture"
            } else {
                c"fb_attach_obj"
            };
            gl_error_at(rc as u32, function.as_ptr());
        }
    }
}

pub(super) unsafe extern "C" fn h_glFramebufferTexture1D(
    target: u32,
    att: u32,
    _textarget: u32,
    t: u32,
    level: i32,
) {
    if t == 0 {
        fb_attach_obj(target, att, FB_LAYER, 0, 0, 0);
        return;
    }
    red!(
        "glFramebufferTexture1D(%#x, %#x, %u, %d) not implemented",
        target,
        att,
        t,
        level
    );
    gl_error(GL_INVALID_OPERATION);
}
pub(super) unsafe extern "C" fn h_glFramebufferTexture2D(
    target: u32,
    att: u32,
    textarget: u32,
    t: u32,
    level: i32,
) {
    fb_attach_obj(target, att, FB_IMAGE, t, level, textarget as i32)
}
pub(super) unsafe extern "C" fn h_glFramebufferTextureLayer(
    target: u32,
    att: u32,
    t: u32,
    level: i32,
    layer: i32,
) {
    fb_attach_obj(target, att, FB_LAYER, t, level, layer)
}
pub(super) unsafe extern "C" fn h_glFramebufferTexture3D(
    target: u32,
    att: u32,
    _textarget: u32,
    t: u32,
    level: i32,
    z: i32,
) {
    fb_attach_obj(target, att, FB_LAYER, t, level, z)
}
pub(super) unsafe extern "C" fn h_glFramebufferRenderbuffer(
    target: u32,
    att: u32,
    _rbt: u32,
    r: u32,
) {
    fb_attach_obj(target, att, FB_BUFFER, r, 0, 0)
}
pub(super) unsafe extern "C" fn h_glNamedFramebufferTexture(fb: u32, att: u32, t: u32, level: i32) {
    fb_attach_obj(fb, att, FB_NAMED, t, level, 0)
}

pub(super) unsafe extern "C" fn h_glGetFramebufferAttachmentParameteriv(
    target: u32,
    att: u32,
    p: u32,
    v: *mut i32,
) {
    report_error(feo_gl_fb_query(&raw const fb_host, target, att, p, v) as u32)
}

pub(super) unsafe extern "C" fn fb_color(
    fb: u32,
    draw: i32,
    level: *mut i32,
    slice: *mut i32,
) -> Id {
    *level = 0;
    *slice = 0;
    if fb == 0 {
        let disabled = if draw < 0 {
            S.default_read == 0
        } else {
            draw != 0 || S.default_draw == 0
        };
        if disabled {
            return null_mut();
        }
        if g_win.made == 0 {
            let (mut w, mut h) = (0, 0);
            dm_vi_layer_size(&mut w, &mut h);
            win_make(
                if w > 0 { w as u32 } else { 1280 },
                if h > 0 { h as u32 } else { 720 },
            );
        }
        return g_win.col[g_win.cur];
    }
    let a = feo_gl_fb_color(&raw const fb_host, fb, draw, level, slice);
    if a.is_null() {
        null_mut()
    } else {
        att_tex(a, &mut 0)
    }
}

// Preserve GL's bottom-row-first orientation during same-format blits.
unsafe fn compatible(src: Id, dst: Id) -> bool {
    send!(src,c"pixelFormat";usize) == send!(dst,c"pixelFormat";usize)
        && send!(src,c"sampleCount";usize) == send!(dst,c"sampleCount";usize)
}

unsafe fn color_view(fb: u32, draw: i32, x: i32, y: i32) -> TextureView {
    let (mut level, mut slice) = (0, 0);
    let image = fb_color(fb, draw, &mut level, &mut slice);
    TextureView::at(
        image,
        slice as usize,
        level as usize,
        x as usize,
        y as usize,
        0,
    )
}

bigstack!(blit_impl_bs,blit_impl,arg:*const blit_args);
unsafe extern "C" fn blit_impl(a: *const blit_args) {
    let _pool = Pool::new();
    let a = &*a;
    if a.mask & !GL_COLOR_BUFFER_BIT != 0 {
        red!("glBlitFramebuffer of depth or stencil not implemented");
    }
    if a.mask & GL_COLOR_BUFFER_BIT == 0 {
        return;
    }
    if g_pend_clear.bits != 0 {
        clears_flush();
    }
    let src = color_view(S.read_fb, -1, a.s[0], a.s[1]);
    let w = a.s[2].wrapping_sub(a.s[0]);
    let h = a.s[3].wrapping_sub(a.s[1]);
    if src.image.is_null()
        || w <= 0
        || h <= 0
        || w != a.d[2].wrapping_sub(a.d[0])
        || h != a.d[3].wrapping_sub(a.d[1])
    {
        red!("glBlitFramebuffer with scaling, flipping or a format change not implemented");
        return;
    }
    let mut dst = [src; NGL_COLORS];
    for (i, d) in dst.iter_mut().enumerate() {
        *d = color_view(S.fb, i as i32, a.d[0], a.d[1]);
        if !d.image.is_null() && !compatible(src.image, d.image) {
            red!("glBlitFramebuffer with a format or sample count change not implemented");
            return;
        }
    }
    pass_end();
    let b = send!(cb_get(),c"blitCommandEncoder";Id);
    for d in dst {
        if !d.image.is_null() {
            src.copy_to(b, plane(w as usize, h as usize), d);
        }
    }
    finish_blit(b);
}

pub(super) unsafe extern "C" fn h_glBlitFramebuffer(
    sx0: i32,
    sy0: i32,
    sx1: i32,
    sy1: i32,
    dx0: i32,
    dy0: i32,
    dx1: i32,
    dy1: i32,
    mask: u64,
    _filter: u64,
) {
    blit_impl_bs(&blit_args {
        s: [sx0, sy0, sx1, sy1],
        d: [dx0, dy0, dx1, dy1],
        mask: mask as u32,
    });
}
pub(super) unsafe extern "C" fn h_glResolveMultisampleFramebufferAPPLE() {
    red!("glResolveMultisampleFramebufferAPPLE not implemented");
}

fn block(f: &fmt_t) -> feo_gl_block {
    feo_gl_block {
        bw: f.bw,
        bh: f.bh,
        bytes: f.bytes,
        kind: f.kind,
    }
}

unsafe fn copy_image_tex(a: copy_image_t) -> Option<(Id, feo_gl_surface)> {
    let (image, format) = if a.target == GL_RENDERBUFFER {
        let r = rb_of(a.name);
        if r.is_null() {
            return None;
        }
        ((*r).tex, (*r).fmt)
    } else {
        let t = tex_of(a.name);
        if t.is_null() || (*t).target != a.target || ((*t).made == 0 && tex_make(t, 0) == 0) {
            return None;
        }
        (*t).r#use = g_serial;
        ((*t).tex, (*t).fmt)
    };
    if image.is_null()
        || a.level < 0
        || a.level as usize >= send!(image,c"mipmapLevelCount";usize)
        || a.x < 0
        || a.y < 0
        || a.z < 0
    {
        return None;
    }
    let surface = feo_gl_surface {
        layers: send!(image,c"arrayLength";usize),
        samples: send!(image,c"sampleCount";usize),
        format: send!(image,c"pixelFormat";usize),
        w: send!(image,c"width";usize) as u32,
        h: send!(image,c"height";usize) as u32,
        d: send!(image,c"depth";usize) as u32,
        block: block(fmt(format)),
    };
    Some((image, surface))
}

bigstack!(copy_image_impl_bs,copy_image_impl,arg:*const copy_image_args);
unsafe extern "C" fn copy_image_impl(args: *const copy_image_args) {
    let _pool = Pool::new();
    let a = &*args;
    let name = c"glCopyImageSubData".as_ptr();
    if a.w < 0 || a.h < 0 || a.d < 0 {
        gl_error_at(GL_INVALID_VALUE, name);
        return;
    }
    if a.w == 0 || a.h == 0 || a.d == 0 {
        return;
    }
    if g_pend_clear.bits != 0 {
        clears_flush();
    }
    let (Some((src, from)), Some((dst, to))) = (copy_image_tex(a.src), copy_image_tex(a.dst))
    else {
        gl_error_at(GL_INVALID_VALUE, name);
        return;
    };
    let mut plan: feo_gl_copy_plan = zeroed();
    let err = feo_gl_transfer_copy(a, &from, &to, &mut plan);
    if err != 0 {
        if err == GL_INVALID_OPERATION {
            red!(
                "glCopyImageSubData between Metal formats %lu and %lu not implemented",
                from.format,
                to.format
            );
        }
        gl_error_at(err, name);
        return;
    }
    let staging = if plan.staged != 0 {
        let mut offset = 0;
        let buffer = arena_alloc(plan.image_bytes, &mut offset);
        let length = send!(buffer,c"length";usize);
        if buffer.is_null() || offset > length || plan.image_bytes > length - offset {
            gl_error_at(GL_OUT_OF_MEMORY, name);
            return;
        }
        Some(BufferView {
            buffer,
            offset,
            pitch: plan.pitch,
            bytes: plan.image_bytes,
        })
    } else {
        None
    };
    pass_end();
    let b = send!(cb_get(),c"blitCommandEncoder";Id);
    for i in 0..plan.layers {
        let from = TextureView::layer(src, i, a.src, plan.src_volume);
        let to = TextureView::layer(dst, i, a.dst, plan.dst_volume);
        if let Some(view) = staging {
            // One uncompressed texel holds the bytes of a compressed block.
            from.read(b, plan.source, view);
            to.upload(b, plan.destination, view);
        } else {
            from.copy_to(b, plan.source, to);
        }
    }
    finish_blit(b);
}
pub(super) unsafe extern "C" fn h_glCopyImageSubData(
    sn: u32,
    st: u32,
    sl: i32,
    sx: i32,
    sy: i32,
    sz: i32,
    dn: u32,
    dt: u32,
    dl: i64,
    dx: i64,
    dy: i64,
    dz: i64,
    w: i64,
    h: i64,
    d: i64,
) {
    let src = copy_image_t {
        name: sn,
        target: st,
        level: sl,
        x: sx,
        y: sy,
        z: sz,
    };
    let dst = copy_image_t {
        name: dn,
        target: dt,
        level: dl as i32,
        x: dx as i32,
        y: dy as i32,
        z: dz as i32,
    };
    copy_image_impl_bs(&copy_image_args {
        src,
        dst,
        w: w as i32,
        h: h as i32,
        d: d as i32,
    });
}

// Clipping leaves the destination outside the source framebuffer unchanged.
unsafe fn tex_copy(mut r: copy_slice_args) {
    let t = bound_tex(r.target);
    let face = if cube_face(r.target) {
        (r.target - GL_TEXTURE_CUBE_MAP_POSITIVE_X) as usize
    } else if r.target == GL_TEXTURE_2D_ARRAY {
        r.zo as usize
    } else {
        0
    };
    let name = if matches!(r.target, GL_TEXTURE_3D | GL_TEXTURE_2D_ARRAY) {
        c"glCopyTexSubImage3D"
    } else {
        c"glCopyTexSubImage2D"
    };
    if t.is_null()
        || !(0..MAXLV as i32).contains(&r.lv)
        || r.xo < 0
        || r.yo < 0
        || r.zo < 0
        || r.w < 0
        || r.h < 0
    {
        gl_error_at(GL_INVALID_VALUE, name.as_ptr());
        return;
    }
    if g_pend_clear.bits != 0 {
        clears_flush();
    }
    let (mut sl, mut ss) = (0, 0);
    let src = fb_color(S.read_fb, -1, &mut sl, &mut ss);
    if (*t).made == 0 && tex_make(t, 0) == 0 {
        return;
    }
    let dst = (*t).tex;
    if src.is_null() || dst.is_null() || r.lv >= (*t).levels {
        red!(
            "%s with no colour image to read or no texture level to write",
            name.as_ptr()
        );
        return;
    }
    let width = send!(src,c"width";usize) as u32;
    let height = send!(src,c"height";usize) as u32;
    let rc = feo_gl_transfer_clip(&mut r, width, height, sl, (*t).w, (*t).h, (*t).d);
    if rc < 0 {
        gl_error_at(GL_INVALID_VALUE, name.as_ptr());
        return;
    }
    if rc == 0 {
        return;
    }
    if !compatible(src, dst) {
        red!(
            "%s from a %lu image into a %lu texture: only the same format is copied",
            name.as_ptr(),
            send!(src,c"pixelFormat";usize),
            send!(dst,c"pixelFormat";usize)
        );
        return;
    }
    pass_end();
    let b = send!(cb_get(),c"blitCommandEncoder";Id);
    let (slice, z) = if send!(src,c"textureType";usize) == MTLTextureType3D {
        (0, ss as usize)
    } else {
        (ss as usize, 0)
    };
    let from = TextureView::at(src, slice, sl as usize, r.x as usize, r.y as usize, z);
    let dst_z = if r.target == GL_TEXTURE_3D {
        r.zo as usize
    } else {
        0
    };
    let to = TextureView::at(
        dst,
        face,
        r.lv as usize,
        r.xo as usize,
        r.yo as usize,
        dst_z,
    );
    from.copy_to(b, plane(r.w as usize, r.h as usize), to);
    finish_blit(b);
    (*t).r#use = g_serial;
}

pub(super) unsafe extern "C" fn h_glCopyTexSubImage2D(
    target: u32,
    lv: i32,
    xo: i32,
    yo: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let _pool = Pool::new();
    tex_copy(copy_slice_args {
        target,
        lv,
        xo,
        yo,
        zo: 0,
        x,
        y,
        w,
        h,
    });
}
bigstack!(copy_slice_impl_bs,copy_slice_impl,arg:*const copy_slice_args);
unsafe extern "C" fn copy_slice_impl(a: *const copy_slice_args) {
    let _pool = Pool::new();
    tex_copy(*a);
}
pub(super) unsafe extern "C" fn h_glCopyTexSubImage3D(
    target: u32,
    lv: i32,
    xo: i32,
    yo: i32,
    zo: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    if !matches!(target, GL_TEXTURE_3D | GL_TEXTURE_2D_ARRAY) {
        gl_error(GL_INVALID_ENUM);
        return;
    }
    copy_slice_impl_bs(&copy_slice_args {
        target,
        lv,
        xo,
        yo,
        zo,
        x,
        y,
        w,
        h,
    });
}
pub(super) unsafe extern "C" fn h_glCopyTexImage2D(
    target: u32,
    level: i32,
    ifmt: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    border: i32,
) {
    let _pool = Pool::new();
    let f = feo_gl_format(ifmt as i32, GL_RGBA, GL_UNSIGNED_BYTE, &mut 0);
    if f < 0 || fmt(f).kind == K_BLOCK {
        red!(
            "glCopyTexImage2D into internal format %#x not implemented",
            ifmt
        );
        return;
    }
    if w <= 0 || h <= 0 || border != 0 {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    tex_image(
        tex_image_bound(target),
        target,
        level,
        ifmt as i32,
        f,
        w as u32,
        h as u32,
        1,
        null_mut(),
        fmt_pitch(f, w as u32),
    );
    tex_copy(copy_slice_args {
        target,
        lv: level,
        xo: 0,
        yo: 0,
        zo: 0,
        x,
        y,
        w,
        h,
    });
}

// CPU readback commits the active command buffer. The retained handle survives
// cb_commit clearing g_cb, so status is read after all GPU writes complete.
unsafe fn readback_commit(cb: Id) -> bool {
    let wait = Owned(objc_retain(cb));
    cb_commit();
    send!(wait.0,c"waitUntilCompleted";());
    dm_gfx_leave();
    send!(wait.0,c"status";usize) == MTLCommandBufferStatusCompleted
}

unsafe fn readback_pixels(
    layout: &feo_gl_read_layout,
    buffer: Id,
    pb: *mut buf_t,
    data: Id,
) -> u32 {
    let output = if pb.is_null() {
        data.cast::<u8>()
    } else {
        send!((*pb).mb,c"contents";*mut u8)
    };
    let err = feo_gl_transfer_pixels(layout, send!(buffer,c"contents";*const u8), output);
    if err == 0 && !pb.is_null() {
        (*pb).write_use = 0;
    }
    err
}

unsafe fn read_bc_pipeline() -> bool {
    if !g_read_bc_pso.is_null() {
        return true;
    }
    let kernel = Owned(send!(g_util,c"newFunctionWithName:",Id=>ns(c"read_bc_rgba8");Id));
    if kernel.0.is_null() {
        red!("compressed texture readback kernel is missing");
        return false;
    }
    let mut error = null_mut();
    g_read_bc_pso = send!(g_dev,c"newComputePipelineStateWithFunction:error:",Id=>kernel.0,*mut Id=>&mut error;Id);
    if g_read_bc_pso.is_null() {
        red!("compressed texture readback: %s", error_text(error));
        return false;
    }
    true
}

unsafe fn decode_blocks(cb: Id, view: TextureView, size: MTLSize, buffer: Id) {
    let c = send!(cb,c"computeCommandEncoder";Id);
    let region = [
        view.origin.x as u32,
        view.origin.y as u32,
        size.width as u32,
        size.height as u32,
    ];
    let level = view.level as u32;
    send!(c,c"setComputePipelineState:",Id=>g_read_bc_pso;());
    send!(c,c"setTexture:atIndex:",Id=>view.image,usize=>0;());
    send!(c,c"setBuffer:offset:atIndex:",Id=>buffer,usize=>0,usize=>0;());
    send!(c,c"setBytes:length:atIndex:",*const u32=>region.as_ptr(),usize=>size_of::<[u32;4]>(),usize=>1;());
    send!(c,c"setBytes:length:atIndex:",*const u32=>&level,usize=>size_of::<u32>(),usize=>2;());
    send!(c,c"dispatchThreads:threadsPerThreadgroup:",MTLSize=>size,MTLSize=>plane(16,8);());
    send!(c,c"endEncoding";());
}

unsafe fn readpix_impl(mut a: readpix_args) {
    let _pool = Pool::new();
    let pb = S.pack_buf.obj;
    let name = if a.target != 0 {
        c"glGetTexImage"
    } else {
        c"glReadPixels"
    };
    if (pb.is_null() && a.data.is_null()) || (a.target == 0 && (a.w <= 0 || a.h <= 0)) {
        return;
    }
    let view = if a.target == 0 {
        color_view(S.read_fb, -1, a.x, a.y)
    } else {
        let cube = cube_face(a.target);
        if a.target != GL_TEXTURE_2D && !cube {
            red!("glGetTexImage target %#x not implemented", a.target);
            return;
        }
        if g_pend_clear.bits != 0 {
            clears_flush();
        }
        let t = bound_tex(a.target);
        if t.is_null() || ((*t).made == 0 && tex_make(t, 0) == 0) {
            return;
        }
        let sl = if cube {
            (a.target - GL_TEXTURE_CUBE_MAP_POSITIVE_X) as usize
        } else {
            0
        };
        if a.level < 0 || a.level >= (*t).levels {
            gl_error(GL_INVALID_VALUE);
            return;
        }
        (*t).r#use = g_serial;
        a.w = ((*t).w >> a.level).max(1) as i32;
        a.h = ((*t).h >> a.level).max(1) as i32;
        TextureView::at(
            (*t).tex,
            sl,
            a.level as usize,
            a.x as usize,
            a.y as usize,
            0,
        )
    };
    let format = send!(view.image,c"pixelFormat";usize);
    let is_2d = send!(view.image,c"textureType";usize) == MTLTextureType2D;
    let (pack, capacity) = if pb.is_null() {
        (0, 0)
    } else {
        (if (*pb).mb.is_null() { -1 } else { 1 }, (*pb).size)
    };
    let mut layout: feo_gl_read_layout = zeroed();
    let err = feo_gl_transfer_read(
        &a,
        format,
        is_2d as i32,
        S.transfer.pack_align,
        pack,
        capacity,
        &mut layout,
    );
    if err == GL_INVALID_ENUM {
        red!(
            "%s(%#x, %#x) of a %lu image not implemented",
            name.as_ptr(),
            a.format,
            a.r#type,
            format
        );
        return;
    }
    if err != 0 {
        gl_error_at(err, name.as_ptr());
        return;
    }
    let size = plane(a.w as usize, a.h as usize);
    if g_pend_clear.bits != 0 {
        clears_flush();
    }
    if layout.mode == 3 {
        // A direct pack-buffer copy runs with the frame. Its next CPU reader
        // synchronizes via write_use, including pixel-unpack consumers.
        dm_gfx_enter();
        pass_end();
        let b = send!(cb_get(),c"blitCommandEncoder";Id);
        view.read(
            b,
            size,
            BufferView {
                buffer: (*pb).mb,
                offset: layout.offset,
                pitch: layout.pitch,
                bytes: layout.length,
            },
        );
        send!(b,c"endEncoding";());
        (*pb).r#use = g_serial;
        (*pb).write_use = g_serial;
        dm_gfx_leave();
        return;
    }
    let out = Owned(
        send!(g_dev,c"newBufferWithLength:options:",usize=>layout.length,usize=>MTLResourceStorageModeShared;Id),
    );
    if out.0.is_null() {
        gl_error_at(GL_OUT_OF_MEMORY, name.as_ptr());
        return;
    }
    let decompress = layout.mode == 2;
    if decompress && !read_bc_pipeline() {
        return;
    }
    dm_gfx_enter();
    pass_end();
    let cb = cb_get();
    if decompress {
        decode_blocks(cb, view, size, out.0);
    } else {
        let b = send!(cb,c"blitCommandEncoder";Id);
        view.read(
            b,
            size,
            BufferView {
                buffer: out.0,
                offset: 0,
                pitch: layout.pitch,
                bytes: layout.length,
            },
        );
        send!(b,c"endEncoding";());
    }
    if readback_commit(cb) {
        let err = readback_pixels(&layout, out.0, pb, a.data);
        if err != 0 {
            gl_error_at(err, name.as_ptr());
        }
    }
}

pub(super) unsafe extern "C" fn h_glReadPixels(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    ty: u32,
    data: Id,
) {
    readpix_impl(readpix_args {
        x,
        y,
        w,
        h,
        format,
        r#type: ty,
        data,
        target: 0,
        level: 0,
    });
}

unsafe fn gl_texture_info(t: *const tex_t) -> feo_gl_texture_info {
    if t.is_null() || !(0..F_N).contains(&(*t).fmt) {
        return zeroed();
    }
    feo_gl_texture_info {
        w: (*t).w,
        h: (*t).h,
        d: (*t).d,
        levels: (*t).levels,
        storage: (*t).slevels,
        defined: (*t).defined as u32,
        internal: (*t).ifmt,
        block: block(fmt((*t).fmt)),
    }
}

pub(super) unsafe extern "C" fn h_glGetTexLevelParameteriv(
    target: u32,
    level: i32,
    p: u32,
    value: *mut i32,
) {
    let info = gl_texture_info(bound_tex(target));
    report_error(feo_gl_transfer_level(&info, target, level, p, value))
}

pub(super) unsafe extern "C" fn h_glGetCompressedTexImage(target: u32, level: i32, data: Id) {
    let t = bound_tex(target);
    if t.is_null()
        || ((*t).made == 0 && tex_make(t, 0) == 0)
        || (*t).tex.is_null()
        || fmt((*t).fmt).kind != K_BLOCK
    {
        gl_error(GL_INVALID_OPERATION);
        return;
    }
    if level < 0 || level >= (*t).levels {
        gl_error(GL_INVALID_VALUE);
        return;
    }
    let pb = S.pack_buf.obj;
    let (offset, capacity) = if pb.is_null() {
        if data.is_null() {
            return;
        }
        (0, usize::MAX)
    } else {
        if (*pb).mb.is_null() || send!((*pb).mb,c"contents";Id).is_null() {
            gl_error(GL_INVALID_OPERATION);
            return;
        }
        (
            data as usize,
            (*pb).size.min(send!((*pb).mb,c"length";usize)),
        )
    };
    let _pool = Pool::new();
    let info = gl_texture_info(t);
    let mut layout: feo_gl_compressed = zeroed();
    let err = feo_gl_transfer_compressed(&info, target, level, offset, capacity, &mut layout);
    if err != 0 {
        gl_error(err);
        return;
    }
    let out = Owned(
        send!(g_dev,c"newBufferWithLength:options:",usize=>layout.length,usize=>MTLResourceStorageModeShared;Id),
    );
    if out.0.is_null() {
        gl_error(GL_OUT_OF_MEMORY);
        return;
    }
    if g_pend_clear.bits != 0 {
        clears_flush();
    }
    dm_gfx_enter();
    pass_end();
    let cb = cb_get();
    let b = send!(cb,c"blitCommandEncoder";Id);
    for i in 0..layout.layers {
        let src = TextureView::at((*t).tex, layout.face + i, level as usize, 0, 0, 0);
        let dst = BufferView {
            buffer: out.0,
            offset: i * layout.image,
            pitch: layout.pitch,
            bytes: layout.image,
        };
        src.read(b, plane(layout.w as usize, layout.h as usize), dst);
    }
    send!(b,c"endEncoding";());
    if readback_commit(cb) {
        let rows = feo_gl_read_layout {
            pitch: layout.length,
            stride: layout.length,
            length: layout.length,
            offset: layout.offset,
            mode: 0,
            rows: 1,
        };
        report_error(readback_pixels(&rows, out.0, pb, data));
    }
}

pub(super) unsafe extern "C" fn h_glGetTexImage(
    target: u32,
    level: i32,
    format: u32,
    ty: u32,
    data: Id,
) {
    if target == 0 {
        gl_error(GL_INVALID_ENUM);
        return;
    }
    readpix_impl(readpix_args {
        format,
        r#type: ty,
        data,
        target,
        level,
        ..zeroed()
    });
}

// The callback tables are consumed through the C ABI by independently
// compiled GL modules. Keep the agreement checks next to this producer.
const _: () = {
    assert!(size_of::<fmt_t>() == 24 && offset_of!(fmt_t, bytes) == 8);
    assert!(size_of::<feo_gl_image>() == 28 && F_RG16 == 51 && F_N == 52);
    assert!(size_of::<samp_p>() == 60 && offset_of!(samp_p, border) == 44);
    assert!(size_of::<feo_gl_sampler_cache>() == 12292 && size_of::<feo_gl_sampler_plan>() == 64);
    assert!(size_of::<feo_gl_sampler_texture>() == 40 && size_of::<feo_gl_sampler_objects>() == 48);
    assert!(size_of::<so_bind_t>() == 16 && offset_of!(so_bind_t, obj) == 8);
    assert!(size_of::<tex_t>() == 4032 && offset_of!(tex_t, pend) == 48);
    assert!(offset_of!(tex_t, defined) == 3888 && offset_of!(tex_t, tex) == 3896);
    assert!(offset_of!(tex_t, smp_dirty) == 4000 && offset_of!(tex_t, ifmt) == 4008);
    assert!(size_of::<level_t>() == 40 && offset_of!(level_t, w) == 24);
    assert!(size_of::<feo_gl_texture_desc>() == 36 && size_of::<feo_gl_texture_level>() == 48);
    assert!(size_of::<feo_gl_texture_objects>() == 48 && size_of::<tex_bind_t>() == 16);
    assert!(offset_of!(tex_bind_t, obj) == 8 && offset_of!(tex_t, target) == 0);
    assert!(
        offset_of!(feo_gl_texture_unit, t2d) == 0 && offset_of!(feo_gl_texture_unit, tcube) == 16
    );
    assert!(
        offset_of!(feo_gl_texture_unit, t3d) == 32 && offset_of!(feo_gl_texture_unit, t2da) == 48
    );
    assert!(offset_of!(feo_gl_texture_unit, tbuf) == 64 && NUNITS == 96);
    assert!(size_of::<feo_gl_texture_ops>() == 120);
    assert!(size_of::<teximg_args>() == 72 && offset_of!(teximg_args, pixels) == 40);
    assert!(size_of::<tex3d_args>() == 64 && offset_of!(tex3d_args, pixels) == 48);
    assert!(size_of::<compressed_args>() == 72 && offset_of!(compressed_args, data) == 48);
    assert!(size_of::<copy_image_args>() == 60 && offset_of!(copy_image_args, w) == 48);
    assert!(size_of::<feo_gl_surface>() == 40 && offset_of!(feo_gl_surface, block) == 36);
    assert!(size_of::<feo_gl_copy_plan>() == 80 && offset_of!(feo_gl_copy_plan, pitch) == 48);
    assert!(size_of::<copy_slice_args>() == 36 && size_of::<feo_gl_texture_info>() == 32);
    assert!(size_of::<feo_gl_compressed>() == 56);
    assert!(size_of::<readpix_args>() == 40 && offset_of!(readpix_args, data) == 24);
    assert!(size_of::<feo_gl_read_layout>() == 40 && offset_of!(feo_gl_read_layout, rows) == 36);
};

#[cfg(test)]
#[path = "texture_tests.rs"]
mod hardware;

#[cfg(test)]
pub(super) unsafe fn texture_tests() {
    hardware::run();
}
