// SPDX-License-Identifier: MIT
//! Marshal thread-local memory events and replay resolved buffer handles.
//! Adapted from Ryujinx Team and Contributors and nxnative contributors (MIT).
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    static class BindlessLocalMemory
    {
        private enum Kind { Block, Edge, Load, Call, UnknownBank, UnknownOffset, UnknownValue, Word, Pair, Reload, Read }

        [StructLayout(LayoutKind.Sequential)]
        private readonly record struct Row(Kind Tag, int A = 0, int B = 0, int X = 0, int Y = 0);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_spills")]
        private static extern int Resolve(ref Row rows, int count);

        public static void RunPass(BasicBlock[] blocks)
        {
            List<LinkedListNode<INode>> reads = null;
            foreach (var block in blocks)
            {
                for (var node = block.Operations.First; node != null; node = node.Next)
                {
                    if (node.Value is TextureOperation tex && (tex.Flags & TextureFlags.Bindless) != 0 &&
                        !tex.Inst.IsImage() && (tex.Type & SamplerType.Mask) == SamplerType.TextureBuffer &&
                        tex.GetSource(0).AsgOp is Operation { Inst: Instruction.Load, StorageKind: StorageKind.LocalMemory })
                        (reads ??= []).Add(node);
                }
            }
            if (reads == null) return;

            Dictionary<INode, int> ids = [];
            int Id(INode op)
            {
                if (!ids.TryGetValue(op, out int id)) ids.Add(op, id = ids.Count);
                return id;
            }

            List<Row> graph = [];
            // Walk any extra predecessor blocks too, but only index loads in the input array.
            List<BasicBlock> body = new(blocks);
            for (int i = 0; i < body.Count; i++)
            {
                var block = body[i];
                graph.Add(new(Kind.Block, block.Index));
                foreach (var pred in block.Predecessors)
                {
                    int index = pred.Index;
                    if ((uint)index >= body.Count || body[index] != pred) index = body.IndexOf(pred);
                    if (index < 0) { index = body.Count; body.Add(pred); }
                    graph.Add(new(Kind.Edge, index));
                }
                foreach (var node in block.Operations)
                {
                    if (node is not Operation op) continue;
                    if (op.Inst == Instruction.Call) { graph.Add(new(Kind.Call)); continue; }
                    if (op.StorageKind != StorageKind.LocalMemory) continue;
                    Operand bank = op.SourcesCount > 0 ? op.GetSource(0) : null;
                    Operand offset = op.SourcesCount > 1 ? op.GetSource(1) : null;
                    if (op.Inst == Instruction.Load)
                    {
                        if (i < blocks.Length && op.SourcesCount == 2 &&
                            bank?.Type == OperandType.Constant && offset?.Type == OperandType.Constant)
                            graph.Add(new(Kind.Load, bank.Value, offset.Value, Id(op)));
                        continue;
                    }
                    if (bank?.Type != OperandType.Constant) { graph.Add(new(Kind.UnknownBank)); continue; }
                    int a = bank.Value;
                    if (offset?.Type != OperandType.Constant) { graph.Add(new(Kind.UnknownOffset, a)); continue; }
                    int b = offset.Value;
                    Operand value = op.Inst == Instruction.Store && op.SourcesCount == 3 ? op.GetSource(2) : null;
                    graph.Add(value switch
                    {
                        { Type: OperandType.ConstantBuffer } => new(Kind.Word, a, b, value.Value),
                        { AsgOp: Operation { Inst: Instruction.Load } load } => new(Kind.Reload, a, b, Id(load)),
                        { AsgOp: Operation { Inst: Instruction.BitwiseOr, SourcesCount: >= 2 } pair } when
                            pair.GetSource(0) is { Type: OperandType.ConstantBuffer } x &&
                            pair.GetSource(1) is { Type: OperandType.ConstantBuffer } y => new(Kind.Pair, a, b, x.Value, y.Value),
                        _ => new(Kind.UnknownValue, a, b)
                    });
                }
            }

            int start = graph.Count;
            foreach (var node in reads) graph.Add(new(Kind.Read, Id(node.Value.GetSource(0).AsgOp)));
            Span<Row> rows = CollectionsMarshal.AsSpan(graph);
            if (Resolve(ref rows[0], rows.Length) != 0) throw new InvalidOperationException("Invalid local memory graph");
            foreach (var node in reads)
            {
                Row row = rows[start++];
                if (row.X == 0) continue;
                Operand source = new(OperandType.ConstantBuffer, row.A);
                if (row.X == 2)
                {
                    Operand combined = OperandHelper.Local();
                    node.List.AddBefore(node, new Operation(Instruction.BitwiseOr, combined, source, new Operand(OperandType.ConstantBuffer, row.B)));
                    source = combined;
                }
                node.Value.SetSource(0, source);
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/Optimizations/BindlessLocalMemory.cs");
    crate::pinned(
        &path,
        "1a030bed9dab42ae60bbc2f43ce5404938325519009ed3f5896d993eb4c100ab",
    )?;
    fs::write(path, BRIDGE)?;
    Ok(())
}
