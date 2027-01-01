// SPDX-License-Identifier: MIT
//! Finish the transition to translator/src/spirv.rs after ryu_spirv installs
//! Module.Batch. Only numeric literals still need a width on the managed side.
//! The operand tags remain part of the deterministic interning hashes.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

fn edit(src: &mut String, from: &str, to: &str, replacement: &str) -> Result<()> {
    let start = src
        .find(from)
        .with_context(|| format!("Missing SPIR-V operand hook {from}"))?;
    let end = src[start..]
        .find(to)
        .with_context(|| format!("Missing SPIR-V operand boundary {to}"))?;
    src.replace_range(start..start + end, replacement);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Spv.Generator");
    // Verify all inputs before writing anything. Instruction and LiteralInteger
    // already expose the result IDs, argument spans and bits to Module.Batch.
    let mut instruction = pinned(
        &dir.join("Instruction.cs"),
        "d32fccaa3c6823c3e03403c4eaa593a5d06e9e8709788e00062cb8f011f62e32",
    )?;
    let mut integer = pinned(
        &dir.join("LiteralInteger.cs"),
        "074544e5766b3554d98d791d87d7445b375f63857b99ba446eabc6c99739d09b",
    )?;
    let mut string = pinned(
        &dir.join("LiteralString.cs"),
        "a1bdf42ab790783a2b860fd86f62c11748a5175bb5535b08b4ef965d998b94d4",
    )?;
    let mut operand = pinned(
        &dir.join("IOperand.cs"),
        "1b3435e53b286cad99325a1417fd5668eac604a0ae856132f9008a2e459dd504",
    )?;

    edit(&mut operand, "\n        ushort WordCount", "    }", "")?;
    edit(
        &mut instruction,
        "        public ushort GetTotalWordCount()",
        "        public void AddOperand(IOperand value)",
        "",
    )?;
    edit(
        &mut instruction,
        "        public void WriteOperand(",
        "        internal uint BoundId()",
        "\n",
    )?;
    edit(
        &mut integer,
        "        public void WriteOperand(",
        "        public override bool Equals(",
        "",
    )?;
    edit(
        &mut string,
        "        public ushort WordCount",
        "        public override bool Equals(",
        "",
    )?;
    string = string.replace("using System.Text;\n", "");
    for literal in [&mut integer, &mut string] {
        *literal = literal.replace("return Type == cmpObj.Type && ", "return ");
    }

    // C# 14 converts both read-only spans to ReadOnlySpan<IOperand> without
    // copying. Keep the scalar overloads, including literal conversions.
    for ty in ["LiteralInteger", "Instruction"] {
        edit(
            &mut instruction,
            &format!("        public void AddOperand(ReadOnlySpan<{ty}> value)"),
            &format!("        public void AddOperand({ty} value)"),
            "",
        )?;
    }
    // Retain the generator's distinction between operand and result-type
    // equality. Only EqualsResultType compares the result type's opcode.
    edit(
        &mut instruction,
        "            bool result = Type == cmpObj.Type",
        "        public bool EqualsResultType(",
        r#"            return Id == cmpObj.Id &&
                   object.Equals(_resultType, cmpObj._resultType) &&
                   EqualsContent(cmpObj);
        }

        public bool EqualsContent(Instruction cmpObj)
        {
            return Arguments.SequenceEqual(cmpObj.Arguments);
        }

"#,
    )?;
    for (name, src) in [
        ("IOperand.cs", operand),
        ("Instruction.cs", instruction),
        ("LiteralInteger.cs", integer),
        ("LiteralString.cs", string),
    ] {
        fs::write(dir.join(name), src.replace("using System.IO;\n", ""))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the pinned Ryujinx generator"]
    fn writers_retired_only_after_batch_installation() -> Result<()> {
        let generator = "dm/third_party/ryujinx/src/Spv.Generator";
        let pin = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine")
            .join(generator);
        let stage = tempfile::tempdir()?;
        let dir = stage.path().join(generator);
        fs::create_dir_all(&dir)?;
        let files = [
            "Instruction.cs",
            "LiteralInteger.cs",
            "LiteralString.cs",
            "IOperand.cs",
        ];
        for name in files.into_iter().chain(["Module.cs"]) {
            fs::copy(pin.join(name), dir.join(name))?;
        }
        assert!(apply(stage.path()).is_err());
        crate::ryu_spirv::apply(stage.path())?;

        // Drift in even the last input must be detected before changing
        // any of the earlier files.
        let last = dir.join("IOperand.cs");
        let original = fs::read(&last)?;
        fs::write(&last, b"changed")?;
        assert!(apply(stage.path()).is_err());
        fs::write(last, original)?;
        apply(stage.path())?;

        for name in files {
            let source = fs::read_to_string(dir.join(name))?;
            assert!(!source.contains("BinaryWriter") && !source.contains("WriteOperand"));
            assert_eq!(source.contains("WordCount"), name == "LiteralInteger.cs");
        }
        let instruction = fs::read_to_string(dir.join("Instruction.cs"))?;
        assert!(instruction.contains("internal uint BoundId()"));
        assert!(instruction.contains("public void AddOperand(ReadOnlySpan<IOperand> value)"));
        assert!(instruction.contains("internal Span<IOperand> Arguments"));
        assert!(fs::read_to_string(dir.join("LiteralInteger.cs"))?.contains("internal ulong Bits"));
        Ok(())
    }
}
