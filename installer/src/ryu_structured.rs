// SPDX-License-Identifier: MIT
//! Bind structured IR type queries to the precomputed Rust tables.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const ROOT: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader";

// Inline arrays of signed 16-bit values match translator/src/structured.rs.
// Only the class constructor crosses the managed/native boundary.
const INSTRUCTIONS: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.StructuredIr
{
    static class InstructionInfo
    {
        [InlineArray(4)] struct Sources { private short _first; }
        struct Row
        {
            public short Dest;
            public Sources Sources;
            public short Uniform, Count, Unary;
        }

        [InlineArray((int)Instruction.Count)] struct Bank { private Row _first; }
        [InlineArray(5)] struct Banks { private Bank _first; }
        [InlineArray((int)OperandType.Undefined + 1)] struct Operands { private short _first; }
        [InlineArray(33)] struct Vectors { private short _first; }
        struct Tables
        {
            public Banks Instructions;
            public Operands Operands;
            public Vectors Vectors;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_structured")]
        static extern int Load(out Tables tables, int bytes);
        static readonly Tables Data;

        static InstructionInfo()
        {
            if (Load(out Data, Unsafe.SizeOf<Tables>()) != 0)
                throw new InvalidOperationException("Structured IR type table size mismatch");
        }

        static ref readonly Row Lookup(Instruction inst)
        {
            int flags = (int)inst >> 16;
            int bank = flags == 0 ? 0 : 1 + (flags & 3);
            return ref Data.Instructions[bank][(int)(inst & Instruction.Mask)];
        }

        public static AggregateType GetDestVarType(Instruction inst)
        {
            AggregateType type = (AggregateType)Lookup(inst).Dest;
            return type != AggregateType.Void ? type :
                throw new ArgumentException($"Invalid operand for instruction \"{inst}\".");
        }

        public static AggregateType GetSrcVarType(Instruction inst, int index)
        {
            ref readonly Row row = ref Lookup(inst);
            if (row.Uniform != 0) return (AggregateType)row.Uniform;
            if (row.Count < 0) throw new NullReferenceException();
            if ((uint)index >= row.Count) throw new IndexOutOfRangeException();
            return (AggregateType)row.Sources[index];
        }

        public static bool IsUnary(Instruction inst) => Lookup(inst).Unary switch
        {
            -1 => throw new NullReferenceException(),
            0 => false,
            _ => true,
        };

        internal static AggregateType OperandTypeOf(OperandType type) =>
            (uint)type <= (uint)OperandType.Undefined ? (AggregateType)Data.Operands[(int)type] : AggregateType.Invalid;

        internal static AggregateType Vector(int count) => (AggregateType)Data.Vectors[count];
    }
}
"#;

const OPERANDS: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;

namespace Ryujinx.Graphics.Shader.StructuredIr
{
    static class OperandInfo
    {
        public static AggregateType GetVarType(AstOperand operand) =>
            operand.Type == OperandType.LocalVariable ? operand.VarType : GetVarType(operand.Type);

        public static AggregateType GetVarType(OperandType type)
        {
            AggregateType result = InstructionInfo.OperandTypeOf(type);
            return result != AggregateType.Invalid ? result :
                throw new ArgumentException($"Invalid operand type \"{type}\".");
        }
    }
}
"#;

const VECTOR: &str = r#"        public AggregateType GetVectorType(AggregateType scalarType) =>
            scalarType | InstructionInfo.Vector(BitOperations.PopCount((uint)Index));
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join(ROOT);
    for (path, digest) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
        (
            "Translation/AggregateType.cs",
            "0dc4a1eca954c38efdd8c43f2db606803aa283af043f852f4c6251e047406eb7",
        ),
        (
            "StructuredIr/AstOperand.cs",
            "c134ff7566983a5ab8d66dad7f67f3c31a0875c169ba397ea1da4d97261b71fd",
        ),
        (
            "StructuredIr/InstructionInfo.cs",
            "a20ea1cb54093a1c7b9dff59ede9a6f8122d8d5b563ffe0cc4f1bcfcf01d3ab0",
        ),
        (
            "StructuredIr/OperandInfo.cs",
            "97900a93d45fb12db773b63f6279eb7a4ceaae1a9e6e90fdc4fb8d2639cc0c6a",
        ),
    ] {
        pinned(&shader.join(path), digest)?;
    }
    let dir = shader.join("StructuredIr");
    let operation = dir.join("AstOperation.cs");
    let source = pinned(
        &operation,
        "58630ed338ae2df8de55289d24e8469b5794d6088399d427d629446f82438f27",
    )?;
    let (prefix, _) = source
        .split_once("        public AggregateType GetVectorType(")
        .context("Missing structured IR vector type method")?;
    fs::write(operation, format!("{prefix}{VECTOR}"))?;
    fs::write(dir.join("InstructionInfo.cs"), INSTRUCTIONS)?;
    fs::write(dir.join("OperandInfo.cs"), OPERANDS)?;
    Ok(())
}
