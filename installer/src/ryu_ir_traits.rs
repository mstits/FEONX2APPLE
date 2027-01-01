// SPDX-License-Identifier: MIT
//! Bind the pinned shader enums to the Rust instruction and storage metadata.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const ROOT: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/IntermediateRepresentation";

// The table mirrors translator/src/ir_traits.rs. Class initialization runs
// exactly once, even if multiple shader workers arrive concurrently.
const INSTRUCTIONS: &str = r#"    static class InstructionExtensions
    {
        [System.Runtime.CompilerServices.InlineArray((int)Instruction.Count)]
        struct Opcodes { private byte _first; }
        [System.Runtime.CompilerServices.InlineArray((int)Instruction.Count)]
        struct Lowerings { private StructuredIr.StructuredProgram.Plan _first; }
        const int FlagCount = ((int)Instruction.FP64 >> 16) + 1;
        [System.Runtime.CompilerServices.InlineArray(FlagCount)]
        struct Flags { private byte _first; }
        [System.Runtime.CompilerServices.InlineArray((int)StorageKind.GlobalMemoryVector + 1)]
        struct Storage { private byte _first; }
        struct Tables
        {
            public Lowerings Plans;
            public Opcodes Traits, Single;
            public Flags SingleFlags;
            public Storage Kinds;
        }

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_ir_traits")]
        static extern int Load(out Tables tables, int bytes);
        static readonly Tables Data;

        static InstructionExtensions()
        {
            if (Load(out Data, System.Runtime.CompilerServices.Unsafe.SizeOf<Tables>()) != 0)
                throw new InvalidOperationException("Shader IR metadata size mismatch");
        }

        static int Traits(Instruction op) =>
            unchecked((uint)op) < (uint)Instruction.Count ? Data.Traits[(int)op] : 0;

        public static bool IsAtomic(this Instruction inst) => (Traits(inst & Instruction.Mask) & 1) != 0;
        public static bool IsComparison(this Instruction inst) => (Traits(inst & Instruction.Mask) & 2) != 0;
        public static bool IsTextureQuery(this Instruction inst) => (Traits(inst & Instruction.Mask) & 4) != 0;
        public static bool IsImage(this Instruction inst) => (Traits(inst & Instruction.Mask) & 8) != 0;
        public static bool IsImageStore(this Instruction inst) => (Traits(inst & Instruction.Mask) & 16) != 0;
        public static bool IsControlFlow(this Instruction inst) => (Traits(inst) & 32) != 0;

        internal static StructuredIr.StructuredProgram.Plan Lowering(this Instruction inst) =>
            unchecked((uint)inst) < (uint)Instruction.Count ? Data.Plans[(int)inst] : default;

        public static Instruction SinglePrecision(this Instruction op)
        {
            if (unchecked((uint)op) < (uint)Instruction.Count)
                return (Instruction)Data.Single[(int)op];

            int flags = (int)op >>> 16;
            return flags < FlagCount ? (op & Instruction.Mask) | (Instruction)(Data.SingleFlags[flags] << 16) : op;
        }

        internal static int StorageTraits(StorageKind kind) =>
            unchecked((uint)kind) <= (uint)StorageKind.GlobalMemoryVector ? Data.Kinds[(int)kind] : 0;
    }
}
"#;

const STORAGE: &str = r#"    static class StorageKindExtensions
    {
        public static bool IsInputOrOutput(this StorageKind storageKind) => (InstructionExtensions.StorageTraits(storageKind) & 1) != 0;
        public static bool IsOutput(this StorageKind storageKind) => (InstructionExtensions.StorageTraits(storageKind) & 2) != 0;
        public static bool IsPerPatch(this StorageKind storageKind) => (InstructionExtensions.StorageTraits(storageKind) & 4) != 0;
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join(ROOT);
    let instruction = dir.join("Instruction.cs");
    let storage = dir.join("StorageKind.cs");
    let op = pinned(
        &instruction,
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    let kind = pinned(
        &storage,
        "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
    )?;
    let (op_enum, _) = op
        .split_once("    static class InstructionExtensions")
        .context("Missing instruction extensions")?;
    let (kind_enum, _) = kind
        .split_once("    static class StorageKindExtensions")
        .context("Missing storage kind extensions")?;
    fs::write(instruction, format!("{op_enum}{INSTRUCTIONS}"))?;
    fs::write(storage, format!("{kind_enum}{STORAGE}"))?;
    Ok(())
}
