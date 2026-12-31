//! Retain the historical command line. The worker runs directly as feo-pack,
//! with no import or execution of the Python translation chain.
use anyhow::Result;
use std::{fs, path::Path};

pub(crate) fn apply(tools: &Path) -> Result<()> {
    // shader_dryrun::Tools mirrors the chain's CROSS_MSL, SPIRV_CROSS
    // and MAC_MIN_FLAG definitions. Review them together at pin updates.
    crate::pinned(
        &tools.join("dmsh_chain.py"),
        "cfc3e69ab2ca69c7803720d6ef37ee621ae211690320a4d9990d97ed355be7af",
    )?;
    let path = tools.join("dmsh_dryrun.py");
    crate::pinned(
        &path,
        "ac42e5dd160a6f49e29f507063bae058999218af001b11296911cabcf115223e",
    )?;
    fs::write(
        path,
        r#"#!/usr/bin/env python3
import os, sys
from pathlib import Path
pack = str(Path(__file__).resolve().parents[2] / 'mac/feo-pack')
os.execv(pack, [pack, 'shader-dryrun', *sys.argv[1:]])
"#,
    )?;
    Ok(())
}
