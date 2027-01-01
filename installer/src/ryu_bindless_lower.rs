// SPDX-License-Identifier: MIT
//! Wire the late Rust bindless access and local-memory passes into the
//! staged shader translator after ryu_bindless, ryu_handle_lower and ryu_spills.
//! Adapted from Ryujinx Team and Contributors and nxnative contributors.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const TYPES: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_bindless_edges"), SuppressGCTransition]
        private static extern int Edges(int opcode, StorageKind storage, int count);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_bindless_accept")]
        private static extern int Accept(SamplerType type, ref SamplerType known, int count);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_bindless_retype"), SuppressGCTransition]
        private static extern int Retype(ref SamplerType type, Instruction inst, SamplerType sampled, Options options, int expand);

"#;

const RETYPE: &str = r#"                SamplerType type = tex.Type;
                int extra = Retype(ref type, tex.Inst, gpu.QuerySamplerType(offset, slot), options, InstEmit.Sample1DAs2D ? 1 : 0);
                tex.Type = type;
                if (extra > 0 && (options & Options.InsertLod) != 0) tex.SetLodLevelFlag();
                for (int i = 0; i < extra; i++) tex.InsertSource(2 + i, Const(0));
"#;

const DYNAMIC: &str = r#"            Span<int> row = stackalloc int[20];
            if (Access(ref row[0], row.Length, tex.Inst, tex.Index, 0, 0, plan.TextureLength, plan.SamplerLength) != 0)
                throw new InvalidOperationException("Invalid dynamic texture access");
            Slots regs = default;
            regs[0] = handle;
            Emit(node, row, ref regs);
            tex.SetSource(0, regs[row[1]]);
"#;

const EMIT: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_bindless_access")]
        private static extern int Access(ref int row, int words, Instruction inst, int index, int pooled, int lod, int textures, int samplers);

        [System.Runtime.CompilerServices.InlineArray(24)]
        internal struct Slots { private Operand _first; }

        // The same register file and instruction layout cover LDC arrays,
        // pooled handles, slot arrays and both kinds of descriptor queries.
        internal static void Emit(LinkedListNode<INode> node, ReadOnlySpan<int> row, ref Slots regs, Operand binding = null)
        {
            for (int i = 0; i < row[3]; i++)
            {
                int p = 4 + 4 * i;
                Instruction inst = (Instruction)row[p];
                int x = row[p + 1], y = row[p + 2], z = row[p + 3];
                Operand dst = regs[6 + i] = Local();
                Operation op = inst == Instruction.Load
                    ? new(inst, StorageKind.StorageBuffer, dst, binding, Const(0), x < 0 ? Const(~x) : regs[x])
                    : z switch
                    {
                        -1 => new(inst, dst, regs[x], Const(y)),
                        -2 => new(inst, dst, regs[x], regs[y]),
                        0 => new(inst, dst, regs[x], regs[y], Const(0)),
                        _ => new(inst, dst, regs[x], regs[y], regs[z])
                    };
                node.List.AddBefore(node, op);
            }
        }

        private static void LowerMetadataQuery(BasicBlock block, LinkedListNode<INode> node,
            TextureOperation query, Operand binding, Operand handle, int lodSourceIndex)
        {
            Span<int> row = stackalloc int[76];
            if (Access(ref row[0], row.Length, query.Inst, query.Index, handle == null ? 0 : 1, lodSourceIndex, 0, 0) != 0)
                throw new InvalidOperationException("Invalid texture metadata query");
            Slots regs = default;
            regs[1] = handle;
            if (row[0] >= 0)
            {
                regs[2] = query.GetSource(row[0]);
                regs[3] = Const(row[1]);
                regs[4] = Const(row[2]);
            }
            Emit(node, row, ref regs, binding);
            block.Operations.AddBefore(node, new Operation(Instruction.Copy, query.Dest, regs[5 + row[3]]));
            Utils.DeleteNode(node, query);
        }
"#;

const EVENTS: &str = r#"        private const Instruction Block = (Instruction)(-1), Edge = (Instruction)(-2), Read = (Instruction)(-3);

        [StructLayout(LayoutKind.Sequential)]
        private readonly record struct Arg(OperandType Type, int Value);

        [StructLayout(LayoutKind.Sequential)]
        private readonly record struct Event(Instruction Inst, int Id, int Count = 0, Instruction Producer = 0,
            Arg Bank = default, Arg Offset = default, Arg Value = default, Arg Left = default, Arg Right = default);

        [StructLayout(LayoutKind.Sequential)]
        private readonly record struct Result(int Tag, int A, int B, int X, int Y);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_bindless_spills")]
        private static extern int Resolve(ref Event rows, int count);

        private static Arg Source(Operation op, int i) =>
            op?.SourcesCount > i && op.GetSource(i) is Operand arg ? new(arg.Type, arg.Value) : default;

"#;

const GATHER: &str = r#"                    if (node is not Operation op || (op.Inst != Instruction.Call && op.StorageKind != StorageKind.LocalMemory)) continue;
                    var producer = op.SourcesCount > 2 ? op.GetSource(2)?.AsgOp as Operation : null;
                    int id = op.Inst == Instruction.Load && i < blocks.Length ? Id(op)
                        : producer?.Inst == Instruction.Load ? Id(producer) : -1;
                    graph.Add(new(op.Inst, id, op.SourcesCount, producer?.Inst ?? 0,
                        Source(op, 0), Source(op, 1), Source(op, 2), Source(producer, 0), Source(producer, 1)));
                }
            }

            foreach (var node in reads) graph.Add(new(Read, Id(node.Value.GetSource(0).AsgOp)));
            Span<Event> events = CollectionsMarshal.AsSpan(graph);
            int start = Resolve(ref events[0], events.Length);
            if (start < 0) throw new InvalidOperationException("Invalid local memory graph");
            var rows = MemoryMarshal.Cast<Event, Result>(events);
            foreach (var node in reads)
            {
                Result row = rows[start++];
"#;

fn replace(source: &mut String, first: &str, next: &str, new: &str) -> Result<()> {
    let start = source
        .find(first)
        .with_context(|| format!("Missing {first}"))?;
    let len = source[start..]
        .find(next)
        .with_context(|| format!("Missing {next}"))?;
    source.replace_range(start..start + len, new);
    Ok(())
}

pub fn apply(tree: &Path) -> Result<()> {
    let base =
        tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/Optimizations");
    let elimination = base.join("BindlessElimination.cs");
    let arrays = base.join("BindlessToArray.cs");
    let spills = base.join("BindlessLocalMemory.cs");
    let mut source = crate::pinned(
        &elimination,
        "d04612d802ee8da78d1409fd4efbfbc922de0e935561f389d8335bc833eb81c3",
    )?;
    let mut ldc = crate::pinned(
        &arrays,
        "2092ecd16475092f08f463672b09484b9d3e8f7e2172868095c16676563db4c1",
    )?;
    let mut local = crate::pinned(
        &spills,
        "e96e23ad78ce9dfaac1ea04f273ee54354120e4a7ed44a1c39b55d15fe18b16b",
    )?;

    replace(
        &mut source,
        "            graph.Add(gpu.QueryHost",
        "            for (var node = first;",
        r#"            graph.AddRange((ReadOnlySpan<int>)[gpu.QueryHostSupportsSeparateSampler() ? 1 : 0,
                gpu.QueryTextureArrayLengthFromPool(), gpu.QuerySamplerArrayLengthFromPool(),
                gpu.QueryConstantBuffer1Size() > 0 ? 1 : 0, defer ? 1 : 0]);
"#,
    )?;
    replace(
        &mut source,
        "                graph.Add(Id(tex.",
        "            }",
        r#"                graph.AddRange((ReadOnlySpan<int>)[Id(tex.GetSource(0)), (int)tex.Inst,
                    (int)tex.Type, (int)tex.Flags, (int)tex.Format]);
"#,
    )?;
    replace(
        &mut source,
        "                int edges = phi",
        "                for (int j = 0; j < edges;",
        r#"                int opcode = phi ? -1 : (int)(op?.Inst ?? 0);
                StorageKind storage = op?.StorageKind ?? 0;
                int edges = Edges(opcode, storage, value.AsgOp?.SourcesCount ?? 0);
                graph.AddRange((ReadOnlySpan<int>)[(int)value.Type, value.Value, opcode, (int)storage,
                    slot, phi ? Id(Utils.FindLastOperation(value, block)) : i, edges]);
"#,
    )?;
    replace(
        &mut source,
        "        private static SamplerType Shape(",
        "        private static bool Resolve(",
        TYPES,
    )?;
    replace(
        &mut source,
        "                    if (rm.GetTextureTypes",
        "                }",
        r#"                    var known = CollectionsMarshal.AsSpan(rm.GetTextureTypes(t.GetCbufSlot(), t.GetCbufOffset(), tex.Inst.IsImage()));
                    if (known.IsEmpty || Accept(tex.Type, ref known[0], known.Length) != 0) choices[count++] = c;
"#,
    )?;
    replace(
        &mut source,
        "                SamplerType type = gpu.QuerySamplerType(",
        "            }\n            tex.SetBinding",
        RETYPE,
    )?;
    replace(
        &mut source,
        "            Operand Emit(",
        "            bool slots =",
        DYNAMIC,
    )?;
    replace(
        &mut source,
        "            tex.InsertSource(1, Emit(",
        "            var separate =",
        "            tex.InsertSource(1, regs[row[2]]);\n",
    )?;
    source = source.replace(
        "TextureHandle.PackOffsets(0, 0, TextureHandleType.Direct)",
        "row[0]",
    );
    replace(
        &mut source,
        "            if (o.AsgOp is PhiNode phi)",
        "        [System.Runtime.InteropServices.DllImport(",
        r#"            if (o.AsgOp is not (Operation or PhiNode)) return o.Type.ToString();
            string name = o.AsgOp is Operation op
                ? op.StorageKind == StorageKind.None ? op.Inst.ToString() : $"{op.Inst}.{op.StorageKind}"
                : "phi";
            string[] parts = new string[o.AsgOp.SourcesCount];
            for (int i = 0; i < parts.Length; i++) parts[i] = Describe(o.AsgOp.GetSource(i), depth + 1);
            return name + "(" + string.Join(", ", parts) + ")";
        }

"#,
    )?;
    replace(
        &mut source,
        "        [System.Runtime.InteropServices.DllImport(",
        "    }\n}",
        EMIT,
    )?;

    replace(
        &mut ldc,
        "        [InlineArray(14)]",
        "        public static void RunPassOgl(",
        "\n",
    )?;
    ldc = ldc
        .replace("using System.Runtime.CompilerServices;\n", "")
        .replace(
            "using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;\n",
            "",
        )
        .replace(
            "            Slots slots =",
            "            BindlessElimination.Slots slots =",
        );
    replace(
        &mut ldc,
        "            for (int i = 0; i < count; i++)",
        "            tex.SetSource(",
        "            BindlessElimination.Emit(c.Node, row, ref slots);\n",
    )?;

    replace(
        &mut local,
        "        private enum Kind",
        "        public static void RunPass(",
        EVENTS,
    )?;
    local = local
        .replace("List<Row>", "List<Event>")
        .replace("new(Kind.", "new(");
    replace(
        &mut local,
        "                    if (node is not Operation op)",
        "                if (row.X == 0)",
        GATHER,
    )?;

    fs::write(elimination, source)?;
    fs::write(arrays, ldc)?;
    fs::write(spills, local)?;
    Ok(())
}
