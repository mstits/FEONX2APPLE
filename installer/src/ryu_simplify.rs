//! Install the Rust simplification rules in the disposable Ryujinx tree.
//! Managed code reads live SSA facts and commits edits through Operation,
//! which owns the use lists and assignment links.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.Instructions.InstEmitAluHelper;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    static class Simplification
    {
        private const int Bases = 128, Width = 64;
        private static readonly byte[] Rules = new byte[3 * Bases * Width];
        private enum Probe : byte { None, Pair, Condition, Complement, BooleanPair, XorPair, SameFloat }
        private enum Edit : byte { Keep, CopyX, CopyY, CopyZ, Zero, Ones, CopyInner, Swap, OrderedFalse, NotNan }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_simplify_table")]
        private static extern int Build(ref byte table, int length);

        static Simplification()
        {
            if (Build(ref Rules[0], Rules.Length) != 0)
                throw new InvalidOperationException("Invalid shader simplification table");
        }

        // Match Rust's Input order. -1, 0 and 1 map to indices 1..3.
        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        private static int Kind(Operand x)
        {
            uint n = unchecked((uint)x.Value + 1);
            return x.Type == OperandType.Constant ? 1 + (int)Math.Min(n, 3u) : 0;
        }

        private static int BooleanKind(Operand x) =>
            x.AsgOp is Operation op && op.Inst.IsComparison() ? 5 : Kind(x);

        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        private static int Key(Probe probe, Operation op)
        {
            Operand x = op.GetSource(0);
            if (probe == Probe.Condition) return Kind(x);
            if (probe == Probe.Complement)
                return x.AsgOp is Operation { Inst: Instruction.BitwiseNot } ? 1 : 0;

            Operand y = op.GetSource(1);
            if (probe == Probe.SameFloat) return IsSameFloatOperand(x, y) ? 1 : 0;
            if (probe == Probe.BooleanPair) return BooleanKind(x) * 6 + BooleanKind(y);
            if (probe == Probe.XorPair &&
                x.AsgOp is Operation { Inst: Instruction.BitwiseExclusiveOr } a &&
                y.AsgOp is Operation { Inst: Instruction.BitwiseExclusiveOr } b)
            {
                return 32 | (a != b ? 1 : 0) | (b.GetSource(0) == x ? 2 : 0) |
                       (b.GetSource(1) == a.GetSource(1) ? 4 : 0) | (x.UseOps.Count == 2 ? 8 : 0);
            }
            return Kind(x) * 5 + Kind(y);
        }

        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        public static bool RunPass(BasicBlock block, LinkedListNode<INode> node, Operation operation)
        {
            int code = (int)(operation.Inst & Instruction.Mask);
            int bank = (int)operation.Inst >> 16;
            if (code >= Bases || (uint)bank >= 3) return false;
            int row = (bank * Bases + code) * Width;
            Probe probe = (Probe)Rules[row];
            if (probe == Probe.None) return false;

            int key = probe == Probe.Pair ?
                Kind(operation.GetSource(0)) * 5 + Kind(operation.GetSource(1)) : Key(probe, operation);
            Edit edit = (Edit)Rules[row + 1 + key];
            return edit != Edit.Keep && Apply(block, node, operation, edit);
        }

        private static bool Apply(BasicBlock block, LinkedListNode<INode> node, Operation operation, Edit edit)
        {
            switch (edit)
            {
                case Edit.CopyX: operation.TurnIntoCopy(operation.GetSource(0)); break;
                case Edit.CopyY: operation.TurnIntoCopy(operation.GetSource(1)); break;
                case Edit.CopyZ: operation.TurnIntoCopy(operation.GetSource(2)); break;
                case Edit.Zero: operation.TurnIntoCopy(Const(0)); break;
                case Edit.Ones: operation.TurnIntoCopy(Const(-1)); break;
                case Edit.CopyInner: operation.TurnIntoCopy(operation.GetSource(0).AsgOp.GetSource(0)); break;
                case Edit.Swap:
                    Operation a = (Operation)operation.GetSource(0).AsgOp;
                    Operation b = (Operation)operation.GetSource(1).AsgOp;
                    Operand first = a.GetSource(0);
                    a.TurnIntoCopy(a.GetSource(1));
                    b.TurnIntoCopy(first);
                    operation.TurnIntoCopy(a.Dest);
                    break;
                case Edit.OrderedFalse:
                    operation.TurnIntoCopy(Const(0));
                    return true;
                case Edit.NotNan:
                    Operand value = UnwrapForIsNan(operation.GetSource(0));
                    Operand result = Local();
                    Instruction type = operation.Inst & ~Instruction.Mask;
                    block.Operations.AddBefore(node, new Operation(type | Instruction.IsNan, result, value));
                    operation.TurnInto(Instruction.BitwiseNot, result);
                    return true;
            }
            return false;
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
    crate::pinned(
        &shader.join("Instructions/InstEmitAluHelper.cs"),
        "727ac1727eb8fa9b576433c1eee206bd1f0e0a6fc908565ffdceef324d71308d",
    )?;
    let path = shader.join("Translation/Optimizations/Simplification.cs");
    crate::pinned(
        &path,
        "9c7f8b2643aa15d52fa406fdb36c6a66c2079da41804f3b257810d3d9a2c7113",
    )?;
    fs::write(path, BRIDGE)?;
    Ok(())
}
