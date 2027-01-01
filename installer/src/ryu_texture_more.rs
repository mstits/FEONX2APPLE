// SPDX-License-Identifier: MIT
//! Materialize the shared Maxwell/Ampere texture and image operand streams.
//! Descriptor reads and failures must occur at the planned position in IR.
use anyhow::{Result, ensure};
use std::{fs, path::Path};

const TEXTURE: &str = r#"        private static Operand TextureRead(EmitterContext c, int reg) =>
            reg == 65535 ? Const(0) : c.Copy(Register(reg & 255, reg >= 256 ? RegisterType.Uniform : RegisterType.Gpr));

        private static void EmitTexturePlan(EmitterContext c)
        {
            var p = c.Plan;
            if (p.Length > 1) ApplyTexture(c, p, p[3], TextureOperation.DefaultCbufSlot, null, false);
            else if (p[0] < 0) c.TranslatorContext.GpuAccessor.Log(
                p[0] == -1 ? "Invalid texture sampler type." : "Invalid texel fetch sampler type.");
        }

        // A linear fetch has an optional handle, X, Y padding and level.
        // The descriptor determines how many of those operands survive.
        [System.Runtime.CompilerServices.InlineArray(4)]
        private struct LinearInputs { private Operand _first; }

        private static void ApplyTexture(EmitterContext c, ReadOnlySpan<int> p, int handle, int slot,
                                         Operand uniform, bool ampere)
        {
            var gpu = c.TranslatorContext.GpuAccessor;
            var inst = (Instruction)p[0];
            var type = (SamplerType)p[1];
            var flags = (TextureFlags)p[2];
            int meta = -1, length = p[5];
            LinearInputs linear = default;
            Operand[] args = (flags & TextureFlags.RowWrap) == 0 ? new Operand[length] : null;
            Span<Operand> inputs = args == null ? linear : args;
            Operand packed0 = null, packed1 = null;
            foreach (int cmd in p.Slice(8, p[6]))
            {
                int index = (cmd >> 16) & 255, arg = cmd & 65535;
                switch (cmd >> 24)
                {
                    case 0:
                        Operand value = TextureRead(c, arg);
                        if (index != 255) inputs[index] = value;
                        break;
                    case 1: inputs[index] = Const(arg); break;
                    case 2: packed0 = TextureRead(c, arg); break;
                    case 3: packed1 = TextureRead(c, arg); break;
                    case 4:
                    case 5:
                        inputs[index] = c.BitfieldExtractS32((cmd >> 24) == 4 ? packed0 : packed1,
                            Const(arg & 255), Const(arg >> 8));
                        break;
                    case 6: inputs[index] = c.BitwiseAnd(packed0, Const(65535)); break;
                    case 7: inputs[index] = uniform; break;
                    case 8:
                        meta = gpu.QueryTextureMetadataSlot(handle, slot);
                        type = meta >= 0 ? SamplerType.Texture2D : gpu.QuerySamplerType(handle, slot);
                        break;
                    case 9:
                        if (type != (SamplerType)index || gpu.QuerySamplerType(handle) != SamplerType.TextureBuffer) break;
                        length -= arg >> 8;
                        type = (SamplerType)(arg & 255);
                        flags &= ~TextureFlags.RowWrap;
                        if (type == SamplerType.TextureBuffer) flags &= ~TextureFlags.LodLevel;
                        break;
                    case 10:
                        if ((flags & TextureFlags.RowWrap) != 0) gpu.RecordTexelFetch1D(handle);
                        break;
                    default: throw new InvalidOperationException("Invalid texture source command.");
                }
            }
            if (p[0] < 0)
            {
                if (ampere) throw AFail(c, $"TXQ query {p[4]}");
                gpu.Log($"Invalid or unsupported query type \"{(TexQuery)p[4]}\".");
                return;
            }
            args ??= inputs[..length].ToArray();
            SetBindingPair binding = (flags & TextureFlags.Bindless) != 0 ? default :
                meta >= 0 ? new SetBindingPair(TextureOperation.SlotQuerySet, meta) :
                c.ResourceManager.GetTextureOrImageBinding(inst, type, TextureFormat.Unknown, flags, slot, handle);
            var output = p[(8 + p[6])..];
            Operand[] results = ampere || inst == Instruction.TextureSample ? new Operand[p[7]] : null;
            for (int i = 0; i < p[7]; i++)
            {
                int dest = output[i], component = dest >> 9;
                Operand target = (dest & 256) != 0 ? Local() : Register(dest & 255, RegisterType.Gpr);
                if (results != null) results[i] = target;
                if (inst == Instruction.TextureSample) continue;
                if (component == -2) c.Add(new CommentNode("Unsupported component z or w found"));
                Operand result = component < 0 ? Const(0) : inst switch
                {
                    Instruction.Lod => c.FP32ConvertToS32(c.FPMultiply(c.Lod(type, flags, binding, component, args), ConstF(256f))),
                    Instruction.TextureQuerySize => c.TextureQuerySize(type, flags, binding, component, args),
                    _ => c.TextureQuerySamples(type, flags, binding, args),
                };
                c.Copy(target, result);
            }
            if (inst == Instruction.TextureSample) c.TextureSample(type, flags, binding, p[4], results, args);
            foreach (int write in output[p[7]..])
            {
                int i = write >> 16;
                Operand value = i < results.Length ? results[i] : ConstF(0);
                if ((write & 512) != 0)
                    value = c.PackHalf2x16(value, i + 1 < results.Length ? results[i + 1] : ConstF(0));
                if ((write & 256) == 0) c.Copy(Register(write & 255, RegisterType.Gpr), value);
            }
        }
    }
}
"#;

const SURFACE: &str = r#"        private static void EmitSurfacePlan(EmitterContext context)
        {
            var p = context.Plan;
            ApplySurface(context, p, p[13], TextureOperation.DefaultCbufSlot);
        }

        private static void ApplySurface(EmitterContext c, ReadOnlySpan<int> p, int handle,
                                         int slot, TextureFormat? forced = null)
        {
            var inst = (Instruction)p[0];
            var type = (SamplerType)p[1];
            var flags = (TextureFlags)p[2];
            bool bindless = p[8] != 0;
            bool metal = inst == Instruction.ImageAtomic && c.TranslatorContext.Options.Flags.HasFlag(TranslationFlags.MetalImageAtomics);
            bool tracing = c.TranslatorContext.RayTracingProgram != null;
            if (inst == Instruction.ImageLoad)
            {
                if (tracing) throw new InvalidOperationException("RT surface loads require a separately defined typed image-load contract.");
                if (p[5] == RegisterConsts.RegisterZeroIndex) return;
            }
            if (inst == Instruction.ImageStore && tracing && !bindless && !forced.HasValue)
            {
                if (p[7] == 0) throw new InvalidOperationException("RT surface stores support only bound, formatted R/RG/RGBA operations.");
                int[] record = p.ToArray();
                RayTracingSurfaces.EmitFormattedStore(c, handle, slot, format => ApplySurface(c, record, handle, slot, format));
                return;
            }
            if (metal)
            {
                if (p[11] == 2)
                    throw new NotSupportedException($"Metal 64-bit image atomics: only a 2D / 2D-array / 3D U64 max or min with no result ({(SuatomOp)(p[12] >> 8)}, {(SuDim)(p[12] & 255)}).");
                if (p[11] == 1)
                    throw new NotSupportedException("Metal image atomics require a 32-bit integer source size.");
                flags |= TextureFlags.AtomicMetal;
            }
            var gpu = c.TranslatorContext.GpuAccessor;
            if (type == SamplerType.None)
            {
                if (tracing && inst == Instruction.ImageStore)
                    throw new InvalidOperationException("RT formatted image store has an unsupported surface dimension.");
                gpu.Log(inst != Instruction.ImageAtomic ? "Invalid image store sampler type." : p[5] < 0
                    ? "Invalid image reduction sampler type." : "Invalid image atomic sampler type.");
                return;
            }

            Operand[] args = new Operand[p[6] + (metal && p[11] == 3 ? 1 : 0)];
            TextureFormat format = TextureFormat.Unknown;
            int index = 0;
            foreach (int cmd in p[14..])
            {
                if (cmd == -1)
                    format = p[3] switch
                    {
                        >= 0 => (TextureFormat)p[3],
                        _ when bindless => TextureFormat.Unknown,
                        -1 => forced ?? ShaderProperties.GetTextureFormat(gpu, handle, slot),
                        _ when slot != TextureOperation.DefaultCbufSlot => (TextureFormat)(-p[3]),
                        _ => ShaderProperties.GetTextureFormatAtomic(gpu, handle, strict: metal)
                    };
                else if (cmd < 0) args[p[8]] = c.ShiftRightS32(args[p[8]], Const(-2 - cmd));
                else if (index < args.Length) args[index++] = TextureRead(c, cmd);
            }
            SetBindingPair binding = bindless ? default :
                c.ResourceManager.GetTextureOrImageBinding(inst, type, format, flags, slot, handle);
            if (inst == Instruction.ImageLoad)
            {
                Operand[] dests = new Operand[p[9]];
                for (int i = 0; i < dests.Length; i++) dests[i] = Register(p[5] + i, RegisterType.Gpr);
                c.ImageLoad(type, format, flags, binding, p[4], dests, args);
                if (p[10] > 0) c.Copy(dests[0], c.BitwiseAnd(dests[0], Const(p[10])));
                if (p[10] < 0) c.Copy(dests[0], c.BitfieldExtractS32(dests[0], Const(0), Const(-p[10])));
            }
            else if (inst == Instruction.ImageStore)
                c.ImageStore(type, format, flags, binding, args);
            else
            {
                Operand result = c.ImageAtomic(type, format, flags, binding, args);
                if (p[5] >= 0) c.Copy(Register(p[5], RegisterType.Gpr), result);
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    crate::pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    let texture = shader.join("Instructions/InstEmitTexture.cs");
    let surface = shader.join("Instructions/InstEmitSurface.cs");
    let mut tex = crate::pinned(
        &texture,
        "0037f8d3d8ed2acb152f10d6c5c4b8a724382f1b7c254e8503fbc6431960efa7",
    )?;
    let mut surf = crate::pinned(
        &surface,
        "f4cd37b276bc7435e3ebe2b2ad12ce4acc6f04cfbf60753f656688114229a6eb",
    )?;
    for (src, anchor, body) in [
        (&mut tex, "        private enum TextureAction", TEXTURE),
        (&mut surf, "        private enum SurfaceAction", SURFACE),
    ] {
        ensure!(src.matches(anchor).count() == 1);
        src.truncate(src.find(anchor).unwrap());
        src.push_str(body);
    }
    fs::write(texture, tex)?;
    fs::write(surface, surf)?;
    Ok(())
}
