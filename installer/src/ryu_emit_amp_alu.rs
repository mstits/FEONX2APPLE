// SPDX-License-Identifier: MIT
//! Install the Ampere ALU plan reader after registration and LOP3 adaptation.
//! The Rust dispatcher supplies one immutable slice per decoded instruction.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [System.Runtime.CompilerServices.InlineArray(160)]
        private struct AluSlots { private Operand _first; }

        private static void EmitAmpereAlu(EmitterContext context)
        {
            ReadOnlySpan<int> plan = context.Plan;
            AmpereOp x = new(context.CurrOp);
            bool u = (plan[0] & 1) != 0;
            ASrc sa = default, sb = default, sc = default;
            if ((plan[0] & 2) != 0)
                (sa, sb, sc) = AAluSrcs(context, x, u, abs: (plan[0] & 4) == 0);
            ASrc Source(int i) => i == 0 ? sa : i == 1 ? sb : sc;

            AluSlots v = default;
            Operand second = null;
            for (int i = 1; i < plan.Length; i += 2)
            {
                int op = plan[i], arg = plan[i+1], slot = (i+1)/2;
                int a = arg & 255, b = (arg >> 8) & 255, c = (arg >> 16) & 255, d = (int)((uint)arg >> 24);
                switch (op)
                {
                    case -1: v[slot] = Const(arg); break;
                    case -2: v[slot] = AGet(context, Source(arg)); break;
                    case -3: v[slot] = AGetHigh(context, Source(arg)); break;
                    case -4: v[slot] = AFloat(context, Source(arg)); break;
                    case -5: v[slot] = ADouble(context, Source(arg)); break;
                    case -6: v[slot] = Register(arg, RegisterType.Gpr); break;
                    case -7: v[slot] = APredReg(arg & 7, (arg & 8) != 0); break;
                    case -8: context.Copy(ADestReg(b, u), v[a]); break;
                    case -9: ASetPred(context, b, v[a], u); break;
                    case -10: throw AFail(context, AluError(x, arg));
                    case -11: v[slot] = EmitPrmtValue(context, v[a], v[b], v[c], (PMode)d); break;
                    case -12: v[slot] = Lop3Expression.GetFromTruthTable(context, v[a], v[b], v[c], d); break;
                    case -13: v[slot] = Lop3Expression.PredLut(context, v[a], v[b], v[c], d); break;
                    case -14: v[slot] = FPFlushSigned(context, v[a], true); break;
                    case -15: v[slot] = context.FPSaturate(v[a]); break;
                    case -16: v[slot] = FPApplyFmz(context, true, v[a], v[b], v[c], v[d]); break;
                    case -17: v[slot] = FPAddRounded(context, (RoundMode)c, v[a], v[b]); break;
                    case -18:
                        v[slot] = v[a];
                        if (v[a].AsgOp is Operation mul)
                            mul.FmulRzFlags = (FmulRzFlags)(1 | b << 1 | c << 2);
                        break;
                    case -19: v[slot] = FPMultiplyRounded(context, (RoundMode)d, v[a], v[b], v[c]); break;
                    case -20: v[slot] = FPFusedMultiplyAddRounded(context, (RoundMode)d, v[a], v[b], v[c]); break;
                    case -21: SetDest(context, v[a], x.Rd, isFP64: true); break;
                    case -22: v[slot] = FPMinMax(context, v[a], v[b], v[c]); break;
                    case -23: (v[slot], second) = FlushDenormalForCompare(context, v[a], v[b], true); break;
                    case -24: v[slot] = second; break;
                    case -25:
                        v[slot] = GetFPComparison(context, (FComp)c, v[a], v[b], d == 0 ? Instruction.FP32 : Instruction.FP64);
                        break;
                    case -26: v[slot] = AHalfLanes(context, sb, arg)[0]; break;
                    case -27: v[slot] = context.UnpackDouble2x32High(v[a]); break;
                    case -28: v[slot] = b == 0 ? context.UnpackHalf2x16Low(v[a]) : context.UnpackHalf2x16High(v[a]); break;
                    case -29: v[slot] = context.FPAbsNeg(v[a], sb.Abs, sb.Neg); break;
                    case -30:
                        EmitF2F(context, (DstFmt)b, (DstFmt)c, IntegerRound.Pass, v[a], x.Rd, d != 0 && sb.Abs, d != 0 && sb.Neg, false);
                        break;
                    case -31:
                        EmitF2I(context, (DstFmt)b, (IDstFmt)c, (RoundMode2)d, v[a], x.Rd, b == 2 && sb.Abs, b == 2 && sb.Neg);
                        break;
                    case -32: EmitI2F(context, (ISrcFmt)b, (DstFmt)c, v[a], (ByteSel)d, x.Rd, false, false); break;
                    case -35: context.Copy(v[a], v[b]); break;
                    case -33:
                    case -34:
                        Operand[] pair = op == -33
                            ? AHalfLanes(context, Source(a).WithMods((b & 8) != 0, (b & 4) != 0), b & 3)
                            : AHalfFlush(context, [v[a], v[b]]);
                        v[slot] = pair[0];
                        second = pair[1];
                        break;
                    default:
                        v[slot] = d != 0 ? context.Add((Instruction)op, Local(), v[a], v[b], v[c], v[d])
                            : c != 0 ? context.Add((Instruction)op, Local(), v[a], v[b], v[c])
                            : b != 0 ? context.Add((Instruction)op, Local(), v[a], v[b])
                            : context.Add((Instruction)op, Local(), v[a]);
                        break;
                }
            }
        }

        private static string AluError(AmpereOp x, int error) => error switch
        {
            1 => "IMAD predicate output",
            2 => "IMAD.WIDE negation",
            3 => "IMAD.HI negation",
            4 => "IDP modifiers",
            5 => "VABSDIFF predicate field or modifiers",
            6 => $"I2I form {x.Form}",
            7 => $"I2I with fields 60..63 = {(x.Form != 4 ? x.Bits(60, 64) : 0)}, 72..75 = {x.Bits(72, 76)}, 78..90 = {x.Bits(78, 91)}",
            8 => $"PRMT mode {x.Bits(72, 75)}",
            9 => "FLO predicate output",
            10 => $"PLOP3.SIGN with fields 16..23 = 0x{x.Bits(16, 24):x}, 40..63 = 0x{x.Bits(40, 64):x}, 80 = {(x.Bit(80) ? 1 : 0)}, pd1 = {x.Bits(84, 87)}, 87..90 = 0x{x.Bits(87, 91):x}",
            11 => "UP2UR with a merge source or a mask past the predicates",
            12 => "FMUL scale 0",
            13 => "MUFU.F16 RCP64H / RSQ64H",
            14 => $"MUFU op {x.Bits(74, 80)}",
            15 => "FRND of a float that is not 16-bit, 32-bit or 64-bit, or to another size",
            16 => "F2F size",
            17 => "F2I 64-bit size",
            18 => "F2I from a float that is neither 16-bit nor 32-bit",
            19 => $"F2I to a {8 << x.Bits(75, 77)}-bit integer",
            20 => "I2F from 64 bits to something other than an F32 or F64",
            21 => "I2F from a 64-bit immediate",
            22 => "I2F size",
            23 => "I2F byte select of a 32-bit source",
            24 => "F2FP bit 72",
            25 => "F2IP form",
            26 => "BF16 half pair",
            _ => throw new InvalidOperationException("Unknown Ampere ALU error")
        };

"#;

fn lower(source: &str) -> Result<String> {
    // Registration has already been consumed by ryu_ampere. Preserve the
    // delegates and all public emitter symbols referenced by AmpereRows.
    let (head, rest) = source
        .split_once("        public static void RegisterAmpereAlu(")
        .context("Missing Ampere ALU registrations")?;
    let start = rest
        .find("        private static bool AUniform(")
        .context("Missing uniform helper")?;
    let mut body = &rest[start..];
    let mut output = format!("{head}{BRIDGE}");
    let mut count = 0;
    for (begin, end) in [
        ("// ---- float ----", "// ---- packed halves ----"),
        (
            "// The swizzle fields:",
            "// The sources of a two-source half-pair operation",
        ),
        (
            "// The result: two halves packed",
            "private static int AHalf2Mod(",
        ),
        ("private static bool ATryHalf2Binary(", "// ---- moves ----"),
        ("public static void AR2ur(", "public static void ACs2r("),
        ("public static void AFswzadd(", "// 0x80d:"),
        ("// IADD3 Rd,", "public static void APixelCovered("),
        ("// UP2UR URd,", "// VOTE Rd,"),
    ] {
        let start = body
            .find(&format!("        {begin}"))
            .with_context(|| format!("Missing Ampere ALU {begin}"))?;
        output.push_str(&body[..start]);
        body = &body[start..];
        let finish = body
            .find(&format!("        {end}"))
            .with_context(|| format!("Missing Ampere ALU boundary {end}"))?;
        for line in body[..finish]
            .lines()
            .filter(|l| l.starts_with("        public static void "))
        {
            ensure!(
                line.ends_with("(EmitterContext context)"),
                "Unexpected Ampere ALU signature"
            );
            output.push_str(line);
            output.push_str(" => EmitAmpereAlu(context);\n");
            count += 1;
        }
        output.push('\n');
        body = &body[finish..];
    }
    ensure!(count == 49, "Unexpected Ampere ALU handler count {count}");
    output.push_str(body);
    Ok(output)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    pinned(
        &shader.join("Decoders/AmpereOp.cs"),
        "7c18fec6e7a7b5327a2a17ab131f66ee793327d448369b8242afe22eb5197975",
    )?;
    let path = shader.join("Instructions/InstEmitAmpereAlu.cs");
    let source = pinned(
        &path,
        "47b2b08fdb92615e1cbd23e9f35e39c7f912a61cdcdd9692c1a021eb13127997",
    )?;
    fs::write(path, lower(&source)?)?;
    Ok(())
}
