// SPDX-License-Identifier: MIT
//! Bind the disposable Ryujinx translator to Rust's SPIR-V type tables.
//! Preserve the exact enum layout and exception behavior of the pinned
//! sources. Compile IR dispatch into direct calls during setup so the AOT
//! image needs neither a delegate per opcode nor a native call per operation.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, fmt::Write, fs, path::Path};

const ROOT: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";
const INSTRUCTIONS: &str = "b616720d6f430417b27f59aa4ad47a7c2e199d03bf2ccf6da608c548c7af671e";
const IR: &str = "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795";

// All records are consecutive 32-bit words, matching translator/src/spirv_types.rs.
const TYPES: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using static Spv.Specification;

namespace Ryujinx.Graphics.Shader.CodeGen.Spirv
{
    static class EnumConversion
    {
        internal readonly record struct Stage(ExecutionModel Model, int Input, int Output);
        internal readonly record struct Image(ImageFormat Format, AggregateType Component);
        internal readonly record struct Io(BuiltIn BuiltIn, AggregateType Type, int Length, int Vertex, int Field);

        const int DimensionsCount = 5, VariablesCount = 51;
        internal const int FormatCount = 40;

        [InlineArray((int)ShaderStage.Count)] struct Stages { private Stage _first; }
        [InlineArray(DimensionsCount)] struct Dimensions { private Dim _first; }
        [InlineArray(FormatCount)] struct Images { private Image _first; }
        [InlineArray(VariablesCount)] struct Variables { private Io _first; }

        struct Tables
        {
            public Stages Stages;
            public Dimensions Dimensions;
            public Images Images;
            public Variables Variables;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_spirv_types")]
        static extern int Load(out Tables tables, int bytes);
        static readonly Tables Data;

        static EnumConversion()
        {
            if (Load(out Data, Unsafe.SizeOf<Tables>()) != 0)
                throw new InvalidOperationException("SPIR-V type table size mismatch");
        }

        public static ExecutionModel Convert(this ShaderStage stage) =>
            stage < ShaderStage.Count ? Data.Stages[(int)stage].Model :
                throw new ArgumentException($"Invalid shader stage \"{stage}\".");

        internal static bool PerVertexArray(ShaderStage stage, bool output) =>
            stage < ShaderStage.Count &&
            (output ? Data.Stages[(int)stage].Output : Data.Stages[(int)stage].Input) != 0;

        internal static Io Variable(IoVariable variable) =>
            Data.Variables[(uint)variable < VariablesCount ? (int)variable : 0];

        internal static Image ImageType(TextureFormat format) =>
            Data.Images[(uint)format < FormatCount ? (int)format : 0];

        internal static Dim Dimension(SamplerType type, bool sampler)
        {
            type &= SamplerType.Mask;
            int index = (int)type - 1;
            if ((uint)index < DimensionsCount) return Data.Dimensions[index];
            string error = $"Invalid sampler type \"{type}\".";
            if (sampler) throw new InvalidOperationException(error);
            throw new ArgumentException(error);
        }
    }
}
"#;

const IO: &str = r#"        public static (BuiltIn, AggregateType) GetSpirvBuiltIn(IoVariable variable)
        {
            var row = EnumConversion.Variable(variable);
            return (row.BuiltIn, row.Type);
        }

        public static int GetSpirvBuiltInArrayLength(IoVariable variable) =>
            EnumConversion.Variable(variable).Length;

        public static bool IsPerVertex(IoVariable variable, ShaderStage stage, bool isOutput) =>
            !isOutput && EnumConversion.Variable(variable).Vertex != 0 &&
            EnumConversion.PerVertexArray(stage, false);

        public static bool IsPerVertexBuiltIn(IoVariable variable) =>
            EnumConversion.Variable(variable).Field >= 0;

        public static bool IsPerVertexArrayBuiltIn(StorageKind storageKind, ShaderStage stage) =>
            EnumConversion.PerVertexArray(stage, storageKind == StorageKind.Output);

        public static int GetPerVertexStructFieldIndex(IoVariable variable)
        {
            int index = EnumConversion.Variable(variable).Field;
            return index >= 0 ? index : throw new ArgumentException($"Invalid built-in variable {variable}.");
        }
    }
}
"#;

fn declarations(source: &str) -> Result<String> {
    let (prefix, rest) = source
        .split_once("                    Dim dim = (sampler.Type & SamplerType.Mask) switch")
        .context("Missing SPIR-V sampler dimension")?;
    let (_, rest) = rest
        .split_once("                    };")
        .context("Missing SPIR-V sampler cases")?;
    let (images, rest) = rest
        .split_once("        private static Dim GetDim(")
        .context("Missing SPIR-V image dimension")?;
    let (_, suffix) = rest
        .split_once("        private static void DeclareInputsAndOutputs")
        .context("Missing SPIR-V I/O declarations")?;
    Ok(format!(
        r#"{prefix}                    Dim dim = EnumConversion.Dimension(sampler.Type, true);{images}        private static Dim GetDim(SamplerType type) => EnumConversion.Dimension(type, false);

        private static ImageFormat GetImageFormat(TextureFormat format) =>
            (uint)format < EnumConversion.FormatCount ? EnumConversion.ImageType(format).Format :
                throw new ArgumentException($"Invalid texture format \"{{format}}\".");

        private static void DeclareInputsAndOutputs{suffix}"#
    ))
}

fn dispatch(source: &str, ir: &str) -> Result<String> {
    let (prefix, rest) = source
        .split_once("        private static readonly Func<CodeGenContext, AstOperation, OperationResult>[] _instTable;")
        .context("Missing SPIR-V instruction table")?;
    let (registrations, suffix) = rest
        .split_once("        private static OperationResult GenerateAbsolute(")
        .context("Missing SPIR-V handlers")?;
    let mut handlers = BTreeMap::new();
    for line in registrations.lines() {
        let Some(row) = line.trim().strip_prefix("Add(Instruction.") else {
            continue;
        };
        let (name, handler) = row
            .strip_suffix(");")
            .and_then(|row| row.split_once(','))
            .context("Invalid SPIR-V instruction registration")?;
        ensure!(
            handlers.insert(name, handler.trim()).is_none(),
            "Duplicate SPIR-V handler for {name}"
        );
    }
    ensure!(handlers.len() == 131, "Unexpected SPIR-V handler count");

    let mut output = prefix.to_string();
    output.push_str(r#"        public static OperationResult Generate(CodeGenContext context, AstOperation operation)
        {
            Instruction opcode = operation.Inst & Instruction.Mask;
            if ((uint)opcode >= (uint)Instruction.Count) throw new IndexOutOfRangeException();
            return opcode switch
            {
"#);
    // Emit in IR order. Operations lowered by earlier passes have no handler.
    let variants = ir
        .split_once("    enum Instruction\n    {")
        .and_then(|(_, rest)| rest.split_once("        Count,"))
        .context("Missing IR instruction enum")?
        .0;
    for line in variants.lines() {
        let name = line.trim().trim_end_matches(',').trim_end_matches(" = 1");
        if let Some(handler) = handlers.remove(name) {
            writeln!(
                output,
                "                Instruction.{name} => {handler}(context, operation),"
            )?;
        }
    }
    ensure!(handlers.is_empty(), "Unrecognized SPIR-V instruction");
    output.push_str(
        r#"                _ => throw new NotImplementedException(operation.Inst.ToString()),
            };
        }

        private static OperationResult GenerateAbsolute("#,
    );
    output.push_str(suffix);
    Ok(output)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join(ROOT);
    let codegen = shader.join("CodeGen/Spirv");
    for (path, digest) in [
        (
            "../Spv.Generator/spirv.cs",
            "ec579210692eca52a153e9510b715bdb46262baf607cba1dc90fe5168c96150a",
        ),
        (
            "ShaderStage.cs",
            "638b5c4b3c28b3ac4268ac4f2fb067d82eef662866b81f56bd83d062363709ed",
        ),
        (
            "SamplerType.cs",
            "37ea0446fac9f1d8bc500f7e06e2b71bbd643969535330e0fb98104d179f962b",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "Translation/AggregateType.cs",
            "0dc4a1eca954c38efdd8c43f2db606803aa283af043f852f4c6251e047406eb7",
        ),
        (
            "CodeGen/Spirv/EnumConversion.cs",
            "ae7cef29d218a116fe335b77e4a6769745fe1c6a75aa1e7903d83c6c2df331bd",
        ),
    ] {
        pinned(&shader.join(path), digest)?;
    }
    let io = codegen.join("IoMap.cs");
    let source = pinned(
        &io,
        "16f7eadc56686600a0b8f9d7eeed397ac3d1524566416b2ca96b7e594b8b79f6",
    )?;
    let (io_prefix, _) = source
        .split_once("        // At least 16 attributes")
        .context("Missing SPIR-V I/O map")?;
    let texture = shader.join("TextureFormat.cs");
    let formats = pinned(
        &texture,
        "be50c441ce53c81bc64008a88bc4d193d6b68fee81ba83ea11dab5a8e1b65218",
    )?;
    let (format_prefix, _) = formats
        .split_once("        public static AggregateType GetComponentType(")
        .context("Missing texture components")?;
    let decl = codegen.join("Declarations.cs");
    let declarations = declarations(&pinned(
        &decl,
        "12e56ec60f53982aa9a97069cf09bc4e924a9da04ddcc35d224a73cddce969ff",
    )?)?;
    let inst = codegen.join("Instructions.cs");
    let instructions = dispatch(
        &pinned(&inst, INSTRUCTIONS)?,
        &pinned(
            &shader.join("IntermediateRepresentation/Instruction.cs"),
            IR,
        )?,
    )?;

    fs::write(codegen.join("EnumConversion.cs"), TYPES)?;
    fs::write(io, format!("{io_prefix}{IO}"))?;
    fs::write(
        texture,
        format!(
            "{format_prefix}        public static AggregateType GetComponentType(this TextureFormat format) =>\n            CodeGen.Spirv.EnumConversion.ImageType(format).Component;\n    }}\n}}\n"
        ),
    )?;
    fs::write(decl, declarations)?;
    crate::ryu_spv_dispatch::apply(&shader, &instructions)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the pinned Ryujinx sources"]
    fn every_spirv_handler() -> Result<()> {
        let shader = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine")
            .join(ROOT);
        let source = pinned(&shader.join("CodeGen/Spirv/Instructions.cs"), INSTRUCTIONS)?;
        let ir = pinned(
            &shader.join("IntermediateRepresentation/Instruction.cs"),
            IR,
        )?;
        let generated = dispatch(&source, &ir)?;
        let calls = generated
            .split_once("return opcode switch")
            .unwrap()
            .1
            .split_once("_ => throw new NotImplementedException")
            .unwrap()
            .0;
        assert!(!generated.contains("_instTable"));
        assert!(generated.contains("operation.Inst & Instruction.Mask"));
        assert!(generated.contains("opcode >= (uint)Instruction.Count"));
        assert_eq!(calls.matches("(context, operation),").count(), 131);
        for line in source.lines().filter(|l| l.contains("Add(Instruction.")) {
            let words: Vec<_> = line.split_whitespace().collect();
            let opcode = words[0].trim_start_matches("Add(").trim_end_matches(',');
            let handler = words[1].trim_end_matches(");");
            let expected = format!("{opcode} => {handler}(context, operation),");
            assert_eq!(calls.matches(&expected).count(), 1, "{opcode}");
        }
        for bad in ["Absolute", "Unknown"] {
            let malformed = source.replacen(
                "Add(Instruction.Add,",
                &format!("Add(Instruction.{bad},"),
                1,
            );
            assert!(dispatch(&malformed, &ir).is_err());
        }
        Ok(())
    }
}
