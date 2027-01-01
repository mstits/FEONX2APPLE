// SPDX-License-Identifier: MIT
//! Specialize the pinned SPIR-V declarations for the private shader translator
//! after its grammar and all managed consumers have been adapted. Keep the
//! original Khronos notice, constants, declaration order and explicit values.
use crate::{pinned, ryu_spv_grammar::identifiers};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

const FILE: &str = "dm/third_party/ryujinx/src/Spv.Generator/spirv.cs";
const PIN: &str = "ec579210692eca52a153e9510b715bdb46262baf607cba1dc90fe5168c96150a";

// Integer casts at the native boundary don't leave a member name in C#.
// Include these even if the only visible use is a type in a signature.
// In particular, Instruction.ToString() prints the symbolic opcode.
fn numeric_root(kind: &str, value: u32) -> bool {
    match kind {
        // translator/src/spirv_types.rs
        "ExecutionModel" => value <= 5,
        "Dim" => matches!(value, 0..=3 | 5),
        "ImageFormat" => value <= 39,
        "BuiltIn" => {
            matches!(value, 0..=28 | 41..=43 | 4416..=4420 | 4424..=4426 | 5253 | 5286..=5287)
        }
        // spv_declarations.rs and spv_resources.rs
        "Decoration" => matches!(value, 2 | 3 | 6 | 11 | 13..=15 | 18 | 30..=32 | 5250),
        // spv_modes.rs and spv_ops.rs
        "AddressingModel" => matches!(value, 0 | 5348),
        "ExecutionMode" => matches!(value, 0..=5 | 7..=9 | 11 | 12 | 17 | 19..=29 | 5366),
        "Capability" => {
            matches!(value, 1..=3 | 9..=11 | 25 | 35 | 46 | 47 | 50 | 53 | 62 | 64 | 65 | 68
            | 4427 | 5251 | 5254 | 5255 | 5284 | 5347 | 5378)
        }
        // Rust dispatch, compound operations and code generation plans.
        "ImageOperandsMask" => matches!(value, 0 | 1 | 2 | 4 | 8 | 16 | 32 | 64),
        "Op" => {
            matches!(value, 0 | 12 | 56 | 60..=62 | 65 | 77 | 80 | 87..=90 | 95..=97 | 103..=107 | 109..=113 | 115 | 120 | 124 | 126..=133 | 135 | 136 | 141
            | 151 | 152 | 155 | 156 | 165..=180 | 182 | 184 | 186 | 188 | 190 | 194..=205 | 207 | 208
            | 218 | 219 | 224 | 225 | 229 | 232..=234 | 236..=242 | 245 | 249 | 250 | 252..=254 | 334..=336 | 339 | 345..=348
            | 365 | 366 | 4474 | 4476 | 4477 | 4479 | 5364 | 5365 | 6018..=6020 | 6022..=6025 | 6031 | 6032)
        }
        // The independent native/checks/spirv.sh fixture also uses GLSL450,
        // Private, MaskNone and ArrayStride (Decoration 6 above).
        "MemoryModel" => value == 1,
        "StorageClass" => value == 6,
        "FunctionControlMask" => value == 0,
        _ => false,
    }
}

fn identifier(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && word.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

// Return source spans, not regenerated declarations. Resolve aliases within
// each enum so either direction of a synonym (including equal literals) keeps
// every spelling, even if only one spelling occurs in the managed sources.
fn members<'a>(kind: &str, body: &'a str, names: &HashSet<String>) -> Result<Vec<&'a str>> {
    let mut assigned = HashMap::new();
    let mut lines = Vec::new();
    let mut live = HashSet::new();
    let referenced = names.contains(kind);
    for line in body.split_inclusive('\n') {
        let code = line.split_once("//").map_or(line, |(code, _)| code);
        let (name, rhs) = code
            .trim()
            .strip_suffix(',')
            .and_then(|s| s.split_once(" = "))
            .context("Expected explicit SPIR-V enumerant")?;
        ensure!(identifier(name), "Invalid SPIR-V member {kind}.{name}");
        let value = if let Some(hex) = rhs.strip_prefix("0x") {
            u32::from_str_radix(hex, 16)?
        } else if identifier(rhs) {
            *assigned
                .get(rhs)
                .with_context(|| format!("Unknown SPIR-V alias {kind}.{rhs}"))?
        } else {
            rhs.parse::<u32>()?
        };
        ensure!(
            assigned.insert(name, value).is_none(),
            "Duplicate SPIR-V member {kind}.{name}"
        );
        if numeric_root(kind, value) || (referenced && names.contains(name)) {
            live.insert(value);
        }
        lines.push((line, value));
    }
    ensure!(!lines.is_empty(), "Empty SPIR-V enum {kind}");
    // A type-only use with no identifiable value is ambiguous. Keep the
    // complete declaration in that case. Also preserve default(T) names.
    let all = referenced && live.is_empty();
    if referenced {
        live.insert(0);
    }
    Ok(lines
        .into_iter()
        .filter_map(|(line, value)| (all || live.contains(&value)).then_some(line))
        .collect())
}

fn select(source: &str, names: &HashSet<String>) -> Result<String> {
    const ENUM: &str = "        public enum ";
    const OPEN: &str = "        {\n";
    const CLOSE: &str = "        }\n";
    let start = source.find(ENUM).context("Missing SPIR-V declarations")?;
    let end = source
        .strip_suffix("    }\n}\n")
        .context("Incomplete SPIR-V specification")?
        .len();
    let mut result = source[..start].to_owned();
    let mut kinds = HashSet::new();
    let mut count = 0;
    for block in source[start..end].split_inclusive(CLOSE) {
        let block = block.strip_prefix('\n').unwrap_or(block);
        let (declaration, rest) = block
            .split_once(OPEN)
            .context("Malformed SPIR-V declaration")?;
        let kind = declaration
            .strip_prefix(ENUM)
            .and_then(|s| s.strip_suffix('\n'))
            .context("Expected public SPIR-V enum")?;
        ensure!(
            identifier(kind) && kinds.insert(kind),
            "Unexpected SPIR-V enum {kind}"
        );
        let body = rest.strip_suffix(CLOSE).context("Incomplete SPIR-V enum")?;
        count += body.lines().count();
        let selected = members(kind, body, names)?;
        if !selected.is_empty() {
            if result.len() > start {
                result.push('\n');
            }
            result.push_str(&block[..declaration.len() + OPEN.len()]);
            result.extend(selected);
            result.push_str(&block[block.len() - CLOSE.len()..]);
        }
    }
    ensure!(
        kinds.len() == 46 && count == 1387,
        "Unexpected SPIR-V enum inventory"
    );
    result.push_str(&source[end..]);
    Ok(result)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join(FILE);
    let source = pinned(&path, PIN)?;
    let names = identifiers(tree, &["spirv.cs"])?;
    for required in ["Specification", "Op", "OpVariable", "OpLabel", "OpConstant"] {
        ensure!(
            names.contains(required),
            "Missing SPIR-V consumer of {required}"
        );
    }
    let selected = select(&source, &names)?;
    fs::write(path, selected)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_sets_follow_values_in_both_directions() -> Result<()> {
        let body = "Default = 0,\nA = 0x01,\nB = A,\nC = B,\nD = 1, // duplicate value\nE = 2,\nF = 3,\nG = 4,\nH = 5,\n";
        for mask in 0u16..256 {
            let mut names = HashSet::from(["Type".to_owned()]);
            for bit in 0..8 {
                if mask & (1 << bit) != 0 {
                    names.insert(char::from(b'A' + bit).to_string());
                }
            }
            let selected = members("Type", body, &names)?;
            let mut expected = Vec::new();
            for (line, bits) in body
                .split_inclusive('\n')
                .zip([255, 15, 15, 15, 15, 16, 32, 64, 128])
            {
                if mask == 0 || mask & bits != 0 {
                    expected.push(line);
                }
            }
            assert_eq!(selected, expected, "mask {mask}");
            assert!(members("Unrelated", body, &names)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn malformed_members_fail_even_if_unused() {
        for body in [
            "",
            "A,",
            "A = 1",
            "A = NotDefined,",
            "A = A,",
            "A = 0,\nA = 1,",
            "A = 1 << 2,",
            "A = 0xQ,",
            "A = 4294967296,",
            "A.B = 1,",
        ] {
            assert!(members("Unused", body, &HashSet::new()).is_err(), "{body}");
        }
    }

    #[test]
    #[ignore = "requires the verified engine checkout"]
    fn every_pinned_member_survives_by_name() -> Result<()> {
        let source = pinned(&Path::new("../engine").join(FILE), PIN)?;
        let (header, _) = source.split_once("        public enum ").unwrap();
        let mut all = HashSet::new();
        let numeric = select(&source, &all)?;
        assert!(numeric.starts_with(header));
        assert!(numeric.ends_with("    }\n}\n"));
        for marker in [
            "BaryCoordKHR = 5286,   // nxnative: SPV_KHR_fragment_shader_barycentric",
            "FragmentBarycentricKHR = 5284,   // nxnative",
            "FragmentBarycentricNV = 5284,",
            "PhysicalStorageBuffer64EXT = PhysicalStorageBuffer64,",
            "OpVectorExtractDynamic = 77,",
            "OpBeginInvocationInterlockEXT = 5364,",
            "OpEndInvocationInterlockEXT = 5365,",
        ] {
            assert!(numeric.contains(marker), "Lost numeric entry {marker}");
        }
        assert!(!numeric.contains("public enum SourceLanguage"));
        let mut count = 0;
        for block in source.split("        public enum ").skip(1) {
            let (kind, entries) = block.split_once("\n        {\n").unwrap();
            let (body, _) = entries.split_once("        }\n").unwrap();
            all.insert(kind.to_owned());
            for row in body.lines() {
                let name = row.split_whitespace().next().unwrap();
                all.insert(name.to_owned());
                let names = HashSet::from([kind.to_owned(), name.to_owned()]);
                let chosen = select(&source, &names)?;
                let (_, rest) = chosen.split_once(&format!("public enum {kind}\n")).unwrap();
                let (kept, _) = rest.split_once("        }\n").unwrap();
                assert!(kept.lines().any(|line| line == row), "{kind}.{name}");
                count += 1;
            }
        }
        assert_eq!(count, 1387);
        assert_eq!(select(&source, &all)?, source);
        Ok(())
    }
}
