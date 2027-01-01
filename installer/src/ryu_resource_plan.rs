// SPDX-License-Identifier: MIT
//! Marshal whole-stage resource layouts and apply Rust texture and buffer plans.
//! Adapted from Ryujinx Team and Contributors and nxnative contributors (MIT).
use anyhow::{Context, Result};
use std::{fs, path::Path};

const RESERVATIONS: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_reservations")]
        private static extern int Plan(ref int plan, int words);

        internal ResourceReservations(bool isTransformFeedbackEmulated, bool vertexAsCompute)
            : this(null, isTransformFeedbackEmulated, vertexAsCompute, null, default, false) { }

        internal ResourceReservations(IGpuAccessor gpuAccessor, bool isTransformFeedbackEmulated,
            bool vertexAsCompute, IoUsage? vacInput, IoUsage vacOutput)
            : this(gpuAccessor, isTransformFeedbackEmulated, vertexAsCompute, vacInput, vacOutput, vertexAsCompute) { }

        private ResourceReservations(IGpuAccessor gpu, bool tfe, bool vertex, IoUsage? input, IoUsage output, bool maps)
        {
            const int Header = 14, Map = 144;
            Span<int> plan = stackalloc int[maps ? Header + 2 * Map : Header];
            plan.Clear();
            plan[0] = tfe ? 1 : 0;
            plan[1] = vertex ? 1 : 0;
            if (maps)
            {
                GeometryInputFixed = gpu.QueryGeometryInputFixed();
                if (input.HasValue)
                {
                    plan[2] = GeometryInputFixed ? 2 : 1;
                    if (!GeometryInputFixed) Gather(plan[3..], input.Value, gpu);
                }
                Gather(plan[6..], output, gpu);
            }
            if (Plan(ref plan[0], plan.Length) != 0) throw new InvalidOperationException("Invalid resource reservations");

            ReservedConstantBuffers = plan[0];
            ReservedStorageBuffers = plan[1];
            ReservedTextures = plan[2];
            ReservedImages = plan[3];
            VertexInfoConstantBufferBinding = plan[4];
            VertexOutputStorageBufferBinding = plan[5];
            GeometryVertexOutputStorageBufferBinding = plan[6];
            GeometryIndexOutputStorageBufferBinding = plan[7];
            IndexBufferTextureBinding = plan[8];
            TopologyRemapBufferTextureBinding = plan[9];
            _tfeBufferSbBaseBinding = plan[10];
            _vertexBufferTextureBaseBinding = plan[11];
            InputSizePerInvocation = plan[12];
            OutputSizePerInvocation = plan[13];
            if (!maps) return;
            _offsets = new(InputSizePerInvocation + OutputSizePerInvocation);
            AddOffsets(StorageKind.Input, plan.Slice(Header, InputSizePerInvocation));
            AddOffsets(StorageKind.Output, plan.Slice(Header + Map, OutputSizePerInvocation));
        }

        private static void Gather(Span<int> dst, IoUsage io, IGpuAccessor gpu)
        {
            dst[0] = (io.UsesRtLayer ? 1 : 0)
                | (io.UsesViewportIndex && gpu.QueryHostSupportsViewportIndexVertexTessellation() ? 2 : 0)
                | (io.UsesViewportMask && gpu.QueryHostSupportsViewportMask() ? 4 : 0);
            dst[1] = io.ClipDistancesWritten;
            dst[2] = io.UserDefinedMap;
        }

        private void AddOffsets(StorageKind storage, ReadOnlySpan<int> map)
        {
            for (int offset = 0; offset < map.Length; offset++)
            {
                int key = map[offset];
                if (key != 0) _offsets.Add(new(storage, (IoVariable)(key & 255), (key >> 8) & 255, key >> 16), offset);
            }
        }

"#;

const UNIFY: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        private readonly record struct ResourceRow(int Set, int Binding, int A, int B, int C, int Result);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_unify_arrays")]
        private static extern int Unify(ref ResourceRow rows, int count);

        public void UnifyArrayTypes(IReadOnlyList<Function> funcs)
        {
            List<TextureOperation> ops = [];
            foreach (var func in funcs)
                foreach (var block in func.Blocks)
                    foreach (var node in block.Operations)
                        if (node is TextureOperation op) ops.Add(op);
            if (ops.Count < 2) return;

            Span<ResourceRow> rows = ops.Count <= 64 ? stackalloc ResourceRow[ops.Count] : new ResourceRow[ops.Count];
            for (int i = 0; i < ops.Count; i++)
            {
                var op = ops[i];
                Properties.Textures.TryGetValue(new(op.Set, op.Binding), out var def);
                rows[i] = new(op.Set, op.Binding, (int)op.Type, (int)op.Inst, (int)op.Flags, def.ArrayLength);
            }
            if (Unify(ref rows[0], rows.Length) != 0) throw new InvalidOperationException("Invalid texture uses");
            HashSet<SetBindingPair> changed = null;
            for (int i = 0; i < ops.Count; i++)
            {
                int layer = rows[i].Result;
                var op = ops[i];
                if (layer == 0 || (op.Type & SamplerType.Array) != 0) continue;
                if (layer > 0)
                    op.InsertSource(layer, (op.Flags & TextureFlags.IntCoords) != 0 ? OperandHelper.Const(0) : OperandHelper.ConstF(0f));
                op.Type |= SamplerType.Array;
                SetBindingPair pair = new(op.Set, op.Binding);
                if (!(changed ??= []).Add(pair)) continue;
                var def = Properties.Textures[pair];
                Properties.AddOrUpdateTexture(new(def.Set, def.Binding, def.ArrayLength, def.Separate,
                    def.Name, def.Type | SamplerType.Array, def.Format, def.Flags));
            }
            if (changed == null) return;
            foreach (var (key, meta) in new List<KeyValuePair<TextureInfo, TextureMeta>>(_usedTextures))
            {
                if (meta.Type == SamplerType.None || !changed.Contains(new(meta.Set, meta.Binding))) continue;
                var updated = meta;
                updated.Type |= SamplerType.Array;
                _usedTextures[key] = updated;
            }
        }

"#;

const BUFFERS: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_buffer_descriptors")]
        private static extern int BuildBuffers(ref ResourceRow rows, int count, int storage, uint written, uint bounded);

        public BufferDescriptor[] GetConstantBufferDescriptors() => GetBufferDescriptors(false);
        public BufferDescriptor[] GetStorageBufferDescriptors() => GetBufferDescriptors(true);

        private BufferDescriptor[] GetBufferDescriptors(bool storage)
        {
            int count = storage ? _sbSlots.Count : _cbSlotToBindingMap.Length;
            if (count == 0) return [];
            Span<ResourceRow> rows = count <= 32 ? stackalloc ResourceRow[count] : new ResourceRow[count];
            if (storage)
            {
                int i = 0;
                foreach (var (key, slot) in _sbSlots)
                {
                    var pair = _sbSlotToBindingMap[slot];
                    rows[i++] = new(pair.SetIndex, pair.Binding, slot, key, 0, 0);
                }
            }
            else
            {
                for (int slot = 0; slot < count; slot++)
                {
                    var pair = _cbSlotToBindingMap[slot];
                    bool used = _usedConstantBufferBindings.Contains(pair.Binding);
                    int words = used && pair.Binding >= 0 && Properties.BoundedConstantBuffers.TryGetValue(pair.Binding, out int idx)
                        ? Properties.FixedUniformWords[idx] : 0;
                    rows[slot] = new(pair.SetIndex, pair.Binding, slot, words, used ? 1 : 0, 0);
                }
            }
            int n = BuildBuffers(ref rows[0], count, storage ? 1 : 0, _sbSlotWritten, _sbSlotBounded);
            if ((uint)n > count) throw new InvalidOperationException("Invalid buffer descriptor count");
            // The original uniform table has one entry per distinct used binding.
            if (!storage && n > _usedConstantBufferBindings.Count) throw new IndexOutOfRangeException();
            var result = new BufferDescriptor[n];
            for (int i = 0; i < n; i++)
            {
                var row = rows[i];
                result[i] = storage
                    ? new(row.Set, row.Binding, row.A, row.B, row.C, (BufferUsageFlags)row.Result)
                    : new(row.Set, row.Binding, row.A, row.Result);
            }
            return result;
        }

"#;

fn replace(source: &mut String, start: &str, end: &str, bridge: &str) -> Result<()> {
    let at = source.find(start).context("Missing resource method")?;
    let length = source[at..]
        .find(end)
        .context("Missing resource method boundary")?;
    source.replace_range(at..at + length, bridge);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "Translation/IoUsage.cs",
            "ec826cfa20ab4327f794fc3ab6e725165b408dc9e5229e4df3ef817a1052d307",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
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
            "BufferUsageFlags.cs",
            "83ab1648d0040c1b2cb76ac873910dd506baa6a17f1f01dcf3e305645469d0f7",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    let reservations = shader.join("Translation/ResourceReservations.cs");
    let manager = shader.join("Translation/ResourceManager.cs");
    let mut layout = crate::pinned(
        &reservations,
        "6b4aee2be9f9b3784248568991b3735c17a32b230b7944d85d24b50f94993034",
    )?
    .replace(
        "using System.Numerics;",
        "using System;\nusing System.Runtime.InteropServices;",
    );
    let mut resources = crate::pinned(
        &manager,
        "e1c9e32efdf97daa2e3ebd060fdba2fe37037b1270c905ad0fcb231ae8599590",
    )?
    .replace(
        "using System.Globalization;",
        "using System.Globalization;\nusing System.Runtime.InteropServices;",
    );
    replace(
        &mut layout,
        "        internal ResourceReservations(bool",
        "        internal static bool IsVectorOrArrayVariable",
        RESERVATIONS,
    )?;
    replace(
        &mut resources,
        "        public void UnifyArrayTypes(",
        "        private static TextureMeta MergeTextureMeta(",
        UNIFY,
    )?;
    replace(
        &mut resources,
        "        public BufferDescriptor[] GetConstantBufferDescriptors()",
        "        // nxnative: every access sharing",
        BUFFERS,
    )?;
    fs::write(reservations, layout)?;
    fs::write(manager, resources)?;
    Ok(())
}
