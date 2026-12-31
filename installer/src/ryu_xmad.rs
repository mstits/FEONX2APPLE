//! Snapshot candidate integer adds and their SSA producers once per block.
//! The managed IR owns assignment links, use sets and linked-list nodes.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    static class XmadOptimizer
    {
        [StructLayout(LayoutKind.Sequential)]
        private struct Def { public int Inst, A, B; }

        [StructLayout(LayoutKind.Sequential)]
        private struct Edit { public int Dest, X, Y, Addend; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_xmad")]
        private static extern int Plan(ref Def rows, int length, ref Edit edits, int count);

        public static void RunPass(BasicBlock block)
        {
            List<LinkedListNode<INode>> roots = null;
            for (var node = block.Operations.First; node != null; node = node.Next)
            {
                if (node.Value is Operation { Inst: Instruction.Add } op &&
                    op.GetSource(1).AsgOp is Operation rhs &&
                    (rhs.Inst == Instruction.Add ||
                     (rhs.Inst is Instruction.Multiply or Instruction.Copy &&
                      op.GetSource(0).AsgOp is Operation { Inst: Instruction.ShiftLeft })))
                    (roots ??= []).Add(node);
            }
            if (roots != null) Rewrite(block, roots);
        }

        private static void Rewrite(BasicBlock block, List<LinkedListNode<INode>> roots)
        {
            int capacity = checked(roots.Count * 3);
            Dictionary<Operand, int> ids = new(capacity);
            List<Operand> values = new(capacity);
            int Id(Operand value)
            {
                if (value == null) return -1;
                ref int id = ref CollectionsMarshal.GetValueRefOrAddDefault(ids, value, out bool found);
                if (!found)
                {
                    id = values.Count;
                    values.Add(value);
                }
                return id;
            }

            Span<Edit> edits = roots.Count <= 64 ? stackalloc Edit[roots.Count] : new Edit[roots.Count];
            for (int i = 0; i < roots.Count; i++)
            {
                INode op = roots[i].Value;
                edits[i] = new Edit { Dest = Id(op.Dest), X = Id(op.GetSource(0)), Y = Id(op.GetSource(1)) };
            }

            // Follow producer links iteratively, including across blocks.
            // Stop at phis and unrelated instructions.
            List<Def> rows = new(checked(values.Count + roots.Count));
            for (int i = 0; i < values.Count; i++)
            {
                Operand value = values[i];
                Def row = default;
                if (value.Type == OperandType.Constant)
                    row = new Def { Inst = -1, A = value.Value };
                else if (value.AsgOp is Operation op &&
                    op.Inst is Instruction.Copy or Instruction.Add or Instruction.Multiply or
                        Instruction.BitwiseAnd or Instruction.BitwiseOr or Instruction.ShiftLeft or Instruction.ShiftRightU32)
                {
                    row.Inst = (int)op.Inst;
                    row.A = Id(op.GetSource(0));
                    if (op.Inst != Instruction.Copy) row.B = Id(op.GetSource(1));
                }
                rows.Add(row);
            }
            CollectionsMarshal.SetCount(rows, checked(rows.Count + roots.Count));
            int done = Plan(ref CollectionsMarshal.AsSpan(rows)[0], rows.Count,
                            ref MemoryMarshal.GetReference(edits), edits.Length);
            if ((uint)done > edits.Length) throw new InvalidOperationException("Invalid XMAD graph");

            for (int i = 0; i < done; i++)
            {
                Edit e = edits[i];
                if (e.X < 0) continue;
                var node = roots[i];
                Operand dest = node.Value.Dest;
                Operand product = e.Addend < 0 ? dest : OperandHelper.Local();
                var mul = block.Operations.AddAfter(node, new Operation(Instruction.Multiply, product, values[e.X], values[e.Y]));
                if (e.Addend >= 0)
                    block.Operations.AddAfter(mul, new Operation(Instruction.Add, dest, product, values[e.Addend]));
                Optimizer.RemoveNode(block, node);
            }
            // Preserve the original failure point for incomplete XMAD sequences.
            if (done != edits.Length) throw new NullReferenceException();
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    crate::pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    let path = shader.join("Translation/Optimizations/XmadOptimizer.cs");
    crate::pinned(
        &path,
        "e866ccfcf4cc89ef2f79f07b0f44803efafbab4313c05e5353c99d474ac4df95",
    )?;
    fs::write(path, BRIDGE)?;
    Ok(())
}
