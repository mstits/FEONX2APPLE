// SPDX-License-Identifier: MIT
//! Keep the managed IR owners and the FP helper still shared with
//! Ampere. Maxwell delegates consume the Rust plan attached to their op.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        public static void DsetR(EmitterContext context) => EmitComparison(context);
        public static void DsetI(EmitterContext context) => EmitComparison(context);
        public static void DsetC(EmitterContext context) => EmitComparison(context);
        public static void DsetpR(EmitterContext context) => EmitComparison(context);
        public static void DsetpI(EmitterContext context) => EmitComparison(context);
        public static void DsetpC(EmitterContext context) => EmitComparison(context);
        public static void FcmpR(EmitterContext context) => EmitComparison(context);
        public static void FcmpI(EmitterContext context) => EmitComparison(context);
        public static void FcmpC(EmitterContext context) => EmitComparison(context);
        public static void FcmpRc(EmitterContext context) => EmitComparison(context);
        public static void FsetR(EmitterContext context) => EmitComparison(context);
        public static void FsetI(EmitterContext context) => EmitComparison(context);
        public static void FsetC(EmitterContext context) => EmitComparison(context);
        public static void FsetpR(EmitterContext context) => EmitComparison(context);
        public static void FsetpI(EmitterContext context) => EmitComparison(context);
        public static void FsetpC(EmitterContext context) => EmitComparison(context);
        public static void Hset2R(EmitterContext context) => EmitComparison(context);
        public static void Hset2I(EmitterContext context) => EmitComparison(context);
        public static void Hset2C(EmitterContext context) => EmitComparison(context);
        public static void Hsetp2R(EmitterContext context) => EmitComparison(context);
        public static void Hsetp2I(EmitterContext context) => EmitComparison(context);
        public static void Hsetp2C(EmitterContext context) => EmitComparison(context);

        public static void IcmpR(EmitterContext context) => EmitComparison(context);
        public static void IcmpI(EmitterContext context) => EmitComparison(context);
        public static void IcmpC(EmitterContext context) => EmitComparison(context);
        public static void IcmpRc(EmitterContext context) => EmitComparison(context);
        public static void IsetR(EmitterContext context) => EmitComparison(context);
        public static void IsetI(EmitterContext context) => EmitComparison(context);
        public static void IsetC(EmitterContext context) => EmitComparison(context);
        public static void IsetpR(EmitterContext context) => EmitComparison(context);
        public static void IsetpI(EmitterContext context) => EmitComparison(context);
        public static void IsetpC(EmitterContext context) => EmitComparison(context);

        [System.Runtime.CompilerServices.InlineArray(36)]
        private struct ComparisonOperands { private Operand _item; }

        private static void EmitComparison(EmitterContext context)
        {
            ReadOnlySpan<int> plan = context.Plan;
            if (plan.IsEmpty) throw new InvalidOperationException("Missing Maxwell comparison plan");
            ComparisonOperands values = default;
            for (int i = 0; i < plan.Length; i++)
            {
                int word = plan[i];
                int a = (word >> 8) & 255, b = (word >> 16) & 255, c = word >>> 24;
                Instruction inst = (Instruction)(word & 255);
                switch ((int)inst)
                {
                    case 240: values[i] = Register(a, (RegisterType)b); break;
                    case 241: values[i] = Const(word >> 8); break;
                    case 243: values[i] = Cbuf(a & 31, word >>> 13); break;
                    case 244: context.Copy(Register(b, (RegisterType)c), values[a]); break;
                    case 248: values[i] = Const(word & ~255); break;
                    case (int)Instruction.ConditionalSelect:
                        values[i] = context.ConditionalSelect(values[a], values[b], values[c]);
                        break;
                    case (int)Instruction.UnpackHalf2x16:
                        values[i] = b == 0 ? context.UnpackHalf2x16Low(values[a]) : context.UnpackHalf2x16High(values[a]);
                        break;
                    default:
                        Instruction typed = inst | (Instruction)(c << 16);
                        values[i] = inst is Instruction.Absolute or Instruction.Negate or Instruction.IsNan or Instruction.BitwiseNot
                            ? context.Add(typed, Local(), values[a])
                            : context.Add(typed, Local(), values[a], values[b]);
                        break;
                }
            }
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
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
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
    ] {
        pinned(&shader.join(file), digest)?;
    }
    let dir = shader.join("Instructions");
    let integer = dir.join("InstEmitIntegerComparison.cs");
    let float = dir.join("InstEmitFloatComparison.cs");
    pinned(
        &integer,
        "ee1eb5105f2b9110e3f99e436ca6567bccfc388f004e09a024c8fd1399e3d8a5",
    )?;
    let mut source = pinned(
        &float,
        "256a9e5c96ae4e973fdab755e9055b31a412a1c6443c888c7dc6ae43f2f59c80",
    )?;
    let start = source
        .find("        public static void DsetR")
        .context("Missing comparison emitter")?;
    let end = source
        .find("        private static Operand GetFPComparison(")
        .context("Missing shared FP comparison helper")?;
    source.replace_range(start..end, BRIDGE);
    fs::write(float, source)?;
    fs::remove_file(integer)?;
    Ok(())
}
