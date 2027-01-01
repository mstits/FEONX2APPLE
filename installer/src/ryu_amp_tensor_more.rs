// SPDX-License-Identifier: MIT
//! Adapt the post-B28 tensor emitter. The native batch chooses the operations,
//! while the managed bridge binds live resources and constructs SSA operands.
//! Derived from Ryujinx, copyright (c) Ryujinx Team and Contributors and 2026 seedds.

use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const HALF: &str = r#"        public static void AHsetp2(EmitterContext context) => EmitAmpereAlu(context);
        public static void AHset2(EmitterContext context) => EmitAmpereAlu(context);
        public static void AHmnmx2(EmitterContext context) => EmitAmpereAlu(context);

"#;

const LANES: &str = r#"        // The same lane programs run here and during later TensorPass lowering.
        private static class MatrixPlans
        {
            [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_tensor_lanes")]
            private static extern int Read(ref int first, int capacity);

            internal static readonly int[] Words = new int[80];

            static MatrixPlans()
            {
                if (Read(ref Words[0], Words.Length) <= 0)
                    throw new System.InvalidOperationException("Invalid tensor lane programs");
            }
        }

        [System.Runtime.CompilerServices.InlineArray(32)]
        private struct MatrixSlots { private Operand _first; }

        private static Operand MatrixLane(EmitterContext context, int program, Operand g = null, Operand t = null,
            Operand src = null, int id = 0, int m = 0)
        {
            int[] p = MatrixPlans.Words;
            MatrixSlots v = default;
            v[1] = g;
            v[2] = t;
            v[3] = src;
            Operand Get(int slot) => slot switch
            {
                255 => Const(m * 8),
                254 => Const(context.TranslatorContext.Definitions.ComputeLocalSizeX),
                253 => Const(context.TranslatorContext.Definitions.ComputeLocalSizeX * context.TranslatorContext.Definitions.ComputeLocalSizeY),
                >= 128 => Const(slot - 128),
                _ => v[slot]
            };

            int next = 4;
            for (int i = p[program]; i < p[program + 1]; i++)
            {
                int word = p[i], op = word & 255, a = (word >> 8) & 255, b = (word >> 16) & 255, c = word >>> 24;
                v[next++] = op switch
                {
                    (int)Instruction.Load => context.Load(StorageKind.SharedMemory, id, Get(a)),
                    240 => context.Load(StorageKind.Input, IoVariable.ThreadId, null, Get(a)),
                    _ => c == 0 ? context.Add((Instruction)op, Local(), Get(a), Get(b))
                                : context.Add((Instruction)op, Local(), Get(a), Get(b), Get(c))
                };
            }
            return v[next - 1];
        }

        public static Operand LdsmLane(EmitterContext context, Operand g, Operand t, Operand addr, int id, int m, int mode)
            => MatrixLane(context, mode == 0 ? 0 : 1, g, t, addr, id, m);

        public static Operand MovmLane(EmitterContext context, Operand lane, Operand src)
            => MatrixLane(context, 2, lane, src: src);

        public static void ALdsm(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < 0) throw AFail(context, $"LDSM mode {p[1]} count {-p[0]}");
            Operand addr = context.IAdd(AScaledAddress(context, p[3], 0, p[4]), Const(p[5]));
            int id = context.ResourceManager.SharedMemoryId;
            bool compute = context.TranslatorContext.Definitions.Stage == ShaderStage.Compute;
            Operand lane = compute ? null : ALaneId(context);
            Operand g = compute ? null : context.ShiftRightU32(lane, Const(2));
            Operand t = compute ? null : context.BitwiseAnd(lane, Const(3));

            // Metal needs subgroup barriers before and after all cross-lane reads,
            // even when the compute shader defers individual loads to TensorPass.
            context.SubgroupBarrier();
            for (int m = 0; m < p[0]; m++)
            {
                Operand value = compute
                    ? context.Add(Instruction.MatrixLoad, Local(), Const(id), Const(p[1]), addr, Const(m))
                    : LdsmLane(context, g, t, addr, id, m, p[1]);
                context.Copy(AGpr(p[2] + m), value);
            }
            context.SubgroupBarrier();
        }

        public static void AMovm(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] != 0) throw AFail(context, $"MOVM mode {p[0]}");
            Operand src = AGpr(p[1]);
            Operand result = context.TranslatorContext.Definitions.Stage == ShaderStage.Compute
                ? context.Add(Instruction.MatrixMove, Local(), src)
                : MovmLane(context, ALaneId(context), src);
            if (p[2] >= 0) context.Copy(AGpr(p[2]), result);
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join(
        "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Instructions/InstEmitAmpereTensor.cs",
    );
    let mut text = crate::pinned(
        &path,
        "4f1ccd57a99a5df9c81c8735ac19891e9637aec24ac16d69fc33d2562a37a78c",
    )?;
    // AmpereTable already owns the registrations in the pinned B28 build.
    for (start, end, replacement) in [
        (
            "        public static void RegisterAmpereTensor(",
            "        public static void ARedux(",
            "",
        ),
        (
            "        public static void RegisterAmpereHalfCompare(",
            "        private static Operand ALaneId(",
            HALF,
        ),
        (
            "                Operand tidX =",
            "                (Operand d0, Operand d1)",
            "                Operand block = MatrixLane(context, 3);\n\n",
        ),
    ] {
        let from = text.find(start).context("Missing tensor start marker")?;
        let to = text.find(end).context("Missing tensor end marker")?;
        ensure!(from < to, "Unexpected Ampere tensor layout");
        text.replace_range(from..to, replacement);
    }
    let matrix = text
        .find("        // LDSM.16.M88.n")
        .context("Missing matrix section")?;
    text.replace_range(matrix.., LANES);
    fs::write(path, text)?;
    Ok(())
}
