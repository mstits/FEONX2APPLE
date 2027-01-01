//! Install after gl_upload. Rust owns texture metadata, pending levels and
//! upload ordering. Keep GL dispatch, diagnostics and ARC operations here.
use anyhow::{Context, Result};

const LIFETIME: &str = r#"// GL texture lifetime
_Static_assert(sizeof(tex_t) == 4032 && __builtin_offsetof(tex_t, pend) == 48 &&
               __builtin_offsetof(tex_t, defined) == 3888 && __builtin_offsetof(tex_t, tex) == 3896 &&
               __builtin_offsetof(tex_t, smp_dirty) == 4000 && __builtin_offsetof(tex_t, ifmt) == 4008, "GL texture ABI");
_Static_assert(sizeof(fmt_t) == 24 && __builtin_offsetof(fmt_t, bytes) == 8 && F_N == 52 &&
               K_COL == 0 && K_DEPTH == 1 && K_DS == 2 && K_BLOCK == 3, "GL texture formats");
extern void feo_gl_texture_drop(tex_t *);
static void tex_drop(tex_t *t) {
    feo_gl_texture_drop(t);
    t->tex = t->linear_rt = nil;
}
"#;

const MAKE: &str = r#"typedef struct {
    uint32_t type, height, depth, layers;
    int levels;
    uint32_t usage;
    int is_private, swizzled;
    MTLTextureSwizzleChannels channels;
} feo_gl_texture_desc;
_Static_assert(sizeof(feo_gl_texture_desc) == 36 && MTLTextureType2D == 2 && MTLTextureType2DArray == 3 &&
               MTLTextureTypeCube == 5 && MTLTextureType3D == 7 && MTLTextureUsageShaderRead == 1 &&
               MTLTextureUsageRenderTarget == 4, "GL texture descriptor ABI");
static int tex_allocate(tex_t *t, const feo_gl_texture_desc *p, int rt) {
    MTLTextureDescriptor *td = [MTLTextureDescriptor new];
    td.textureType = p->type;
    td.pixelFormat = g_fmt[t->fmt].pf;
    td.width = t->w; td.height = p->height; td.depth = p->depth; td.arrayLength = p->layers;
    td.mipmapLevelCount = p->levels;
    td.usage = p->usage;
    td.storageMode = p->is_private ? MTLStorageModePrivate : MTLStorageModeShared;
    if (p->swizzled) td.swizzle = p->channels;
    if (p->swizzled && rt) RED1("texture %ux%u %s with a swizzle is a framebuffer attachment (Metal renders into no swizzled texture)", t->w, t->h, g_fmt[t->fmt].name);
    t->linear_rt = nil;
    t->tex = [g_dev newTextureWithDescriptor:td];
    if (!t->tex) GLOG("[RED] texture %ux%u %s (%d levels) could not be made", t->w, t->h, g_fmt[t->fmt].name, p->levels);
    return t->tex != nil;
}
extern int feo_gl_texture_make(tex_t *, int, const fmt_t *, __typeof__(&tex_swz), __typeof__(&tex_allocate), __typeof__(&tex_write));
static int tex_make(tex_t *t, int rt) {
    if (t->made) return t->tex != nil;
    @autoreleasepool {
        if (!feo_gl_texture_make(t, rt, g_fmt, tex_swz, tex_allocate, tex_write)) return 0;
    }
    OLOG("texture %ux%u %s, %d levels%s", t->w, t->h, g_fmt[t->fmt].name, t->levels, tex_faces(t) == 6 ? ", cube" : "");
    return 1;
}
"#;

const IMAGE: &str = r#"typedef struct {
    GLenum target; GLint level, ifmt, f; uint32_t w, h, d; void *data; size_t pitch;
} feo_gl_texture_level;
_Static_assert(sizeof(feo_gl_texture_level) == 48, "GL texture level ABI");
extern int feo_gl_texture_image(tex_t *, const feo_gl_texture_level *, const fmt_t *, __typeof__(&tex_clear_flush), __typeof__(&tex_drop), __typeof__(&tex_write));
static void tex_image(tex_t *t, GLenum target, GLint level, GLint ifmt, int f, uint32_t w, uint32_t h, uint32_t depth, void *conv, size_t pitch) {
    feo_gl_texture_level a = {target, level, ifmt, f, w, h, depth, conv, pitch};
    switch (feo_gl_texture_image(t, &a, g_fmt, tex_clear_flush, tex_drop, tex_write)) {
        case 1: RED1("glTexImage target %#x level %d with no texture bound", target, level); break;
        case 2: RED1("texture level %d in format %s, its level 0 in %s", level, g_fmt[f].name, g_fmt[t->fmt].name); break;
        case 3: RED1("texture level %d given after the texture was made with %d levels: ignored", level, t->levels); break;
    }
}

"#;

const STORAGE: &str = r#"extern void feo_gl_texture_storage_set(tex_t *, int, GLenum, int, int, int, int, __typeof__(&tex_drop));
static void tex_storage_set(tex_t *t, GLsizei levels, GLenum ifmt, int f, GLsizei w, GLsizei h, GLsizei d) {
    feo_gl_texture_storage_set(t, levels, ifmt, f, w, h, d, tex_drop);
}
"#;

const UPLOAD: &str = r#"static void texture_warning(int code, GLint ifmt, GLenum format, GLenum type, int f, int w, int h, int size, size_t need) {
    switch (code) {
        case 0: GLOG("[RED] texture internal format %#x (format %#x, type %#x) not mapped", ifmt, format, type); break;
        case 1: RED1("glTexImage3D internal format %#x (format %#x, type %#x) not mapped", ifmt, format, type); break;
        case 2: RED1("glCompressedTexImage2D: %d bytes for %dx%d %s (%zu expected)", size, w, h, g_fmt[f].name, need); break;
        case 3: RED1("texture data of format %#x type %#x into %s not converted (zeros)", format, type, g_fmt[f].name); break;
        case 4: RED1("texture data of format %#x type %#x into %s not converted (zeros)", format, type, g_fmt[f].name); break;
        case 5: RED1("colour-index texture data with GL_COLOR_TABLE disabled"); break;
    }
}
typedef struct {
    const fmt_t *formats;
    __typeof__(&tex_of) named;
    __typeof__(&bound_tex) bound, image_bound;
    __typeof__(&feo_gl_format) format;
    __typeof__(&feo_gl_sub_format) sub_format;
    __typeof__(&unpack_layout) layout;
    __typeof__(&unpack_resolve) resolve;
    __typeof__(&pixels_convert) convert;
    __typeof__(&tex_clear_flush) flush;
    __typeof__(&tex_make) make;
    __typeof__(&tex_write) write;
    __typeof__(&tex_image) image;
    __typeof__(&tex_generate_mipmap) mips;
    __typeof__(&texture_warning) warn;
} feo_gl_texture_ops;
static const feo_gl_texture_ops texture_ops = {
    g_fmt, tex_of, bound_tex, tex_image_bound, feo_gl_format, feo_gl_sub_format, unpack_layout, unpack_resolve,
    pixels_convert, tex_clear_flush, tex_make, tex_write, tex_image, tex_generate_mipmap, texture_warning
};
_Static_assert(sizeof(feo_gl_texture_ops) == 120 && sizeof(teximg_args) == 72 &&
               __builtin_offsetof(teximg_args, pixels) == 40 && CV_NONE == 7 && CV_INDEX == 5, "GL image upload ABI");
extern GLenum feo_gl_texture_upload2(const feo_gl_texture_ops *, const teximg_args *, int, int);
"#;

const UPLOAD2: &str = r#"static void teximg_impl(const teximg_args *a) {
    @autoreleasepool {
        GLenum err = feo_gl_texture_upload2(&texture_ops, a, S.unpack_buf.obj != NULL, S.transfer.color_table);
        if (err) gl_error(err);
    }
}
"#;
const UPLOAD3: &str = r#"_Static_assert(sizeof(tex3d_args) == 64 && __builtin_offsetof(tex3d_args, pixels) == 48, "GL 3D upload ABI");
extern GLenum feo_gl_texture_upload3(const feo_gl_texture_ops *, const tex3d_args *, int);
static void tex3d_impl(const tex3d_args *a) {
    @autoreleasepool {
        GLenum err = feo_gl_texture_upload3(&texture_ops, a, S.unpack_buf.obj != NULL);
        if (err) gl_error(err);
    }
}
"#;

const CLEAR: &str = r#"extern GLenum feo_gl_texture_clear(const feo_gl_texture_ops *, GLuint, GLint, GLenum, GLenum, const void *, int,
                                    __typeof__(&convert_pixel), __typeof__(&clears_flush));
GLB(glClearTexImage, void, GLuint name, GLint level, GLenum format, GLenum type, const void *data) {
    @autoreleasepool {
        GLenum err = feo_gl_texture_clear(&texture_ops, name, level, format, type, data, g_pend_clear.bits, convert_pixel, clears_flush);
        if (err) gl_error(err);
    }
}
"#;

const COMPRESSED: &str = r#"_Static_assert(sizeof(compressed_args) == 72 && __builtin_offsetof(compressed_args, data) == 48, "GL block upload ABI");
extern GLenum feo_gl_texture_compressed(const feo_gl_texture_ops *, const compressed_args *, int);
static void compressed_impl(const compressed_args *a) {
    @autoreleasepool {
        GLenum err = feo_gl_texture_compressed(&texture_ops, a, S.unpack_buf.obj != NULL);
        const char *sub = a->sub ? "Sub" : "";
        if (err == 1) RED1("glCompressedTex%sImage3D target %#x not implemented (2D arrays only)", sub, a->target);
        else if (err == 2) RED1("glCompressedTex%sImage%dD format %#x not mapped", sub, a->dims, a->format);
        else if (err) gl_error(err);
    }
}
"#;

const MIPS: &str = r#"extern int feo_gl_texture_mipmap(tex_t *, const fmt_t *, const uint64_t *, __typeof__(&tex_clear_flush), __typeof__(&tex_make), uint32_t *);
extern int feo_gl_texture_expand(tex_t *, int, __typeof__(&tex_make));
static void tex_generate_mipmap(tex_t *t) {
    uint32_t slices;
    int route = feo_gl_texture_mipmap(t, g_fmt, &g_serial, tex_clear_flush, tex_make, &slices);
    if (route < 0) { RED1("glGenerateMipmap of a %s texture not implemented", g_fmt[t->fmt].name); return; }
    if (!route) return;
    id<MTLCommandBuffer> cb;
    if (route == 2) { pass_end(); cb = cb_get(); } else { cb = [g_q commandBuffer]; cb.label = @"gl mipmaps"; }
    id<MTLBlitCommandEncoder> b = [cb blitCommandEncoder];
    if (slices) {
        id<MTLTexture> old = t->tex;
        t->tex = nil;
        if (!feo_gl_texture_expand(t, old.storageMode == MTLStorageModePrivate, tex_make)) { [b endEncoding]; return; }
        [b copyFromTexture:old sourceSlice:0 sourceLevel:0 toTexture:t->tex destinationSlice:0 destinationLevel:0
                sliceCount:slices levelCount:1];
        t->gen++;
    }
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let at = text
        .find("static void teximg_impl(")
        .context("Missing GL texture dispatch")?;
    text.insert_str(at, UPLOAD);
    for (start, end, code) in [
        ("GLB(glClearTexImage,", "GL(glTexStorage2D,", CLEAR),
        (
            "static void compressed_impl(const compressed_args *a) {",
            "static void compressed_call(",
            COMPRESSED,
        ),
        ("static uint32_t umin(", "static uint32_t umax(", ""),
        (
            "static void lv_free(",
            "static void texture_buffer_attach(",
            LIFETIME,
        ),
        (
            "// Make the Metal texture from the levels",
            "void *dm_gl_retain_texture_2d(",
            MAKE,
        ),
        (
            "// glTexImage2D / glTexImage3D / glCompressedTexImage2D",
            "// ---------- Render passes",
            IMAGE,
        ),
        (
            "static void teximg_impl(const teximg_args *a) {",
            "GL_SPLIT_STACK(glTexImage2D,",
            UPLOAD2,
        ),
        (
            "static void tex_storage_set(",
            "static void tex_storage(",
            STORAGE,
        ),
        (
            "static void tex3d_impl(const tex3d_args *a) {",
            "GL_SPLIT_STACK(glTexSubImage3D,",
            UPLOAD3,
        ),
        (
            "static void tex_generate_mipmap(tex_t *t) {",
            "    if (t->levels > 1) [b generateMipmapsForTexture:",
            MIPS,
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing GL texture anchor {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing GL texture end {end}"))?;
        text.replace_range(from..to, code);
    }
    Ok(())
}
