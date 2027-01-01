// SPDX-License-Identifier: MIT
//! Share the packed move reader across both architectures. Rust selects
//! the register, subgroup operations and branches. Managed replay supplies
//! the live stage, topology, compute dimensions and host subgroup size.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const EXTRA: &str = r#"                    case 230:
                        bool active = a switch
                        {
                            1 => subgroup <= 32,
                            2 => subgroup == 64,
                            3 => subgroup > 32 && subgroup != 64,
                            4 => subgroup > 32,
                            5 => context.TranslatorContext.Stage == ShaderStage.Fragment,
                            6 => context.TranslatorContext.UsesDirectCbe,
                            7 => context.TranslatorContext.Stage is ShaderStage.TessellationControl or ShaderStage.TessellationEvaluation,
                            8 => context.TranslatorContext.Stage is not (ShaderStage.Compute or ShaderStage.Fragment or ShaderStage.TessellationControl or ShaderStage.TessellationEvaluation),
                            9 => context.TranslatorContext.RayTracingProgram != null,
                            _ => throw new InvalidOperationException("Bad move condition")
                        };
                        if (!active) i += b;
                        break;
                    case 231: values[a] = values[b]; break;
                    case 232: subgroup = context.TranslatorContext.GpuAccessor.QueryHostSubgroupSize(); break;
                    case 233:
                        var defs = context.TranslatorContext.Definitions;
                        values[dest] = Const(a == 0 ? defs.InputTopology.InputVertexCount << 16
                            : a == 1 ? defs.ComputeLocalSizeX : defs.ComputeLocalSizeX * defs.ComputeLocalSizeY);
                        break;
                    case 234: values[dest] = Register(a, RegisterType.UniformPredicate); break;
                    case 235: context.Copy(Register(a, RegisterType.Uniform), values[b]); break;
                    case 236:
                        var (sa, sb, sc) = AAluSrcs(context, new AmpereOp(context.CurrOp), a != 0, fields: words[++i]);
                        if (b > 6) throw AFail(context, $"PRMT mode {b}");
                        values[77] = AGet(context, sa);
                        values[78] = AGet(context, sb);
                        values[79] = AGet(context, sc);
                        break;
                    case 237: context.TranslatorContext.GpuAccessor.Log($"Invalid vote operation: {a}."); break;
                    case 238: values[c] = context.ConditionalSelect(values[a], values[b], values[c]); break;
                    case 244: values[dest] = EmitLoadSubgroupLaneId(context); break;
                    case (int)Instruction.Ballot: values[dest] = context.Ballot(values[a], b); break;
                    case (int)Instruction.Load:
                        values[dest] = b == 0 ? context.Load(StorageKind.Input, (IoVariable)a)
                            : context.Load(StorageKind.Input, (IoVariable)a, null, Const(b - 1));
                        break;"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let instructions = shader.join("Instructions");
    let moves = instructions.join("InstEmitMove.cs");
    let warp = instructions.join("InstEmitWarp.cs");
    let source = crate::pinned(
        &moves,
        "f90115da1040a00e9b77631fd97e6b6bf474918ad4cb2100f50ce3e33d435632",
    )?;
    let ops = crate::pinned(
        &warp,
        "6df68350fde02a2dc6dfa595fdc385ba670497f602c2d1e7f1535252799457e7",
    )?;
    for (path, digest) in [
        (
            "Decoders/InstDecoders.cs",
            "9de7e242e729b2f518edfb860a07ef772522bd59fcc96385515c3f8aaedc0d9a",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
    ] {
        crate::pinned(&shader.join(path), digest)?;
    }
    let (head, _) = source
        .split_once("        private static Operand EmitSReg(")
        .context("SReg entry")?;
    let lane = source
        .find("        private static Operand EmitLoadSubgroupLaneId")
        .context("Lane read")?;
    let end = source
        .find("        private static Operand EmitLoadSubgroupMask")
        .context("Mask read")?;
    let mut output = head
        .replace(
            " S2r(EmitterContext context) => EmitMove(context);",
            " S2r(EmitterContext context) => EmitLongMove(context);",
        )
        .replace(
            "            ReadOnlySpan<int> words = context.Plan;",
            "            int subgroup = 0;\n            ReadOnlySpan<int> words = context.Plan;",
        )
        .replace(
            "                    case 244: values[dest] = EmitSReg(context, (SReg)data); break;",
            EXTRA,
        );
    output.push_str(&source[lane..end]);
    let start = ops
        .find("        public static void Fswzadd")
        .context("FSWZADD")?;
    let shuffle = ops
        .find("            var (result, valid) =")
        .context("SHFL")?;
    output.push_str(&ops[start..shuffle]);
    output.push_str(r#"            var (result, valid) = c.Add((Instruction)p[4], (Local(), Local()), a, b, mask);
            c.Copy(GetDest(p[0]), result);
            c.Copy(pred, valid);
        }

        public static void Vote(EmitterContext c) => EmitLongMove(c);
    }
}
"#);
    fs::write(moves, output)?;
    fs::remove_file(warp)?;
    Ok(())
}
