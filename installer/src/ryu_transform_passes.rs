// SPDX-License-Identifier: MIT
//! Batch shader-local IR edits at the two boundaries around texture lowering.
//! Adapted from Ryujinx.Graphics.Shader/Translation/Transforms, Copyright (c)
//! Ryujinx Team and Contributors and Copyright (c) 2026 nxnative contributors.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const PASSES: &str = r#"using Ryujinx.Graphics.Shader.Instructions;
using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation.Optimizations;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;
using Node = System.Collections.Generic.LinkedListNode<Ryujinx.Graphics.Shader.IntermediateRepresentation.INode>;

namespace Ryujinx.Graphics.Shader.Translation.Transforms
{
    static class TransformPasses
    {
        private enum Edit { None, Draw, Precise, Vector, Call, Quad, LoadLane, MoveLane }

        [StructLayout(LayoutKind.Sequential)]
        private struct Row
        {
            public int Inst, Storage, Sources, Dests, Flags, A, B;
            public Edit Action;
            public int Next;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_transform_passes")]
        private static extern int Plan(ref Row rows, int count, int stage, int language, int features);

        public static void RunPass(TransformContext context)
        {
            TensorPass.Prepare(context);
            Batch(context, true);
            TexturePass.RunPass(context);
            Batch(context, false);
            GeometryToCompute.RunPass(context);
        }

        private static void Batch(TransformContext context, bool early)
        {
            IGpuAccessor gpu = context.GpuAccessor;
            bool draw = early && context.Stage == ShaderStage.Vertex;
            bool precise = early && context.Stage == ShaderStage.Fragment && gpu.QueryHostReducedPrecision();
            bool vectors = early && gpu.QueryHostHasVectorIndexingBug();
            if (early && !draw && !precise && !vectors) return;
            bool shuffles = context.UsedFeatures.HasFlag(FeatureFlags.Shuffle);
            List<Node> nodes = [];
            List<Row> rows = [];
            void Add(Node n, Row row)
            {
                nodes.Add(n);
                rows.Add(row);
            }

            foreach (BasicBlock block in context.Blocks)
            for (Node n = block.Operations.First; n != null; n = n.Next)
            {
                if (n.Value is not Operation op) continue;
                int count = op.SourcesCount;
                if (early)
                {
                    if (draw)
                    {
                        int replace = gpu.QueryHasConstantBufferDrawParameters() ? 1 : 0;
                        for (int i = 0; i < count; i++)
                        {
                            Operand source = op.GetSource(i);
                            if (source.Type == OperandType.ConstantBuffer)
                                Add(n, new Row { Inst = -1, A = source.Value, B = i, Flags = replace });
                        }
                    }
                    if (precise && op.Inst == (Instruction.FP32 | Instruction.Divide) &&
                        op.GetSource(1).AsgOp is Operation producer)
                    {
                        Operand numerator = op.GetSource(0);
                        Add(n, new Row { Inst = (int)op.Inst, Storage = (int)producer.Inst, A = numerator.Value,
                            Flags = (numerator.Type == OperandType.Constant ? 1 : 0) |
                                (producer.SourcesCount > 1 && producer.GetSource(1).Type == OperandType.Constant ? 2 : 0) });
                    }
                    // Only dynamic indices into statically known fields have
                    // a vector type available through the resource manager.
                    if (vectors && op.Inst == Instruction.Load && op.StorageKind == StorageKind.ConstantBuffer &&
                        count >= 3 && op.GetSource(0).Type == OperandType.Constant &&
                        op.GetSource(1).Type == OperandType.Constant && op.GetSource(count - 1).Type != OperandType.Constant)
                    {
                        var buffer = context.ResourceManager.Properties.ConstantBuffers[op.GetSource(0).Value];
                        var field = buffer.Type.Fields[op.GetSource(1).Value];
                        Add(n, new Row { Inst = (int)op.Inst, Storage = (int)op.StorageKind, Sources = count, A = (int)field.Type });
                    }
                    continue;
                }

                if (op.Inst is not (Instruction.Store or Instruction.AtomicMaxS32 or Instruction.AtomicMinS32 or
                    Instruction.MatrixLoad or Instruction.MatrixMove or Instruction.MatrixMultiplyAdd or
                    Instruction.Shuffle or Instruction.ShuffleDown or Instruction.ShuffleUp or Instruction.ShuffleXor)) continue;
                Row row = new() { Inst = (int)op.Inst, Storage = (int)op.StorageKind, Sources = count, Dests = op.DestsCount };
                if (shuffles && op.Inst is (Instruction.Shuffle or Instruction.ShuffleDown or Instruction.ShuffleUp or Instruction.ShuffleXor) &&
                    count == 3 && row.Dests == 2 && context.TargetLanguage == TargetLanguage.Spirv &&
                    context.Stage is (ShaderStage.Fragment or ShaderStage.Compute) && gpu.QueryAmpereStageMemory() == null)
                {
                    Operand index = op.GetSource(1), mask = op.GetSource(2);
                    row.A = index.Value;
                    row.B = mask.Value;
                    row.Flags = 4 | (index.Type == OperandType.Constant ? 1 : 0) | (mask.Type == OperandType.Constant ? 2 : 0);
                }
                Add(n, row);
            }

            if (rows.Count == 0) return;
            var span = CollectionsMarshal.AsSpan(rows);
            int cursor = Plan(ref span[0], span.Length, (int)context.Stage, (int)context.TargetLanguage, (int)context.UsedFeatures);
            for (; cursor >= 0; cursor = span[cursor].Next)
            {
                Node node = nodes[cursor];
                Operation op = (Operation)node.Value;
                ref Row edit = ref span[cursor];
                switch (edit.Action)
                {
                    case Edit.Draw:
                        context.UsedFeatures |= FeatureFlags.DrawParameters;
                        if (edit.Flags != 0)
                        {
                            Operand input = Local();
                            node.List.AddBefore(node, new Operation(Instruction.Load, StorageKind.Input, input, Const(edit.A)));
                            op.SetSource(edit.B, input);
                        }
                        continue;
                    case Edit.Precise:
                        ((Operation)op.GetSource(1).AsgOp).ForcePrecise = true;
                        continue;
                    case Edit.Vector:
                        Expand(node, op, edit.A);
                        continue;
                    case Edit.Call:
                        HelperFunctionName name = (HelperFunctionName)edit.A;
                        int id = edit.B == 0 ? context.Hfm.GetOrCreateShuffleFunctionId(name, gpu.QueryHostSubgroupSize())
                                              : context.Hfm.GetOrCreateFunctionId(name, op.GetSource(0).Value);
                        Operand result = edit.Dests == 0 ? null : op.Dest;
                        Operand[] args = new Operand[1 + edit.Sources + (edit.Dests == 2 ? 1 : 0)];
                        args[0] = Const(id);
                        for (int i = 0; i < edit.Sources; i++) args[i + 1] = op.GetSource(edit.B + i);
                        if (edit.Dests == 2)
                        {
                            args[^1] = op.GetDest(1);
                            op.Dest = null;
                        }
                        node.List.AddBefore(node, new Operation(Instruction.Call, 0, result, args));
                        break;
                    case Edit.Quad:
                        Operand value = op.Dest, valid = op.GetDest(1);
                        op.Dest = null;
                        node.List.AddBefore(node, new Operation((Instruction)edit.A, value, op.GetSource(0), Const(edit.B)));
                        if (valid.UseOps.Count != 0)
                            node.List.AddBefore(node, new Operation(Instruction.Copy, valid, Const(IrConsts.True)));
                        break;
                    default:
                        EmitterContext emit = new();
                        Operand lane = emit.Load(StorageKind.Input, IoVariable.SubgroupLaneId);
                        if (gpu.QueryHostSubgroupSize() > 32) lane = emit.BitwiseAnd(lane, Const(31));
                        Operand matrix = edit.Action == Edit.LoadLane
                            ? InstEmit.LdsmLane(emit, emit.ShiftRightU32(lane, Const(2)), emit.BitwiseAnd(lane, Const(3)),
                                op.GetSource(2), op.GetSource(0).Value, op.GetSource(3).Value, op.GetSource(1).Value)
                            : InstEmit.MovmLane(emit, lane, op.GetSource(0));
                        emit.Copy(op.Dest, matrix);
                        foreach (Operation item in emit.GetOperations()) node.List.AddBefore(node, item);
                        break;
                }
                Utils.DeleteNode(node, op);
            }
        }

        private static void Expand(Node node, Operation op, int steps)
        {
            Operand[] args = new Operand[op.SourcesCount];
            for (int i = 0; i < args.Length - 1; i++) args[i] = op.GetSource(i);
            Operand index = op.GetSource(args.Length - 1);
            Operand result = null, value = null, match = null;
            int component = 0;
            for (; steps != 0; steps >>= 2)
            {
                switch (steps & 3)
                {
                    case 1:
                        args[^1] = Const(component++);
                        value = Local();
                        node.List.AddBefore(node, new Operation(Instruction.Load, StorageKind.ConstantBuffer, value, args));
                        result ??= value;
                        break;
                    case 2:
                        match = Local();
                        node.List.AddBefore(node, new Operation(Instruction.CompareEqual, match, index, Const(component - 1)));
                        break;
                    case 3:
                        Operand select = Local();
                        node.List.AddBefore(node, new Operation(Instruction.ConditionalSelect, select, match, value, result));
                        result = select;
                        break;
                }
            }
            op.TurnIntoCopy(result);
        }
    }
}
"#;

const REPLACED: [(&str, &str); 7] = [
    (
        "DrawParametersReplace.cs",
        "7332f163658fd1c3e13adc50237d207371972b733a6a5489dc7fbef01c14d269",
    ),
    (
        "ForcePreciseEnable.cs",
        "38ee7389d40d742a3540211aac955ab0dec5b6bb522f25a1fda82952597c69c8",
    ),
    (
        "ITransformPass.cs",
        "28ed1477ced191ebfadd9a123cc095796e8a5c0fe5e9d5bd6ddbfa762667b892",
    ),
    (
        "SharedAtomicSignedCas.cs",
        "5b8c476a863268202207f524abaedd5be1fd77cc243e1e1a2de38922ced1f972",
    ),
    (
        "SharedStoreSmallIntCas.cs",
        "635670f094e8677102a1f7758c11dd9d2961318ab64662bc2209fbdd0fb068c3",
    ),
    (
        "ShufflePass.cs",
        "313f1229362460a31e0c665bbcf2be75b0b04a23a027747734c1de33e4da9f18",
    ),
    (
        "VectorComponentSelect.cs",
        "3b58a57ee2c1eb6fdc4510325293e8af8ad229854d58061290a56fb7f62bde34",
    ),
];

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir =
        tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/Transforms");
    for (name, digest) in REPLACED {
        crate::pinned(&dir.join(name), digest)?;
    }
    let driver = dir.join("TransformPasses.cs");
    crate::pinned(
        &driver,
        "404aff668837bb658a484dab51de3af8b71d4508300c13b26431cca1973c7448",
    )?;
    let tensor = dir.join("TensorPass.cs");
    let mut text = crate::pinned(
        &tensor,
        "a8663a39d58c6ffbf769129e71e5c555f9378cef87eeb0f47b382a7cd6d61fe1",
    )?;
    let start = text
        .find("        public static bool IsEnabled(")
        .context("tensor pass gate")?;
    let end = text
        .find("        [StructLayout(")
        .context("tensor graph ABI")?;
    text.replace_range(start..end, "");
    let cut = text
        .find("        public static LinkedListNode<INode> RunPass(")
        .context("tensor pass lowering")?;
    text.truncate(cut);
    text.push_str("    }\n}\n");
    let text = text
        .replace(
            "    class TensorPass : ITransformPass",
            "    static class TensorPass",
        )
        .replace("using Ryujinx.Graphics.Shader.Instructions;\n", "")
        .replace(
            "using Ryujinx.Graphics.Shader.Translation.Optimizations;\n",
            "",
        )
        .replace("using System.Diagnostics;\n", "");
    texture(&dir)?;
    fs::write(tensor, text)?;
    fs::write(driver, PASSES)?;
    for (name, _) in REPLACED {
        fs::remove_file(dir.join(name))?;
    }
    Ok(())
}
const TEXTURE: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        private struct Step { public int Op, A, B, C; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_texture_steps")]
        private static extern int Steps(ref int dims, int replay, ref Step output, int capacity);

        private static Node Apply(TransformContext context, Node node, TextureOperation tex, ref Sample p, bool replay, Operand[] values)
        {
            Span<Step> steps = stackalloc Step[108];
            int length = Steps(ref p.Dims, replay ? 1 : 0, ref steps[0], steps.Length);
            if ((uint)length > steps.Length) throw new InvalidOperationException("Invalid texture edits");
            int scale = p.BiasScale;
            Operand Get(int id) => id switch
            {
                >= 0 => values[id], -1 => Const(0), -2 => ConstF(1), -3 => Const(scale),
                _ => tex.GetSource(-4 - id)
            };

            Node old = node, query = null;
            Operand[] args = null, dests = null;
            for (int i = 0; i < length; i++)
            {
                ref Step s = ref steps[i];
                switch (s.Op)
                {
                    case -1:
                        values[i] = Local();
                        query = node.List.AddBefore(node, new TextureOperation(Instruction.TextureQuerySize,
                            tex.Type, tex.Format, tex.Flags, tex.Set, tex.Binding, s.A, [values[i]], [Const(0)]));
                        context.ResourceManager.SetUsageFlagsForTextureQuery(tex.Binding, tex.Type);
                        break;
                    case -2:
                        values[i] = Size(node, tex, s.A, p.Handles, Get(s.B));
                        break;
                    case -3:
                        tex.SetSource(s.A, Get(s.B));
                        if (s.C != 0) InsertTextureSizeUnscale(context.Hfm, query, context.ResourceManager, context.Stage);
                        break;
                    case -4:
                        values[i] = Local();
                        node.List.AddBefore(node, Texture(tex, Instruction.Lod, 0, [values[i]], args[..s.A]));
                        break;
                    case -5:
                        args[s.A] = Get(s.B);
                        break;
                    case -6:
                        node = node.List.AddBefore(node, Texture(tex, Instruction.TextureSample,
                            s.A < 0 ? tex.Index : s.B, s.A < 0 ? dests : [dests[s.A]], args));
                        break;
                    case -7:
                        args = new Operand[tex.SourcesCount - p.Remove];
                        for (int j = 0; j < args.Length; j++) args[j] = tex.GetSource(j < p.First ? j : j + p.Remove);
                        dests = new Operand[tex.DestsCount];
                        for (int j = 0; j < dests.Length; j++) dests[j] = tex.GetDest(j);
                        break;
                    default:
                        Instruction inst = (Instruction)s.Op;
                        values[i] = inst switch
                        {
                            Instruction.IsNan or Instruction.ConvertFP32ToS32 or Instruction.ConvertS32ToFP32 =>
                                Emit(node, inst, Get(s.A)),
                            Instruction.ConditionalSelect => Emit(node, inst, Get(s.A), Get(s.B), Get(s.C)),
                            _ => Emit(node, inst, Get(s.A), Get(s.B))
                        };
                        break;
                }
            }
            if (args != null)
            {
                node.List.Remove(old);
                for (int i = 0; i < tex.SourcesCount; i++) tex.SetSource(i, null);
            }
            return node;
        }

"#;

fn texture(dir: &Path) -> Result<()> {
    let path = dir.join("TexturePass.cs");
    let mut text = crate::pinned(
        &path,
        "59d1be2671a2616759c7945cfd28cf1eec7e6feea89374f4d0fb7489f292bb9f",
    )?;
    let start = text
        .find("        private static void Coordinates(")
        .context("texture coordinates")?;
    let end = text
        .find("        private static Node Snorm(")
        .context("texture normalization")?;
    text.replace_range(start..end, TEXTURE);
    let text = text.replace("            int cursor = 0, remaining = 0;", "            Operand[] values = null;\n            int cursor = 0, remaining = 0;")
        .replace("                    if (p.Normalize != 0 || p.Bias != 0) Coordinates(context, node, tex, in p);\n", "")
        .replace("                        node = Replace(node, tex, in p);\n                    }", "                    }\n                    if (p.Normalize != 0 || p.Bias != 0 || (!replay && p.Mode != Mode.Keep))\n                        node = Apply(context, node, tex, ref p, replay, values ??= new Operand[108]);");
    fs::write(path, text)?;
    Ok(())
}
