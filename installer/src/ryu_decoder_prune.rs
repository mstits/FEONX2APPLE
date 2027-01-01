// SPDX-License-Identifier: MIT
//! Remove unreferenced internal Maxwell decoder types from the installed
//! shader project once every instruction adapter has finished. Keep complete
//! declarations, including attributes, numeric assignments and all members.

use crate::pinned;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{collections::HashSet, fs, path::Path};

const SOURCE: &str = "9de7e242e729b2f518edfb860a07ef772522bd59fcc96385515c3f8aaedc0d9a";
const PREFIX: &str = "using System;\n\nnamespace Ryujinx.Graphics.Shader.Decoders\n{\n";

fn declaration(block: &str) -> Result<(&str, &str)> {
    let plain = block.strip_prefix("    [Flags]\n").unwrap_or(block);
    let head = plain
        .split_once("\n    {\n")
        .context("Missing decoder declaration")?
        .0;
    let name = head
        .strip_prefix("    enum ")
        .or_else(|| head.strip_prefix("    readonly struct "))
        .context("Unknown decoder declaration")?;
    ensure!(
        block.ends_with("\n    }") && !name.is_empty(),
        "Incomplete decoder type {name}"
    );
    Ok((name, block))
}

struct Uses<'a> {
    candidates: HashSet<&'a str>,
    live: HashSet<&'a str>,
    escaped: Regex,
}

impl<'a> Uses<'a> {
    fn new(types: &[(&'a str, &str)]) -> Result<Self> {
        Ok(Self {
            candidates: types.iter().map(|&(name, _)| name).collect(),
            live: HashSet::new(),
            // C# identifiers may contain Unicode escapes or ignored formatting
            // marks. Keep all declarations if literal tokens cannot suffice.
            escaped: Regex::new(r"\\[uU]|\p{Cf}")?,
        })
    }

    fn include(&mut self, text: &str) {
        if self.escaped.is_match(text) {
            self.live.extend(&self.candidates);
            return;
        }
        // Also keep incidental mentions in comments, strings, names after @,
        // and conditional compilation branches even when currently inactive.
        for token in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            if let Some(name) = self.candidates.get(token) {
                self.live.insert(name);
            }
        }
    }

    fn scan(&mut self, shader: &Path, excluded: &Path) -> Result<()> {
        let mut dirs = vec![shader.to_owned()];
        while let Some(dir) = dirs.pop() {
            for item in fs::read_dir(dir)? {
                let item = item?;
                let kind = item.file_type()?;
                let path = item.path();
                ensure!(
                    !kind.is_symlink(),
                    "Unexpected shader link at {}",
                    path.display()
                );
                if kind.is_dir() {
                    dirs.push(path);
                } else if path != excluded
                    && path
                        .extension()
                        .is_some_and(|x| x.eq_ignore_ascii_case("cs"))
                {
                    ensure!(
                        kind.is_file(),
                        "Unexpected shader source at {}",
                        path.display()
                    );
                    self.include(&fs::read_to_string(path)?);
                }
            }
        }
        Ok(())
    }

    fn render(mut self, types: &[(&str, &str)]) -> String {
        // InstConditional needs Ccc even if no other user mentions it.
        loop {
            let before = self.live.len();
            for &(name, body) in types {
                if self.live.contains(name) {
                    self.include(body);
                }
            }
            if before == self.live.len() {
                break;
            }
        }
        let kept = types
            .iter()
            .filter_map(|&(name, body)| self.live.contains(name).then_some(body))
            .collect::<Vec<_>>()
            .join("\n\n");
        format!("{PREFIX}{kept}\n}}\n")
    }
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let path = shader.join("Decoders/InstDecoders.cs");
    let text = pinned(&path, SOURCE)?;
    let types = text
        .strip_prefix(PREFIX)
        .and_then(|t| t.strip_suffix("\n}\n"))
        .context("Unexpected Maxwell decoder namespace")?
        .split("\n\n")
        .map(declaration)
        .collect::<Result<Vec<_>>>()?;
    let mut uses = Uses::new(&types)?;
    ensure!(
        types.len() == 79 && uses.candidates.len() == types.len(),
        "Unexpected decoder inventory"
    );
    for name in [
        "Decoders/Decoder.cs",
        "Translation/Translator.cs",
        "Instructions/InstEmitAmpere.cs",
    ] {
        ensure!(
            shader.join(name).is_file(),
            "Missing decoder consumer {name}"
        );
    }
    uses.scan(&shader, &path)?;
    ensure!(!uses.live.is_empty(), "Missing Maxwell decoder references");
    fs::write(path, uses.render(&types))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_attributes_and_dependency_closure() -> Result<()> {
        let types = [
            declaration("    enum Ccc\n    {\n        T = 15,\n    }")?,
            declaration(
                "    readonly struct InstConditional\n    {\n        public Ccc Condition;\n    }",
            )?,
            declaration("    [Flags]\n    enum VectorSelect\n    {\n        All = 7,\n    }")?,
            declaration("    enum Lod\n    {\n        Zero = 0,\n    }")?,
        ];
        let mut refs = Uses::new(&types)?;
        refs.include("var input = new @InstConditional(); // VectorSelect Lod2 _Lod");
        let result = refs.render(&types);
        assert_eq!(
            result,
            format!(
                "{PREFIX}{}\n\n{}\n\n{}\n}}\n",
                types[0].1, types[1].1, types[2].1
            )
        );
        Ok(())
    }

    #[test]
    fn scan_nested_consumers_but_skip_the_declarations() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let declarations = root.join("InstDecoders.cs");
        fs::write(&declarations, "Unused InstConditional")?;
        fs::create_dir(root.join("Instructions"))?;
        fs::write(root.join("Instructions/Image.cs"), "SuDim a; SuatomOp b;")?;
        fs::write(root.join("More.CS"), "#if OTHER\nTexQuery c;\n#endif")?;
        let names =
            ["Unused", "InstConditional", "SuDim", "SuatomOp", "TexQuery"].map(|name| (name, ""));
        let mut refs = Uses::new(&names)?;
        refs.scan(root, &declarations)?;
        assert_eq!(refs.live, HashSet::from(["SuDim", "SuatomOp", "TexQuery"]));
        Ok(())
    }

    #[test]
    fn hidden_identifier_spelling_disables_pruning() -> Result<()> {
        for text in [r"Tex\u0051uery", r"Tex\U00000051uery", "Tex\u{200d}Query"] {
            let mut refs = Uses::new(&[("TexQuery", ""), ("SuDim", "")])?;
            refs.include(text);
            assert_eq!(refs.live, refs.candidates);
        }
        Ok(())
    }
}
