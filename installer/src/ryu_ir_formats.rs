// SPDX-License-Identifier: MIT
//! Keep accessor calls and diagnostics on the managed side of the shader format selector.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        private enum Access { Load, FormattedLoad, Atomic, StrictAtomic }
        private enum Diagnostic { None, Unknown, Unsupported, Reject }
        [StructLayout(LayoutKind.Sequential)]
        private struct Selection
        {
            public TextureFormat Format;
            public Diagnostic Diagnostic;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ir_formats"), SuppressGCTransition]
        private static extern Selection SelectFormat(TextureFormat format, Access access);

        public static TextureFormat GetTextureFormat(IGpuAccessor gpuAccessor, int handle, int cbufSlot = -1) =>
            ResolveFormat(gpuAccessor, handle, cbufSlot,
                gpuAccessor.QueryHostSupportsImageLoadFormatted() ? Access.FormattedLoad : Access.Load);

        public static TextureFormat GetTextureFormatAtomic(IGpuAccessor gpuAccessor, int handle, int cbufSlot = -1, bool strict = false) =>
            ResolveFormat(gpuAccessor, handle, cbufSlot, strict ? Access.StrictAtomic : Access.Atomic);

        private static TextureFormat ResolveFormat(IGpuAccessor gpuAccessor, int handle, int cbufSlot, Access access)
        {
            TextureFormat format = access == Access.FormattedLoad ? default : gpuAccessor.QueryTextureFormat(handle, cbufSlot);
            Selection result = SelectFormat(format, access);
            if (result.Diagnostic == Diagnostic.Unknown)
                gpuAccessor.Log($"Unknown format for texture {handle}.");
            else if (result.Diagnostic == Diagnostic.Unsupported)
                gpuAccessor.Log($"Unsupported format for texture {handle}: {format}.");
            else if (result.Diagnostic == Diagnostic.Reject)
                throw new NotSupportedException($"Metal image atomics require an R32 integer descriptor format, got {format}.");
            return result.Format;
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    // Validate the descriptor numbers after the type and resource adapters.
    pinned(
        &shader.join("TextureFormat.cs"),
        "5aea33b43df63abf63c2dc1a992b89e2f05a5e935f1a7cedddaa0647356f2cac",
    )?;
    let path = shader.join("StructuredIr/ShaderProperties.cs");
    let source = pinned(
        &path,
        "e7975f7618e33f0e137d60943161ec4c0c85034d324789b780dea51247e190b8",
    )?;
    let (prefix, _) = source
        .split_once("        public static TextureFormat GetTextureFormat(")
        .context("Missing structured IR texture format lookup")?;
    fs::write(
        path,
        format!("using System.Runtime.InteropServices;\n{prefix}{BRIDGE}"),
    )?;
    Ok(())
}
