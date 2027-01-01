// SPDX-License-Identifier: MIT
//! Install block-wide handle analysis after ryu_bindless has added its
//! metadata query plans. Adapted from Ryujinx and nxnative contributors.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BATCH: &str = r#"        private enum HandleKind
        {
            Other, Buffer, Constant, Undefined, Phi, Copy, And, Or,
            Load, InputOrStorage, ShaderLiteral, Memory
        }

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_handle_graph")]
        private static extern int AnalyzeHandles(ref int graph, int words, int count, ref int output, int capacity);

        private sealed class HandleBatch
        {
            public readonly List<Operand> Values = new();
            public readonly int[] Plans;

            // Snapshot only the part of the SSA graph used for provenance.
            // Texture outputs terminate the walk. Binding registration and
            // all shape checks stay in instruction order on the live block.
            public HandleBatch(LinkedListNode<INode> first, ResourceManager resources, IGpuAccessor gpu, bool defer)
            {
                Dictionary<Operand, int> ids = new();
                List<int> graph = new();
                int Id(Operand operand)
                {
                    if (!ids.TryGetValue(operand, out int id))
                    {
                        id = Values.Count;
                        ids.Add(operand, id);
                        Values.Add(operand);
                    }
                    return id;
                }

                for (var node = first; node != null; node = node.Next)
                {
                    if (node.Value is not TextureOperation tex || (tex.Flags & TextureFlags.Bindless) == 0) continue;
                    graph.Add(Id(tex.GetSource(0)));
                    graph.Add((IsPooled(tex) ? 1 : 0) | (tex.Inst.IsImage() ? 2 : 0) |
                              (tex.Inst.IsImageStore() ? 4 : 0) | (defer ? 8 : 0));
                }
                int count = graph.Count / 2;
                for (int i = 0; i < Values.Count; i++)
                {
                    Operand value = Values[i];
                    HandleKind kind = value.AsgOp switch
                    {
                        PhiNode => HandleKind.Phi,
                        Operation { Inst: Instruction.BitwiseOr } => HandleKind.Or,
                        Operation { Inst: Instruction.BitwiseAnd } => HandleKind.And,
                        Operation { Inst: Instruction.Copy, StorageKind: StorageKind.None } => HandleKind.Copy,
                        Operation { Inst: Instruction.Copy or Instruction.Call } => HandleKind.Memory,
                        Operation { Inst: Instruction.Load, StorageKind: StorageKind.Input or StorageKind.StorageBuffer } => HandleKind.InputOrStorage,
                        Operation { Inst: Instruction.Load } load => IsShaderLiteralLoad(load, resources, gpu) ? HandleKind.ShaderLiteral : HandleKind.Load,
                        _ when value.Type == OperandType.ConstantBuffer => HandleKind.Buffer,
                        _ when value.Type == OperandType.Constant => HandleKind.Constant,
                        _ when value.Type == OperandType.Undefined => HandleKind.Undefined,
                        _ => HandleKind.Other
                    };
                    int edges = kind switch
                    {
                        HandleKind.Phi => value.AsgOp.SourcesCount,
                        HandleKind.Copy => 1,
                        HandleKind.And or HandleKind.Or => 2,
                        _ => 0
                    };
                    graph.Add((int)kind);
                    graph.Add(value.Value);
                    graph.Add(edges);
                    for (int j = 0; j < edges; j++) graph.Add(Id(value.AsgOp.GetSource(j)));
                }

                // Three header words plus room for two pairs per root.
                // An OR of two phis can require a larger Cartesian product.
                Plans = new int[checked(7 * count)];
                Span<int> data = System.Runtime.InteropServices.CollectionsMarshal.AsSpan(graph);
                int used = AnalyzeHandles(ref data[0], data.Length, count, ref Plans[0], Plans.Length);
                if (used > Plans.Length)
                {
                    Plans = new int[used];
                    used = AnalyzeHandles(ref data[0], data.Length, count, ref Plans[0], Plans.Length);
                }
                if (used < count * 3 || used > Plans.Length)
                    throw new InvalidOperationException("Invalid texture handle graph");
            }
        }

"#;

const TABLE: &str = r#"        private static TableHandle TryTableHandle(BasicBlock block, ResourceManager resourceManager, IGpuAccessor gpuAccessor, TextureOperation texOp, LinkedListNode<INode> node, HandleBatch batch, int position)
        {
            int count = batch.Plans[position + 1];
            if (count < 0) return TableHandle.Deferred;
            if (count == 0) return TableHandle.None;

            Operand handle = texOp.GetSource(0);
            List<(Operand Texture, Operand Sampler)> found = new(count);
            int p = batch.Plans[position + 2];
            for (int i = 0; i < count; i++)
            {
                Operand texture = batch.Values[batch.Plans[p++]];
                int sampler = batch.Plans[p++];
                found.Add((texture, sampler < 0 ? null : batch.Values[sampler]));
            }

            if (count > 1)
            {
"#;

fn replace_region(source: &mut String, start: &str, end: &str, replacement: &str) -> Result<()> {
    let from = source.find(start).context("Missing bindless pass start")?;
    let to = from
        + source[from..]
            .find(end)
            .context("Missing bindless pass end")?;
    source.replace_range(from..to, replacement);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    // Verify packed operand layout and the NVN uniform bank range.
    crate::pinned(
        &shader.join("IntermediateRepresentation/Operand.cs"),
        "b9a82b4d57695b7e19d85dc4a119878ceabe7e997e4d54848ad90024bf914507",
    )?;
    crate::pinned(
        &shader.join("Constants.cs"),
        "935cb3ad5c0023e3441c9d0845090ed4be7bfff8fbdba58287929cc3c61a0c5e",
    )?;
    let path = shader.join("Translation/Optimizations/BindlessElimination.cs");
    let mut source = crate::pinned(
        &path,
        "5415c34e1cd7c9d005b2cd129fac4f3e970874530aa034398b6e375344ff31b9",
    )?;
    for (start, end, text) in [
        (
            "        private const int NvnCombinedTexBase",
            "        private const int NvnSeparateSamplerBase",
            "",
        ),
        (
            "        // A global load GlobalToStorage served",
            "        // NVN embeds c[1]",
            BATCH,
        ),
        (
            "        private static TableHandle TryTableHandle(",
            "                found = found.FindAll(candidate => resourceManager",
            TABLE,
        ),
        (
            "        private static bool IsTableWord(",
            "        private static bool IsSamplerWord(",
            "",
        ),
        (
            "        private static bool IsSameBankWord(",
            "        // nxnative: an operand as text",
            "",
        ),
        (
            "        // The values a phi can take",
            "        private static bool GenerateBindlessAccess(",
            "",
        ),
        (
            "        private static bool IsBindlessHandleAllowed(",
            "        // nxnative: a fixed word loaded",
            "",
        ),
    ] {
        replace_region(&mut source, start, end, text)?;
    }

    // Lazily snapshot the remaining bindless roots on the first failure.
    // Each later bindless operation consumes a header even if static handle
    // conversion succeeds and the plan is not needed.
    for (from, to, count) in [
        (
            "LinkedListNode<INode> nextNode;",
            "LinkedListNode<INode> nextNode;\n            HandleBatch batch = null;\n            int position = 0;",
            1,
        ),
        (
            "                if (TryConvertBindless(block, node, resourceManager, gpuAccessor, texOp))",
            "                if (batch != null) position += 3;\n                if (TryConvertBindless(block, node, resourceManager, gpuAccessor, texOp))",
            1,
        ),
        (
            "                TableHandle table = TryTableHandle(block, resourceManager, gpuAccessor, texOp, node, deferSeveral);",
            r#"                batch ??= new HandleBatch(node, resourceManager, gpuAccessor, deferSeveral);
                int access = batch.Plans[position];
                TableHandle table = TryTableHandle(block, resourceManager, gpuAccessor, texOp, node, batch, position);"#,
            1,
        ),
        (
            "GenerateBindlessAccess(block, resourceManager, gpuAccessor, texOp, node)",
            "GenerateBindlessAccess(block, resourceManager, gpuAccessor, texOp, node, access)",
            2,
        ),
        (
            "            LinkedListNode<INode> node)\n        {\n            if (!gpuAccessor.QueryHostSupportsSeparateSampler())",
            "            LinkedListNode<INode> node, int access)\n        {\n            if (!gpuAccessor.QueryHostSupportsSeparateSampler())",
            1,
        ),
        (
            "!pooled && !IsBindlessHandleAllowed(bindlessHandle)",
            "!pooled && access == 0",
            1,
        ),
        (
            "!pooled && IsC2SlotHandle(bindlessHandle)",
            "!pooled && access == 2",
            1,
        ),
    ] {
        ensure!(
            source.matches(from).count() == count,
            "Unexpected bindless handle call sites"
        );
        source = source.replace(from, to);
    }
    fs::write(path, source)?;
    Ok(())
}
