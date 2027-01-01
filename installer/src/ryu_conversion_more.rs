// SPDX-License-Identifier: MIT
//! The Ampere ALU now emits its conversions and P2R entirely in Rust.
//! Retain the Maxwell plan reader and its decoder entry points.
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    crate::pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    crate::pinned(
        &shader.join("Decoders/RegisterConsts.cs"),
        "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
    )?;
    let path = shader.join("Instructions/InstEmitConversion.cs");
    let source = crate::pinned(
        &path,
        "a612ce996a175da7a8b4480f39d5adf98cbc847d3fd8b9ffe173417e31c06331",
    )?;
    let (reader, _) = source
        .split_once("        private static void EmitP2r(")
        .context("missing Ampere conversion helpers")?;
    let reader = reader.replace(
        "using static Ryujinx.Graphics.Shader.Instructions.InstEmitAluHelper;\nusing static Ryujinx.Graphics.Shader.Instructions.InstEmitHelper;\n",
        "",
    );
    fs::write(path, format!("{}\n    }}\n}}\n", reader.trim_end()))?;
    Ok(())
}
