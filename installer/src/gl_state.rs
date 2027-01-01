//! Keep Metal storage, ARC callbacks and GL dispatch guards in hle_gl.
//! Rust operates on the pixel-store portion of the active context and the
//! format geometry from the renderer's Metal table, once per upload or clear.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const STORE: &str = r#"typedef struct {
    int unpack_align, unpack_row, unpack_skip_rows, unpack_skip_pixels, pack_align, unpack_swap;
    uint32_t palette[256]; int npalette, color_table, index_shift, index_offset;
} feo_gl_store;
_Static_assert(sizeof(feo_gl_store) == 1064 && __builtin_offsetof(feo_gl_store, palette) == 24 &&
               __builtin_offsetof(feo_gl_store, npalette) == 1048, "GL transfer state ABI");

"#;

const UPLOAD: &str = r#"typedef struct {
    uint32_t w, h, format, type;
    int f, cv;
    uint8_t bytes, bw, bh, kind;
} feo_gl_image;
_Static_assert(sizeof(feo_gl_image) == 28 && F_RG16 == 51 && F_N == 52 && CV_CONVERT == 8, "GL transfer format ABI");

extern int feo_gl_format(GLint, GLenum, GLenum, int *);
extern int feo_gl_sub_format(int, GLenum, GLenum);
extern GLenum feo_gl_pixel(int, GLenum, GLenum, const void *, uint8_t *, size_t);
extern size_t feo_gl_layout(const feo_gl_store *, feo_gl_image);
extern int feo_gl_pixels(const feo_gl_store *, feo_gl_image, const void *, uint8_t *, size_t);

static feo_gl_image gl_image_desc(uint32_t w, uint32_t h, GLenum format, GLenum type, int f, int cv) {
    const fmt_t *m = &g_fmt[f];
    return (feo_gl_image){w, h, format, type, f, cv, m->bytes, m->bw, m->bh, m->kind};
}

static size_t unpack_layout(uint32_t w, uint32_t h, GLenum format, GLenum type, int f, int cv) {
    return feo_gl_layout(&S.transfer, gl_image_desc(w, h, format, type, f, cv));
}

static void *pixels_convert(const void *src, uint32_t w, uint32_t h, GLenum format, GLenum type, int f, int cv, size_t *pitch_out) {
    size_t dp = fmt_pitch(f, w), rows = fmt_rows(f, h), len;
    if (__builtin_mul_overflow(dp, rows, &len) || len >= PTRDIFF_MAX) die("[gl] texture upload too large");
    uint8_t *dst = zalloc(len + 1);
    *pitch_out = dp;
    if (src && len && !feo_gl_pixels(&S.transfer, gl_image_desc(w, h, format, type, f, cv), src, dst, len))
        gl_error(GL_INVALID_VALUE);
    return dst;
}

static GLenum convert_pixel(int f, GLenum format, GLenum type, const void *data, uint8_t *out) {
    return feo_gl_pixel(f, format, type, data, out, g_fmt[f].bytes);
}

"#;

const PARAMS: &str = r#"extern int feo_gl_store_param(feo_gl_store *, GLenum, GLint);
extern int feo_gl_transfer_param(feo_gl_store *, GLenum, GLint);
extern int feo_gl_color_table(feo_gl_store *, GLenum, GLsizei, GLenum, GLenum, const void *);

GL(glPixelStorei, void, GLenum p, GLint v) {
    int rc = feo_gl_store_param(&S.transfer, p, v);
    if (rc < 0) gl_error(GL_INVALID_VALUE);
    else if (!rc) RED1("glPixelStorei(%#x, %d) not implemented", p, v);
}
GL(glPixelTransferi, void, GLenum p, GLint v) {
    if (!feo_gl_transfer_param(&S.transfer, p, v)) RED1("glPixelTransferi(%#x) not implemented", p);
}
GL(glColorTable, void, GLenum target, GLenum ifmt, GLsizei w, GLenum format, GLenum type, const void *table) {
    if (!feo_gl_color_table(&S.transfer, target, w, format, type, table)) {
        RED1("glColorTable(%#x, %#x, %d, %#x, %#x) not implemented", target, ifmt, w, format, type);
        return;
    }
    RED1("paletted texture (glColorTable, %d entries): palette lookup at upload, the index shift is %d", w, S.transfer.index_shift);
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/gl/hle_gl.m");
    let mut text = pinned(
        &path,
        "46d694ba54facf698ad8760849125ee229cb2176ed15fdb35885d6473a8b3729",
    )?;
    for (start, end, replacement) in [
        (
            "    int unpack_align,",
            "    int swap_interval;",
            "    feo_gl_store transfer;\n",
        ),
        (
            "// internal format (+ format / type",
            "static size_t fmt_pitch(",
            "",
        ),
        (
            "static GLenum convert_pixel(",
            "// ---------- Textures",
            UPLOAD,
        ),
        ("GL(glPixelStorei,", "GL(glGetError,", PARAMS),
        (
            "// The conversion of data given in format",
            "// With GL_PIXEL_UNPACK_BUFFER",
            "",
        ),
        (
            "// One scalar of pixel-transfer data.",
            "// glClearTexImage (GL 4.4)",
            "",
        ),
    ] {
        let from = text.find(start).context("Missing GL transfer start")?;
        let to = from + text[from..].find(end).context("Missing GL transfer end")?;
        text.replace_range(from..to, replacement);
    }
    text.insert_str(
        text.find("#define NCLIP 8").context("Missing GL context")?,
        STORE,
    );
    for (old, new) in [
        (
            ".unpack_align = 4, .pack_align = 4",
            ".transfer = {.unpack_align = 4, .pack_align = 4}",
        ),
        ("S.color_table", "S.transfer.color_table"),
        ("S.unpack_row", "S.transfer.unpack_row"),
        ("S.unpack_skip_", "S.transfer.unpack_skip_"),
        ("S.unpack_align", "S.transfer.unpack_align"),
        ("S.pack_align", "S.transfer.pack_align"),
        ("fmt_pick(", "feo_gl_format("),
        ("sub_cv(", "feo_gl_sub_format("),
        ("f, cv, NULL, NULL, NULL, NULL)", "f, cv)"),
    ] {
        text = text.replace(old, new);
    }
    crate::gl_shader::apply(&mut text)?;
    crate::gl_draw::apply(&mut text)?;
    crate::gl_fixed::apply(&mut text)?;
    crate::gl_uniform::apply(&mut text)?;
    crate::gl_raster::apply(&mut text)?;
    crate::gl_buffer::apply(&mut text)?;
    crate::gl_encoder::apply(&mut text)?;
    crate::gl_program::apply(&mut text)?;
    crate::gl_sampler::apply(&mut text)?;
    crate::gl_transfer::apply(&mut text)?;
    crate::gl_upload::apply(&mut text)?;
    crate::gl_texture::apply(&mut text)?;
    crate::gl_names::apply(&mut text)?;
    crate::gl_framebuffer::apply(&mut text)?;
    crate::gl_capture::apply(&mut text)?;
    crate::gl_egl::apply(&mut text)?;
    crate::gl_query::apply(&mut text)?;
    crate::gl_lookup::apply(&mut text)?;
    fs::write(path, text)?;
    Ok(())
}
