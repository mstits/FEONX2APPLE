// SPDX-License-Identifier: MIT
//! Retain only the two inline Metal shader strings from the pinned Vulkan
//! implementation. They remain runtime-compiled with their own math options.
use anyhow::{Context, Result, bail};
use std::{fs, io::Write, path::Path};

fn shader(text: &str, name: &str) -> Result<String> {
    let start = format!("static const char {name}[] =\n");
    let (_, rest) = text
        .split_once(&start)
        .with_context(|| format!("Missing {name} source"))?;
    let mut source = String::new();
    for line in rest.lines().map(str::trim) {
        // These pinned literals use the common subset of C and JSON escapes.
        let literal = line.strip_suffix(';').unwrap_or(line);
        source.push_str(&serde_json::from_str::<String>(literal)?);
        if line.ends_with(';') {
            return Ok(source);
        }
    }
    bail!("Unterminated {name} source")
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/vk/hle_vk.m");
    let text = crate::pinned(
        &path,
        "090eb43be743482734ef0964c9203447a977b367dd227098ac72a960b2026dbd",
    )?;
    // The handlers, registration table and teardown now live in Rust.
    // Isolated comparison fixtures may contain only the main translation unit.
    let mut obsolete = vec![path.clone()];
    for (file, digest) in [
        (
            "hle_vk_teardown.inc",
            "f064627f3d549aaab579a1435953eb98ac64e759f6d1fec38a94cbd3cf78f9f4",
        ),
        (
            "hle_vk_teardown_decl.inc",
            "b6c6030ccf7e8278bc933a463bbd94ce2cf5c5fd92fa7b671f6a60fdc0edf0df",
        ),
    ] {
        let include = path.with_file_name(file);
        if include.try_exists()? {
            crate::pinned(&include, digest)?;
            obsolete.push(include);
        }
    }
    for name in ["transfer_msl", "conv_msl"] {
        let source = shader(&text, name)?;
        fs::File::create_new(path.with_file_name(format!("{name}.metal")))?
            .write_all(source.as_bytes())?;
    }
    for file in obsolete {
        fs::remove_file(file)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_literals_preserve_newlines_and_stop_at_their_terminator() {
        let text = r#"static const char test[] =
        "first\n"
        "last;\n";
        int unrelated;
        "#;
        assert_eq!(shader(text, "test").unwrap(), "first\nlast;\n");
        assert!(shader(text, "other").is_err());
        assert!(shader(text.split_once(";\n").unwrap().0, "test").is_err());
    }
}
