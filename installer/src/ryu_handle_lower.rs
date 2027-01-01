// SPDX-License-Identifier: MIT
//! Install the Rust texture handle planner after ryu_handles. Keep the
//! managed use lists, descriptor registry and diagnostics in shader order.
//! Adapted from Ryujinx Team and Contributors and nxnative contributors.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.Instructions;
using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.StructuredIr;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    static class BindlessElimination
    {
        private enum Mode { Direct, Deferred, Pool, Query, Slots, C2Slots, Reject, NeedsSign, UnsupportedAtomic }
        [Flags] private enum Options { Retype = 1, InsertLod = 2, Unsigned = 4 }

        [StructLayout(LayoutKind.Sequential)]
        private readonly record struct Plan(Mode Mode, int Slot, int Handle, Options Options,
            int TextureLength, int SamplerLength, int Start, int Count);

        [StructLayout(LayoutKind.Sequential)]
        private readonly record struct Choice(int Texture, int Sampler, int Slot, int Handle);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_handle_lower")]
        private static extern int Lower(ref int graph, int words, int count, ref int output, int capacity);

        // Bound the per-thread scratch, detach it on re-entry and drop all
        // references to shader operands before caching it for another block.
        [ThreadStatic] private static (List<int> Graph, Dictionary<Operand, int> Ids) _scratch;

        // Preserve both raw SSA edges (phi equality, masks and table candidates)
        // and the operand implied by the existing control-flow guards.
        private static int[] Analyze(BasicBlock block, LinkedListNode<INode> first, ResourceManager rm,
            IGpuAccessor gpu, bool defer, List<Operand> values)
        {
            var (graph, ids) = _scratch;
            _scratch = default;
            graph ??= new(64);
            ids ??= new();

            int Id(Operand operand)
            {
                ref int id = ref CollectionsMarshal.GetValueRefOrAddDefault(ids, operand, out bool found);
                if (!found)
                {
                    id = values.Count;
                    values.Add(operand);
                }
                return id;
            }

            graph.Add(gpu.QueryHostSupportsSeparateSampler() ? 1 : 0);
            graph.Add(gpu.QueryTextureArrayLengthFromPool());
            graph.Add(gpu.QuerySamplerArrayLengthFromPool());
            graph.Add(gpu.QueryConstantBuffer1Size() > 0 ? 1 : 0);
            graph.Add(defer ? 1 : 0);
            for (var node = first; node != null; node = node.Next)
            {
                if (node.Value is not TextureOperation tex || (tex.Flags & TextureFlags.Bindless) == 0) continue;
                graph.Add(Id(tex.GetSource(0)));
                graph.Add((int)tex.Inst);
                graph.Add((int)tex.Type);
                graph.Add((int)tex.Flags);
                graph.Add((int)tex.Format);
            }
            int count = (graph.Count - 5) / 5;
            for (int i = 0; i < values.Count; i++)
            {
                Operand value = values[i];
                Operation op = value.AsgOp as Operation;
                bool phi = value.AsgOp is PhiNode;
                int slot = -1;
                if (op is { Inst: Instruction.Load, SourcesCount: > 0 } &&
                    op.GetSource(0) is { Type: OperandType.Constant } binding)
                {
                    if (op.StorageKind == StorageKind.StorageBuffer && rm.TryGetComputeUniformSlot(binding.Value, out int uniform)) slot = uniform;
                    if (op.StorageKind == StorageKind.ConstantBuffer && rm.TryGetConstantBufferSlot(binding.Value, out int bank)) slot = bank;
                }
                int edges = phi ? value.AsgOp.SourcesCount : op switch
                {
                    { Inst: Instruction.Copy or Instruction.Shuffle } => 1,
                    { Inst: Instruction.BitwiseAnd or Instruction.BitwiseOr or Instruction.ShiftLeft or Instruction.ShiftRightU32 } => 2,
                    { Inst: Instruction.Load, StorageKind: StorageKind.StorageBuffer, SourcesCount: 3 } => 3,
                    _ => 0
                };
                graph.Add((int)value.Type);
                graph.Add(value.Value);
                graph.Add(phi ? -1 : (int)(op?.Inst ?? 0));
                graph.Add((int)(op?.StorageKind ?? 0));
                graph.Add(slot);
                graph.Add(phi ? Id(Utils.FindLastOperation(value, block)) : i);
                graph.Add(edges);
                for (int j = 0; j < edges; j++) graph.Add(Id(value.AsgOp.GetSource(j)));
            }

            Span<int> data = CollectionsMarshal.AsSpan(graph);
            int[] output = new int[checked(count * 12)];
            int used = Lower(ref data[0], data.Length, count, ref output[0], output.Length);
            if (used > output.Length)
            {
                output = new int[used];
                used = Lower(ref data[0], data.Length, count, ref output[0], output.Length);
            }
            if (used < count * 8 || used > output.Length)
                throw new InvalidOperationException("Invalid texture handle plans");
            if (graph.Capacity <= 16384)
            {
                graph.Clear();
                ids.Clear();
                _scratch = (graph, ids);
            }
            return output;
        }

        public static void RunPass(BasicBlock block, ResourceManager resourceManager, IGpuAccessor gpuAccessor, bool deferSeveral = false)
        {
            List<Operand> values = null;
            int[] output = null;
            int index = 0;
            LinkedListNode<INode> next;
            for (var node = block.Operations.First; node != null; node = next)
            {
                next = node.Next;
                if (node.Value is not TextureOperation tex) continue;
                if ((tex.Flags & TextureFlags.Bindless) == 0)
                {
                    if (tex.Set == TextureOperation.SlotQuerySet && tex.Inst is Instruction.TextureQuerySize or Instruction.TextureQuerySamples)
                        LowerMetadataQuery(block, node, tex, Const(resourceManager.GetSlotTextureQueryBinding(tex.Binding)), null, 0);
                    continue;
                }

                output ??= Analyze(block, node, resourceManager, gpuAccessor, deferSeveral, values = new());
                Plan plan = MemoryMarshal.Cast<int, Plan>(output.AsSpan())[index++];
                if (plan.Mode == Mode.Deferred) continue;
                if (plan.Mode == Mode.Direct)
                {
                    Bind(block, node, tex, resourceManager, gpuAccessor, plan.Slot, plan.Handle, plan.Options);
                    continue;
                }
                if (plan.Count > 0)
                {
                    Span<Choice> choices = MemoryMarshal.Cast<int, Choice>(output.AsSpan(plan.Start, 4 * plan.Count));
                    if (Resolve(block, node, tex, resourceManager, gpuAccessor, values, choices, plan.Options)) continue;
                }
                Dynamic(block, node, tex, resourceManager, gpuAccessor, plan);
            }
        }

        private static SamplerType Shape(SamplerType type)
        {
            type &= SamplerType.Mask | SamplerType.Array | SamplerType.Multisample;
            return type == SamplerType.TextureBuffer ? SamplerType.Texture1D : type;
        }

        private static bool Resolve(BasicBlock block, LinkedListNode<INode> node, TextureOperation tex,
            ResourceManager rm, IGpuAccessor gpu, List<Operand> values, Span<Choice> choices, Options options)
        {
            // Earlier operations may have established new descriptor shapes.
            // Retain the Rust candidate order and compact the live matches.
            if (choices.Length > 1)
            {
                int count = 0;
                foreach (Choice c in choices)
                {
                    Operand t = values[c.Texture];
                    if (rm.GetTextureTypes(t.GetCbufSlot(), t.GetCbufOffset(), tex.Inst.IsImage())
                        .TrueForAll(type => Shape(type) == Shape(tex.Type))) choices[count++] = c;
                }
                choices = choices[..count];
                if (count == 0) return false;
            }

            Operand original = tex.GetSource(0);
            int last = choices.Length - 1;
            Operand[] matches = new Operand[last];
            Operand[][] results = new Operand[last][];
            for (int i = 0; i <= last; i++)
            {
                Choice c = choices[i];
                Operand candidate = values[c.Texture];
                if (c.Sampler >= 0)
                {
                    candidate = Local();
                    block.Operations.AddBefore(node, new Operation(Instruction.BitwiseOr, candidate, values[c.Texture], values[c.Sampler]));
                }
                if (i == last)
                {
                    tex.SetSource(0, candidate);
                    break;
                }
                Operand[] sources = new Operand[tex.SourcesCount];
                sources[0] = candidate;
                for (int j = 1; j < sources.Length; j++) sources[j] = tex.GetSource(j);
                results[i] = new Operand[tex.DestsCount];
                for (int j = 0; j < results[i].Length; j++) results[i][j] = Local();
                TextureOperation read = new(tex.Inst, tex.Type, tex.Format, tex.Flags, tex.Set, tex.Binding, tex.Index, results[i], sources);
                Bind(block, block.Operations.AddBefore(node, read), read, rm, gpu, c.Slot, c.Handle, options);
                matches[i] = Local();
                block.Operations.AddBefore(node, new Operation(Instruction.CompareEqual, matches[i], original, candidate));
            }

            var after = node;
            for (int d = 0; d < tex.DestsCount && last != 0; d++)
            {
                Operand dest = tex.GetDest(d), value = Local();
                tex.SetDest(d, value);
                for (int i = last - 1; i >= 0; i--)
                {
                    Operand selected = i == 0 ? dest : Local();
                    after = block.Operations.AddAfter(after, new Operation(Instruction.ConditionalSelect, selected, matches[i], results[i][d], value));
                    value = selected;
                }
            }
            gpu.Log(last == 0
                ? "Bindless handle taken from the one constant buffer handle among its phi inputs."
                : $"Bindless handle chosen at run time among {choices.Length} constant buffer handles of its phi inputs.");
            if (Environment.GetEnvironmentVariable("DMSH_BINDLESS_TRACE") != null)
                Console.Error.WriteLine($"bindless handle from {choices.Length} phi candidate(s): {Describe(original, 0)}");
            Bind(block, node, tex, rm, gpu, choices[last].Slot, choices[last].Handle, options);
            return true;
        }

        private static void Bind(BasicBlock block, LinkedListNode<INode> node, TextureOperation tex,
            ResourceManager rm, IGpuAccessor gpu, int slot, int offset, Options options)
        {
            if (tex.Inst.IsImage() && tex.Format == TextureFormat.Unknown)
                tex.Format = tex.Inst == Instruction.ImageAtomic
                    ? ShaderProperties.GetTextureFormatAtomic(gpu, offset, slot, strict: tex.Flags.HasFlag(TextureFlags.AtomicMetal))
                    : ShaderProperties.GetTextureFormat(gpu, offset, slot);
            if ((options & Options.Retype) != 0)
            {
                if (tex.Inst is Instruction.TextureQuerySize or Instruction.TextureQuerySamples)
                {
                    int meta = gpu.QueryTextureMetadataSlot(offset, slot);
                    if (meta >= 0)
                    {
                        LowerMetadataQuery(block, node, tex, Const(rm.GetSlotTextureQueryBinding(meta)), null, 1);
                        return;
                    }
                }
                SamplerType type = gpu.QuerySamplerType(offset, slot);
                if (tex.Inst.IsTextureQuery()) tex.Type = type;
                else if (type == SamplerType.Texture1D)
                {
                    int coords = 2;
                    tex.Type = InstEmit.Sample1DAs2D ? SamplerType.Texture2D : type;
                    if (InstEmit.Sample1DAs2D) tex.InsertSource(coords++, Const(0));
                    if ((options & Options.InsertLod) != 0)
                    {
                        tex.SetLodLevelFlag();
                        tex.InsertSource(coords, Const(0));
                    }
                }
            }
            tex.SetBinding(rm.GetTextureOrImageBinding(tex.Inst, tex.Type, tex.Format,
                tex.Flags & ~TextureFlags.Bindless, slot, offset));
        }

        private static void Dynamic(BasicBlock block, LinkedListNode<INode> node, TextureOperation tex,
            ResourceManager rm, IGpuAccessor gpu, Plan plan)
        {
            Operand handle = tex.GetSource(0);
            if ((plan.Options & Options.Unsigned) != 0) tex.Format = TextureFormat.R32Uint;
            switch (plan.Mode)
            {
                case Mode.NeedsSign:
                    throw new NotSupportedException("Metal image min/max requires known descriptor signedness.");
                case Mode.UnsupportedAtomic:
                    throw new NotSupportedException("Metal image atomics require a statically resolved image handle.");
                case Mode.Query:
                    LowerMetadataQuery(block, node, tex, Const(rm.GetTextureQueryBinding()), handle, 1);
                    return;
                case Mode.Reject:
                    string name = tex.Inst.IsImage() ? tex.Type.GetGlslImageTypeName(tex.Format.GetComponentType()) : tex.Type.GlslTextureTypeName;
                    gpu.Log($"Failed to find handle source for bindless access of type \"{name}\".");
                    if (Environment.GetEnvironmentVariable("DMSH_BINDLESS_TRACE") != null)
                        Console.Error.WriteLine($"bindless {name} handle: {Describe(handle, 0)}");
                    for (int d = 0; d < tex.DestsCount; d++)
                        block.Operations.AddBefore(node, new Operation(Instruction.Copy, tex.GetDest(d), Const(0)));
                    Utils.DeleteNode(node, tex);
                    return;
            }

            Operand Emit(Instruction inst, Operand input, int immediate)
            {
                Operand result = Local();
                block.Operations.AddBefore(node, new Operation(inst, result, input, Const(immediate)));
                return result;
            }
            Operand texture = Emit(Instruction.BitwiseAnd, handle, 0xfffff);
            Operand sampler = Emit(Instruction.ShiftRightU32, handle, 20);
            tex.SetSource(0, Emit(Instruction.MinimumU32, texture, plan.TextureLength - 1));
            bool slots = plan.Mode is Mode.Slots or Mode.C2Slots;
            var binding = rm.GetTextureOrImageBinding(tex.Inst, tex.Type, tex.Format, tex.Flags & ~TextureFlags.Bindless,
                0, plan.Handle, plan.TextureLength, plan.SamplerLength != 0);
            if (slots) rm.NoteDynamicSlotArray(binding, plan.Mode == Mode.C2Slots);
            if (plan.SamplerLength == 0)
            {
                tex.TurnIntoArray(binding);
                return;
            }
            tex.InsertSource(1, Emit(Instruction.MinimumU32, sampler, plan.SamplerLength - 1));
            var separate = rm.GetTextureOrImageBinding(tex.Inst, SamplerType.None, tex.Format, TextureFlags.None,
                0, TextureHandle.PackOffsets(0, 0, TextureHandleType.Direct), plan.SamplerLength);
            if (slots) rm.NoteDynamicSlotArray(separate, plan.Mode == Mode.C2Slots);
            tex.TurnIntoArray(binding, separate);
        }

"#;

fn region<'a>(source: &'a str, first: &str, last: &str) -> Result<&'a str> {
    let start = source.find(first).context("Missing bindless helper")?;
    let length = source[start..]
        .find(last)
        .context("Missing end of bindless helper")?;
    Ok(&source[start..start + length])
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "IntermediateRepresentation/OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
        (
            "IntermediateRepresentation/TextureFlags.cs",
            "aa22b565cb2057812569c102ece2fcf9658c8f936ae6beb4d46d0feb4f3a5427",
        ),
        (
            "SamplerType.cs",
            "37ea0446fac9f1d8bc500f7e06e2b71bbd643969535330e0fb98104d179f962b",
        ),
        (
            "TextureFormat.cs",
            "e6d140246e688190c335f2c0603de4ff3f47f7c16a1fb510bdd036ac1641e155",
        ),
        (
            "TextureHandle.cs",
            "e72ac096d6dddcb57db0831fbf2e6d1269708f6e08446cc5f0ac5b9815c931d3",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    let path = shader.join("Translation/Optimizations/BindlessElimination.cs");
    let source = crate::pinned(
        &path,
        "af6fd8131ff74d917be11f6ed7b04ec90a0b78c75692a0a69c43b9ad3bca4821",
    )?;
    let trace = region(
        &source,
        "        // nxnative: an operand as text",
        "        private static bool GenerateBindlessAccess(",
    )?;
    let queries = region(
        &source,
        "        [System.Runtime.InteropServices.DllImport(\"feo_ryu\", EntryPoint = \"feo_ryu_bindless_queries\")]",
        "        // nxnative: a fixed word loaded",
    )?;
    fs::write(path, [BRIDGE, trace, queries, "    }\n}\n"].concat())?;
    Ok(())
}
