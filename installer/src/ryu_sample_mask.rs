// SPDX-License-Identifier: MIT
//! Marshal a shader's quad comparison regions into one immutable SSA snapshot.
//! The native planner returns edits in the original linked-list order.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    static class SampleMask
    {
        private struct Row
        {
            public int Block, Op, Sampler, Flags, Dest, Destinations, PredicateUses, Start, End, Edit;
        }
        private struct Edge { public int Id, Kind, Value, Producer; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_sample_mask")]
        private static extern int Plan(ref Row rows, int count, int roots, ref Edge edges, int length);

        public static void RunPass(BasicBlock[] blocks, IGpuAccessor gpuAccessor)
        {
            List<LinkedListNode<INode>> live = [];
            List<Operation> ops = [];
            List<Row> rows = [];
            List<Edge> edges = [];
            Dictionary<Operation, int> index = [];
            Dictionary<Operand, int> ids = [];
            int Id(Operand value)
            {
                if (value == null) return 0;
                if (!ids.TryGetValue(value, out int id)) ids.Add(value, id = ids.Count + 1);
                return id;
            }
            for (int i = 0; i < blocks.Length; i++)
                for (var node = blocks[i].Operations.First; node != null; node = node.Next)
                    if (node.Value is Operation op)
                    {
                        live.Add(node);
                        index.TryAdd(op, ops.Count);
                        ops.Add(op);
                        rows.Add(new Row { Block = i });
                    }
            if (live.Count == 0) return;
            // Queue retained producers that no longer belong to a live block.
            for (int i = 0; i < ops.Count; i++)
            {
                Operation op = ops[i];
                var tex = op as TextureOperation;
                Row row = new() { Block = rows[i].Block, Op = (int)op.Inst,
                    Sampler = tex == null ? -1 : (int)tex.Type, Flags = tex == null ? 0 : (int)tex.Flags,
                    Dest = Id(op.Dest), Destinations = op.DestsCount, Start = edges.Count,
                    PredicateUses = op.DestsCount > 1 ? op.GetDest(1)?.UseOps.Count ?? 0 : 0 };
                for (int j = 0; j < op.SourcesCount; j++)
                {
                    Operand src = op.GetSource(j);
                    int id = -1;
                    if (src?.AsgOp is Operation parent && !index.TryGetValue(parent, out id))
                    {
                        index.Add(parent, id = ops.Count);
                        ops.Add(parent);
                        rows.Add(default);
                    }
                    edges.Add(new Edge { Id = Id(src), Kind = src == null ? -1 : (int)src.Type,
                        Value = src?.Value ?? 0, Producer = id });
                }
                row.End = edges.Count;
                rows[i] = row;
            }
            if (Plan(ref CollectionsMarshal.AsSpan(rows)[0], rows.Count, live.Count,
                     ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(edges)), edges.Count) != 0)
                throw new InvalidOperationException("Invalid SAM/RAM graph");
            for (int i = 0; i < live.Count; i++)
            {
                Operation op = ops[i];
                switch (rows[i].Edit)
                {
                    case 0: break;
                    case 2:
                        gpuAccessor.Log("Shader SAM/RAM region is not a zero-gradient cube comparison.");
                        goto case 1;
                    case 1: live[i].List.Remove(live[i]); break;
                    case 3:
                        op.AppendSources([OperandHelper.ConstF(0)]);
                        ((TextureOperation)op).SetLodLevelFlag();
                        break;
                    case 4:
                        if (op.DestsCount > 1) op.SetDest(1, null);
                        op.TurnIntoCopy(op.GetSource(0));
                        break;
                    case 5: throw new IndexOutOfRangeException();
                    default: throw new InvalidOperationException("Invalid SAM/RAM edit");
                }
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, pin) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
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
    ] {
        crate::pinned(&shader.join(name), pin)?;
    }
    let path = shader.join("Translation/Optimizations/SampleMask.cs");
    crate::pinned(
        &path,
        "198fc25cbc1cda820b34cfb0e50b363481aef8f5356332e75004cc20ba615e5d",
    )?;
    fs::write(path, BRIDGE)?;
    Ok(())
}
