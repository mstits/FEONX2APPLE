// SPDX-License-Identifier: MIT
//! Install the replay side of the batched Ampere traversal plans. Preserve
//! the state ABI used by RayQuery.cs and the existing Ampere dispatch table.

use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const REPLAY: &str = r#"        [System.Runtime.CompilerServices.InlineArray(96)]
        private struct TtuSlots { private Operand _first; }

        private static void EmitAmpereTtu(EmitterContext context)
        {
            int memory = context.ResourceManager.GetTtuStateMemoryId();
            var plan = context.Plan;
            TtuSlots v = default;
            for (int i = 0; i < plan.Length; i += 2)
            {
                int op = plan[i], arg = plan[i + 1], slot = i / 2 + 1;
                int a = arg & 255, b = (arg >> 8) & 255, c = arg >> 16;
                switch (op)
                {
                    case -1: v[slot] = Const(arg); break;
                    case -2: v[slot] = Register(arg, RegisterType.Gpr); break;
                    case -3: context.Copy(Register(a, RegisterType.Gpr), v[b]); break;
                    case -4: v[slot] = context.Load(StorageKind.LocalMemory, memory, Const(arg)); break;
                    case -5: context.Store(StorageKind.LocalMemory, memory, Const(a), v[b]); break;
                    case -6:
                        v[slot] = context.Load(StorageKind.GlobalMemory, v[a], v[b]);
                        if (c != 0 && v[slot].AsgOp is Operation load)
                        {
                            if (c == 1) context.GlobalVectorGroups++;
                            load.GlobalVectorGroup = context.GlobalVectorGroups;
                            load.GlobalVectorCount = 4;
                            load.GlobalVectorWord = c - 1;
                        }
                        break;
                    case -7:
                        int binding = context.ResourceManager.GetConstantBufferBinding(0);
                        context.ResourceManager.SetUsedConstantBufferBinding(binding);
                        v[slot] = Const(binding);
                        break;
                    case -8:
                        v[slot] = Label();
                        context.BranchIfTrue(v[slot], v[a]);
                        break;
                    case -9: context.Add(new Operation(Instruction.TtuStep, null, Const(memory), v[a])); break;
                    case -10: context.MarkLabel(v[a]); break;
                    case -11: throw AFail(context, $"unsupported TTUST slot 0x{arg:x}");
                    case -12: throw AFail(context, $"unsupported TTULD slot 0x{arg:x}");
                    default:
                        v[slot] = c == 0 ? context.Add((Instruction)op, Local(), v[a], v[b])
                            : context.Add((Instruction)op, Local(), v[a], v[b], v[c]);
                        break;
                }
            }
        }

        public static void ATtuOpen(EmitterContext context) => EmitAmpereTtu(context);
        public static void ATtuSt(EmitterContext context) => EmitAmpereTtu(context);
        public static void ATtuGo(EmitterContext context) => EmitAmpereTtu(context);
        public static void ATtuLd(EmitterContext context) => EmitAmpereTtu(context);
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, hash) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
        (
            "Decoders/AmpereOp.cs",
            "7c18fec6e7a7b5327a2a17ab131f66ee793327d448369b8242afe22eb5197975",
        ),
    ] {
        pinned(&shader.join(name), hash)?;
    }
    let path = shader.join("Instructions/InstEmitAmpereTtu.cs");
    let text = pinned(
        &path,
        "904b73a4bc32e8ce6fb165eddb50935e0d13c94932cd7eea245e5e981777c840",
    )?;
    let (prefix, _) = text
        .split_once("    // Ampere (SM86)")
        .context("Missing TTU namespace")?;
    let start = text
        .find("    static partial class InstEmit")
        .context("Missing TTU emitters")?;
    let end = text
        .find("        public static void RegisterAmpereTtu")
        .context("Missing TTU registration")?;
    let layout = text.get(start..end).context("Invalid TTU layout")?;
    fs::write(path, format!("{prefix}{layout}{REPLAY}"))?;
    Ok(())
}
