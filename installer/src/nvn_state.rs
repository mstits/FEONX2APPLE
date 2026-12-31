//! Bind NVN state objects directly to the Rust implementation. Keep the
//! original NVN(...) signatures for both the type checks and ARM32 scanner.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const DECLARE: &str = r#"#pragma push_macro("NVN")
#undef NVN
#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static const NVNT_##name chk_##name __attribute__((unused)) = h_##name; \
    DM_REGISTER("swnvn", nvn_impl, e_##name, {#name, (void *)h_##name})
"#;

pub fn apply(tree: &Path) -> Result<()> {
    let nvn = tree.join("dm/gfx/nvn");
    let path = nvn.join("hle_nvn.c");
    let mut source = pinned(
        &path,
        "24d34055134f389ae821b9611f7583d9957115edb23080ccfca8824d8fdb3eea",
    )?;
    pinned(
        &nvn.join("include/nvn.h"),
        "4a3bd6602959449cbe5449cd45adf300db77e19542c35cde276a07632ea6d6a3",
    )?;
    pinned(
        &nvn.join("nvn_protos.h"),
        "35bae852916d1a2aa8845dc37b4ea13a18887c279402e9cfaa76450565b84c59",
    )?;
    pinned(
        &nvn.join("nvn_obj.h"),
        "3d284ca8cf516bf55c38adc81fe2491b5c0acd344df76472a76cad5d96356db9",
    )?;

    // All state signatures occupy one line in this revision. Leave the
    // unimplemented sample-location array call and its registration in C.
    for (first, after, count) in [
        (
            "#define ST(T, x)",
            "NVN(nvnMultisampleStateSetSampleLocations,",
            17,
        ),
        (
            "NVN(nvnMultisampleStateGetSamples,",
            "static _Atomic uint64_t g_sub_wall_ns",
            24,
        ),
        (
            "NVN(nvnColorStateSetAlphaTest,",
            "// Builder and pool queries",
            37,
        ),
    ] {
        let start = source.find(first).context("Missing NVN state start")?;
        let end = start
            + source[start..]
                .find(after)
                .context("Missing NVN state end")?;
        let mut declarations = String::from(DECLARE);
        let mut found = 0;
        for line in source[start..end]
            .lines()
            .filter(|line| line.starts_with("NVN("))
        {
            let (signature, _) = line.split_once(" {").context("NVN state signature")?;
            declarations.push_str(signature);
            declarations.push_str(";\n");
            found += 1;
        }
        ensure!(
            found == count,
            "Expected {count} NVN state declarations starting at {first}"
        );
        declarations.push_str("#pragma pop_macro(\"NVN\")\n");
        source.replace_range(start..end, &declarations);
    }
    Ok(fs::write(path, source)?)
}
