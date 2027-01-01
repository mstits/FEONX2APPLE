//! Share GL level metadata with the Rust upload path. ObjC still owns
//! texture objects, pending allocation lifetime and Metal writes.
use anyhow::{Context, Result};

const ABI: &str = r#"typedef struct {
    GLenum target;
    int format, made, levels, storage;
    uint32_t defined, w, h, d;
} feo_gl_upload_info;
typedef struct { GLint x, y, z, w, h, d; } feo_gl_region;
typedef struct { uint8_t bytes, bw, bh, kind; } feo_gl_upload_block;
typedef struct { uint8_t *data; size_t pitch; uint32_t w, h, slices, layers; } feo_gl_fill;
_Static_assert(sizeof(feo_gl_upload_info) == 36 && sizeof(level_t) == 40 && __builtin_offsetof(level_t, w) == 24 &&
               sizeof(feo_gl_region) == 24 && sizeof(feo_gl_fill) == 32 && K_BLOCK == 3 && MAXLV == 16, "GL upload ABI");
extern GLenum feo_gl_upload_pending(const feo_gl_upload_info *, level_t *, GLint, feo_gl_region, feo_gl_upload_block,
                                    const uint8_t *, size_t, int);
extern GLenum feo_gl_upload_storage(GLenum, int, GLsizei, GLenum, GLsizei, GLsizei);
extern GLenum feo_gl_upload_clear(const feo_gl_upload_info *, GLint, uint32_t, const uint8_t *, feo_gl_fill *);
static feo_gl_upload_info upload_info(const tex_t *t) {
    return (feo_gl_upload_info){t->target, t->fmt, t->made, t->levels, t->slevels, (uint32_t)t->defined, t->w, t->h, t->d};
}
static feo_gl_upload_block upload_block(int f) {
    const fmt_t *m = &g_fmt[f];
    return (feo_gl_upload_block){m->bytes, m->bw, m->bh, m->kind};
}
"#;

const PATCH_2D: &str = r#"                feo_gl_upload_info info = upload_info(t);
                feo_gl_region region = {a->x, a->y, 0, a->w, a->h, 1};
                GLenum rc = feo_gl_upload_pending(&info, l, a->level, region, upload_block(f), conv, pitch, 0);
                if (rc > 1) { gl_error(rc); free(conv); return; }
                if (rc == 1) tex_make(t, 0);
"#;

const PATCH_3D: &str = r#"            feo_gl_upload_info info = upload_info(t);
            feo_gl_region region = {a->x, a->y, a->z, a->w, a->h, a->d};
            GLenum rc = feo_gl_upload_pending(&info, l, a->level, region, upload_block(f), conv, pitch, 1);
            if (rc != 1) {
                if (rc) gl_error(rc);
                free(conv); return;
            }
"#;

const STORAGE: &str = r#"    tex_t *t = tex_of(name);
    GLenum err = feo_gl_upload_storage(t ? t->target : 0, t ? t->slevels : 0, levels, ifmt, w, h);
    if (err) { gl_error(err); return; }
"#;

const CLEAR: &str = r#"        feo_gl_upload_info info = upload_info(t);
        feo_gl_fill fill;
        error = feo_gl_upload_clear(&info, level, g_fmt[t->fmt].bytes, one, &fill);
        if (error) { gl_error(error); return; }
        for (uint32_t k = 0; k < fill.layers; k++) for (uint32_t z = 0; z < fill.slices; z++)
            tex_write(t, (int)k, level, 0, 0, z, fill.w, fill.h, fill.data, fill.pitch);
        free(fill.data);
"#;

const COMPRESSED: &str = r#"typedef struct { GLenum target; int face; size_t pitch, layer; void *copy; } feo_gl_upload_plan;
_Static_assert(sizeof(compressed_args) == 72 && __builtin_offsetof(compressed_args, data) == 48 &&
               sizeof(feo_gl_upload_plan) == 32, "GL compressed upload ABI");
extern GLenum feo_gl_upload_begin(const compressed_args *, GLenum, feo_gl_upload_plan *);
extern GLenum feo_gl_upload_layout(const compressed_args *, feo_gl_upload_block, int, feo_gl_upload_plan *);
extern GLenum feo_gl_upload_finish(const compressed_args *, const feo_gl_upload_info *, level_t *, int,
                                   feo_gl_upload_block, const uint8_t *, feo_gl_upload_plan *);
static void compressed_impl(const compressed_args *a) {
    @autoreleasepool {
        const char *sub = a->sub ? "Sub" : "";
        tex_t *t = a->dsa ? tex_of(a->tex_name) : NULL;
        feo_gl_upload_plan plan = {0};
        GLenum rc = feo_gl_upload_begin(a, t ? t->target : 0, &plan);
        if (rc == 1) { RED1("glCompressedTex%sImage3D target %#x not implemented (2D arrays only)", sub, a->target); return; }
        if (rc) { gl_error(rc); return; }
        int cv, f = feo_gl_format(a->format, 0, 0, &cv);
        if (f < 0) { RED1("glCompressedTex%sImage%dD format %#x not mapped", sub, a->dims, a->format); return; }
        feo_gl_upload_block block = upload_block(f);
        rc = feo_gl_upload_layout(a, block, S.unpack_buf.obj != NULL, &plan);
        if (rc) { gl_error(rc); return; }
        const void *data = a->data;
        if (S.unpack_buf.obj && !unpack_resolve(a->data, (size_t)a->size, &data)) return;
        if (!a->dsa) t = bound_tex(plan.target);
        if (!t) { gl_error(GL_INVALID_OPERATION); return; }
        feo_gl_upload_info info = upload_info(t);
        rc = feo_gl_upload_finish(a, &info, &t->pend[plan.face][a->level], f, block, data, &plan);
        if (!rc) return;
        if (rc == 1) {
            tex_image(t, plan.target, a->level, a->format, f, a->w, a->h, a->d, plan.copy, plan.pitch);
            return;
        }
        if (rc != 2) { gl_error(rc); return; }
        if (!t->made && !tex_make(t, 0)) return;
        if (!t->tex || a->level >= t->levels) { gl_error(GL_INVALID_OPERATION); return; }
        for (GLsizei k = 0; k < a->d; k++)
            tex_write(t, plan.target == GL_TEXTURE_2D_ARRAY ? a->z + k : plan.face, a->level, a->x, a->y, 0,
                      a->w, a->h, (const uint8_t *)data + k * plan.layer, plan.pitch);
    }
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let at = text
        .find("static void teximg_impl(")
        .context("Missing GL image upload")?;
    text.insert_str(at, ABI);
    for (a, b, code) in [
        (
            "                if (l->data && a->x + a->w",
            "            }\n            if (t->made",
            PATCH_2D,
        ),
        (
            "static uint32_t tex_max_levels(",
            "static void tex_storage_set(",
            "",
        ),
        (
            "    tex_t *t = tex_of(name);\n    if (!t || (t->target != GL_TEXTURE_2D && t->target != GL_TEXTURE_CUBE_MAP))",
            "    int cv, f = feo_gl_format(",
            STORAGE,
        ),
        (
            "        int f = t->fmt; size_t bytes = g_fmt[f].bytes;",
            "    }\n}\nGL(glTexStorage2D,",
            CLEAR,
        ),
        (
            "            uint32_t lw = umax(1, t->w >> a->level), lh = umax(1, t->h >> a->level);\n            uint32_t ld",
            "        }\n        if (!t->made) tex_make(t, 0);",
            PATCH_3D,
        ),
        (
            "static void compressed_impl(const compressed_args *a) {",
            "static void compressed_call(",
            COMPRESSED,
        ),
    ] {
        let from = text
            .find(a)
            .with_context(|| format!("Missing GL upload anchor {a}"))?;
        let to = from
            + text[from..]
                .find(b)
                .with_context(|| format!("Missing GL upload anchor {b}"))?;
        text.replace_range(from..to, code);
    }
    Ok(())
}
