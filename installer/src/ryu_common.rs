// SPDX-License-Identifier: MIT
//! Keep the Common dependency closure of the pinned SPIR-V tool. This runs
//! on the disposable export after the header and backend adapters. The source
//! digest in translator::apply guards the complete input, including omissions.
use crate::{hash, pinned};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const KEEP: [&str; 4] = [
    "Memory/IArray.cs",
    "Memory/StructArrayHelpers.cs",
    "Pools/ObjectPool.cs",
    "Utilities/BitUtils.cs",
];

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let src = tree.join("dm/third_party/ryujinx/src");
    let shader = src.join("Ryujinx.Graphics.Shader");
    // GLSL declarations dynamically load embedded resources through Common.
    ensure!(
        !shader.join("CodeGen/Glsl/Declarations.cs").try_exists()?,
        "Common requires the SPIR-V backend adapter"
    );
    let header = shader.join("Translation/ShaderHeader.cs");
    let text = pinned(
        &header,
        "6d25a1eef811013d1d11363c183b148fcb9aee39e0eeec8a5008860faa872f2f",
    )?;
    // Header decoding moved to Rust, taking the final bitfield helper use.
    let text = text
        .strip_prefix("using Ryujinx.Common.Utilities;\n")
        .context("Missing old shader header import")?;
    reduce(&src.join("Ryujinx.Common"))?;
    fs::write(header, text)?;
    Ok(())
}

fn omit(source: &mut String, first: &str, next: &str) -> Result<()> {
    let start = source
        .find(first)
        .with_context(|| format!("Missing {first}"))?;
    let len = source[start..]
        .find(next)
        .with_context(|| format!("Missing {next}"))?;
    source.replace_range(start..start + len, "");
    Ok(())
}

fn reduce(common: &Path) -> Result<()> {
    let project = common.join("Ryujinx.Common.csproj");
    let mut xml = pinned(
        &project,
        "875e6e55f9f4fce53453bced2a6aed54ab8dbd0dc6b499bed94c0720c6b955a1",
    )?;
    // All four packages were exclusive to omitted units. The translator
    // consumes the assembly directly, so no intermediate NuGet pack is needed.
    omit(
        &mut xml,
        "    <GeneratePackageOnBuild>",
        "  </PropertyGroup>",
    )?;
    omit(&mut xml, "\n  <ItemGroup>", "</Project>")?;

    // ResourceManager rounds up local and shared memory sizes in words.
    let bits = common.join("Utilities/BitUtils.cs");
    let mut math = pinned(
        &bits,
        "3f33297b391f95cfba6d3ec848b69f94534848b74f919310181e0a51eb450261",
    )?;
    omit(
        &mut math,
        "        public static T AlignUp",
        "        public static T DivRoundUp",
    )?;
    omit(
        &mut math,
        "\n\n        public static int Pow2RoundDown",
        "\n    }\n}",
    )?;

    // Program and graphics state use Array8/32. SupportBuffer also embeds
    // Array73, whose layout depends recursively on Array64 down to Array1.
    let arrays = common.join("Memory/StructArrayHelpers.cs");
    let mut layouts = pinned(
        &arrays,
        "ee9871e0099b206b7306214402b7241cc61d22632e5709708122f581b2d7074a",
    )?;
    omit(
        &mut layouts,
        "    public struct Array65<",
        "    public struct Array73<",
    )?;
    omit(
        &mut layouts,
        "\n\n    public struct Array96<",
        "\n}\n#pragma",
    )?;

    // Check the exact 145 paths again after the other adapters ran. A file
    // added by a later migration must never be silently discarded here.
    let files = sources(common)?;
    ensure!(
        hash(files.join("\0").as_bytes())
            == "2332adb71639f12fb88b64b0092cf7bd959b05d27d33248aa6d9d692af16aab6",
        "Unexpected pinned Common inventory"
    );
    fs::write(project, xml)?;
    fs::write(bits, math)?;
    fs::write(arrays, layouts)?;
    for path in files {
        if !KEEP.contains(&path.as_str()) {
            fs::remove_file(common.join(path))?;
        }
    }
    Ok(())
}

fn sources(common: &Path) -> Result<Vec<String>> {
    let mut dirs = vec![common.to_owned()];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            ensure!(!kind.is_symlink(), "Unexpected link at {}", path.display());
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "cs") {
                files.push(
                    path.strip_prefix(common)?
                        .to_str()
                        .context("Invalid Common source path")?
                        .to_owned(),
                );
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_uses_only_the_framework() -> Result<()> {
        let lock: serde_json::Value =
            serde_json::from_str(include_str!("../../translator/packages.lock.json"))?;
        assert_eq!(
            lock["dependencies"]["net10.0"]["ryujinx.common"],
            serde_json::json!({"type": "Project"})
        );
        Ok(())
    }

    #[test]
    fn inventory_rejects_links() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join("Memory"))?;
        fs::write(root.join("Memory/IArray.cs"), [])?;
        fs::write(root.join("LICENSE.txt"), [])?;
        assert_eq!(sources(root)?, ["Memory/IArray.cs"]);
        std::os::unix::fs::symlink("Memory", root.join("link"))?;
        assert!(sources(root).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires the verified engine checkout"]
    fn pinned_common_closure() -> Result<()> {
        let pin = Path::new("../engine/dm/third_party/ryujinx/src/Ryujinx.Common");
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let project = "Ryujinx.Common.csproj";
        for path in sources(pin)? {
            let dest = root.join(&path);
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::copy(pin.join(path), dest)?;
        }
        fs::copy(pin.join(project), root.join(project))?;

        // A different source set of the same size must fail before writes.
        let old = root.join("AsyncWorkQueue.cs");
        let new = root.join("Extra.cs");
        fs::rename(&old, &new)?;
        assert!(reduce(root).is_err());
        assert_eq!(fs::read(root.join(project))?, fs::read(pin.join(project))?);
        fs::rename(new, old)?;
        reduce(root)?;
        assert_eq!(sources(root)?, KEEP);
        for path in ["Memory/IArray.cs", "Pools/ObjectPool.cs"] {
            assert_eq!(fs::read(root.join(path))?, fs::read(pin.join(path))?);
        }
        let xml = fs::read_to_string(root.join(project))?;
        assert!(!xml.contains("PackageReference") && !xml.contains("GeneratePackageOnBuild"));
        let math = fs::read_to_string(root.join("Utilities/BitUtils.cs"))?;
        assert!(math.contains("DivRoundUp<T>"));
        let arrays = "Memory/StructArrayHelpers.cs";
        let original = fs::read_to_string(pin.join(arrays))?;
        let kept = fs::read_to_string(root.join(arrays))?;
        assert_eq!(kept.matches("public struct Array").count(), 65);
        for n in (1..=64).chain([73]) {
            let name = format!("public struct Array{n}<");
            let body = |s: &str| {
                let start = s.find(&name).unwrap();
                let end = s[start..].find("\n    }").unwrap();
                s[start..start + end].to_owned()
            };
            assert_eq!(body(&kept), body(&original));
        }
        Ok(())
    }
}
