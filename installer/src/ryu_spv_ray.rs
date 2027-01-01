// SPDX-License-Identifier: MIT
//! Leave managed object allocation in the SPIR-V module. The Rust plan
//! contains all traversal, packing, source validation and branch decisions.
use crate::pinned;
use anyhow::Result;
use std::{fs, path::Path};

const FILE: &str = "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/CodeGen/Spirv/RayQuery.cs";
const PIN: &str = "cb6efc0f206f95023a6d4d098f1edbdfe5202da085d558aaf5d2adc82f5c8d6a";

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.StructuredIr;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Buffers;
using System.Runtime.InteropServices;
using static Spv.Specification;
using SpvInstruction = Spv.Generator.Instruction;

namespace Ryujinx.Graphics.Shader.CodeGen.Spirv
{
    static partial class Instructions
    {
        private static OperationResult GenerateRayQueryTrace(CodeGenContext c, AstOperation op) => EmitRay(c, op, 0);
        private static OperationResult GenerateRayQueryInit(CodeGenContext c, AstOperation op) => EmitRay(c, op, 1);
        private static OperationResult GenerateRayQueryProceed(CodeGenContext c, AstOperation op) => EmitRay(c, op, 2);
        private static OperationResult GenerateRayQueryReadHit(CodeGenContext c, AstOperation op) => EmitRay(c, op, 3);
        private static OperationResult GenerateRayQueryConfirm(CodeGenContext c, AstOperation op) => EmitRay(c, op, 4);
        private static OperationResult GenerateRayQueryTerminate(CodeGenContext c, AstOperation op) => EmitRay(c, op, 5);
        private static OperationResult GenerateTtuStep(CodeGenContext c, AstOperation op) => EmitRay(c, op, 6);

        // Blittable rows matching translator/src/spv_ray.rs. Values are local
        // to this invocation because Get can recursively lower a source.
        private readonly record struct RayStep(int Code, int A, int B, int C, int D, int E, int F, int G);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_ray")]
        private static extern int RayPlan(int kind, int sources, int words, int operand, int flags,
            ref int slots, int count, ref RayStep result, int capacity);

        private static OperationResult EmitRay(CodeGenContext c, AstOperation op, int kind)
        {
            int n = op.SourcesCount;
            int words = 0, memory = 0, operand = 0;
            int flags = (c.RayQueryScene != null ? 1 : 0) | (c.RayQueryVariable != null ? 2 : 0);
            if (kind is 0 or 2 or 3 or 6 && n > 0 &&
                op.GetSource(0) is AstOperand { Type: OperandType.Constant } mem &&
                c.Properties.LocalMemories.TryGetValue(mem.Value, out MemoryDefinition def) &&
                def.Type == (AggregateType.Array | AggregateType.U32))
            {
                memory = mem.Value;
                words = def.ArrayLength;
            }
            if (n > 1 && op.GetSource(1) is AstOperand { Type: OperandType.Constant } arg)
            {
                operand = arg.Value;
                flags |= 4;
            }
            int count = kind == 6 ? c.AccelerationStructures.Count : 0;
            Span<int> slots = count <= 32 ? stackalloc int[33] : new int[count];
            int next = 0;
            if (count != 0)
                foreach (int slot in c.AccelerationStructures.Keys) slots[next++] = slot;

            int capacity = kind is 4 or 5 ? 2 : kind is 1 or 2 ? 32 : checked(512 + 32 * count);
            RayStep[] steps = ArrayPool<RayStep>.Shared.Rent(capacity);
            SpvInstruction[] v = null;
            try
            {
                int length = RayPlan(kind, n, words, operand, flags, ref slots[0], count, ref steps[0], steps.Length);
                if (length <= 0)
                    throw new InvalidOperationException(length switch
                    {
                        -1 => "RayQueryTrace requires a scene and a 22-word private hit context.",
                        -2 => "RayQueryInit requires a scene and 10 ray parameters.",
                        -3 => "RayQueryProceed requires a 22-word private hit context.",
                        -4 => "RayQueryReadHit requires a 22-word private hit context and scope 0/1.",
                        -7 => "TtuStep requires a 48-word private ttu_state array and c[0] binding.",
                        -8 => "TtuStep requires at least one acceleration structure binding.",
                        _ => "Invalid ray query plan."
                    });
                v = ArrayPool<SpvInstruction>.Shared.Rent(length + 1);
                v[0] = null;
                for (int i = 0; i < length; i++)
                {
                    RayStep s = steps[i];
                    int dst = i + 1;
                    switch (s.Code)
                    {
                        case -1: v[dst] = c.TypeU32(); break;
                        case -2: v[dst] = c.TypeFP32(); break;
                        case -3: v[dst] = c.TypeBool(); break;
                        case -4: v[dst] = c.TypeS32(); break;
                        case -5: v[dst] = c.TypeVector(v[s.A], s.B); break;
                        case -6: v[dst] = c.TypeMatrix(v[s.A], s.B); break;
                        case -7: v[dst] = c.TypePointer(s.B == 0 ? StorageClass.Private : StorageClass.Uniform, v[s.A]); break;
                        case -8: v[dst] = c.TypeAccelerationStructureKHR(); break;
                        case -9: v[dst] = c.Constant(v[s.A], s.B); break;
                        case -10: v[dst] = c.Constant(v[s.A], unchecked((uint)s.B)); break;
                        case -11: v[dst] = c.LocalMemories[memory]; break;
                        case -12: v[dst] = c.RayQueryVariable; break;
                        case -13: v[dst] = c.RayQueryScene; break;
                        case -14: v[dst] = c.Get((AggregateType)s.B, op.GetSource(s.A)); break;
                        case -15: v[dst] = c.Label(); break;
                        case -16: c.AddLabel(v[s.A]); break;
                        case -17: c.SelectionMerge(v[s.A], SelectionControlMask.MaskNone); break;
                        case -18: c.LoopMerge(v[s.A], v[s.B], LoopControlMask.MaskNone); break;
                        case -19: v[dst] = c.CompositeExtract(v[s.A], v[s.B], s.C); break;
                        case -20: v[dst] = c.CompositeExtract(v[s.A], v[s.B], s.C, s.D); break;
                        case -21: v[dst] = c.AccelerationStructures[s.A]; break;
                        case -22: v[dst] = c.ConstantBuffers[operand]; break;
                        case 4473:
                            c.RayQueryInitializeKHR(c.RayQueryVariable, v[s.A], v[s.B], v[s.C],
                                v[s.D], v[s.E], v[s.F], v[s.G]);
                            break;
                        case 4474: c.RayQueryTerminateKHR(v[s.B]); break;
                        case 4476: c.RayQueryConfirmIntersectionKHR(v[s.B]); break;
                        default:
                            if (s.A == 0) c.EmitEffect((Op)s.Code, v[s.B], v[s.C], v[s.D]);
                            else v[dst] = c.EmitSelected((Op)s.Code, 0, v[s.A],
                                s.C == 0 ? 1 : s.D == 0 ? 2 : s.E == 0 ? 3 : 4, v[s.B], v[s.C], v[s.D], v[s.E]);
                            break;
                    }
                }
                return OperationResult.Invalid;
            }
            finally
            {
                if (v != null) ArrayPool<SpvInstruction>.Shared.Return(v, clearArray: true);
                ArrayPool<RayStep>.Shared.Return(steps);
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join(FILE);
    pinned(&path, PIN)?;
    fs::write(path, BRIDGE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the pinned Ryujinx generator"]
    fn replaces_only_the_reviewed_ray_generator() -> Result<()> {
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine");
        let source = pinned(&engine.join(FILE), PIN)?;
        let stage = tempfile::tempdir()?;
        let path = stage.path().join(FILE);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, format!("{source}\n"))?;
        assert!(apply(stage.path()).is_err());
        fs::write(&path, source)?;
        apply(stage.path())?;
        assert_eq!(fs::read_to_string(path)?, BRIDGE);
        assert!(apply(stage.path()).is_err());
        Ok(())
    }
}
