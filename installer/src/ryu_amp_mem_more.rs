// SPDX-License-Identifier: MIT
//! Route the post-B28 Ampere memory emitters to the common replay engines.
//! Keep late-bound GPU queries in the managed frontend.

use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const REPLAY: &str = r#"        public static void ALepc(EmitterContext c) => ReplayMemory(c, c.Plan, Const((int)c.CurrOp.Address));
        public static void AAl2p(EmitterContext context) => AReplayMemory(context);
        public static void AAld(EmitterContext context) => AReplayMemory(context);
        public static void AAst(EmitterContext context) => AReplayMemory(context);
        public static void ALdTram(EmitterContext context) => AReplayMemory(context);
        public static void ALdg(EmitterContext context) => AReplayMemory(context);
        public static void AUldg(EmitterContext context) => AReplayMemory(context);
        public static void AStg(EmitterContext context) => AReplayMemory(context);
        public static void ALdLocalShared(EmitterContext context) => AReplayMemory(context);
        public static void AStLocalShared(EmitterContext context) => AReplayMemory(context);
        public static void ARed(EmitterContext context) => AReplayMemory(context);
        public static void AAtomg(EmitterContext context) => AReplayMemory(context);
        public static void AAtomgCas(EmitterContext context) => AReplayMemory(context);
        public static void AAtoms(EmitterContext context) => AReplayMemory(context);
        public static void AAtomsCas(EmitterContext context) => AReplayMemory(context);

        private static void AReplayMemory(EmitterContext context)
        {
            var p = context.Plan;
            switch (p[0])
            {
                case -1: throw AFail(context, $"ULDG form {p[1]:x8}");
                case -2: throw AFail(context, $"STG size {(LsSize)p[1]}");
                case -3: throw AFail(context, $"ATOMG.CAS size {p[1]}");
                case -4: throw AFail(context, "ATOMS with a uniform register");
                case -5: throw new NotSupportedException($"LDTRAM of a[0x{p[1]:x}], not a user attribute");
                case -6: throw AFail(context, "ALD with an offset register and an address");
                case -7: throw AFail(context, "AST with an offset register and an address");
                case 0: ReplayMemory(context, p); break;
                default:
                    // Indexed patch stores share one dispatch tree across their lanes.
                    Operand address = GetSrcReg(context, p[1]);
                    for (int i = 0; i < p[0]; i++)
                    {
                        Operand lane = context.IAdd(address, Const(p[3] + i * 4));
                        ReplayMemory(context, p[4..], lane, GetSrcReg(context, p[2] + i));
                    }
                    break;
            }
        }

"#;

const STAGE: &str = r#"            int baseAddress = words > 0 ? 0 : stage[p[0]];
            ReplayMemory(context, p[5..], Const(baseAddress + p[4]), memoryId: id);
        }

        public static void AStageOut(EmitterContext context)
        {
            var p = context.Plan;
            int[] stage = context.TranslatorContext.GpuAccessor.QueryAmpereStageMemory();
            if (stage == null || p[0] < 0)
                throw AFail(context, $"stage output store mode {p[1]:x2} outside a task or mesh shader");
            if (p[0] == 4) return;
            ReplayMemory(context, p[5..], Const(stage[p[0]] + p[4]));
        }

"#;

fn replace(source: &mut String, start: &str, stop: &str, replacement: &str) -> Result<()> {
    let first = source
        .find(start)
        .with_context(|| format!("Missing Ampere memory anchor {start}"))?;
    let last = source[first..]
        .find(stop)
        .with_context(|| format!("Missing Ampere memory anchor {stop}"))?;
    source.replace_range(first..first + last, replacement);
    Ok(())
}

fn lower(mut source: String) -> Result<String> {
    replace(
        &mut source,
        "        public static void ALepc(",
        "        public static void ABar(",
        "",
    )?;
    replace(
        &mut source,
        "            EmitIpa(context,",
        "        public static void AOut(",
        &format!("            ReplayMemory(context, p[3..], index, at);\n        }}\n\n{REPLAY}"),
    )?;
    replace(
        &mut source,
        "            Operand address = p[0] == 0",
        "        private static Operand AScaledAddress(",
        STAGE,
    )?;
    // The tensor LDSM emitter uses AScaledAddress directly.
    replace(
        &mut source,
        "        // LDSM also uses this helper",
        "        // MEMBAR:",
        "",
    )?;
    replace(
        &mut source,
        "        [System.Runtime.CompilerServices.InlineArray(11)]",
        "        public static void ATex(",
        "",
    )?;
    let (prefix, _) = source
        .split_once("            var type = (SamplerType)p[4];")
        .context("Missing Ampere texture replay")?;
    let output = format!(
        "{prefix}            ApplyTexture(c, p[4..], handle, slot, uniform, true);\n        }}\n    }}\n}}\n"
    );
    Ok(output)
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (path, hash) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "Translation/AttributeConsts.cs",
            "b791b5a5145f2868b7207b458d8680981f1ee50cf6bbd024aaa4a3e60d65c3a9",
        ),
    ] {
        crate::pinned(&shader.join(path), hash)?;
    }
    let path = shader.join("Instructions/InstEmitAmpereMem.cs");
    let original = crate::pinned(
        &path,
        "383dbf5cfc7d781b6f7d4ed9f65738cc220c2f0b5438642385fce729a71feefc",
    )?;
    let changed = lower(original.clone())?;
    for line in original
        .lines()
        .filter(|line| line.trim_start().starts_with("public static void "))
    {
        let name = line.split_once('(').context("Missing Ampere method")?.0;
        ensure!(
            changed.matches(&format!("{name}(")).count() == 1,
            "Lost Ampere method {name}"
        );
    }
    fs::write(path, changed)?;
    Ok(())
}
