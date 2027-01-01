// SPDX-License-Identifier: MIT
//! Let Rust schedule storage image instructions. The bridge borrows a
//! stack-local plan and resolves the managed objects in its prescribed order.
use crate::hash;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        private readonly record struct ImageStep(short Op, byte Dst, byte Type, byte A, byte B, byte C, byte D);
        [System.Runtime.CompilerServices.InlineArray(48)]
        private struct ImageSteps { private ImageStep _first; }

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_spv_image")]
        private static extern int PlanImage(Instruction op, SamplerType sampler, TextureFormat format,
            TextureFlags flags, AggregateType scalar, int sources, int features, out ImageSteps steps, int bytes);

        private static OperationResult GenerateImage(CodeGenContext context, AstTextureOperation tex, Instruction op)
        {
            Slots values = default;
            int start = 0;
            int features = context.HostCapabilities.MetalImageAtomics ? 2 : 0;
            AggregateType scalar;
            if (op == Instruction.Lod)
            {
                scalar = AggregateType.FP32;
                values[1] = GenerateSampledImageLoad(context, tex, context.Samplers[tex.GetTextureSetAndBinding()], ref start);
            }
            else
            {
                scalar = tex.Format.GetComponentType();
                var declaration = context.Images[tex.GetTextureSetAndBinding()];
                if (declaration.IsIndexed) features |= 1;
                values[1] = declaration.Image;
                values[2] = declaration.ImageType;
                values[3] = declaration.ImagePointerType;
            }

            int count = PlanImage(op, tex.Type, tex.Format, tex.Flags, scalar, tex.SourcesCount,
                features, out ImageSteps rows, System.Runtime.CompilerServices.Unsafe.SizeOf<ImageSteps>());
            if (count < 0)
                throw count switch
                {
                    -1 => new NotSupportedException("Metal image atomics require IGN without a predicate result; TRAP semantics are not implemented."),
                    -2 => new NotSupportedException("Metal 64-bit image atomics support a max or min with no result on 2D/2D-array/3D images only."),
                    -3 => new NotSupportedException("Metal image atomics support 32-bit buffer/2D/2D-array/3D images only."),
                    -4 => new ArgumentException($"Invalid sampler type \"{tex.Type}\"."),
                    _ => new InvalidOperationException("SPIR-V image plan ABI mismatch"),
                };

            for (int i = 0; i < count; i++)
            {
                ImageStep s = rows[i];
                switch (s.Op)
                {
                    case -1: values[s.Dst] = context.GetType((AggregateType)s.Type); break;
                    case -2: values[s.Dst] = context.TypePointer(StorageClass.Image, values[s.Type]); break;
                    case -3: values[s.Dst] = context.Get((AggregateType)s.Type, tex.GetSource(start + s.A)); break;
                    case -4: MarkNonUniform(context, values[s.A]); break;
                    case -5: values[s.Dst] = context.TypeVector(values[s.Type], (int)s.A); break;
                    case -6: values[s.Dst] = BiasBufferImageCoordinate(context, tex, values[s.A]); break;
                    case -7: values[s.Dst] = context.ImageRead(values[s.Type], values[s.A], values[s.B], ImageOperandsMask.MaskNone); break;
                    case -8: values[s.Dst] = GetSwizzledResult(context, values[s.A], tex.GetVectorType(scalar), tex.Index); break;
                    case -9: context.ImageWrite(values[s.A], values[s.B], values[s.C], ImageOperandsMask.MaskNone); break;
                    case -10:
                        values[s.Dst] = scalar switch
                        {
                            AggregateType.S32 => context.Constant(context.TypeS32(), 0),
                            AggregateType.U32 => context.Constant(context.TypeU32(), 0u),
                            _ => context.Constant(context.TypeFP32(), 0f),
                        };
                        break;
                    case -11: values[s.Dst] = context.Label(); break;
                    case -12: context.SelectionMerge(values[s.A], SelectionControlMask.MaskNone); break;
                    case -13: context.BranchConditional(values[s.A], values[s.B], values[s.C]); break;
                    case -14: context.AddLabel(values[s.A]); break;
                    case -15: context.Branch(values[s.A]); break;
                    case -16: values[s.Dst] = context.Constant(values[s.Type], (int)s.A); break;
                    case -17:
                        values[s.Dst] = context.AtomicCompareExchange(values[s.Type], values[s.A], values[s.B],
                            values[s.C], values[s.C], values[s.D], values[7]);
                        break;
                    case -18: values[s.Dst] = context.CompositeExtract(values[s.Type], values[s.A], (SpvLiteralInteger)tex.Index); break;
                    default:
                        values[s.Dst] = context.EmitSelected((Op)s.Op, 0, values[s.Type],
                            s.B == 0 ? 1 : s.C == 0 ? 2 : s.D == 0 ? 3 : 4, values[s.A], values[s.B], values[s.C], values[s.D]);
                        break;
                }
            }
            return op == Instruction.ImageStore ? OperationResult.Invalid : new OperationResult(scalar, values[23]);
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let file = tree
        .join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/CodeGen/Spirv/Instructions.cs");
    let mut body = fs::read_to_string(&file)?;
    // Adjacent instruction groups are adapted independently.
    for (first, next, digest, replacement) in [
        (
            "ImageAtomic",
            "Load",
            "6f361f46c96f4c8dff84ad526ccad59748c77e1d915cff2d1b9836f755603984",
            BRIDGE,
        ),
        (
            "Lod",
            "LoopBreak",
            "813942d8fa9c0c294b97f1d55e95e217cb80be7198d6be540326e590c267c813",
            "",
        ),
    ] {
        let method = |name: &str| format!("        private static OperationResult Generate{name}(");
        let start = body.find(&method(first)).context("Missing image handler")?;
        let end = start
            + body[start..]
                .find(&method(next))
                .context("Missing image boundary")?;
        ensure!(
            hash(&body.as_bytes()[start..end]) == digest,
            "Unexpected image handler {first}"
        );
        body.replace_range(start..end, replacement);
    }
    for name in ["ImageLoad", "ImageStore", "ImageAtomic", "Lod"] {
        let arm = format!("Instruction.{name} => Generate{name}(context, operation),");
        ensure!(
            body.matches(&arm).count() == 1,
            "Unexpected {name} dispatch"
        );
        body = body.replace(&arm, &format!("Instruction.{name} => GenerateImage(context, (AstTextureOperation)operation, opcode),"));
    }
    fs::write(file, body)?;
    Ok(())
}
