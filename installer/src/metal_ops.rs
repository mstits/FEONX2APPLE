//! Move the pool range indexes to Rust. Keep synchronization, generation
//! counters and teardown with the renderer which owns each table.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

fn splice(src: &mut String, from: &str, until: &str, body: &str) -> Result<()> {
    let start = src.find(from).with_context(|| format!("Missing {from}"))?;
    let end = src[start..]
        .find(until)
        .with_context(|| format!("Missing {until}"))?;
    src.replace_range(start..start + end, body);
    Ok(())
}

pub fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/nvn/nvn_mtl.m");
    // This revision already has the packed/RGB row adapters from formats.
    let mut src = pinned(
        &path,
        "0c8450a73661920b4971aabea0e6825bf415615392238013fcde175eef6c6d82",
    )?;
    splice(
        &mut src,
        "static struct { uintptr_t lo, hi; } *g_addr;",
        "static int g_gmem_active;",
        r#"typedef struct { uintptr_t lo, hi; } feo_pool_span;
_Static_assert(sizeof(feo_pool_span) == 16, "Unexpected address range ABI");
extern int feo_pool_overlaps(const feo_pool_span *, size_t, uintptr_t, uintptr_t);
extern int feo_pool_update(feo_pool_span **, size_t *, size_t *, uintptr_t, uintptr_t, int touch, int remove);
static feo_pool_span *g_addr; static size_t g_naddr, g_addr_cap;
static int addr_meets(uintptr_t lo, uintptr_t hi) {
    return feo_pool_overlaps(g_addr, g_naddr, lo, hi);
}
"#,
    )?;
    for remove in [0, 1] {
        splice(
            &mut src,
            "    size_t i = addr_first(lo);",
            "    os_unfair_lock_unlock(&g_mu);",
            &format!(
                "    if (feo_pool_update(&g_addr, &g_naddr, &g_addr_cap, lo, hi, 0, {remove})) atomic_fetch_add(&g_pool_gen, 1);\n"
            ),
        )?;
    }
    splice(
        &mut src,
        "static struct { uintptr_t lo, hi; } *g_vtouch;",
        "static int big_of(uint64_t addr);",
        r#"_Static_assert(VRANGE_SHIFT == 22 && VRANGE_LARGE_CELLS == 64 &&
    sizeof(vrange_item) == 24 && sizeof(vrange_cell) == 16 &&
    sizeof(vrange_ent) == 32 && sizeof(vrange_tab) == 112 &&
    __builtin_offsetof(vrange_tab, map) == 24 &&
    __builtin_offsetof(vrange_tab, cells) == 56 &&
    __builtin_offsetof(vrange_tab, large) == 88, "Unexpected pool index ABI");
extern int vrange_put(vrange_tab *, uint64_t, const void *, uintptr_t, uintptr_t);
extern int vrange_del(vrange_tab *, uint64_t, uintptr_t *, uintptr_t *);
extern int vrange_drop_pool(vrange_tab *, const void *);
extern int vrange_drop_range(vrange_tab *, uintptr_t, uintptr_t);
extern int vrange_overlaps(const vrange_tab *, uintptr_t, uintptr_t);
extern int vrange_find_max_ex(const vrange_tab *, uintptr_t, uintptr_t *, uintptr_t *, uintptr_t *);
extern int vrange_find_max(const vrange_tab *, uintptr_t, uintptr_t *, uintptr_t *);
extern int vrange_covers(const vrange_tab *, uintptr_t, uintptr_t);
static feo_pool_span *g_vtouch; static size_t g_nvtouch, g_vtouch_cap;
static int vtouch_overlaps(uintptr_t lo, uintptr_t hi) {
    return hi > lo && feo_pool_overlaps(g_vtouch, g_nvtouch, lo, hi);
}
"#,
    )?;
    splice(
        &mut src,
        "static int vtouch_add_locked(",
        "// Address → pool index",
        r#"static int vtouch_add_locked(uintptr_t lo, uintptr_t hi) {
    return feo_pool_update(&g_vtouch, &g_nvtouch, &g_vtouch_cap, lo, hi, 1, 0);
}
static void vtouch_drop_range_locked(uintptr_t lo, uintptr_t hi) {
    feo_pool_update(&g_vtouch, &g_nvtouch, &g_vtouch_cap, lo, hi, 1, 1);
}
"#,
    )?;
    // A Vulkan guest thread may have no autorelease pool. Drain the
    // reference returned by Rust's own_ext_take after the renderer has
    // either retired the image or retained it for an in-flight present.
    let signature = "void mtl_ext_tex_release(uint64_t serial) {";
    let start = src
        .find(signature)
        .context("Missing external texture release")?
        + signature.len();
    let end = start
        + src[start..]
            .find("\n}")
            .context("Missing external texture release end")?
        + 2;
    src.insert_str(end, " }");
    src.insert_str(start, " @autoreleasepool {");
    Ok(fs::write(path, src)?)
}
