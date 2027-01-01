// SPDX-License-Identifier: MIT
//! Extend the post-B28 ALU reader with runtime metadata operations. All
//! arithmetic, address selection, subword extraction and writes are planned
//! by Rust. Keep the existing delegate names consumed by the Ampere table.

use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const CASES: &str = r#"                    case -36:
                        if (ALogicalMoveSource(context) is Operand logical)
                        {
                            context.Copy(ADestReg(arg, u), logical);
                            return;
                        }
                        break;
                    case -37:
                        if (context.TranslatorContext.Definitions.Stage != (arg == 30 ? ShaderStage.Vertex : ShaderStage.Fragment))
                            throw AFail(context, AluError(x, arg));
                        break;
                    case -38:
                        v[slot] = context.Load(StorageKind.Input, arg == 3 ? IoVariable.SampleId : IoVariable.HelperInvocation);
                        break;
                    case -39: v[slot] = Register(arg, RegisterType.Uniform); break;
                    case -40:
                        var (bank, offset) = AMapC0(context, arg >> 16, arg & 65535);
                        v[slot] = Const(bank);
                        second = Const(offset);
                        break;
                    case -41: banks = ARuntimeBanks(context, arg); break;
                    case -42: v[slot] = EmitLoadConstant(context, v[a], v[b], banks); break;
                    case -43: v[slot] = ABindlessConstant(context, b & 63, v[a], arg >> 14); break;
                    case -51: (sa, sb, sc) = AAluSrcs(context, x, false, neg: false, abs: false); break;
"#;

const ERRORS: &str = r#"            27 => $"constant load size {x.Bits(73, 76)}",
            28 => $"0x582 form (bindless bit {(x.Bit(91) ? 1 : 0)}, size {x.Bits(73, 76)})",
            29 => "LDC with a bindless bank or the .IL address mode",
            30 => "a 0x80d not of the guard band cull",
            31 => $"0x925 form {x.Bits(78, 81)} outside a covered pixel's or sample index read in a pixel shader",
            32 => "BF16 .F32 source swizzle",
            41 => "HMNMX2 .F32 / .XORSIGN",
            42 => "HMNMX2 .BF16 .FTZ",
"#;

fn lower(source: &str) -> Result<String> {
    let (reader, methods) = source
        .split_once("        private static bool AUniform(")
        .context("Missing Ampere helper boundary")?;
    let (start, tail) = reader
        .split_once("                    case -30:")
        .context("Missing Ampere conversion reader")?;
    let (_, tail) = tail
        .split_once("                    case -35:")
        .context("Missing Ampere register reassignment")?;
    let mut out = String::with_capacity(source.len());
    for line in start.lines() {
        if line.contains("case -11:") || line.contains("case -26:") {
            continue;
        }
        if line.contains("Operand second = null;") {
            out.push_str("            uint? banks = null;\n");
        }
        out.push_str(&line.replace(
            "GetFPComparison(context, (FComp)c,",
            "GetFPComparison(context, c,",
        ));
        out.push('\n');
    }
    out.push_str(CASES);
    out.push_str("                    case -35:");
    let (reassign, tail) = tail
        .split_once("                    case -33:")
        .context("Missing half-pair reader")?;
    out.push_str(reassign);
    let (_, tail) = tail
        .split_once("                    default:")
        .context("Missing ALU fallback")?;
    out.push_str("                    default:");
    for line in tail.lines() {
        if line.contains("8 => $\"PRMT mode") {
            continue;
        }
        if line.contains("_ => throw new InvalidOperationException(") {
            out.push_str(ERRORS);
        }
        out.push_str(line);
        out.push('\n');
    }
    for marker in [
        "private static Operand ALogicalMoveSource(",
        "// The banks a run-time bank of LDC .IS",
    ] {
        let start = methods
            .find(&format!("        {marker}"))
            .with_context(|| format!("Missing Ampere helper {marker}"))?;
        let (helper, _) = methods[start..]
            .split_once("\n        }\n")
            .context("Unterminated Ampere helper")?;
        out.push_str(helper);
        out.push_str("\n        }\n\n");
    }

    let mut count = 0;
    for line in methods.lines() {
        if let Some(signature) = line.strip_prefix("        public static void ") {
            let (name, _) = signature
                .split_once("(EmitterContext context)")
                .context("Unexpected Ampere delegate signature")?;
            let target = match name {
                "ACs2r" | "AS2r" | "AR2p" | "APrmt" => "EmitLongMove",
                "AVote" => "Vote",
                "AShfl" => "Shfl",
                _ => "EmitAmpereAlu",
            };
            out.push_str(&format!(
                "        public static void {name}(EmitterContext context) => {target}(context);\n"
            ));
            count += 1;
        }
    }
    ensure!(count == 62, "Unexpected Ampere ALU delegate count {count}");
    out.push_str("    }\n}\n");
    Ok(out)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join(
        "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Instructions/InstEmitAmpereAlu.cs",
    );
    let source = pinned(
        &path,
        "67ce78c7a8236fb17250f3f268e9a87cb6ac9499412f3c96d1f6aa837252601c",
    )?;
    fs::write(path, lower(&source)?)?;
    Ok(())
}
