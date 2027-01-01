//! The renderer and teardown keep their C table globals and Metal library.
//! Rust owns the TSV grammar, resource arrays, sorting and lookup.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"_Static_assert(sizeof(shres) == 10 && __builtin_offsetof(shres, count) == 4 &&
    sizeof(tess_layout) == 24 && sizeof(geom_vtx_layout) == 136 && sizeof(shinfo) == 352 &&
    __builtin_offsetof(shinfo, frag) == 88 && __builtin_offsetof(shinfo, res) == 112 &&
    __builtin_offsetof(shinfo, tess_input) == 136 && __builtin_offsetof(shinfo, geom_vtx) == 216, "Vulkan shader table ABI");
extern int sh_read_resources(shinfo *, char *);
extern void feo_vk_table_read(FILE *, shinfo **, int *);
extern const shinfo *feo_vk_table_find(const shinfo *, int, const char *);
extern int feo_vk_table_load(const char *, char *, size_t, shinfo **, int *);
static inline __attribute__((unused)) void sh_read_table(FILE *f) { feo_vk_table_read(f, &g_sh, &g_nsh); }
static inline const shinfo *sh_find(const char *key) { return feo_vk_table_find(g_sh, g_nsh, key); }
FILE *feo_vk_table_open(const char *dir, char *path, size_t cap, void **buf, int *trailer) {
    return dm_msl_open_shader_tsv(dir, "vk/vk_shaders.tsv", 0, path, cap, buf, trailer);
}
static void sh_load(void) {
    const char *d = getenv("DM_MSL_DIR"); char p[1024];
    if (!feo_vk_table_load(d, p, sizeof p, &g_sh, &g_nsh)) return;
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    // These helpers are also used by stand-alone engine tests.
    for name in ["compute_encoder_stage", "is_arg"] {
        let signature = format!("static int {name}(");
        let at = text
            .find(&signature)
            .with_context(|| format!("Missing Vulkan {name}"))?;
        text.insert_str(at + "static ".len(), "__attribute__((unused)) ");
    }
    let start = text
        .find("static int sh_cmp(")
        .context("Vulkan shader table start")?;
    let library = start
        + text[start..]
            .find("    NSError *err = nil;")
            .context("Vulkan library loader")?;
    ensure!(
        text[start..library].contains("static void sh_load(void)"),
        "Expected Vulkan shader loader"
    );
    text.replace_range(start..library, BRIDGE);
    let find = text
        .find("static const shinfo *sh_find(")
        .context("Vulkan shader lookup")?;
    let end = find
        + text[find..]
            .find('\n')
            .context("Vulkan shader lookup end")?;
    text.replace_range(find..=end, "");
    Ok(())
}
