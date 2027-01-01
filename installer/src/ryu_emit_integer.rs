// SPDX-License-Identifier: MIT
//! Bind the Maxwell integer emitters to the batched Rust IR planner.
use anyhow::Result;
use std::{fs, path::Path};

// Keep the decoder's delegate names. The bridge builds managed operand objects
// and attaches each planned IR instruction to the current context.
const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.Decoders;
using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Runtime.CompilerServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Instructions
{
    static partial class InstEmit
    {
        public static void IaddR(EmitterContext context) => EmitInteger(context);
        public static void IaddI(EmitterContext context) => EmitInteger(context);
        public static void IaddC(EmitterContext context) => EmitInteger(context);
        public static void Iadd32i(EmitterContext context) => EmitInteger(context);
        public static void Iadd3R(EmitterContext context) => EmitInteger(context);
        public static void Iadd3I(EmitterContext context) => EmitInteger(context);
        public static void Iadd3C(EmitterContext context) => EmitInteger(context);
        public static void ImadR(EmitterContext context) => EmitInteger(context);
        public static void ImadI(EmitterContext context) => EmitInteger(context);
        public static void ImadC(EmitterContext context) => EmitInteger(context);
        public static void ImadRc(EmitterContext context) => EmitInteger(context);
        public static void Imad32i(EmitterContext context) => EmitInteger(context);
        public static void ImnmxR(EmitterContext context) => EmitInteger(context);
        public static void ImnmxI(EmitterContext context) => EmitInteger(context);
        public static void ImnmxC(EmitterContext context) => EmitInteger(context);
        public static void ImulR(EmitterContext context) => EmitInteger(context);
        public static void ImulI(EmitterContext context) => EmitInteger(context);
        public static void ImulC(EmitterContext context) => EmitInteger(context);
        public static void Imul32i(EmitterContext context) => EmitInteger(context);
        public static void IscaddR(EmitterContext context) => EmitInteger(context);
        public static void IscaddI(EmitterContext context) => EmitInteger(context);
        public static void IscaddC(EmitterContext context) => EmitInteger(context);
        public static void Iscadd32i(EmitterContext context) => EmitInteger(context);
        public static void LeaR(EmitterContext context) => EmitInteger(context);
        public static void LeaI(EmitterContext context) => EmitInteger(context);
        public static void LeaC(EmitterContext context) => EmitInteger(context);
        public static void LeaHiR(EmitterContext context) => EmitInteger(context);
        public static void LeaHiC(EmitterContext context) => EmitInteger(context);
        public static void LopR(EmitterContext context) => EmitInteger(context);
        public static void LopI(EmitterContext context) => EmitInteger(context);
        public static void LopC(EmitterContext context) => EmitInteger(context);
        public static void Lop3R(EmitterContext context) => EmitInteger(context);
        public static void Lop3I(EmitterContext context) => EmitInteger(context);
        public static void Lop3C(EmitterContext context) => EmitInteger(context);
        public static void Lop32i(EmitterContext context) => EmitInteger(context);
        public static void XmadR(EmitterContext context) => EmitInteger(context);
        public static void XmadI(EmitterContext context) => EmitInteger(context);
        public static void XmadC(EmitterContext context) => EmitInteger(context);
        public static void XmadRc(EmitterContext context) => EmitInteger(context);

        // Slot zero denotes an absent source. XMAD needs at most 48 values.
        [InlineArray(49)] private struct IntegerSlots { private Operand _first; }

        private static void EmitInteger(EmitterContext context)
        {
            ReadOnlySpan<int> plan = context.Plan;
            if (plan.IsEmpty) throw new InvalidOperationException("Missing Maxwell integer plan");
            IntegerSlots slots = default;
            int next = 1;
            for (int pc = 0; pc < plan.Length; pc++)
            {
                int word = plan[pc];
                int op = word & 255, x = (word >> 8) & 255, y = (word >> 16) & 255, z = word >>> 24;
                switch (op)
                {
                    case 244:
                        context.Add(Instruction.Copy, Register(y, (RegisterType)z), slots[x]);
                        continue;
                    case 246:
                        context.TranslatorContext.GpuAccessor.Log($"Iadd3 has invalid component selection {x}.");
                        continue;
                    case 247:
                        context.TranslatorContext.GpuAccessor.Log($"Invalid XMAD mode \"{x}\".");
                        continue;
                }

                slots[next++] = op switch
                {
                    240 => Register(x, (RegisterType)y),
                    241 => Const(word >> 8),
                    242 => Const(plan[++pc]),
                    243 => Cbuf(word >>> 22, (word >> 8) & 0x3fff),
                    245 => Lop3Expression.GetFromTruthTable(context, slots[1], slots[2], slots[3], x),
                    _ when z != 0 => context.Add((Instruction)op, Local(), slots[x], slots[y], slots[z]),
                    _ when y != 0 => context.Add((Instruction)op, Local(), slots[x], slots[y]),
                    _ => context.Add((Instruction)op, Local(), slots[x]),
                };
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    // Pin the installed tables after ryu_maxwell_fields and ryu_lop3.
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, digest) in [
        (
            "Decoders/InstTable.cs",
            "c7ce8221e232a12a1030ce75e3201e14599fbd8d831fa2a95c4929e1bf961d8e",
        ),
        (
            "Decoders/InstDecoders.cs",
            "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
        ),
        (
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "Instructions/Lop3Expression.cs",
            "541540c741b28a26a4fb638254b424ef83f06032592ddca0b91d78521e9665f4",
        ),
        (
            "Instructions/InstEmitIntegerArithmetic.cs",
            "11c2e58c7b2390c6d3b87caa3cd3cc17a65b3471933a4609b0aff703ffd40632",
        ),
        (
            "Instructions/InstEmitIntegerLogical.cs",
            "6a164293db85cb37a0ffebb074b48c9010a6c4181bf56cf32c3cc255f377bf4a",
        ),
        (
            "Instructions/InstEmitIntegerMinMax.cs",
            "7aebb95cc968fe1a6e13bebf89033c6dc7c21dcef91fff25567ce51cedc6bff5",
        ),
    ] {
        crate::pinned(&shader.join(name), digest)?;
    }
    let dir = shader.join("Instructions");
    fs::write(dir.join("InstEmitIntegerArithmetic.cs"), BRIDGE)?;
    fs::remove_file(dir.join("InstEmitIntegerLogical.cs"))?;
    fs::remove_file(dir.join("InstEmitIntegerMinMax.cs"))?;
    Ok(())
}
