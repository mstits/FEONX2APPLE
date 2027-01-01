// SPDX-License-Identifier: MIT
//! Send one structured function to Rust and replay its goto elimination plan.
//! Use the original setters and constructors to retain use/definition tracking.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.StructuredIr
{
    static class GotoElimination
    {
        readonly record struct Row(int Kind, int Inst, int First, int Next, int Left, int Right);
        readonly record struct Jump(int Branch, int Label, int Condition, int IsLoop);
        readonly record struct Edit(int Kind, int A, int B, int C);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_goto")]
        static extern int Plan(ref Row rows, int count, ref Jump jumps, int length, ref Edit edits, int capacity);

        public static void Eliminate(GotoStatement[] gotos, Func<AggregateType, AstOperand> newTemp)
        {
            if (gotos.Length == 0) return;
            var root = gotos[0].Goto.Parent;
            while (root.Parent != null) root = root.Parent;

            Dictionary<IAstNode, int> ids = new(ReferenceEqualityComparer.Instance);
            List<IAstNode> nodes = [null];
            List<Row> rows = [default];
            int Id(IAstNode node)
            {
                if (node == null) return 0;
                if (ids.TryGetValue(node, out int id)) return id;
                ids.Add(node, id = nodes.Count);
                nodes.Add(node);
                return id;
            }

            Id(root);
            Jump[] jumps = new Jump[gotos.Length];
            for (int i = 0; i < jumps.Length; i++)
            {
                var stmt = gotos[i];
                jumps[i] = new(Id(stmt.Goto), Id(stmt.Label), Id(stmt.Condition), stmt.IsLoop ? 1 : 0);
            }

            // Only unary and binary condition links are observable by this pass.
            for (int i = 1; i < nodes.Count; i++)
            {
                var node = nodes[i];
                int next = Id(node.LLNode?.Next?.Value);
                rows.Add(node switch
                {
                    AstBlock b => new((int)b.Type, 0, Id(b.First), next, Id(b.Condition), 0),
                    AstOperation op => new(op.SourcesCount == 2 ? 7 : 6, (int)op.Inst, 0, next,
                        op.SourcesCount > 0 ? Id(op.GetSource(0)) : 0,
                        op.SourcesCount == 2 ? Id(op.GetSource(1)) : 0),
                    AstOperand { Type: OperandType.Constant } => new(8, 0, 0, next, 0, 0),
                    AstAssignment => new(9, 0, 0, next, 0, 0),
                    _ => new(10, 0, 0, next, 0, 0),
                });
            }

            // Deeply nested crossings may need a larger buffer. The first call
            // returns its exact size without changing the managed graph.
            Edit[] edits = new Edit[checked(16 * jumps.Length + 16)];
            int Run() => Plan(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(rows)), rows.Count,
                              ref jumps[0], jumps.Length, ref edits[0], edits.Length);
            int count = Run();
            if (count > edits.Length)
            {
                edits = new Edit[count];
                count = Run();
            }
            if (count == -2) throw new InvalidOperationException("Found an else without a matching if.");
            if ((uint)count > edits.Length) throw new InvalidOperationException("Invalid shader goto graph");

            foreach (var (kind, a, b, c) in edits.AsSpan(0, count))
            {
                switch (kind)
                {
                    case >= 0 and <= 5: nodes.Add(new AstBlock((AstBlockType)kind, nodes[a])); break;
                    case 6: nodes.Add(new AstOperation((Instruction)a)); break;
                    case 7: nodes.Add(AstHelper.InverseCond(nodes[a])); break;
                    case 8: nodes.Add(new AstOperation((Instruction)a, nodes[b], nodes[c])); break;
                    case 9: nodes.Add(newTemp(AggregateType.Bool)); break;
                    case 10: nodes.Add(AstHelper.Assign(nodes[a], nodes[b])); break;
                    case 11: ((AstBlock)nodes[a]).Condition = nodes[b]; break;
                    case 12:
                        var node = nodes[a];
                        node.Parent?.Remove(node);
                        var parent = (AstBlock)nodes[b];
                        if (c == 0) parent.Add(node);
                        else parent.AddBefore(nodes[c], node);
                        break;
                    case 13:
                        var target = (AstBlock)nodes[a];
                        for (var child = nodes[b]; child != nodes[c];)
                        {
                            var next = AstHelper.Next(child);
                            child.Parent.Remove(child);
                            target.Add(child);
                            child = next;
                        }
                        break;
                    case 14: nodes[a].Parent.Remove(nodes[a]); break;
                    case 15: gotos[a].IsLoop = b != 0; break;
                    default: throw new InvalidOperationException("Unknown shader goto edit");
                }
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, hash) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
        (
            "StructuredIr/AstBlock.cs",
            "5c96f4a40f6825c39557838a82e2e78fe0a2d49362ced5ffc5a0ea941c943c72",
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
            "StructuredIr/GotoStatement.cs",
            "80e6dc91dc9f08bd7dccc5be4302ee2f2fd454da517d018d9ae997a35b09de9c",
        ),
        (
            "StructuredIr/GotoElimination.cs",
            "991c801c9552e24f1ffd926e86cfb3bb8fbb0a8c948e257f315aaab81089dc89",
        ),
    ] {
        crate::pinned(&shader.join(file), hash)?;
    }
    fs::write(shader.join("StructuredIr/GotoElimination.cs"), BRIDGE)?;
    Ok(())
}
