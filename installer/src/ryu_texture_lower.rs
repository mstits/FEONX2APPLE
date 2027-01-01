//! Install a function-wide batch of texture lowering plans. Keep the live
//! use lists, GPU queries, and render-scale helper calls in the managed IR.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;
using Node = System.Collections.Generic.LinkedListNode<Ryujinx.Graphics.Shader.IntermediateRepresentation.INode>;

namespace Ryujinx.Graphics.Shader.Translation.Transforms
{
    static class TexturePass
    {
        private enum Mode { Keep, Texel, Base, ZeroLod, QueryLod, Split, Sampler, Bounds, Overflow, Missing }

        [StructLayout(LayoutKind.Sequential)]
        private struct Sample
        {
            public int Type, Flags, Index, Sources, Dests, Constants, Facts, Precision, Format;
            public int Dims, Handles, Normalize, Bias, BiasScale, Snorm;
            public Mode Mode;
            public int First, Remove, Offsets, Replay;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_texture_lower")]
        private static extern int Plan(ref Sample rows, int count);

        private static Sample Read(TransformContext context, TextureOperation tex)
        {
            ResourceManager rm = context.ResourceManager;
            IGpuAccessor gpu = context.GpuAccessor;
            bool indexed = rm.IsArrayOfTexturesOrImages(tex.Binding, false);
            bool separate = tex.SamplerBinding >= 0;
            bool samplerIndexed = separate && rm.IsArrayOfTexturesOrImages(tex.SamplerBinding, false);
            bool unnormalized = (tex.Flags & TextureFlags.Bindless) == 0 && !indexed &&
                rm.TryGetCbufSlotAndHandleForTexture(tex.Binding, out int slot, out int handle) &&
                !gpu.QueryTextureCoordNormalized(handle, slot);
            int precision = gpu.QueryHostGatherBiasPrecision();
            bool multiple = (tex.Flags & TextureFlags.Offsets) != 0;
            bool gatherOffsets = multiple && gpu.QueryHostSupportsTextureGatherOffsets();
            bool runtime = multiple ? gpu.QueryHostSupportsNonConstantTextureGatherOffsets()
                                    : gpu.QueryHostSupportsNonConstantTextureOffset();
            int format = 0;
            if (tex.Type == SamplerType.TextureBuffer && !gpu.QueryHostSupportsSnormBufferTextureFormat() &&
                (tex.Flags & TextureFlags.Bindless) == 0 &&
                rm.TryGetCbufSlotAndHandleForTexture(tex.Binding, out slot, out handle))
                format = (int)gpu.QueryTextureFormat(handle, slot);

            int constants = 0;
            if ((tex.Flags & (TextureFlags.Offset | TextureFlags.Offsets)) != 0)
                for (int i = 0; i < Math.Min(32, tex.SourcesCount); i++)
                    if (tex.GetSource(i).Type == OperandType.Constant) constants |= 1 << i;

            return new Sample
            {
                Type = (int)tex.Type, Flags = (int)tex.Flags, Index = tex.Index,
                Sources = tex.SourcesCount, Dests = tex.DestsCount, Constants = constants,
                Facts = (indexed ? 1 : 0) | (samplerIndexed ? 2 : 0) | (separate ? 4 : 0) |
                        (unnormalized ? 8 : 0) | (gatherOffsets ? 16 : 0) | (runtime ? 32 : 0) |
                        (context.Stage == ShaderStage.Fragment ? 64 : 0),
                Precision = precision, Format = format
            };
        }

        public static void RunPass(TransformContext context)
        {
            List<Sample> samples = [];
            foreach (BasicBlock block in context.Blocks)
                foreach (INode op in block.Operations)
                    if (op is TextureOperation { Inst: Instruction.TextureSample } tex)
                        samples.Add(Read(context, tex));

            Span<Sample> rows = CollectionsMarshal.AsSpan(samples);
            int changed = rows.IsEmpty ? 0 : Plan(ref rows[0], rows.Length);
            if (changed < 0)
            {
                ref Sample bad = ref rows[~changed];
                throw bad.Mode switch
                {
                    Mode.Sampler => new ArgumentException($"Invalid sampler type \"{(SamplerType)bad.Type}\"."),
                    Mode.Bounds => new IndexOutOfRangeException(),
                    Mode.Overflow => new OverflowException(),
                    Mode.Missing => new NullReferenceException(),
                    _ => new InvalidOperationException("Invalid texture sample operand layout")
                };
            }
            if (changed == 0 && !context.Stage.SupportsRenderScale) return;

            int cursor = 0, remaining = 0;
            foreach (BasicBlock block in context.Blocks)
            {
                for (Node node = block.Operations.First; node != null; node = node.Next)
                {
                    if (node.Value is not TextureOperation tex) continue;
                    if (context.Stage.SupportsRenderScale)
                    {
                        InsertTexelFetchScale(context.Hfm, node, context.ResourceManager, context.Stage);
                        InsertTextureSizeUnscale(context.Hfm, node, context.ResourceManager, context.Stage);
                    }
                    if (tex.Inst != Instruction.TextureSample) continue;
                    // Split gathers are inserted before the preceding sample.
                    // The walker sees earlier insertions again without offsets.
                    bool replay = remaining > 0;
                    ref Sample p = ref rows[replay ? cursor - 1 : cursor++];
                    remaining = replay ? remaining - 1 : p.Replay;
                    if (p.Normalize != 0 || p.Bias != 0) Coordinates(context, node, tex, in p);
                    if (!replay && p.Mode != Mode.Keep)
                    {
                        // With a zero component mask the removed node has no
                        // successor. Advance the plan cursor to the next block.
                        if (p.Offsets == 0)
                            for (Node next = node.Next; next != null; next = next.Next)
                                if (next.Value is TextureOperation { Inst: Instruction.TextureSample }) cursor++;
                        node = Replace(node, tex, in p);
                    }
                    if (p.Snorm != 0) node = Snorm(node, p.Snorm);
                }
            }
        }

        private static Operand Emit(Node node, Instruction inst, params Operand[] args)
        {
            Operand result = Local();
            node.List.AddBefore(node, new Operation(inst, result, args));
            return result;
        }

        private static TextureOperation Texture(TextureOperation src, Instruction inst, int index,
                                                 Operand[] dests, Operand[] args)
        {
            TextureFlags flags = src.Flags;
            if (inst == Instruction.TextureSample) flags &= ~(TextureFlags.Offset | TextureFlags.Offsets);
            TextureOperation op = new(inst, src.Type, src.Format, flags, src.Set, src.Binding, index, dests, args);
            if (src.SamplerBinding >= 0)
                op.TurnIntoArray(new(src.Set, src.Binding), new(src.SamplerSet, src.SamplerBinding));
            return op;
        }

        private static Operand Size(Node node, TextureOperation tex, int index, int handles, Operand lod)
        {
            Operand[] args = new Operand[handles + 1];
            for (int h = 0; h < handles; h++) args[h] = tex.GetSource(h);
            args[handles] = lod;
            Operand size = Local();
            node.List.AddBefore(node, Texture(tex, Instruction.TextureQuerySize, index, [size], args));
            return size;
        }

        private static void Coordinates(TransformContext context, Node node, TextureOperation tex, in Sample p)
        {
            for (int i = 0; i < p.Normalize; i++)
            {
                Operand size = Local();
                Node query = node.List.AddBefore(node, new TextureOperation(Instruction.TextureQuerySize,
                    tex.Type, tex.Format, tex.Flags, tex.Set, tex.Binding, i, [size], [Const(0)]));
                context.ResourceManager.SetUsageFlagsForTextureQuery(tex.Binding, tex.Type);
                Operand divisor = Emit(node, Instruction.ConvertS32ToFP32, size);
                tex.SetSource(i, Emit(node, Instruction.FP32 | Instruction.Divide, tex.GetSource(i), divisor));
                InsertTextureSizeUnscale(context.Hfm, query, context.ResourceManager, context.Stage);
            }
            for (int i = 0; i < p.Bias; i++)
            {
                Operand size = Size(node, tex, i, p.Handles, Const(0));
                Operand scaled = Emit(node, Instruction.FP32 | Instruction.Multiply,
                    Emit(node, Instruction.ConvertS32ToFP32, size), Const(p.BiasScale));
                Operand bias = Emit(node, Instruction.FP32 | Instruction.Divide, ConstF(1f), scaled);
                int slot = p.Handles + i;
                tex.SetSource(slot, Emit(node, Instruction.FP32 | Instruction.Add, tex.GetSource(slot), bias));
            }
        }

        private static Node Replace(Node node, TextureOperation tex, in Sample p)
        {
            Node old = node;
            Operand[] args = new Operand[tex.SourcesCount - p.Remove];
            for (int i = 0; i < args.Length; i++)
                args[i] = tex.GetSource(i < p.First ? i : i + p.Remove);
            Operand[] dests = new Operand[tex.DestsCount];
            for (int i = 0; i < dests.Length; i++) dests[i] = tex.GetDest(i);

            bool split = p.Mode == Mode.Split;
            Operand[] coords = new Operand[p.Dims];
            for (int i = 0; i < coords.Length; i++)
            {
                Operand v = args[p.Handles + i];
                // Match the SPIR-V generator's NaN handling before offsetting.
                coords[i] = split ? Emit(node, Instruction.ConditionalSelect,
                    Emit(node, Instruction.IsNan, v), ConstF(0), v) : v;
            }

            Operand[] sizes = new Operand[p.Dims];
            if (p.Mode != Mode.Texel)
            {
                Operand lod = null;
                if (p.Mode == Mode.QueryLod)
                {
                    lod = Local();
                    node.List.AddBefore(node, Texture(tex, Instruction.Lod, 0, [lod], args[..(p.Handles + p.Dims)]));
                }
                else if (p.Mode == Mode.ZeroLod) lod = Const(0);
                for (int i = 0; i < sizes.Length; i++)
                    sizes[i] = Size(node, tex, i, p.Handles,
                        lod == null ? Const(0) : Emit(node, Instruction.ConvertFP32ToS32, lod));
            }

            int dest = 0;
            for (int offsets = p.Offsets; offsets != 0; offsets >>= 4)
            {
                int start = p.First + (offsets & 15) - 1;
                for (int i = 0; i < p.Dims; i++)
                {
                    Operand displacement = tex.GetSource(start + i);
                    if (p.Mode != Mode.Texel)
                        displacement = Emit(node, Instruction.FP32 | Instruction.Divide,
                            Emit(node, Instruction.ConvertS32ToFP32, displacement),
                            Emit(node, Instruction.ConvertS32ToFP32, sizes[i]));
                    Instruction add = p.Mode == Mode.Texel ? Instruction.Add : Instruction.FP32 | Instruction.Add;
                    args[p.Handles + i] = Emit(node, add, coords[i], displacement);
                }
                // Each split gather selects W, the texel at (0,0).
                node = node.List.AddBefore(node, Texture(tex, Instruction.TextureSample,
                    split ? 8 : tex.Index, split ? [dests[dest++]] : dests, args));
            }

            node.List.Remove(old);
            for (int i = 0; i < tex.SourcesCount; i++) tex.SetSource(i, null);
            return node;
        }

        private static Node Snorm(Node node, int factor)
        {
            INode sample = node.Value;
            for (int i = 0; i < sample.DestsCount; i++)
            {
                Operand dest = sample.GetDest(i);
                INode[] uses = dest.UseOps.ToArray();
                Operation conv = new(Instruction.ConvertS32ToFP32, Local(), dest);
                Operation norm = new(Instruction.FP32 | Instruction.Multiply, Local(), conv.Dest, Const(factor));
                node = node.List.AddAfter(node, conv);
                node = node.List.AddAfter(node, norm);
                foreach (INode use in uses)
                    if (use is Operation op)
                        for (int j = 0; j < op.SourcesCount; j++)
                            if (op.GetSource(j) == dest) op.SetSource(j, norm.Dest);
            }
            return node;
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, hash) in [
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
    ] {
        crate::pinned(&shader.join(file), hash)?;
    }
    let dir = shader.join("Translation/Transforms");
    let pass = dir.join("TexturePass.cs");
    let driver = dir.join("TransformPasses.cs");
    let text = crate::pinned(
        &pass,
        "1e1caf6ed5e7365b645e21cb4aa7f53f9079bc6195203f992de89d1df12a0b16",
    )?;
    // geometry_lower has already combined the final two passes.
    let source = crate::pinned(
        &driver,
        "b28d816beb8f8a17ff5786f967392598cbadd0da5163503744619ff85b48f73e",
    )?;
    let call = "RunPass<TexturePass>(context);";
    ensure!(
        source.matches(call).count() == 1,
        "Unexpected texture pass scheduling"
    );
    let pos = |name: &str| {
        text.find(name)
            .context("Missing pinned texture pass section")
    };
    let start = pos("        private static LinkedListNode<INode> InsertTexelFetchScale(")?;
    let end = pos("        private static LinkedListNode<INode> InsertCoordNormalization(")?;
    let helpers = pos("        private static bool IsImageInstructionWithScale(")?;
    fs::write(pass, [BRIDGE, &text[start..end], &text[helpers..]].concat())?;
    fs::write(
        driver,
        source.replace(call, "TexturePass.RunPass(context);"),
    )?;
    Ok(())
}
