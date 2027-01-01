//! Replace image layout, clipping and row conversion in the pinned GL unit.
//! The Objective-C code retains the Metal objects and the guest stack bridges.
use anyhow::{Context, Result};

const IMAGE: &str = r#"typedef struct { uint8_t bw, bh, bytes, kind; } feo_gl_block;
typedef struct {
    NSUInteger layers, samples, format;
    uint32_t w, h, d;
    feo_gl_block block;
} feo_gl_surface;
typedef struct {
    MTLSize source, destination;
    size_t pitch, image_bytes;
    int layers, src_volume, dst_volume, staged;
} feo_gl_copy_plan;
_Static_assert(sizeof(copy_image_args) == 60 && __builtin_offsetof(copy_image_args, w) == 48 &&
               sizeof(feo_gl_surface) == 40 && __builtin_offsetof(feo_gl_surface, block) == 36 &&
               sizeof(feo_gl_copy_plan) == 80 && __builtin_offsetof(feo_gl_copy_plan, pitch) == 48 &&
               K_COL == 0 && K_BLOCK == 3 && MAXLV == 16, "GL image copy ABI");
extern GLenum feo_gl_transfer_copy(const copy_image_args *, const feo_gl_surface *, const feo_gl_surface *, feo_gl_copy_plan *);
static feo_gl_surface gl_surface(id<MTLTexture> image, const fmt_t *f) {
    return (feo_gl_surface){image.arrayLength, image.sampleCount, image.pixelFormat,
        (uint32_t)image.width, (uint32_t)image.height, (uint32_t)image.depth, {f->bw, f->bh, f->bytes, f->kind}};
}
"#;

const PLAN: &str = r#"        feo_gl_surface from = gl_surface(src, sf), to = gl_surface(dst, df);
        feo_gl_copy_plan plan;
        GLenum err = feo_gl_transfer_copy(a, &from, &to, &plan);
        if (err) {
            if (err == GL_INVALID_OPERATION)
                RED1("glCopyImageSubData between Metal formats %lu and %lu not implemented", (unsigned long)from.format, (unsigned long)to.format);
            gl_error_at(err, "glCopyImageSubData"); return;
        }
        int svol = plan.src_volume, dvol = plan.dst_volume, layers = plan.layers;
        MTLSize ss = plan.source, ds = plan.destination;
        size_t pitch = plan.pitch, image_bytes = plan.image_bytes, off = 0;
        id<MTLBuffer> staging = plan.staged ? arena_alloc(image_bytes, &off) : nil;
        if (plan.staged && (!staging || off > staging.length || image_bytes > staging.length - off)) {
            gl_error_at(GL_OUT_OF_MEMORY, "glCopyImageSubData"); return;
        }
"#;

const CLIP: &str = r#"    copy_slice_args r = {target, level, xo, yo, zo, x, y, w, h};
    int rc = feo_gl_transfer_clip(&r, (uint32_t)src.width, (uint32_t)src.height, sl, t->w, t->h, t->d);
    if (rc < 0) { gl_error_at(GL_INVALID_VALUE, name); return; }
    if (rc == 0) return;
    x = r.x; y = r.y; xo = r.xo; yo = r.yo; w = r.w; h = r.h;
"#;

const READ_ABI: &str = r#"static id<MTLComputePipelineState> g_read_bc_pso;
typedef struct {
    size_t pitch, stride, length, offset;
    uint32_t mode, rows;
} feo_gl_read_layout;
_Static_assert(sizeof(readpix_args) == 40 && __builtin_offsetof(readpix_args, data) == 24 &&
               sizeof(feo_gl_read_layout) == 40 && __builtin_offsetof(feo_gl_read_layout, rows) == 36,
               "GL readback ABI");
_Static_assert(MTLPixelFormatRGBA8Unorm == 70 && MTLPixelFormatRGBA8Unorm_sRGB == 71 &&
               MTLPixelFormatBGRA8Unorm == 80 && MTLPixelFormatRGBA16Float == 115 && MTLPixelFormatRGBA32Float == 125 &&
               MTLPixelFormatR16Uint == 23 && MTLPixelFormatRG32Uint == 103 && MTLPixelFormatRGBA32Uint == 123 &&
               MTLPixelFormatBC1_RGBA == 130 && MTLPixelFormatBC2_RGBA == 132 && MTLPixelFormatBC3_RGBA == 134 &&
               MTLPixelFormatBC4_RUnorm == 140, "Metal readback format ABI");
extern GLenum feo_gl_transfer_read(const readpix_args *, NSUInteger, int, int, int, size_t, feo_gl_read_layout *);
extern GLenum feo_gl_transfer_pixels(const feo_gl_read_layout *, const uint8_t *, uint8_t *);
"#;

const READ: &str = r#"        feo_gl_read_layout layout;
        GLenum err = feo_gl_transfer_read(a, src.pixelFormat, src.textureType == MTLTextureType2D, S.transfer.pack_align,
                                          pb ? (pb->mb ? 1 : -1) : 0, pb ? pb->size : 0, &layout);
        if (err == GL_INVALID_ENUM) {
            RED1("%s(%#x, %#x) of a %lu image not implemented", fn,
                 a->format, a->type, src ? (unsigned long)src.pixelFormat : 0ul); return;
        }
        if (err) { gl_error_at(err, fn); return; }
        size_t pitch = layout.pitch, pbo_off = layout.offset;
        int decompress = layout.mode == 2;
        if (g_pend_clear.bits) clears_flush();
        // Direct GL_PIXEL_PACK_BUFFER blits synchronize on write_use at the next CPU read.
        if (layout.mode == 3) {
"#;

const ROWS: &str = r#"        err = feo_gl_transfer_pixels(&layout, out.contents, pb ? pb->mb.contents : a->data);
        if (err) { gl_error_at(err, fn); return; }
        if (pb) pb->write_use = 0;
"#;

const LEVEL: &str = r#"typedef struct {
    uint32_t w, h, d;
    int levels, storage;
    uint32_t defined;
    GLint internal;
    feo_gl_block block;
} feo_gl_texture_info;
typedef struct {
    uint32_t w, h;
    size_t face, layers, pitch, image, length, offset;
} feo_gl_compressed;
_Static_assert(sizeof(feo_gl_texture_info) == 32 && sizeof(feo_gl_compressed) == 56, "GL level query ABI");
extern GLenum feo_gl_transfer_level(const feo_gl_texture_info *, GLenum, GLint, GLenum, GLint *);
extern GLenum feo_gl_transfer_compressed(const feo_gl_texture_info *, GLenum, GLint, size_t, size_t, feo_gl_compressed *);
static feo_gl_texture_info gl_texture_info(const tex_t *t) {
    if (!t || (unsigned)t->fmt >= F_N) return (feo_gl_texture_info){0};
    const fmt_t *f = &g_fmt[t->fmt];
    return (feo_gl_texture_info){t->w, t->h, t->d, t->levels, t->slevels, (uint32_t)t->defined, t->ifmt,
                                 {f->bw, f->bh, f->bytes, f->kind}};
}
GL(glGetTexLevelParameteriv, void, GLenum target, GLint level, GLenum p, GLint *value) {
    feo_gl_texture_info info = gl_texture_info(bound_tex(target));
    GLenum err = feo_gl_transfer_level(&info, target, level, p, value);
    if (err) gl_error(err);
}
"#;

const COMPRESSED: &str = r#"    buf_t *pb = S.pack_buf.obj;
    if (!pb && !data) return;
    if (pb && (!pb->mb || !pb->mb.contents)) { gl_error(GL_INVALID_OPERATION); return; }
    @autoreleasepool {
        feo_gl_texture_info info = gl_texture_info(t);
        feo_gl_compressed layout;
        GLenum err = feo_gl_transfer_compressed(&info, target, level, pb ? (uintptr_t)data : 0,
                                                pb ? MIN(pb->size, pb->mb.length) : SIZE_MAX, &layout);
        if (err) { gl_error(err); return; }
        uint32_t w = layout.w, h = layout.h;
        NSUInteger face = layout.face, layers = layout.layers;
        size_t pitch = layout.pitch, image = layout.image;
        id<MTLBuffer> out = [g_dev newBufferWithLength:layout.length options:MTLResourceStorageModeShared];
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    // Share the upstream 3D request type with the common slice clipper.
    let line = "typedef struct { GLenum target; GLint lv, xo, yo, zo, x, y; GLsizei w, h; } copy_slice_args;\n";
    let at = text.find(line).context("Missing GL slice request")?;
    text.replace_range(at..at + line.len(), "");
    let at = text
        .find("static void tex_copy(")
        .context("Missing GL texture copy")?;
    text.insert_str(at,&format!("{line}_Static_assert(sizeof(copy_slice_args) == 36, \"GL slice ABI\");\nextern int feo_gl_transfer_clip(copy_slice_args *, uint32_t, uint32_t, int, uint32_t, uint32_t, uint32_t);\n"));
    let start = text
        .find("static MTLSize copy_image_extent(")
        .context("Missing GL image copies")?;
    let end = text[start..]
        .find("// ---------- Shaders and programs")
        .context("Missing GL image copy end")?
        + start;
    let mut body = text[start..end].to_owned();
    for (a, b, code) in [
        (
            "static MTLSize copy_image_extent(",
            "static void copy_image_impl(",
            IMAGE,
        ),
        ("        int through_buffer =", "        pass_end();", PLAN),
        (
            "    uint32_t d = target == GL_TEXTURE_3D ?",
            "    if (src.pixelFormat !=",
            CLIP,
        ),
        (
            "static id<MTLComputePipelineState> g_read_bc_pso;",
            "static void readpix_impl(",
            READ_ABI,
        ),
        (
            "        MTLPixelFormat pf = src.pixelFormat;",
            "            dm_gfx_enter();",
            READ,
        ),
        (
            "        uint8_t *dst = pb ?",
            "    }\n}\nGL(glReadPixels,",
            ROWS,
        ),
        (
            "GL(glGetTexLevelParameteriv,",
            "GLB(glGetCompressedTexImage,",
            LEVEL,
        ),
        (
            "    if (!data) return;\n    @autoreleasepool {\n        uint32_t w = umax(1, t->w >> level)",
            "        if (!out)",
            COMPRESSED,
        ),
        (
            "        if (cb.status == MTLCommandBufferStatusCompleted) memcpy(data, out.contents, image * layers);",
            "    }\n}\nGLB(glGetTexImage,",
            r#"        if (cb.status == MTLCommandBufferStatusCompleted) {
            feo_gl_read_layout rows = {layout.length, layout.length, layout.length, layout.offset, 0, 1};
            err = feo_gl_transfer_pixels(&rows, out.contents, pb ? pb->mb.contents : data);
            if (err) { gl_error(err); return; }
            if (pb) pb->write_use = 0;
        }
"#,
        ),
    ] {
        let from = body
            .find(a)
            .with_context(|| format!("Missing GL image anchor {a}"))?;
        let to = body[from..]
            .find(b)
            .with_context(|| format!("Missing GL image anchor {b}"))?
            + from;
        body.replace_range(from..to, code);
    }
    body = body.replace("pitch * a->h", "layout.length");
    text.replace_range(start..end, &body);
    Ok(())
}
