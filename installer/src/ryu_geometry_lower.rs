// SPDX-License-Identifier: MIT
//! Batch the consecutive vertex and geometry compute passes. The managed
//! bridge resolves reservations and materializes the planned IR in order.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"    static class GeometryToCompute
    {
        [DllImport("feo_ryu", EntryPoint = "feo_ryu_geometry_lower")]
        static extern int Lower(ref int layout, ref int requests, int count, ref int rows, int capacity);

        public static void RunPass(TransformContext context)
        {
            var definitions = context.Definitions;
            if (!context.UsedFeatures.HasFlag(FeatureFlags.VtgAsCompute) ||
                definitions.Stage is not (ShaderStage.Vertex or ShaderStage.Geometry)) return;

            var resources = context.ResourceManager;
            var r = resources.Reservations;
            bool geometry = definitions.Stage == ShaderStage.Geometry;
            List<LinkedListNode<INode>> nodes = new();
            List<int> requests = new();
            int capacity = 0;
            foreach (BasicBlock block in context.Blocks)
            {
                for (var node = block.Operations.First; node != null; node = node.Next)
                {
                    if (node.Value is not Operation op) continue;
                    bool emit = geometry && op.Inst is Instruction.EmitVertex or Instruction.EndPrimitive;
                    bool input = op.Inst == Instruction.Load && op.StorageKind == StorageKind.Input;
                    bool output = op.Inst is Instruction.Load or Instruction.Store && op.StorageKind == StorageKind.Output;
                    if (!emit && !input && !output) continue;

                    IoVariable io = emit ? IoVariable.Invalid : (IoVariable)op.GetSource(0).Value;
                    int location = 0, component = 0, type = 0, offset = 0;
                    bool mapped = false;
                    if (output || (geometry && input))
                        mapped = TryGetOffset(resources, op, op.StorageKind, out offset);
                    else if (input && io == IoVariable.UserDefined)
                    {
                        location = op.GetSource(1).Value;
                        component = op.GetSource(2).Value;
                        type = (int)definitions.GetAttributeType(location);
                    }

                    nodes.Add(node);
                    requests.Add((int)op.Inst);
                    requests.Add((int)op.StorageKind);
                    requests.Add((int)io);
                    requests.Add(location);
                    requests.Add(component);
                    requests.Add(type);
                    requests.Add(mapped ? 1 : 0);
                    requests.Add(offset);
                    // Bound the expanded stream. Only vertex emission scales
                    // with the number of vertex words in the output layout.
                    capacity = checked(capacity + (op.Inst == Instruction.EmitVertex
                        ? 29 + 3 * r.OutputSizePerInvocation : output ? 1 : 14));
                }
            }
            if (nodes.Count == 0) return;

            Span<int> layout = stackalloc int[]
            {
                geometry ? 1 : 0, r.GeometryInputFixed ? 1 : 0, r.VertexInfoConstantBufferBinding,
                r.VertexOutputStorageBufferBinding, r.GeometryVertexOutputStorageBufferBinding,
                r.GeometryIndexOutputStorageBufferBinding, resources.LocalVertexDataMemoryId,
                resources.LocalTopologyRemapMemoryId, resources.LocalVertexIndexVertexRateMemoryId,
                resources.LocalVertexIndexInstanceRateMemoryId, resources.LocalGeometryOutputVertexCountMemoryId,
                resources.LocalGeometryOutputIndexCountMemoryId, r.InputSizePerInvocation, r.OutputSizePerInvocation,
                definitions.ThreadsPerInputPrimitive, definitions.MaxOutputVertices,
                geometry ? definitions.GetGeometryOutputIndexBufferStride(r.GeometryInputFixed) : 0
            };
            int[] rows = new int[checked(9 * capacity)];
            int count = Lower(ref MemoryMarshal.GetReference(layout),
                              ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(requests)), nodes.Count,
                              ref MemoryMarshal.GetArrayDataReference(rows), capacity);
            if ((uint)count > (uint)capacity)
                throw new InvalidOperationException("Invalid compute lowering plan");

            Operand[] temps = new Operand[count];
            for (int i = 0; i < count;)
            {
                int id = rows[i * 9];
                var node = nodes[id];
                var original = (Operation)node.Value;
                bool remove = true;
                do
                {
                    int p = 9 * i;
                    int code = rows[p + 1];
                    int storage = rows[p + 2];
                    if (code <= 0)
                    {
                        if (code == 0)
                        {
                            string kind = storage == (int)StorageKind.Input ? "input" : "output";
                            context.GpuAccessor.Log($"Invalid {kind} \"{(IoVariable)original.GetSource(0).Value}\".");
                        }
                        remove = false;
                        continue;
                    }

                    Operand dest = rows[p + 3] switch
                    {
                        -1 => original.Dest,
                        0 => null,
                        _ => temps[i] = Local()
                    };
                    int tags = rows[p + 4];
                    Operand[] sources = new Operand[tags & 7];
                    for (int j = 0; j < sources.Length; j++)
                    {
                        int value = rows[p + 5 + j];
                        sources[j] = ((tags >> (3 + 2 * j)) & 3) switch
                        {
                            0 => Const(value),
                            1 => temps[value],
                            2 => original.GetSource(value),
                            _ => original.GetSource(original.SourcesCount - 1)
                        };
                    }
                    Operation replacement;
                    if (code == (int)Instruction.TextureSample)
                    {
                        var binding = r.GetVertexBufferTextureSetAndBinding(requests[id * 8 + 3]);
                        replacement = new TextureOperation(Instruction.TextureSample, SamplerType.TextureBuffer,
                            TextureFormat.Unknown, TextureFlags.IntCoords, binding.SetIndex, binding.Binding,
                            storage, [dest], sources);
                    }
                    else
                    {
                        replacement = new Operation((Instruction)code, (StorageKind)storage, dest, sources);
                    }
                    node.List.AddBefore(node, replacement);
                }
                while (++i < count && rows[i * 9] == id);
                if (remove) Utils.DeleteNode(node, original);
            }
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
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
            "VertexInfoBuffer.cs",
            "aae42b60a56790648bdf40298e50afa7bed40da05ce296fbf0748d8c4648bd28",
        ),
        (
            "AttributeType.cs",
            "3d4cbabfa22b5ef7e645967ce292948c9061c4ec03334f3e4abfc0621407db60",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    let dir = shader.join("Translation/Transforms");
    let vertex = dir.join("VertexToCompute.cs");
    let geometry = dir.join("GeometryToCompute.cs");
    let passes = dir.join("TransformPasses.cs");
    crate::pinned(
        &vertex,
        "22e0e3fe28ab3d6098857f872a5776a93177d56999107c0a9dc8754857296163",
    )?;
    let mut source = crate::pinned(
        &geometry,
        "8dcf02acfec6bddf11eb3046b53e83a132a49e0453ece512c2f1222b5fca4a82",
    )?;
    let passes_source = crate::pinned(
        &passes,
        "e446741eea8784a16386c0e3d8a5fe780da6f67b110d7cdf8a14dd7fa73533ed",
    )?;
    let start = source
        .find("    class GeometryToCompute :")
        .context("Missing geometry pass")?;
    let end = source
        .find("        private static bool TryGetOffset(")
        .context("Missing geometry resource lookup")?;
    ensure!(start < end, "Unexpected geometry transform layout");
    source.replace_range(start..end, BRIDGE);
    source.insert_str(0, "using System;\nusing System.Runtime.InteropServices;\n");
    let old = "            RunPass<VertexToCompute>(context);\n            RunPass<GeometryToCompute>(context);";
    ensure!(
        passes_source.contains(old),
        "Missing compute transform pair"
    );
    fs::write(geometry, source)?;
    fs::write(
        passes,
        passes_source.replace(old, "            GeometryToCompute.RunPass(context);"),
    )?;
    fs::remove_file(vertex)?;
    Ok(())
}
