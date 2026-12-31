// SPDX-License-Identifier: MIT
//! Marshal the pinned structured IR in one batch and apply approved removals.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        enum Kind { Other, Comment, Assignment, Block, Operation, Operand, Constant, Local, Single }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_hoist")]
        static extern int Plan(ref int graph, int words, ref int output);

        public static ShaderFirstStore[] Extract(
            StructuredProgramInfo sInfo,
            ShaderDefinitions definitions,
            BufferDescriptor[] cBuffers,
            BufferDescriptor[] sBuffers,
            IGpuAccessor gpuAccessor)
        {
            if (definitions.Stage != ShaderStage.Compute || sInfo.Functions.Count == 0 || sBuffers.Length == 0)
                return Array.Empty<ShaderFirstStore>();

            AstBlock main = sInfo.Functions[0].MainBlock;
            // Avoid serializing shaders without even one direct store under a top-level if.
            bool candidate = false;
            foreach (IAstNode node in main)
            {
                if (node is not AstBlock { Type: AstBlockType.If } block) continue;
                foreach (IAstNode child in block)
                    if (child is AstOperation { Inst: Instruction.Store }) { candidate = true; break; }
                if (candidate) break;
            }
            if (!candidate) return Array.Empty<ShaderFirstStore>();

            int binding = -1;
            if (cBuffers != null)
                foreach (var buffer in cBuffers)
                    if (buffer.Slot == 1) { binding = buffer.Binding; break; }
            int words = binding >= 0 ? Math.Max(0, gpuAccessor?.QueryConstantBuffer1Size() ?? 0) / 4 : 0;
            List<int> graph = new()
            {
                definitions.ComputeLocalSizeX, definitions.ComputeLocalSizeY, definitions.ComputeLocalSizeZ,
                binding, words, sBuffers.Length, 0
            };
            for (int i = 0; i < words; i++)
                graph.Add(unchecked((int)gpuAccessor.ConstantBuffer1Read(i * 4)));
            foreach (var buffer in sBuffers)
            {
                graph.Add(buffer.Binding);
                graph.Add(buffer.SbCbSlot);
                graph.Add(buffer.SbCbOffset);
            }

            List<IAstNode> nodes = new() { null };
            Dictionary<IAstNode, int> ids = new();
            int Id(IAstNode node)
            {
                if (node == null) return 0;
                if (ids.TryGetValue(node, out int id)) return id;
                id = nodes.Count;
                ids.Add(node, id);
                nodes.Add(node);
                return id;
            }
            void Row(Kind kind, int a = 0, int b = 0, int count = 0)
            {
                graph.Add((int)kind);
                graph.Add(a);
                graph.Add(b);
                graph.Add(count);
            }

            // Queue nodes by identity. Include uses outside the enclosing block so
            // Rust can reject escaping temporaries, even for shared subexpressions.
            Id(main);
            for (int i = 1; i < nodes.Count; i++)
            {
                switch (nodes[i])
                {
                    case AstBlock blk:
                        Row(Kind.Block, (int)blk.Type, Id(blk.Condition), blk.Count);
                        foreach (IAstNode child in blk) graph.Add(Id(child));
                        break;
                    case AstAssignment assignment:
                        Row(Kind.Assignment, Id(assignment.Destination), Id(assignment.Source));
                        break;
                    case AstOperation op:
                        Row(Kind.Operation, (int)op.Inst, (int)op.StorageKind, op.SourcesCount);
                        for (int j = 0; j < op.SourcesCount; j++) graph.Add(Id(op.GetSource(j)));
                        break;
                    case AstOperand { Type: OperandType.Constant } literal:
                        Row(Kind.Constant, literal.Value);
                        break;
                    case AstOperand { Type: OperandType.LocalVariable, AddressTaken: false } local:
                        if (local.Defs.Count != 1) { Row(Kind.Local); break; }
                        Row(Kind.Single, count: local.Uses.Count);
                        foreach (IAstNode use in local.Uses) graph.Add(Id(use));
                        break;
                    case AstOperand: Row(Kind.Operand); break;
                    case AstComment: Row(Kind.Comment); break;
                    default: Row(Kind.Other); break;
                }
            }
            graph[6] = nodes.Count - 1;
            Span<int> output = stackalloc int[16];
            int count = Plan(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(graph)), graph.Count,
                             ref MemoryMarshal.GetReference(output));
            if ((uint)count > 4) throw new InvalidOperationException("Invalid first store graph");
            if (count == 0) return Array.Empty<ShaderFirstStore>();

            ShaderFirstStore[] stores = new ShaderFirstStore[count];
            for (int i = 0; i < count; i++)
            {
                int j = i * 4;
                stores[i] = new(output[j + 1], output[j + 2], unchecked((uint)output[j + 3]));
                if (j == 0 || output[j] != output[j - 4])
                {
                    AstBlock block = (AstBlock)nodes[output[j]];
                    DetachUses(block);
                    main.Remove(block);
                }
            }
            return stores;
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "Constants.cs",
            "935cb3ad5c0023e3441c9d0845090ed4be7bfff8fbdba58287929cc3c61a0c5e",
        ),
        (
            "StructuredIr/AstBlockType.cs",
            "52bcd07c80afe49fdc9e4ab08ae09fe66f9bbd982647c74daad8675f7fdc8ffc",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    let file = shader.join("StructuredIr/FirstStoreHoist.cs");
    let mut source = crate::pinned(
        &file,
        "4a61cec4ac7a9dd1675fb85ccaac327311d2a21535dc368eb767f438c8c5efa1",
    )?;
    let start = source
        .find("        private const int MaxFirstStores")
        .context("Missing first store pass")?;
    let end = source
        .find("        private static void DetachUses(")
        .context("Missing first store cleanup")?;
    ensure!(start < end, "Unexpected first store layout");
    source.replace_range(start..end, BRIDGE);
    source.insert_str(0, "using System.Runtime.InteropServices;\n");
    fs::write(file, source)?;
    Ok(())
}
