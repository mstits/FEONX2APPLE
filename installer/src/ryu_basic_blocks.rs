// SPDX-License-Identifier: MIT
//! Build the initial shader graph in Rust. Marshal one row per operation,
//! reuse those rows for compacted block ranges, and retain object identity.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        private struct Row
        {
            internal int Start, End, Next, Branch;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_basic_blocks")]
        private static extern int Build(ref Row first, int count, int labels);

        public static ControlFlowGraph Create(Operation[] operations)
        {
            int n = operations.Length;
            Span<Row> rows = n <= 128 ? stackalloc Row[n] : new Row[n];
            Dictionary<Operand, int> labels = null;
            for (int i = 0; i < n; i++)
            {
                Operation op = operations[i];
                int id = -1;
                if (op.Inst is Instruction.MarkLabel or Instruction.Branch or
                    Instruction.BranchIfTrue or Instruction.BranchIfFalse)
                {
                    labels ??= new();
                    if (!labels.TryGetValue(op.Dest, out id))
                        labels.Add(op.Dest, id = labels.Count);
                }
                rows[i] = new Row { Start = (int)op.Inst, End = id };
            }
            int count = Build(ref MemoryMarshal.GetReference(rows), n, labels?.Count ?? 0);
            if ((uint)count > (uint)n)
                throw new InvalidOperationException("Invalid shader block layout");
            BasicBlock[] blocks = new BasicBlock[count];
            for (int i = 0; i < count; i++) blocks[i] = new BasicBlock(i);
            Dictionary<int, BasicBlock> unresolved = null;
            for (int i = 0; i < count; i++)
            {
                ref var row = ref rows[i];
                var block = blocks[i];
                for (int j = row.Start; j < row.End; j++)
                    block.Operations.AddLast(operations[j]);
                // Add the branch before fallthrough, including coincident
                // edges, to preserve the order of the predecessor lists.
                if (row.Branch >= 0) block.Branch = blocks[row.Branch];
                else if (row.Branch < -1)
                {
                    unresolved ??= new();
                    if (!unresolved.TryGetValue(row.Branch, out var placeholder))
                        unresolved.Add(row.Branch, placeholder = new BasicBlock());
                    block.Branch = placeholder;
                }
                if (row.Next >= 0) block.Next = blocks[row.Next];
            }
            return new ControlFlowGraph(blocks);
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let root = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    pinned(
        &root.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    let path = root.join("Translation/ControlFlowGraph.cs");
    let source = pinned(
        &path,
        "198a184b0bedb39425ca1bad0334fc91c5898bd23c0e0174b5dd1b51b1358b10",
    )?;
    let (prefix, _) = source
        .split_once("        public static ControlFlowGraph Create(")
        .context("Missing shader block builder")?;
    fs::write(
        path,
        format!("using System;\nusing System.Runtime.InteropServices;\n{prefix}{BRIDGE}"),
    )?;
    Ok(())
}
