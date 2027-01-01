// SPDX-License-Identifier: MIT
//! The Mac CLI always requests Vulkan SPIR-V. GLSL text conversion uses the
//! independent SPIRV-Cross executable, never the Ryujinx GLSL generator.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const IMPORT: &str = "using Ryujinx.Graphics.Shader.CodeGen.Glsl;\n";
const ARM: &str = "                TargetLanguage.Glsl => new ShaderProgram(info, TargetLanguage.Glsl, GlslGenerator.Generate(sInfo, parameters)),\n";

fn specialize(context: &str) -> Result<String> {
    ensure!(
        context.matches(IMPORT).count() == 1
            && context.matches(ARM).count() == 1
            && context.contains("TargetLanguage.Spirv => new ShaderProgram(info, TargetLanguage.Spirv, SpirvGenerator.Generate(sInfo, parameters)),"),
        "Unexpected translator backends"
    );
    let source = context.replace(IMPORT, "").replace(ARM, "");
    ensure!(
        !source.contains("GlslGenerator") && !source.contains("TargetLanguage.Glsl"),
        "Unexpected GLSL dependency"
    );
    Ok(source)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    // The complete original translator source tree has been verified by
    // source_id. Check the actual CLI again after applying Rust adapters.
    let dm = tree.join("dm");
    let cli = pinned(
        &dm.join("gfx/tools/dmsh_xlate/Program.cs"),
        "63e4f3517548532a3fb8ccbbb602a214269ceb5149d3ea1b4c45b22bbf9ad8bc",
    )?;
    ensure!(
        cli.matches("new TranslationOptions(").count() == 3
            && cli
                .matches("new TranslationOptions(TargetLanguage.Spirv, TargetApi.Vulkan,")
                .count()
                == 3,
        "Mac translator requires another backend"
    );
    let root = dm.join("third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let proj = root.join("Ryujinx.Graphics.Shader.csproj");
    let project = pinned(
        &proj,
        "fe7c06634ff782ad3f4721e0f9cbf737244446f4c9455bc9489fa5a26e3ce012",
    )?;
    let (dependencies, resources) = project
        .rsplit_once("  <ItemGroup>")
        .context("Missing GLSL resource group")?;
    ensure!(
        resources
            .matches(r#"<EmbeddedResource Include="CodeGen\Glsl\"#)
            .count()
            == 3,
        "Unexpected GLSL resources"
    );
    let path = root.join("Translation/TranslatorContext.cs");
    let context = specialize(&fs::read_to_string(&path)?)?;
    fs::write(path, context)?;
    fs::write(proj, format!("{dependencies}</Project>\n"))?;
    // Only the verified private export is changed. Keep Spv.Generator's
    // GLSL.std.450 extended instruction definitions for SPIR-V math.
    fs::remove_dir_all(root.join("CodeGen/Glsl"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_spirv_and_rejects_other_glsl_consumers() -> Result<()> {
        let spv = "TargetLanguage.Spirv => new ShaderProgram(info, TargetLanguage.Spirv, SpirvGenerator.Generate(sInfo, parameters)),";
        let both = format!("{IMPORT}{ARM}{spv}");
        assert_eq!(specialize(&both)?, spv);
        assert!(specialize(&format!("{both}{ARM}")).is_err());
        assert!(specialize(&format!("{both} GlslGenerator.NewEntry()")).is_err());
        assert!(specialize(&both.replace(spv, "")).is_err());
        Ok(())
    }
}
