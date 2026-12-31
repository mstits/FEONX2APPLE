// SPDX-License-Identifier: MIT
//! Install the Rust logic plans in the verified Ryujinx export. Run after
//! ryu_ampere, which reads the unmodified ALU registration declarations.
//! Based on Ryujinx Team and Contributors and nxnative (MIT).
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Instructions
{
    static class Lop3Expression
    {
        [DllImport("feo_ryu", EntryPoint = "feo_ryu_lop3_plans")]
        private static extern int Load(ref ushort first, int length);

        private static readonly ushort[] Plans = new ushort[8021];

        static Lop3Expression()
        {
            if (Load(ref Plans[0], Plans.Length) != 0)
                throw new InvalidOperationException("Invalid logic lowering table");
        }

        [InlineArray(8)] private struct Slots { private Operand _first; }

        // Replay Rust's exact IR order, retaining managed operand identity.
        private static Operand Emit(EmitterContext context, int index, Operand a, Operand b = null, Operand c = null)
        {
            Slots slots = default;
            slots[0] = a;
            slots[1] = b;
            slots[2] = c;
            int pc = Plans[index];
            while (true)
            {
                int word = Plans[pc++];
                int dst = (word >> 8) & 7;
                int op = word >> 12;
                if (op == 0) return slots[dst];
                Operand x = slots[(word >> 4) & 7];
                Operand y = slots[word & 7];
                slots[dst] = op switch
                {
                    1 => Const(0),
                    2 => Const(-1),
                    3 => context.BitwiseNot(x),
                    4 => context.BitwiseAnd(x, y),
                    5 => context.BitwiseOr(x, y),
                    6 => context.BitwiseExclusiveOr(x, y),
                    7 => context.ICompareEqual(x, Const(0)),
                    8 => context.ICompareNotEqual(x, Const(0)),
                    _ => throw new InvalidOperationException("Invalid logic operation")
                };
            }
        }

        public static Operand GetFromTruthTable(EmitterContext context, Operand a, Operand b, Operand c, int imm) =>
            Emit(context, imm & 255, a, b, c);

        public static Operand PredLut(EmitterContext context, Operand a, Operand b, Operand c, int lut) =>
            Emit(context, 256 + (lut & 255), a, b, c);

        private static int Selector(int op) => (uint)op < 3 ? op : 3;

        public static Operand Lop(EmitterContext context, int op, Operand a, Operand b, bool negA, bool negB) =>
            Emit(context, 512 + Selector(op) + (negA ? 4 : 0) + (negB ? 8 : 0), a, b);

        public static Operand Predicate(EmitterContext context, int op, Operand result) =>
            Emit(context, 528 + Selector(op), result);
    }
}
"#;

fn replace(source: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let left = source.find(start).context("Missing logic lowering")?;
    let right = left
        + source[left..]
            .find(end)
            .context("Missing logic writeback")?;
    source.replace_range(left..right, body);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    // LogicOp and PredicateOp provide the two low bits of each selector.
    pinned(
        &shader.join("Decoders/InstDecoders.cs"),
        "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
    )?;
    pinned(
        &shader.join("IntermediateRepresentation/IrConsts.cs"),
        "57dbca01e0d4e81d23d3ce398ff90c79fb1548afad5c23a5c4cac55f4d56517e",
    )?;
    let dir = shader.join("Instructions");
    let expr = dir.join("Lop3Expression.cs");
    pinned(
        &expr,
        "dad4962501e8048a8cd7da4799a56cac6e7d8aefe33452c2c00fa5e2f07feb06",
    )?;
    let lop = dir.join("InstEmitIntegerLogical.cs");
    let mut logical = pinned(
        &lop,
        "6e5c1b20c2779a6aec237fb527f7a2b90f55edad9bbba2a6b94a4cc67c27df00",
    )?;
    let alu = dir.join("InstEmitAmpereAlu.cs");
    let mut ampere = pinned(
        &alu,
        "df389d17301069a9f7644698bab4c697cfb47673c2a2c495c6c587034b9c7867",
    )?;
    replace(
        &mut logical,
        "srcA = context.BitwiseNot(srcA, invertA);",
        "            EmitLopPredWrite(",
        "Operand res = Lop3Expression.Lop(context, (int)logicOp, srcA, srcB, invertA, invertB);\n\n",
    )?;
    replace(
        &mut logical,
        "Operand pRes;",
        "                context.Copy(Register(pred,",
        "Operand pRes = Lop3Expression.Predicate(context, (int)predOp, result);\n",
    )?;
    replace(
        &mut ampere,
        "lut &= 0xff;",
        "\n        }",
        "return Lop3Expression.PredLut(context, a, b, c, lut);",
    )?;
    fs::write(expr, BRIDGE)?;
    fs::write(lop, logical)?;
    fs::write(alu, ampere)?;
    Ok(())
}
