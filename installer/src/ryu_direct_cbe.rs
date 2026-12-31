// SPDX-License-Identifier: MIT
// Adapted from Ryujinx Team and Contributors and nxnative contributors.
//! Project live SSA definitions into a compact graph. Only Ryujinx owns
//! the managed linked lists, diagnostics and attribute-store construction.
use anyhow::Result;
use std::{fs, path::Path};

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, digest) in [
        (
            "Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
    ] {
        crate::pinned(
            &shader.join("IntermediateRepresentation").join(name),
            digest,
        )?;
    }
    let path = shader.join("Translation/Optimizations/DirectCbeWrites.cs");
    crate::pinned(
        &path,
        "34d4f9963fcf977b0916a6b5d25277f2c029b559a427c85f40fc1c9da9f0bd8a",
    )?;
    fs::write(path, BRIDGE)?;
    Ok(())
}

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.Instructions;
using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    static class DirectCbeWrites
    {
        [StructLayout(LayoutKind.Sequential)]
        private struct Row { public int Op, Storage, Start, Count; }
        [StructLayout(LayoutKind.Sequential)]
        private struct Edge { public int Node, Value; }
        [StructLayout(LayoutKind.Sequential)]
        private struct Edit { public int Tag, Value; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_direct_cbe")]
        private static extern int Plan(int header, int limit, ref Row rows, int n,
                                       ref Edge edges, int m, ref Edit edits, int roots);

        private static Edit[] Snapshot(BasicBlock[] blocks, bool header, int limit, out List<LinkedListNode<INode>> roots)
        {
            roots = [];
            List<INode> nodes = [];
            Dictionary<INode, int> ids = [];
            foreach (BasicBlock block in blocks)
            {
                for (var node = block.Operations.First; node != null; node = node.Next)
                {
                    if (node.Value is Operation op &&
                        ((op.Inst == Instruction.Load && op.StorageKind == StorageKind.Input) ||
                         (!header && op.Inst == Instruction.Store)))
                    {
                        roots.Add(node);
                        ids.TryAdd(node.Value, nodes.Count);
                        nodes.Add(node.Value);
                    }
                }
            }
            if (roots.Count == 0) return [];

            // Grow the worklist iteratively. Definitions may include loop phis
            // or retained SSA producers outside the set of live blocks.
            List<Row> rows = new(nodes.Count);
            List<Edge> edges = [];
            for (int i = 0; i < nodes.Count; i++)
            {
                INode node = nodes[i];
                Operation op = node as Operation;
                rows.Add(new Row { Op = node is PhiNode ? -1 : op == null ? 0 : (int)op.Inst,
                    Storage = op == null ? 0 : (int)op.StorageKind, Start = edges.Count, Count = node.SourcesCount });
                for (int j = 0; j < node.SourcesCount; j++)
                {
                    Operand src = node.GetSource(j);
                    int id = src?.Type == OperandType.Constant ? -1 : -2;
                    if (!header && src?.Type == OperandType.LocalVariable && src.AsgOp is INode producer &&
                        !ids.TryGetValue(producer, out id))
                    {
                        ids.Add(producer, id = nodes.Count);
                        nodes.Add(producer);
                    }
                    edges.Add(new Edge { Node = id, Value = src?.Value ?? 0 });
                }
            }
            Edit[] edits = new Edit[roots.Count];
            if (Plan(header ? 1 : 0, limit,
                     ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(rows)), rows.Count,
                     ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(edges)), edges.Count,
                     ref edits[0], edits.Length) != 0)
                throw new InvalidOperationException("Invalid hull shader address graph");
            return edits;
        }

        public static bool AnswerHeader(BasicBlock[] blocks, ShaderDefinitions definitions)
        {
            Edit[] edits = Snapshot(blocks, true, definitions.PerPatchAttributeCount, out var roots);
            bool modified = false;
            for (int i = 0; i < edits.Length; i++)
            {
                if (edits[i].Tag == 0) continue;
                ((Operation)roots[i].Value).TurnIntoCopy(Const(edits[i].Value));
                modified = true;
            }
            return modified;
        }

        public static void RunPass(BasicBlock[] blocks, ShaderDefinitions definitions, IGpuAccessor gpuAccessor)
        {
            Edit[] edits = Snapshot(blocks, false, definitions.OutputWords.Length, out var roots);
            int lifted = 0, copies = 0, refused = 0;
            HashSet<int> words = [];
            for (int i = 0; i < edits.Length; i++)
            {
                if (edits[i].Tag < 3) continue;
                var node = roots[i];
                var op = (Operation)node.Value;
                int k = edits[i].Value;
                switch (edits[i].Tag)
                {
                    case 3:
                        copies++;
                        break;
                    case 4:
                        gpuAccessor.Log($"Hull shader store to the stage's circular buffer: its address is not the base plus a lane term and constants; dropped.");
                        refused++;
                        break;
                    case 5:
                        gpuAccessor.Log($"Hull shader store to the stage's circular buffer: output word {k} past the header's {definitions.OutputWords.Length}; dropped.");
                        refused++;
                        break;
                    case 6:
                        Operand lane = Local();
                        Operation load = new(Instruction.Load, StorageKind.Input, lane, Const((int)IoVariable.InvocationId));
                        Operation store = AttributeMap.CreateOutputStore(definitions, gpuAccessor, definitions.OutputWords[k], lane, op.GetSource(2), out string reason);
                        if (store == null)
                        {
                            gpuAccessor.Log($"Hull shader store to the stage's circular buffer: output word {k}: {reason}; dropped.");
                            refused++;
                        }
                        else
                        {
                            node.List.AddBefore(node, load);
                            node.List.AddBefore(node, store);
                            words.Add(k);
                            lifted++;
                        }
                        break;
                    default:
                        throw new InvalidOperationException("Invalid hull shader edit");
                }
                Utils.DeleteNode(node, op);
            }
            for (int i = 0; i < edits.Length; i++)
            {
                Operation op = (Operation)roots[i].Value;
                if (edits[i].Tag == 1) op.TurnIntoCopy(Const(edits[i].Value));
                if (edits[i].Tag == 2) op.TurnIntoCopy(op.GetSource(1));
            }
            gpuAccessor.Log($"Hull shader writes its control points to the stage's circular buffer: {lifted} stores became outputs ({words.Count} of the header's {definitions.OutputWords.Length} output words), {copies} copies of its outputs dropped{(refused != 0 ? $", {refused} stores not decoded" : "")}.");
        }
    }
}
"#;
