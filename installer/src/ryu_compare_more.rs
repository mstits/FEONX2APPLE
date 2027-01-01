// SPDX-License-Identifier: MIT
//! Bind preplanned IEEE tests and double source pairs after the B28
//! Maxwell and Ampere adapters have run.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const COMPARISON: &str = r#"        private static Operand GetFPComparison(EmitterContext context, int plan, Operand a, Operand b, Instruction fpType = Instruction.FP32)
        {
            int test = plan & 15;
            if (test is 10 or 11) return Const(-(test & 1));
            bool fp32 = fpType == Instruction.FP32;
            if (IsSameFloatOperand(a, b))
            {
                int self = plan >> 6;
                if (self < 2) return Const(-self);
                Operand v = UnwrapForIsNan(a);
                if (fp32 && v.Type == OperandType.Constant)
                    return Const((float.IsNaN(v.AsFloat()) ^ (self == 3)) ? IrConsts.True : IrConsts.False);
                return context.BitwiseNot(context.IsNan(v, fpType), self == 3);
            }

            var inst = (Instruction)((int)Instruction.CompareEqual + test) | fpType;
            Operand result = test == 12 ? null : context.Add(inst, Local(), a, b);
            if ((plan & 32) != 0)
            {
                for (int i = 0; i < 2; i++)
                {
                    Operand v = i == 0 ? a : b;
                    if (fp32 && IsNonNanConstF32(v)) continue;
                    Operand nan = context.IsNan(v, fpType);
                    result = result == null ? nan : context.BitwiseOr(result, nan);
                }
            }
            return context.BitwiseNot(result ?? Const(IrConsts.False), (plan & 16) != 0);
        }
    }
}
"#;

const FLOAT_INPUTS: &str = r#"                    case FloatStep.Register: dst = Register(arg, RegisterType.Gpr); break;
                    case FloatStep.Immediate: dst = Const(plan[++i]); break;
                    case FloatStep.AlignedConstant: dst = Const(word & ~0x7ff); break;
                    case FloatStep.Bank: dst = Cbuf(arg >> 14, arg & 0x3fff); break;
                    case FloatStep.RegisterPair:
                        dst = context.PackDouble2x32(GetSrcReg(context, arg & 255), GetSrcReg(context, arg >> 8));
                        break;
                    case FloatStep.ImmediatePair:
                        dst = context.PackDouble2x32(Const(0), Const(arg << 12));
                        break;
                    case FloatStep.BankPair:
                        dst = context.PackDouble2x32(Cbuf(arg >> 14, arg & 0x3fff), Cbuf(arg >> 14, header >> 10));
                        break;
                    case FloatStep.Predicate: dst = Register(arg, RegisterType.Predicate); break;
                    case FloatStep.InvertedPredicate: dst = context.BitwiseNot(Register(arg, RegisterType.Predicate)); break;
"#;

// Single-word accessors still used by the other instruction families.
const SOURCES: &str = r#"        public static Operand GetSrcCbuf(EmitterContext context, int cbufSlot, int cbufOffset) =>
            Cbuf(cbufSlot, cbufOffset);

        public static Operand GetSrcImm(EmitterContext context, int imm) => Const(imm);

        public static Operand GetSrcReg(EmitterContext context, int reg) => Register(reg, RegisterType.Gpr);

"#;

fn section(source: &mut String, first: &str, last: &str, replacement: &str) -> Result<()> {
    let begin = source.find(first).context("Missing float adapter start")?;
    let end = source[begin..]
        .find(last)
        .context("Missing float adapter end")?;
    source.replace_range(begin..begin + end, replacement);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    let dir = shader.join("Instructions");
    let cmp_path = dir.join("InstEmitFloatComparison.cs");
    let arithmetic_path = dir.join("InstEmitFloatArithmetic.cs");
    let helper_path = dir.join("InstEmitHelper.cs");
    let mut cmp = pinned(
        &cmp_path,
        "9b5c3645a3c259c9c39f2ce4dc0b6d9d13ee6718ed40aa96a77c8d64fc22ce7d",
    )?;
    let arithmetic = pinned(
        &arithmetic_path,
        "a3bdc21bddec5495d4fb7e9c4be72cca7d8bf18ea8bc10798a6e0922e0d6d39d",
    )?;
    let mut helper = pinned(
        &helper_path,
        "a7ad5e3724237ed6d591214e129a066ba5843890d204c9aa85042de3ffd480d4",
    )?;

    let start = cmp
        .find("        private static Operand GetFPComparison(")
        .context("Missing managed FP comparison")?;
    cmp.replace_range(start.., COMPARISON);
    let mut arithmetic = arithmetic.replace(
        "HalfAdd, HalfMul, HalfFma",
        "HalfAdd, HalfMul, HalfFma, RegisterPair, ImmediatePair, BankPair,\n            AlignedConstant, InvertedPredicate",
    );
    section(
        &mut arithmetic,
        "                    case FloatStep.Register:",
        "                    case FloatStep.Move:",
        FLOAT_INPUTS,
    )?;
    section(
        &mut helper,
        "        public static Operand GetSrcCbuf(",
        "        public static void SetDest(",
        SOURCES,
    )?;
    // Flow, warp and memory planning removed the final users of the
    // predicate, carry, overflow, and subword-extension wrappers.
    section(
        &mut helper,
        "        public static Operand GetCF(",
        "        public static Operand GetDest(",
        "",
    )?;
    let extensions = helper
        .find("        public static Operand SignExtendTo32(")
        .context("Missing Maxwell extension helpers")?;
    helper.replace_range(extensions.., "    }\n}\n");
    fs::write(cmp_path, cmp)?;
    fs::write(arithmetic_path, arithmetic)?;
    fs::write(helper_path, helper)?;
    Ok(())
}
