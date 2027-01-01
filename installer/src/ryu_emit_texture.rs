//! Install the emitters that materialize Rust's texture and image plans.
//! Resource queries and IR construction must occur at the original emission
//! point, after predication and control-flow decisions.
use anyhow::Result;
use std::{fs, path::Path};

const TEXTURE: &str = r#"using Ryujinx.Graphics.Shader.Decoders;
using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Instructions
{
    static partial class InstEmit
    {
        public const bool Sample1DAs2D = true;

        public static void Tex(EmitterContext context) => EmitTexturePlan(context);
        public static void TexB(EmitterContext context) => EmitTexturePlan(context);
        public static void Texs(EmitterContext context) => EmitTexturePlan(context);
        public static void TexsF16(EmitterContext context) => EmitTexturePlan(context);
        public static void Tld(EmitterContext context) => EmitTexturePlan(context);
        public static void TldB(EmitterContext context) => EmitTexturePlan(context);
        public static void Tlds(EmitterContext context) => EmitTexturePlan(context);
        public static void TldsF16(EmitterContext context) => EmitTexturePlan(context);
        public static void Tld4(EmitterContext context) => EmitTexturePlan(context);
        public static void Tld4B(EmitterContext context) => EmitTexturePlan(context);
        public static void Tld4s(EmitterContext context) => EmitTexturePlan(context);
        public static void Tld4sF16(EmitterContext context) => EmitTexturePlan(context);
        public static void Tmml(EmitterContext context) => EmitTexturePlan(context);
        public static void TmmlB(EmitterContext context) => EmitTexturePlan(context);
        public static void Txd(EmitterContext context) => EmitTexturePlan(context);
        public static void TxdB(EmitterContext context) => EmitTexturePlan(context);
        public static void Txq(EmitterContext context) => EmitTexturePlan(context);
        public static void TxqB(EmitterContext context) => EmitTexturePlan(context);

        private enum TextureAction { Skip, Sample, Pack, Lod, Size, Samples, BadQuery }

        private static Operand TextureRead(EmitterContext context, int reg) =>
            reg > RegisterConsts.RegisterZeroIndex ? Const(0) : context.Copy(Register(reg, RegisterType.Gpr));

        private static void EmitTexturePlan(EmitterContext context)
        {
            ReadOnlySpan<int> p = context.Plan;
            if (p[0] == 0) return;
            var gpu = context.TranslatorContext.GpuAccessor;
            if (p[0] < 0)
            {
                gpu.Log(p[0] == -1 ? "Invalid texture sampler type." : "Invalid texel fetch sampler type.");
                return;
            }

            TextureAction action = (TextureAction)p[0];
            SamplerType type = (SamplerType)p[1];
            TextureFlags flags = (TextureFlags)p[2];
            int handle = p[3];
            bool linear = (flags & TextureFlags.RowWrap) != 0;
            bool buffer = linear && gpu.QuerySamplerType(handle) == SamplerType.TextureBuffer;
            Operand[] args = new Operand[buffer ? 1 : p[5]];
            Operand packed0 = null, packed1 = null;

            foreach (int command in p.Slice(8, p[6]))
            {
                int slot = (command >> 16) & 255;
                int arg = command & 65535;
                switch (command >> 24)
                {
                    case 0:
                        Operand value = TextureRead(context, arg);
                        if (slot != 255) args[slot] = value;
                        break;
                    case 1:
                        if (!buffer) args[slot] = Const(arg);
                        break;
                    case 2: packed0 = TextureRead(context, arg); break;
                    case 3: packed1 = TextureRead(context, arg); break;
                    case 4:
                    case 5:
                        args[slot] = context.BitfieldExtractS32((command >> 24) == 4 ? packed0 : packed1,
                            Const(arg & 255), Const(arg >> 8));
                        break;
                    case 6: args[slot] = context.BitwiseAnd(packed0, Const(65535)); break;
                    default: throw new InvalidOperationException("Invalid texture source command.");
                }
            }

            if (buffer)
            {
                type = SamplerType.TextureBuffer;
                flags &= ~(TextureFlags.RowWrap | TextureFlags.LodLevel);
            }
            else if (linear) gpu.RecordTexelFetch1D(handle);

            bool bindless = (flags & TextureFlags.Bindless) != 0;
            int slotQuery = -1;
            if (action >= TextureAction.Size && !bindless)
            {
                slotQuery = gpu.QueryTextureMetadataSlot(handle);
                type = slotQuery >= 0 ? SamplerType.Texture2D : gpu.QuerySamplerType(handle);
            }
            if (action == TextureAction.BadQuery)
            {
                gpu.Log($"Invalid or unsupported query type \"{(TexQuery)p[4]}\".");
                return;
            }

            Instruction inst = action switch
            {
                TextureAction.Size => Instruction.TextureQuerySize,
                TextureAction.Samples => Instruction.TextureQuerySamples,
                TextureAction.Lod => Instruction.Lod,
                _ => Instruction.TextureSample
            };
            SetBindingPair binding = bindless ? default : slotQuery >= 0
                ? new SetBindingPair(TextureOperation.SlotQuerySet, slotQuery)
                : context.ResourceManager.GetTextureOrImageBinding(inst, type, TextureFormat.Unknown, flags,
                    TextureOperation.DefaultCbufSlot, handle);

            ReadOnlySpan<int> output = p[(8 + p[6])..];
            if (inst == Instruction.TextureSample)
            {
                bool half = action == TextureAction.Pack;
                Operand[] dests = new Operand[p[7]];
                for (int i = 0; i < dests.Length; i++)
                    dests[i] = half ? Local() : Register(output[i], RegisterType.Gpr);
                context.TextureSample(type, flags, binding, p[4], dests, args);
                if (half)
                {
                    for (int i = 0; i < 2; i++)
                    {
                        Operand lo = i * 2 < dests.Length ? dests[i * 2] : ConstF(0);
                        Operand hi = i * 2 + 1 < dests.Length ? dests[i * 2 + 1] : ConstF(0);
                        context.Copy(Register(output[i], RegisterType.Gpr), context.PackHalf2x16(lo, hi));
                    }
                }
                return;
            }

            foreach (int result in output)
            {
                Operand dest = Register(result & 255, RegisterType.Gpr);
                int component = result >> 8;
                if (action == TextureAction.Size)
                    context.Copy(dest, context.TextureQuerySize(type, flags, binding, component, args));
                else if (action == TextureAction.Samples)
                    context.Copy(dest, context.TextureQuerySamples(type, flags, binding, args));
                else if (component >= 2)
                {
                    context.Add(new CommentNode("Unsupported component z or w found"));
                    context.Copy(dest, Const(0));
                }
                else
                {
                    Operand lod = context.Lod(type, flags, binding, component, args);
                    context.Copy(dest, context.FP32ConvertToS32(context.FPMultiply(lod, ConstF(256f))));
                }
            }
        }
    }
}
"#;

const SURFACE: &str = r#"using Ryujinx.Graphics.Shader.Decoders;
using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.StructuredIr;
using Ryujinx.Graphics.Shader.Translation;
using System;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Instructions
{
    static partial class InstEmit
    {
        public static void SuatomB(EmitterContext context) => EmitSurfacePlan(context);
        public static void Suatom(EmitterContext context) => EmitSurfacePlan(context);
        public static void SuatomB2(EmitterContext context) => EmitSurfacePlan(context);
        public static void SuatomCasB(EmitterContext context) => EmitSurfacePlan(context);
        public static void SuatomCas(EmitterContext context) => EmitSurfacePlan(context);
        public static void SuldDB(EmitterContext context) => EmitSurfacePlan(context);
        public static void SuldD(EmitterContext context) => EmitSurfacePlan(context);
        public static void SuldB(EmitterContext context) => EmitSurfacePlan(context);
        public static void Suld(EmitterContext context) => EmitSurfacePlan(context);
        public static void SuredB(EmitterContext context) => EmitSurfacePlan(context);
        public static void Sured(EmitterContext context) => EmitSurfacePlan(context);
        public static void SustDB(EmitterContext context) => EmitSurfacePlan(context);
        public static void SustD(EmitterContext context) => EmitSurfacePlan(context);
        public static void SustB(EmitterContext context) => EmitSurfacePlan(context);
        public static void Sust(EmitterContext context) => EmitSurfacePlan(context);

        private enum SurfaceAction { Load = 1, Store, Atomic, Reduce }

        private static void EmitSurfacePlan(EmitterContext context)
        {
            ReadOnlySpan<int> p = context.Plan;
            ApplySurface(context, p, p[15], TextureOperation.DefaultCbufSlot);
        }

        private static void ApplySurface(EmitterContext context, ReadOnlySpan<int> p, int handle,
                                         int cbufSlot, TextureFormat? forced = null)
        {
            SurfaceAction action = (SurfaceAction)p[0];
            SamplerType type = (SamplerType)p[1];
            TextureFlags flags = (TextureFlags)p[2];
            bool bindless = p[8] >= 0;
            bool atomic = action is SurfaceAction.Atomic or SurfaceAction.Reduce;
            bool metal = atomic && context.TranslatorContext.Options.Flags.HasFlag(TranslationFlags.MetalImageAtomics);
            bool tracing = context.TranslatorContext.RayTracingProgram != null;
            if (action == SurfaceAction.Load)
            {
                if (tracing) throw new InvalidOperationException("RT surface loads require a separately defined typed image-load contract.");
                if (p[5] == RegisterConsts.RegisterZeroIndex) return;
            }
            if (action == SurfaceAction.Store && tracing && !bindless && !forced.HasValue)
            {
                if (p[3] != -1 || p[4] is not (1 or 3 or 15))
                    throw new InvalidOperationException("RT surface stores support only bound, formatted R/RG/RGBA operations.");
                int[] record = p.ToArray();
                RayTracingSurfaces.EmitFormattedStore(context, handle, cbufSlot, format =>
                    ApplySurface(context, record, handle, cbufSlot, format));
                return;
            }
            if (metal)
            {
                if (p[13] == 2)
                    throw new NotSupportedException($"Metal 64-bit image atomics: only a 2D / 2D-array / 3D U64 max or min with no result ({(SuatomOp)(p[14] >> 8)}, {(SuDim)(p[14] & 255)}).");
                if (p[13] == 1)
                    throw new NotSupportedException("Metal image atomics require a 32-bit integer source size.");
                flags |= TextureFlags.AtomicMetal;
            }
            var gpu = context.TranslatorContext.GpuAccessor;
            if (type == SamplerType.None)
            {
                if (tracing && action == SurfaceAction.Store)
                    throw new InvalidOperationException("RT formatted image store has an unsupported surface dimension.");
                gpu.Log(action switch
                {
                    SurfaceAction.Atomic => "Invalid image atomic sampler type.",
                    SurfaceAction.Reduce => "Invalid image reduction sampler type.",
                    _ => "Invalid image store sampler type."
                });
                return;
            }

            int coords = p[9] & 255, data = p[11] + (metal && p[13] == 3 ? 1 : 0);
            int x = bindless ? 1 : 0;
            Operand[] args = new Operand[x + coords + (action == SurfaceAction.Load ? 0 : data)];
            if (bindless)
                args[0] = context.Copy(Register(p[8] & 255, p[8] >= 256 ? RegisterType.Uniform : RegisterType.Gpr));
            int ra = p[6];
            for (int i = 0; i < coords; i++)
                args[x + i] = i == 1 && (p[9] & 256) != 0 ? Const(0) : TextureRead(context, ra++);
            if (p[10] >= 0) args[x] = context.ShiftRightS32(args[x], Const(p[10]));

            // A formatted store reads its data before querying the descriptor.
            // An atomic must query the descriptor before reading its data.
            if (action == SurfaceAction.Store)
                for (int i = 0; i < data; i++) args[x + coords + i] = TextureRead(context, p[7] + i);
            TextureFormat format = p[3] switch
            {
                >= 0 => (TextureFormat)p[3],
                _ when bindless => TextureFormat.Unknown,
                -1 => forced ?? ShaderProperties.GetTextureFormat(gpu, handle, cbufSlot),
                _ when cbufSlot != TextureOperation.DefaultCbufSlot => (TextureFormat)(-p[3]),
                _ => ShaderProperties.GetTextureFormatAtomic(gpu, handle, strict: metal)
            };
            if (atomic)
                for (int i = 0; i < data; i++) args[x + coords + i] = TextureRead(context, p[7] + i);

            Instruction inst = action switch
            {
                SurfaceAction.Load => Instruction.ImageLoad,
                SurfaceAction.Store => Instruction.ImageStore,
                _ => Instruction.ImageAtomic
            };
            SetBindingPair binding = bindless ? default :
                context.ResourceManager.GetTextureOrImageBinding(inst, type, format, flags, cbufSlot, handle);
            if (action == SurfaceAction.Load)
            {
                Operand[] dests = new Operand[data];
                for (int i = 0; i < data; i++) dests[i] = Register(p[5] + i, RegisterType.Gpr);
                context.ImageLoad(type, format, flags, binding, p[4], dests, args);
                if (p[12] > 0) context.Copy(dests[0], context.BitwiseAnd(dests[0], Const(p[12])));
                if (p[12] < 0) context.Copy(dests[0], context.BitfieldExtractS32(dests[0], Const(0), Const(-p[12])));
            }
            else if (action == SurfaceAction.Store)
                context.ImageStore(type, format, flags, binding, args);
            else
            {
                Operand result = context.ImageAtomic(type, format, flags, binding, args);
                if (action == SurfaceAction.Atomic) context.Copy(Register(p[5], RegisterType.Gpr), result);
            }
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
            "SamplerType.cs",
            "37ea0446fac9f1d8bc500f7e06e2b71bbd643969535330e0fb98104d179f962b",
        ),
        (
            "IntermediateRepresentation/TextureFlags.cs",
            "aa22b565cb2057812569c102ece2fcf9658c8f936ae6beb4d46d0feb4f3a5427",
        ),
        (
            "TextureFormat.cs",
            "e6d140246e688190c335f2c0603de4ff3f47f7c16a1fb510bdd036ac1641e155",
        ),
        (
            "Instructions/InstEmitTexture.cs",
            "0f1d14153dc50b34121424fcd430e4907dfc467eca6f523313da1438450c8d5d",
        ),
        (
            "Instructions/InstEmitSurface.cs",
            "04f5a12d293f5b3c8d7e160aaef2700e3420da0b62d4028e56e73a85781566c4",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    fs::write(shader.join("Instructions/InstEmitTexture.cs"), TEXTURE)?;
    fs::write(shader.join("Instructions/InstEmitSurface.cs"), SURFACE)?;
    Ok(())
}
