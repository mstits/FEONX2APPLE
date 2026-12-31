//! Keep protection and pool lifetime management entirely in the pinned C
//! tracker. Rust only consumes the two rings and already pinned page spans.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const LOG: &str = r#"_Static_assert(DLOG_N == 4096 && sizeof(dlog_ent) == 16 && _Alignof(dlog_ent) == 8 &&
    __builtin_offsetof(dlog_ent, page) == 8 && sizeof(_Atomic uint64_t) == 8 &&
    _Alignof(_Atomic uint64_t) == 8, "Rust dirty tracker ABI mismatch");
extern int feo_dirty_take(const dlog_ent *, const _Atomic uint64_t *, uint64_t *, uintptr_t *, size_t);
extern int feo_dirty_any(const _Atomic uint64_t *, size_t, uint64_t);
extern size_t feo_dirty_count(const _Atomic uint64_t *, size_t, uint64_t, uintptr_t, size_t,
                              const uintptr_t (*)[2], int, uintptr_t *);
static int dlog_take_from(const dlog_ent *ring, _Atomic uint64_t *head, uint64_t *cursor, uintptr_t *pages, size_t limit) {
    return feo_dirty_take(ring, head, cursor, pages, limit);
}
"#;

const SCAN: &str = r#"    if (p > q || q >= r->cap) return 1;
    return feo_dirty_any(r->gen + p, q - p + 1, stamp);
}
"#;

const EXCEPT: &str = r#"    if (!len) return 0;
    uintptr_t a = (uintptr_t)addr;
    if (len > UINTPTR_MAX - a) return SIZE_MAX;
    range_t *r = pin_span((range_t *)span, a, len);
    if (!r) return SIZE_MAX;
    uintptr_t base = rb(r), p = (a - base) >> g_shift, q = (a + len - 1 - base) >> g_shift;
    size_t n = SIZE_MAX;
    if (p <= q && q < r->cap) {
        int before = stamp < atomic_load_explicit(&r->born, memory_order_relaxed);
        if (!before && stamp >= atomic_load_explicit(&r->max_gen, memory_order_acquire)) n = 0;
        else n = feo_dirty_count(before ? NULL : r->gen + p, q - p + 1, stamp, a, g_pg, ex, nex, first);
    }
    unpin(r);
    return n;
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/nvn/nvn_dirty.c");
    let mut text = pinned(
        &path,
        "911b9ccf0f367062e2f9889f80c1df3cef6a17fd3f7926804ab3fbfaaf368300",
    )?;
    for (function, start, end, replacement) in [
        (
            "static int dlog_take_from(",
            "",
            "int nvn_dirty_log_take(",
            LOG,
        ),
        (
            "static int range_dirty(",
            "    for (uintptr_t i = p;",
            "int nvn_dirty_since_cached(",
            SCAN,
        ),
        (
            "size_t nvn_dirty_since_except(",
            "    if (!len)",
            "// Diagnostic (DM_NVN_DIRTYCHECK",
            EXCEPT,
        ),
    ] {
        let f = text
            .find(function)
            .context("Missing dirty tracker reader")?;
        let a = f + text[f..]
            .find(start)
            .context("Missing dirty tracker start")?;
        let b = a + text[a..].find(end).context("Missing dirty tracker end")?;
        text.replace_range(a..b, replacement);
    }
    fs::write(path, text)?;
    Ok(())
}
