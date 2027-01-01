// SPDX-License-Identifier: MIT
//! Complete the switch from per-opcode managed views to the Rust emission
//! batch. Keep the public emitter names, diagnostics and predication paths.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const CONDITIONS: &str = r#"        public static void Cset(EmitterContext context) => SetCondition(context, false);
        public static void Csetp(EmitterContext context) => SetCondition(context, true);

        private static void SetCondition(EmitterContext context, bool predicates)
        {
            var p = context.Plan;
            var value = GetCondition(context);
            var other = predicates ? context.BitwiseNot(value) : null;
            var src = GetPredicate(context, p[1], p[2] != 0);
            value = GetPredLogicalOp(context, (BoolOp)p[3], value, src);
            if (predicates)
            {
                other = GetPredLogicalOp(context, (BoolOp)p[3], other, src);
                context.Copy(Register(p[4], RegisterType.Predicate), value);
                context.Copy(Register(p[5], RegisterType.Predicate), other);
            }
            else
            {
                var dest = GetDest(p[4]);
                context.Copy(dest, p[5] != 0 ? context.ConditionalSelect(value, ConstF(1), Const(0)) : value);
            }
        }

        private static Operand GetCondition(EmitterContext context)
        {
            int code = context.Plan[0];
            return Read(context, ref code);

            static Operand Read(EmitterContext c, ref int code)
            {
                int token = code & 15;
                code >>= 4;
                return token switch
                {
                    1 => GetNF(),
                    2 => GetZF(),
                    3 => GetCF(),
                    4 => GetVF(),
                    5 => Const(IrConsts.True),
                    6 => Const(IrConsts.False),
                    7 => c.BitwiseAnd(Read(c, ref code), Read(c, ref code)),
                    8 => c.BitwiseOr(Read(c, ref code), Read(c, ref code)),
                    9 => c.BitwiseExclusiveOr(Read(c, ref code), Read(c, ref code)),
                    10 => c.BitwiseNot(Read(c, ref code)),
                    _ => throw new System.InvalidOperationException("Invalid Maxwell condition."),
                };
            }
        }
    }
}
"#;

const MATH: &str = r#"        public static void RroR(EmitterContext c) => EmitRro(c, GetSrcReg(c, c.Plan[1]));
        public static void RroI(EmitterContext c) => EmitRro(c, GetSrcImm(c, c.Plan[1]));
        public static void RroC(EmitterContext c) => EmitRro(c, GetSrcCbuf(c, c.Plan[2], c.Plan[1]));

        private static void EmitRro(EmitterContext c, Operand src)
        {
            var p = c.Plan;
            var result = c.FPAbsNeg(src, p[3] != 0, p[4] != 0);
            c.Copy(GetDest(p[0]), result);
        }

        public static void Mufu(EmitterContext c)
        {
            var p = c.Plan;
            var x = c.FPAbsNeg(GetSrcReg(c, p[1]), p[2] != 0, p[3] != 0);
            var op = (MufuOp)p[4];
            var value = op switch
            {
                MufuOp.Cos => c.FPCosine(x),
                MufuOp.Sin => c.FPSine(x),
                MufuOp.Ex2 => c.FPExponentB2(x),
                MufuOp.Lg2 => c.FPLogarithmB2(x),
                MufuOp.Rcp => c.FPReciprocal(x),
                MufuOp.Rsq => c.FPReciprocalSquareRoot(x),
                MufuOp.Rcp64h => c.UnpackDouble2x32High(c.FPReciprocal(c.PackDouble2x32(OperandHelper.Const(0), x), Instruction.FP64)),
                MufuOp.Rsq64h => c.UnpackDouble2x32High(c.FPReciprocalSquareRoot(c.PackDouble2x32(OperandHelper.Const(0), x), Instruction.FP64)),
                MufuOp.Sqrt => c.FPSquareRoot(x),
                _ => null,
            };
            if (value == null) c.TranslatorContext.GpuAccessor.Log($"Invalid MUFU operation \"{op}\".");
            c.Copy(GetDest(p[0]), c.FPSaturate(value ?? x, p[5] != 0));
        }
    }
}
"#;

const WARP: &str = r#"        public static void Fswzadd(EmitterContext c)
        {
            var p = c.Plan;
            var a = GetSrcReg(c, p[1]);
            var b = GetSrcReg(c, p[2]);
            var dest = GetDest(p[0]);
            c.Copy(dest, c.FPSwizzleAdd(a, b, p[3]));
            InstEmitAluHelper.SetFPZnFlags(c, dest, p[4] != 0);
        }

        public static void Shfl(EmitterContext c)
        {
            var p = c.Plan;
            var pred = Register(p[5], RegisterType.Predicate);
            var a = GetSrcReg(c, p[1]);
            var b = p[2] < 0 ? Const(~p[2]) : GetSrcReg(c, p[2]);
            var mask = p[3] < 0 ? Const(~p[3]) : GetSrcReg(c, p[3]);
            var (result, valid) = (ShflMode)p[4] switch
            {
                ShflMode.Idx => c.Shuffle(a, b, mask),
                ShflMode.Up => c.ShuffleUp(a, b, mask),
                ShflMode.Down => c.ShuffleDown(a, b, mask),
                _ => c.ShuffleXor(a, b, mask),
            };
            c.Copy(GetDest(p[0]), result);
            c.Copy(pred, valid);
        }

        public static void Vote(EmitterContext c)
        {
            var p = c.Plan;
            var pred = GetPredicate(c, p[1], p[2] != 0);
            var mode = (VoteMode)p[3];
            var result = EmitVote(c, mode, pred);
            if (result != null) c.Copy(Register(p[4], RegisterType.Predicate), result);
            else c.TranslatorContext.GpuAccessor.Log($"Invalid vote operation: {mode}.");
            if (p[0] != RegisterConsts.RegisterZeroIndex) c.Copy(GetDest(p[0]), EmitBallot(c, pred));
        }

"#;

const BARRIERS: &str = r#"        public static void Bar(EmitterContext context)
        {
            var mode = (BarOp)context.Plan[0];
            if (mode == BarOp.Sync) context.Barrier();
            else context.TranslatorContext.GpuAccessor.Log($"Invalid barrier mode: {mode}.");
        }

        public static void Depbar(EmitterContext context) { }

        public static void Membar(EmitterContext context)
        {
            if (context.Plan[0] != 0) context.GroupMemoryBarrier();
            else context.MemoryBarrier();
        }
    }
}
"#;

fn discard_views(text: &str, expected: usize) -> Result<String> {
    let mut count = 0;
    let mut output = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with("context.GetOp<Inst") {
            count += 1;
            continue;
        }
        if line.is_empty() && output.ends_with("{\n") {
            continue;
        }
        output.push_str(line);
        output.push('\n');
    }
    ensure!(
        count == expected,
        "Unexpected number of discarded decode views"
    );
    Ok(output)
}

// Exact signatures in the pinned source. The batch planners now construct
// these operations directly. Keep similarly named Ampere overloads intact.
fn retire(source: &mut String, signature: &str, expected: usize) -> Result<()> {
    let mut ranges = Vec::new();
    for (start, _) in source.match_indices("        public static ") {
        let declaration = &source[start..];
        if !declaration.lines().next().unwrap().contains(signature) {
            continue;
        }
        let close = "\n        }\n";
        let end = declaration
            .find(close)
            .context("Unterminated emitter helper")?
            + close.len();
        ensure!(
            !declaration[..end].contains("\n        public static "),
            "Overlapping emitter methods"
        );
        let comment = "        // nxnative: Ampere MUFU.TANH\n";
        let begin = if source[..start].ends_with(comment) {
            start - comment.len()
        } else {
            start
        };
        let blank = usize::from(declaration[end..].starts_with('\n'));
        ranges.push(begin..start + end + blank);
    }
    ensure!(
        ranges.len() == expected,
        "Unexpected overloads for {signature}"
    );
    for range in ranges.into_iter().rev() {
        source.replace_range(range, "");
    }
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let root = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let dec = root.join("Decoders");
    let emit = root.join("Instructions");
    let fields = dec.join("InstDecoders.cs");
    let op = dec.join("InstOp.cs");
    let src = pinned(
        &fields,
        "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
    )?;
    let inst = pinned(
        &op,
        "fbdc111a58fb7ebb48c430b28cdd54bc10e9243e057e26456713268ff7bca13e",
    )?;
    pinned(
        &dec.join("Decoder.cs"),
        "637eaa802a01769829688570808b58f7e104d5ea8f32831624ae9c3e6a8ba9b4",
    )?;
    let decls = src
        .split_once("    readonly struct InstAl2p")
        .context("Missing Maxwell declarations")?
        .0;
    ensure!(
        src.matches("    readonly struct Inst").count() == 292,
        "Unexpected Maxwell views"
    );
    let inst = inst
        .replace(
            "public readonly bool IsAmpere;",
            "public readonly ushort Row;\n        public readonly bool IsAmpere;",
        )
        .replace(
            "ulong rawOpCode, InstName name",
            "ulong rawOpCode, ushort row, InstName name",
        )
        .replace(
            "RawOpCodeHi = 0;",
            "RawOpCodeHi = 0;\n            Row = row;",
        );
    let mut patches = Vec::new();
    for (file, pin, method, body) in [
        (
            "ConditionCode",
            "03fcbb96a26e8b4c209d89f82d96b7779e93e31cf677607a88f4be6481c7f1e4",
            "Cset",
            CONDITIONS,
        ),
        (
            "Warp",
            "1e7a5705759842f895915d90d26d26f0fccab202f12dfd5c30246815dc3758fe",
            "Fswzadd",
            WARP,
        ),
        (
            "Multifunction",
            "dac23a91a76af85d172b6efa095ec59a7978fd310b8de60b465e5c4b2b6895cc",
            "RroR",
            MATH,
        ),
        (
            "Barrier",
            "fa25a3abc08088fa652e713091d420a5050c73616f52141e9e7af19de9103d55",
            "Bar",
            BARRIERS,
        ),
    ] {
        let path = emit.join(format!("InstEmit{file}.cs"));
        let text = pinned(&path, pin)?;
        let start = text
            .find(&format!("        public static void {method}("))
            .context("Missing Maxwell instruction emitter")?;
        let end = if file == "Warp" {
            text.find("        private static Operand EmitVote(")
                .context("Missing shared Ampere vote")?
        } else {
            text.len()
        };
        patches.push((path, format!("{}{}{}", &text[..start], body, &text[end..])));
    }
    // GetOp<T>() was a pure reinterpretation. Preserve every unimplemented
    // instruction's original log plus RAM and SAM operations unchanged.
    for (name, pin, count) in [
        (
            "InstEmit",
            "e9c5d58ef79b0956b85e9f5355c663736d7bd6aab28c352b47cc65bbc91a8f94",
            42,
        ),
        (
            "InstEmitNop",
            "f806f9b3c9ef4a7feee828e00c3efe4a86984ebbc4e9a9a2e616dd4dd1a03ba7",
            1,
        ),
        (
            "InstEmitFlowControl",
            "a05a637abf3d7c41adfcfdb84bae8d3e9d58c51e04d8e82af18d56f21d49c401",
            10,
        ),
    ] {
        let path = emit.join(format!("{name}.cs"));
        let mut text = discard_views(&pinned(&path, pin)?, count)?;
        if name == "InstEmitFlowControl" {
            text = text
                .replace("            InstBrx op = context.GetOp<InstBrx>();\n", "")
                .replace("Register(op.SrcA,", "Register(context.Plan[0],")
                .replace(
                    "            InstExit op = context.GetOp<InstExit>();\n\n",
                    "",
                )
                .replace("op.Ccc == Ccc.T", "context.Plan[0] == 5")
                .replace(
                    "GetCondition(context, op.Ccc, IrConsts.False)",
                    "GetCondition(context)",
                )
                .replace("GetCondition(context, opCond.Ccc)", "GetCondition(context)");
        }
        patches.push((path, text));
    }
    let helper = emit.join("InstEmitHelper.cs");
    let mut text = pinned(
        &helper,
        "2c7b3c3b0651d2232c9f1f2f126ca923ae5b898d0ac623c3a0d2c7a2f1503d02",
    )?;
    retire(&mut text, " GetHalfSrc(", 4)?;
    for name in [
        " FPAbsNeg(",
        " GetHalfUnpacked(",
        " GetHalfPacked(",
        " GetHalfDest(",
        " Imm16ToSInt(",
        " Imm20ToFloat(",
        " Imm20ToSInt(",
        " Imm24ToSInt(",
    ] {
        retire(&mut text, name, 1)?;
    }
    patches.push((helper, text));
    let helper = emit.join("InstEmitAluHelper.cs");
    let mut text = pinned(
        &helper,
        "727ac1727eb8fa9b576433c1eee206bd1f0e0a6fc908565ffdceef324d71308d",
    )?;
    for name in [
        " GetIntMin(ISrcDstFmt",
        " GetIntMax(ISrcDstFmt",
        " Extend(",
        " NegateLong(",
    ] {
        retire(&mut text, name, 1)?;
    }
    patches.push((helper, text));
    let insts = root.join("Translation/EmitterContextInsts.cs");
    let mut text = pinned(
        &insts,
        "65164c9653884e4edf59fcdd5239b75ba80b059503c51e1aef4d0214c91e7fc9",
    )?;
    for name in [
        " AtomicAdd(",
        " AtomicMaxS32(",
        " AtomicMaxU32(",
        " AtomicMinS32(",
        " AtomicMinU32(",
        " AtomicSwap(",
    ] {
        retire(&mut text, name, 2)?;
    }
    for name in [
        " BitCount(",
        " BitfieldReverse(",
        " FindLSB(",
        " FindMSBS32(",
        " FindMSBU32(",
        " FPModulo(",
        " FPHyperbolicTangent(",
        " ICompareGreaterOrEqual(",
        " ICompareLessOrEqual(",
        " ICompareLessOrEqualUnsigned(",
        " IMinimumS32(",
        " MultiplyHighS32(",
        " MultiplyHighU32(",
    ] {
        retire(&mut text, name, 1)?;
    }
    patches.push((insts, text));
    for (path, text) in patches {
        fs::write(path, text)?;
    }
    fs::write(fields, format!("{}\n}}\n", decls.trim_end()))?;
    fs::write(op, inst)?;
    Ok(())
}
