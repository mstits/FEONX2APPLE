//! Apply after gl_state edits the pinned OpenGL source. Keep Metal object
//! creation, stream lifetime and existing C resource consumers in hle_gl.
use anyhow::{Context, Result};

const IMPORTS: &str = r#"_Static_assert(sizeof(shattr) == 50 && sizeof(shuni) == 56 && sizeof(shsamp) == 64 &&
               sizeof(shblk) == 60 && sizeof(shbm) == 112 && sizeof(shinfo) == 112 &&
               __builtin_offsetof(shsamp, sampler) == 56 && __builtin_offsetof(shblk, size) == 52 &&
               __builtin_offsetof(shbm, off) == 104 && __builtin_offsetof(shinfo, a) == 72,
               "GL shader table ABI");
_Static_assert(T_MAT2 == 13 && T_SAMP2D == 22 && T_OTHER == 29 &&
               NUNITS == 96 && NUBO == 72, "GL shader table constants");
extern int feo_gl_shader_table(FILE *, shinfo **, int *);
extern int feo_gl_shader_capture(FILE *, shinfo *);
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "static const char *const g_tnames[]",
            "static const GLenum g_tenums[]",
            "",
        ),
        ("static int tcode(", "static int is_samp(", ""),
        (
            "static int is_intt(",
            "typedef struct { char name[48]; uint8_t slot,",
            "",
        ),
        ("static size_t sh_chomp(", "static void sh_free(", IMPORTS),
        (
            "static int sh_read_row(",
            "static id<MTLLibrary> sh_library(",
            "",
        ),
        (
            "    static char line[65536]; int cap = g_nsh;",
            "        GLOG(\"[RED] GL shader table has an incompatible ABI",
            "    if (!feo_gl_shader_table(f, &g_sh, &g_nsh)) {\n",
        ),
        (
            "    while (fgets(line, sizeof line, f)) {",
            "    if (ferror(f)) GLOG(\"[RED] failed reading",
            "",
        ),
        (
            "        static char line[65536];\n        shinfo info;",
            "            id<MTLFunction> no_depth",
            "        shinfo info;\n        if (f && feo_gl_shader_capture(f, &info)) {\n",
        ),
    ] {
        let from = text.find(start).context("Missing GL shader parser start")?;
        let to = from
            + text[from..]
                .find(end)
                .context("Missing GL shader parser end")?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
