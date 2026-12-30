//! Route replay cache and writable texture polling to the native Rust host.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub fn apply(tree: &Path) -> Result<()> {
    let nvn = tree.join("dm/gfx/nvn");
    let map = nvn.join("nvn_hmap.h");
    let edge = nvn.join("nvn_ft_hash.h");
    let mut map_text = pinned(
        &map,
        "f8b63f93d5941cdb297f58c3ad395acd21974350016d4c42fcdba2ef910fa39e",
    )?;
    let mut edge_text = pinned(
        &edge,
        "f1f743e645a6874840e4e7581f05b51f0a12094aeaf905e526867c36105dd541",
    )?;
    // Retain nvn_hmap itself. The renderer also iterates over occupied slots
    // directly and frees the arrays through the system allocator.
    for source in [&mut map_text, &mut edge_text] {
        source.truncate(
            source
                .find("static inline ")
                .context("Missing Metal helpers")?,
        );
    }
    map_text.push_str(
        r#"_Static_assert(sizeof(nvn_hmap) == 32 &&
    __builtin_offsetof(nvn_hmap, keys) == 0 && __builtin_offsetof(nvn_hmap, vals) == 8 &&
    __builtin_offsetof(nvn_hmap, klen) == 16 && __builtin_offsetof(nvn_hmap, cap) == 20 &&
    __builtin_offsetof(nvn_hmap, n) == 24, "Unexpected replay map ABI");
extern uint64_t nvn_hm_hash(const void *, uint32_t);
extern void nvn_hm_init(nvn_hmap *, uint32_t);
extern void *nvn_hm_get(const nvn_hmap *, const void *);
extern void nvn_hm_grow(nvn_hmap *);
extern void *nvn_hm_put(nvn_hmap *, const void *, void *);
extern void *nvn_hm_del(nvn_hmap *, const void *);
extern void nvn_hm_clear(nvn_hmap *, void (*)(void *));
"#,
    );
    edge_text.push_str("extern uint64_t nvn_ft_hash(const uint8_t *, size_t);\n");
    fs::write(map, map_text)?;
    Ok(fs::write(edge, edge_text)?)
}
