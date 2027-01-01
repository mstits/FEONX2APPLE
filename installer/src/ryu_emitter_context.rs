// SPDX-License-Identifier: MIT
//! Preserve the managed operation graph while Rust plans whole shader stages.
//! The binding runs after the batch emitter and Maxwell field adapters.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_emitter_context")]
        private static extern int BuildStage(ref int request, int words, ref byte locations, int count,
                                             ref int rows, int capacity);

        [System.Runtime.CompilerServices.InlineArray(64)]
        private struct StageValues { private Operand _first; }

        private bool EmitStage(ReadOnlySpan<int> request, int capacity,
                               ReadOnlySpan<byte> locations = default, Operand vertexCount = null)
        {
            int[] rented = null;
            Operand[] large = null;
            int words = checked(capacity * 8);
            Span<int> rows = capacity <= 96 ? stackalloc int[words]
                : (rented = ArrayPool<int>.Shared.Rent(words));
            try
            {
                int result = BuildStage(ref MemoryMarshal.GetReference(request), request.Length,
                    ref MemoryMarshal.GetReference(locations), locations.Length, ref rows[0], capacity);
                int count = result < 0 ? ~result : result;
                if (count > capacity || result == int.MinValue)
                    throw new InvalidOperationException("Invalid shader stage plan");

                StageValues small = default;
                Span<Operand> values = count <= 64 ? small : (large = ArrayPool<Operand>.Shared.Rent(count));
                _operations.EnsureCapacity(checked(_operations.Count + count));
                for (int i = 0; i < count; i++)
                {
                    var row = rows.Slice(8 * i, 8);
                    int kind = row[1];
                    switch (row[0])
                    {
                        case -1: values[i] = Label(); continue;
                        case -2: values[i] = Register(kind, RegisterType.Gpr); continue;
                        case -3: values[i] = Const(kind); continue;
                        case -4:
                            values[i] = Instructions.AttributeMap.GenerateAttributeLoad(this, null, kind, true, false);
                            continue;
                    }

                    var inst = (Instruction)row[0];
                    Debug.Assert(inst != Instruction.FP32, $"Invalid alpha test operation \"{TranslatorContext.Definitions.AlphaTestCompare}\".");
                    Operand dest = row[2] switch { -1 => null, -2 => Local(), int label => values[label] };
                    int arity = row[3] & 7;
                    Operand[] sources = arity == 0 ? [] : new Operand[arity];
                    for (int j = 0; j < arity; j++)
                    {
                        int id = row[4 + j];
                        sources[j] = (row[3] & (8 << j)) == 0 ? Const(id) : id == -1 ? vertexCount : values[id];
                    }
                    switch (inst)
                    {
                        case Instruction.EmitVertex: this.EmitVertex(); break;
                        case Instruction.EndPrimitive: this.EndPrimitive(); break;
                        case Instruction.TextureSample:
                            var reservations = ResourceManager.Reservations;
                            var texture = kind == 0 ? reservations.GetIndexBufferTextureSetAndBinding()
                                : reservations.GetTopologyRemapBufferTextureSetAndBinding();
                            this.TextureSample(SamplerType.TextureBuffer, TextureFlags.IntCoords, texture, 1, [dest], sources);
                            break;
                        default: Add(inst, (StorageKind)kind, dest, sources); break;
                    }
                    values[i] = dest;
                }
                return result >= 0;
            }
            finally
            {
                if (large != null) ArrayPool<Operand>.Shared.Return(large, clearArray: true);
                if (rented != null) ArrayPool<int>.Shared.Return(rented);
            }
        }

        private void EmitStart()
        {
            if (TranslatorContext.Options.Flags.HasFlag(TranslationFlags.VertexA)) return;
            var defs = TranslatorContext.Definitions;
            if (!VertexAsCompute)
            {
                if (defs.Stage == ShaderStage.Vertex)
                    this.Store(StorageKind.Output, IoVariable.PointSize, null, ConstF(defs.PointSize));
                return;
            }

            var rm = ResourceManager;
            var r = rm.Reservations;
            int stride = defs.Stage == ShaderStage.Geometry && r.GeometryInputFixed ? r.OutputSizePerInvocation : -1;
            Span<int> spec = stackalloc int[13 + 34];
            spec[0] = 0;
            spec[1] = (int)defs.Stage;
            spec[2] = BitConverter.SingleToInt32Bits(defs.PointSize);
            spec[3] = r.VertexInfoConstantBufferBinding;
            spec[4] = defs.InputTopology.InputVertexCount;
            spec[5] = rm.LocalVertexIndexVertexRateMemoryId;
            spec[6] = rm.LocalVertexIndexInstanceRateMemoryId;
            spec[7] = rm.LocalTopologyRemapMemoryId;
            spec[8] = rm.LocalGeometryOutputVertexCountMemoryId;
            spec[9] = rm.LocalGeometryOutputIndexCountMemoryId;
            spec[10] = rm.LocalGeometryPrimitiveOpenMemoryId;
            spec[11] = rm.LocalVertexDataMemoryId;
            spec[12] = stride;
            int words = 13;
            if (stride >= 0)
            {
                if (r.TryGetOffset(StorageKind.Output, IoVariable.Position, 0, 3, out int offset)) spec[words++] = offset;
                if (r.TryGetOffset(StorageKind.Output, IoVariable.PointSize, 0, 0, out offset)) spec[words++] = offset;
                for (int i = 0; i < 32; i++)
                    if (r.TryGetOffset(StorageKind.Output, IoVariable.UserDefined, i, 3, out offset)) spec[words++] = offset;
            }
            EmitStage(spec[..words], checked(48 + Math.Max(0, stride) + words - 13));
        }

"#;

const VERTEX: &str = r#"        public void PrepareForVertexReturn()
        {
            var gpu = TranslatorContext.GpuAccessor;
            var defs = TranslatorContext.Definitions;
            if (!gpu.QueryHostSupportsTransformFeedback() && gpu.QueryTransformFeedbackEnabled() &&
                defs.Stage == ShaderStage.Vertex)
            {
                Operand count = this.Load(StorageKind.ConstantBuffer, SupportBuffer.Binding, Const((int)SupportBufferField.TfeVertexCount));
                for (int i = 0; i < ResourceReservations.TfeBuffersCount; i++)
                {
                    var locations = gpu.QueryTransformFeedbackVaryingLocations(i);
                    int stride = gpu.QueryTransformFeedbackStride(i);
                    int binding = locations.ContainsAnyExcept((byte)0xff)
                        ? ResourceManager.Reservations.GetTfeBufferStorageBufferBinding(i) : 0;
                    EmitStage([6, i, stride, binding], checked(11 + 3 * locations.Length), locations, count);
                }
            }

            bool depth = defs.DepthMode && !gpu.QueryHostSupportsDepthClipControl();
            if (defs.ViewportTransformDisable || depth)
                EmitStage([5, defs.ViewportTransformDisable ? 1 : 0, depth ? 1 : 0], 14);
        }

"#;

const FINISH: &str = r#"        public bool PrepareForReturn()
        {
            if (IsNonMain) return true;
            var defs = TranslatorContext.Definitions;
            var gpu = TranslatorContext.GpuAccessor;
            if (defs.LastInVertexPipeline && (defs.Stage is ShaderStage.Vertex or ShaderStage.TessellationEvaluation) &&
                (TranslatorContext.Options.Flags & TranslationFlags.VertexA) == 0)
            {
                PrepareForVertexReturn();
            }
            else if (defs.Stage == ShaderStage.Geometry && defs.GpPassthrough && !gpu.QueryHostSupportsGeometryShaderPassthrough())
            {
                var topology = defs.InputTopology;
                Span<int> spec = stackalloc int[3 + topology.InputVertexCountNoAdjacency];
                spec[0] = 2;
                spec[1] = (int)topology;
                spec[2] = TranslatorContext.UsesViewportMask && gpu.QueryHostSupportsViewportMask() ? 1 : 0;
                var usage = TranslatorContext.AttributeUsage;
                for (int i = 3; i < spec.Length; i++)
                    spec[i] = gpu.QueryGeometryInputFixed() ? ~usage.UsedOutputAttributes : usage.PassthroughAttributes;
                EmitStage(spec, 6 + (spec.Length - 3) * (33 * 8 + 1));
            }
            else if (defs.Stage == ShaderStage.Fragment)
            {
                // Native BGRA support needs at most two rows per channel and 29 for tests and depth.
                bool bgra = gpu.QueryHostSupportsBgraFormat();
                return EmitStage([1, defs.OmapTargets, defs.AlphaToCoverageDitherEnable ? 1 : 0,
                    bgra ? 1 : 0, defs.OmapDepth ? TranslatorContext.GetDepthRegister() : -1,
                    (int)defs.AlphaTestCompare, BitConverter.SingleToInt32Bits(defs.AlphaTestReference)], bgra ? 96 : 224);
            }

            if (VertexAsCompute)
            {
                var r = ResourceManager.Reservations;
                if (defs.Stage == ShaderStage.Vertex)
                {
                    int stride = r.OutputSizePerInvocation;
                    EmitStage([3, r.VertexInfoConstantBufferBinding, r.VertexOutputStorageBufferBinding,
                        ResourceManager.LocalVertexDataMemoryId, stride], checked(6 + 3 * stride));
                }
                else if (defs.Stage == ShaderStage.Geometry)
                {
                    int stride = defs.GetGeometryOutputIndexBufferStridePerInstance(r.GeometryInputFixed);
                    EmitStage([4, r.VertexInfoConstantBufferBinding, r.GeometryIndexOutputStorageBufferBinding,
                        ResourceManager.LocalGeometryOutputIndexCountMemoryId, r.GeometryInputFixed ? 1 : 0,
                        stride, defs.ThreadsPerInputPrimitive], 24);
                }
            }
            return true;
        }

"#;

pub fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, digest) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "ShaderStage.cs",
            "638b5c4b3c28b3ac4268ac4f2fb067d82eef662866b81f56bd83d062363709ed",
        ),
        (
            "InputTopology.cs",
            "452ece086269573775a590793c066e0ac0992f4ab2195507344f4042aeb9e17b",
        ),
        (
            "AlphaTestOp.cs",
            "39d027f1dcd3d6936411edf7c4f512be7979140e92de9c84a507bb57e471341a",
        ),
        (
            "SupportBuffer.cs",
            "c34c4a966fe2a2fd2867d35c28675a362a33e00640b53031523c3cbf179195ca",
        ),
        (
            "VertexInfoBuffer.cs",
            "aae42b60a56790648bdf40298e50afa7bed40da05ce296fbf0748d8c4648bd28",
        ),
    ] {
        crate::pinned(&shader.join(name), digest)?;
    }
    let path = shader.join("Translation/EmitterContext.cs");
    let mut text = crate::pinned(
        &path,
        "341808eafa4fa1ca27f0ee8351f1404ef452c6ab4156b1f239514d43e1d5cd8f",
    )?;
    for (first, after, body) in [
        ("private void EmitStart()", "public Operand Add(", BRIDGE),
        (
            "public void PrepareForVertexReturn()",
            "public void PrepareForVertexReturn(out",
            VERTEX,
        ),
        (
            "public bool PrepareForReturn()",
            "public Operation[] GetOperations()",
            FINISH,
        ),
    ] {
        let start = text
            .find(&format!("        {first}"))
            .context("Missing shader stage")?;
        let end = text
            .find(&format!("        {after}"))
            .context("Missing shader stage end")?;
        ensure!(start < end, "Unexpected shader stage order");
        text.replace_range(start..end, body);
    }
    // emit_memory, gmem and helpers now construct these atomics directly.
    // The retry loops still call the four-source compare-and-swap overload.
    let helpers = shader.join("Translation/EmitterContextInsts.cs");
    let mut insts = crate::pinned(
        &helpers,
        "5e61e71ba0973393dd8d06a8cef4e1c20ad74139a15d22593d2db4fcf6245297",
    )?;
    for (first, after, count) in [
        ("Operand AtomicAnd(", "Operand AtomicCompareAndSwap(", 1),
        ("Operand AtomicOr(", "Operand Ballot(", 7),
    ] {
        let start = insts
            .find(&format!("        public static {first}"))
            .context("Missing emitter overload")?;
        let end = insts
            .find(&format!("        public static {after}"))
            .context("Missing retained overload")?;
        ensure!(
            start < end && insts[start..end].matches("        public static ").count() == count,
            "Unexpected overloads for {first}"
        );
        insts.replace_range(start..end, "");
    }
    fs::write(helpers, insts)?;
    fs::write(
        path,
        text.replace(
            "using System.Numerics;",
            "using System.Runtime.InteropServices;",
        ),
    )?;
    Ok(())
}
