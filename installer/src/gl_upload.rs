//! Direct texture storage uses the shared Rust validation kernel. The texture
//! adapter installs the image, subimage, compressed and clear handlers.
use anyhow::{Context, Result};

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let from = text
        .find("static uint32_t tex_max_levels(")
        .context("Missing GL level bounds")?;
    let to = from
        + text[from..]
            .find("static void tex_storage_set(")
            .context("Missing GL storage setter")?;
    text.replace_range(
        from..to,
        "extern GLenum feo_gl_upload_storage(GLenum, int, GLsizei, GLenum, GLsizei, GLsizei);\n",
    );
    let from = text.find("    tex_t *t = tex_of(name);\n    if (!t || (t->target != GL_TEXTURE_2D && t->target != GL_TEXTURE_CUBE_MAP))").context("Missing GL direct storage")?;
    let to = from
        + text[from..]
            .find("    int cv, f = feo_gl_format(")
            .context("Missing GL storage format")?;
    text.replace_range(
        from..to,
        r#"    tex_t *t = tex_of(name);
    GLenum err = feo_gl_upload_storage(t ? t->target : 0, t ? t->slevels : 0, levels, ifmt, w, h);
    if (err) { gl_error(err); return; }
"#,
    );
    Ok(())
}
