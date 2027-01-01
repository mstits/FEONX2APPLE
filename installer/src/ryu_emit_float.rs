// SPDX-License-Identifier: MIT
//! Materialize the Rust Maxwell floating-point plan on the managed IR.
//! Keep the original public dispatch names for the pinned instruction table.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.Decoders;
using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Runtime.CompilerServices;
using static Ryujinx.Graphics.Shader.Instructions.InstEmitAluHelper;
using static Ryujinx.Graphics.Shader.Instructions.InstEmitHelper;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Instructions
{
    static partial class InstEmit
    {
        public static void DaddR(EmitterContext context) => EmitFloat(context);
        public static void DaddI(EmitterContext context) => EmitFloat(context);
        public static void DaddC(EmitterContext context) => EmitFloat(context);
        public static void DfmaR(EmitterContext context) => EmitFloat(context);
        public static void DfmaI(EmitterContext context) => EmitFloat(context);
        public static void DfmaC(EmitterContext context) => EmitFloat(context);
        public static void DfmaRc(EmitterContext context) => EmitFloat(context);
        public static void DmnmxR(EmitterContext context) => EmitFloat(context);
        public static void DmnmxI(EmitterContext context) => EmitFloat(context);
        public static void DmnmxC(EmitterContext context) => EmitFloat(context);
        public static void DmulR(EmitterContext context) => EmitFloat(context);
        public static void DmulI(EmitterContext context) => EmitFloat(context);
        public static void DmulC(EmitterContext context) => EmitFloat(context);
        public static void FaddR(EmitterContext context) => EmitFloat(context);
        public static void FaddI(EmitterContext context) => EmitFloat(context);
        public static void FaddC(EmitterContext context) => EmitFloat(context);
        public static void Fadd32i(EmitterContext context) => EmitFloat(context);
        public static void FfmaR(EmitterContext context) => EmitFloat(context);
        public static void FfmaI(EmitterContext context) => EmitFloat(context);
        public static void FfmaC(EmitterContext context) => EmitFloat(context);
        public static void FfmaRc(EmitterContext context) => EmitFloat(context);
        public static void Ffma32i(EmitterContext context) => EmitFloat(context);
        public static void FmnmxR(EmitterContext context) => EmitFloat(context);
        public static void FmnmxI(EmitterContext context) => EmitFloat(context);
        public static void FmnmxC(EmitterContext context) => EmitFloat(context);
        public static void FmulR(EmitterContext context) => EmitFloat(context);
        public static void FmulI(EmitterContext context) => EmitFloat(context);
        public static void FmulC(EmitterContext context) => EmitFloat(context);
        public static void Fmul32i(EmitterContext context) => EmitFloat(context);
        public static void Hadd2R(EmitterContext context) => EmitFloat(context);
        public static void Hadd2I(EmitterContext context) => EmitFloat(context);
        public static void Hadd2C(EmitterContext context) => EmitFloat(context);
        public static void Hadd232i(EmitterContext context) => EmitFloat(context);
        public static void Hfma2R(EmitterContext context) => EmitFloat(context);
        public static void Hfma2I(EmitterContext context) => EmitFloat(context);
        public static void Hfma2C(EmitterContext context) => EmitFloat(context);
        public static void Hfma2Rc(EmitterContext context) => EmitFloat(context);
        public static void Hfma232i(EmitterContext context) => EmitFloat(context);
        public static void Hmul2R(EmitterContext context) => EmitFloat(context);
        public static void Hmul2I(EmitterContext context) => EmitFloat(context);
        public static void Hmul2C(EmitterContext context) => EmitFloat(context);
        public static void Hmul232i(EmitterContext context) => EmitFloat(context);

        private enum FloatStep : byte
        {
            Register, Immediate, Bank, Predicate, Move, Low, High,
            Unary, Binary, Ternary, Saturate, Flush, ZeroFactor,
            RoundedAdd, RoundedMul, RoundedFma, Deferred, InvalidScale,
            HalfAdd, HalfMul, HalfFma
        }

        [InlineArray(8)]
        private struct FloatSlots { private Operand _first; }

        private static void EmitFloat(EmitterContext context)
        {
            ReadOnlySpan<int> plan = context.Plan;
            int header = plan[0];
            bool wide = (header & 256) != 0;
            var fp = wide ? Instruction.FP64 : Instruction.FP32;
            FloatSlots v = default;
            for (int i = 1; i < plan.Length; i++)
            {
                int word = plan[i];
                FloatStep step = (FloatStep)(word & 255);
                ref Operand dst = ref v[(word >> 8) & 7];
                int arg = word >>> 11;
                switch (step)
                {
                    case FloatStep.Register: dst = GetSrcReg(context, arg, wide); break;
                    case FloatStep.Immediate: dst = GetSrcImm(context, plan[++i], wide); break;
                    case FloatStep.Bank: dst = GetSrcCbuf(context, arg >> 14, arg & 0x3fff, wide); break;
                    case FloatStep.Predicate: dst = GetPredicate(context, arg & 7, (arg & 8) != 0); break;
                    case FloatStep.Move: dst = v[arg]; break;
                    case FloatStep.Low: dst = context.UnpackHalf2x16Low(v[arg]); break;
                    case FloatStep.High: dst = context.UnpackHalf2x16High(v[arg]); break;
                    case FloatStep.Unary:
                    case FloatStep.Binary:
                    case FloatStep.Ternary:
                        Instruction inst = (Instruction)(arg & 255);
                        if ((arg & 256) != 0) inst |= fp;
                        Operand x = v[(arg >> 9) & 7];
                        Operand y = v[(arg >> 12) & 7];
                        dst = step switch
                        {
                            FloatStep.Unary => context.Add(inst, Local(), x),
                            FloatStep.Binary => context.Add(inst, Local(), x, y),
                            _ => context.Add(inst, Local(), x, y, v[(arg >> 15) & 7]),
                        };
                        break;
                    case FloatStep.Saturate: dst = context.FPSaturate(dst, fp); break;
                    case FloatStep.Flush: dst = FPFlushSigned(context, dst, true); break;
                    case FloatStep.ZeroFactor: dst = FPFmzZeroFactor(context, v[0], v[1]); break;
                    case FloatStep.RoundedAdd: dst = FPAddRounded(context, (RoundMode)arg, v[0], v[1]); break;
                    case FloatStep.RoundedMul: dst = FPMultiplyRounded(context, (RoundMode)arg, v[0], v[1], v[4]); break;
                    case FloatStep.RoundedFma: dst = FPFusedMultiplyAddRounded(context, (RoundMode)arg, v[0], v[1], v[2]); break;
                    case FloatStep.Deferred:
                        if (dst.AsgOp is Operation mul) mul.FmulRzFlags = (FmulRzFlags)arg;
                        break;
                    case FloatStep.InvalidScale:
                        context.TranslatorContext.GpuAccessor.Log($"Invalid FP multiply scale \"{arg}\".");
                        break;
                    case FloatStep.HalfAdd:
                    case FloatStep.HalfMul:
                        var op = step == FloatStep.HalfAdd ? Instruction.Half2Add : Instruction.Half2Mul;
                        dst = context.Add(op, Local(), v[0], v[1], Const(arg));
                        break;
                    case FloatStep.HalfFma:
                        dst = context.Add(Instruction.Half2Fma, Local(), v[0], v[1], v[2], Const(arg));
                        break;
                    default: throw new InvalidOperationException("Invalid Maxwell floating-point step");
                }
            }
            SetDest(context, v[3], header & 255, wide);
            SetFPZnFlags(context, v[3], (header & 512) != 0, fp);
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let dir = shader.join("Instructions");
    // Run after the field layout and before pruning unused decoder views.
    for (file, pin) in [
        (
            "Decoders/InstTable.cs",
            "c7ce8221e232a12a1030ce75e3201e14599fbd8d831fa2a95c4929e1bf961d8e",
        ),
        (
            "Decoders/InstDecoders.cs",
            "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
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
            "IntermediateRepresentation/OperandHelper.cs",
            "402820e7847382e56c7f609fe78529dd69a0e8ac002a984f0aeec92cf22cff50",
        ),
        (
            "Instructions/InstEmitAluHelper.cs",
            "727ac1727eb8fa9b576433c1eee206bd1f0e0a6fc908565ffdceef324d71308d",
        ),
        (
            "Instructions/InstEmitFloatArithmetic.cs",
            "c3ae08ce1db3c3ba385252be1c06cce8597a5d1892bf90ad359a252e490192df",
        ),
        (
            "Instructions/InstEmitFloatMinMax.cs",
            "6b02ec0324992cac15124fee1519a19542a721b391d45e36de6a0febeb544284",
        ),
    ] {
        crate::pinned(&shader.join(file), pin)?;
    }
    fs::write(dir.join("InstEmitFloatArithmetic.cs"), BRIDGE)?;
    fs::remove_file(dir.join("InstEmitFloatMinMax.cs"))?;
    Ok(())
}
