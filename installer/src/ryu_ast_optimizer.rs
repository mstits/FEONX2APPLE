// SPDX-License-Identifier: MIT
//! Marshal shared AST nodes and replay Rust edits through the managed setters.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.StructuredIr
{
    static class AstOptimizer
    {
        readonly record struct Row(int Kind, int Value, int Offset, int Count);
        readonly record struct Edit(int Target, int Slot, int Value);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ast_optimizer")]
        static extern int Plan(ref Row rows, int count, ref int edges, int length,
            int debug, int flatten, ref Edit edits, int capacity);

        public static void Optimize(StructuredProgramContext context, bool flattenElseIf = true)
        {
            var function = context.CurrentFunction;
            Dictionary<IAstNode, int> ids = new(ReferenceEqualityComparer.Instance);
            List<IAstNode> nodes = [null];
            List<Row> rows = [default];
            List<int> edges = [];

            int Id(IAstNode node)
            {
                if (node == null) return 0;
                if (ids.TryGetValue(node, out int id)) return id;
                ids.Add(node, id = nodes.Count);
                nodes.Add(node);
                return id;
            }

            Id(function.MainBlock);
            for (int i = 1; i < nodes.Count; i++)
            {
                int start = edges.Count, kind, value = 0;
                switch (nodes[i])
                {
                    case AstBlock block:
                        kind = (int)block.Type;
                        edges.Add(Id(block.Condition));
                        foreach (var child in block) edges.Add(Id(child));
                        break;
                    case AstAssignment assignment:
                        kind = 6;
                        edges.Add(Id(assignment.Destination));
                        edges.Add(Id(assignment.Source));
                        break;
                    case AstOperation operation:
                        kind = 7;
                        value = (int)operation.Inst;
                        for (int j = 0; j < operation.SourcesCount; j++) edges.Add(Id(operation.GetSource(j)));
                        break;
                    case AstOperand operand:
                        kind = 9 + (int)operand.Type;
                        value = operand.AddressTaken ? -1 : operand.Defs.Count;
                        foreach (var use in operand.Uses) edges.Add(Id(use));
                        break;
                    default:
                        kind = 8;
                        break;
                }
                rows.Add(new(kind, value, start, edges.Count - start));
            }

            Edit[] edits = new Edit[checked(edges.Count + 2 * rows.Count)];
            int count = Plan(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(rows)), rows.Count,
                ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(edges)), edges.Count,
                context.DebugMode ? 1 : 0, flattenElseIf ? 1 : 0, ref edits[0], edits.Length);
            if (count == -2) throw new NullReferenceException();
            if (count == -3) throw new IndexOutOfRangeException();
            if ((uint)count > edits.Length) throw new InvalidOperationException("Invalid shader AST");
            foreach (var edit in edits.AsSpan(0, count))
            {
                var node = nodes[edit.Target];
                var value = nodes[edit.Value];
                var parent = node.Parent;
                switch (edit.Slot)
                {
                    case -1:
                        parent.Remove(node);
                        function.Locals.Remove((AstOperand)value);
                        break;
                    case -2:
                        parent.Remove(node);
                        break;
                    case -3:
                        ((AstBlock)node).TurnIntoIf(AstHelper.InverseCond(((AstBlock)value).Condition));
                        break;
                    case -4:
                        var outer = parent.Parent;
                        parent.Remove(node);
                        outer.AddAfter(parent, node);
                        if (value != null)
                        {
                            parent.Remove(value);
                            outer.AddAfter(node, value);
                        }
                        outer.Remove(parent);
                        ((AstBlock)node).TurnIntoElseIf();
                        break;
                    default:
                        if (node is AstOperation op) op.SetSource(edit.Slot, value);
                        else if (node is AstBlock block) block.Condition = value;
                        else ((AstAssignment)node).Source = value;
                        break;
                }
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let root = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (path, hash) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
        (
            "StructuredIr/AstBlockType.cs",
            "52bcd07c80afe49fdc9e4ab08ae09fe66f9bbd982647c74daad8675f7fdc8ffc",
        ),
        (
            "StructuredIr/AstHelper.cs",
            "1304daedadbfef0e6433070fae0838564bb6bb13df6b3779080ae4922f5fca37",
        ),
        (
            "StructuredIr/AstBlock.cs",
            "5c96f4a40f6825c39557838a82e2e78fe0a2d49362ced5ffc5a0ea941c943c72",
        ),
        (
            "StructuredIr/AstAssignment.cs",
            "7a6505fe566fa653d1215ee4c18ac4870ac5e2e7ed72c01b7018abd73a786318",
        ),
        (
            "StructuredIr/AstOptimizer.cs",
            "ea536a37b66d8f4d8e28ff4858f3877ef31ccbbe8fb55e35246e5e0bdbc73b4c",
        ),
    ] {
        crate::pinned(&root.join(path), hash)?;
    }
    fs::write(root.join("StructuredIr/AstOptimizer.cs"), BRIDGE)?;
    Ok(())
}
