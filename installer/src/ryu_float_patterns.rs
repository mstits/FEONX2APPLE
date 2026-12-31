// SPDX-License-Identifier: MIT
//! Batch the pinned Ryujinx SSA rounding pass while retaining the shared
//! arithmetic emitters and managed use-list updates.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        private struct RzDef { public int Inst, A, B; }
        private struct RzSite { public int Dest, Flags, Live; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_narrow_fmul_rz")]
        private static extern int PlanRz(ref RzDef defs, int length, ref RzSite sites, int count);

        private static void NarrowDirectedFmulRz(BasicBlock[] blocks, ShaderStage stage)
        {
            List<LinkedListNode<INode>> roots = null;
            foreach (var block in blocks)
                for (var node = block.Operations.First; node != null; node = node.Next)
                    if (node.Value is Operation { FmulRzFlags: not FmulRzFlags.None })
                        (roots ??= []).Add(node);
            if (roots == null) return;

            bool fragment = stage == ShaderStage.Fragment;
            Dictionary<Operand, int> ids = fragment ? new(roots.Count) : null;
            List<Operand> values = fragment ? new(roots.Count) : null;
            int Id(Operand value)
            {
                ref int id = ref CollectionsMarshal.GetValueRefOrAddDefault(ids, value, out bool found);
                if (!found)
                {
                    id = values.Count;
                    values.Add(value);
                }
                return id;
            }

            Span<RzSite> sites = roots.Count <= 64 ? stackalloc RzSite[roots.Count] : new RzSite[roots.Count];
            for (int i = 0; i < roots.Count; i++)
            {
                var op = (Operation)roots[i].Value;
                bool live = op.Dest?.UseOps.Count > 0;
                sites[i] = new RzSite { Dest = fragment && live ? Id(op.Dest) : -1,
                    Flags = (int)op.FmulRzFlags, Live = live ? 1 : 0 };
            }

            // Iterative SSA snapshot. Stop at phis and unrelated instructions.
            List<RzDef> defs = fragment ? new(values.Count) : null;
            for (int i = 0; fragment && i < values.Count; i++)
            {
                Operand v = values[i];
                RzDef d = default;
                if (v.Type == OperandType.Constant)
                    d = new RzDef { Inst = -1, A = v.Value };
                else if (v.AsgOp is Operation op)
                {
                    const Instruction F = Instruction.FP32;
                    switch (op.Inst)
                    {
                        case Instruction.Load when op.StorageKind == StorageKind.Input:
                            d = op.SourcesCount == 2
                                ? new RzDef { Inst = -2, A = Id(op.GetSource(0)), B = Id(op.GetSource(1)) }
                                : new RzDef { Inst = -3 };
                            break;
                        case Instruction.Copy when v.Type == OperandType.LocalVariable:
                        case Instruction.Ddx:
                        case Instruction.Ddy:
                        case F | Instruction.Negate:
                        case F | Instruction.Absolute:
                            d = new RzDef { Inst = (int)op.Inst, A = Id(op.GetSource(0)) };
                            break;
                        case F | Instruction.Add:
                        case F | Instruction.Divide:
                        case F | Instruction.Multiply:
                            d = new RzDef { Inst = (int)op.Inst, A = Id(op.GetSource(0)), B = Id(op.GetSource(1)) };
                            break;
                    }
                }
                defs.Add(d);
            }

            var rows = CollectionsMarshal.AsSpan(defs);
            if (PlanRz(ref MemoryMarshal.GetReference(rows), rows.Length,
                       ref MemoryMarshal.GetReference(sites), sites.Length) != 0)
                throw new InvalidOperationException("Invalid deferred FMUL graph");

            for (int i = 0; i < roots.Count; i++)
            {
                var node = roots[i];
                var op = (Operation)node.Value;
                op.FmulRzFlags = FmulRzFlags.None;
                var flags = (FmulRzFlags)sites[i].Flags;
                if (flags == FmulRzFlags.Fmz)
                    InstEmitAluHelper.ExpandDeferredFmulFmz(node, op);
                else if (flags != FmulRzFlags.None)
                    InstEmitAluHelper.ExpandDeferredFmulRz(node, op,
                        (flags & FmulRzFlags.Ftz) != 0, (flags & FmulRzFlags.Fmz) != 0);
            }
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
        (
            "Operation.cs",
            "617bfa8518eed8fc956d8580c27963555eb216897fa81ea3899a85f634b6d1fd",
        ),
    ] {
        crate::pinned(
            &shader.join("IntermediateRepresentation").join(file),
            digest,
        )?;
    }
    let path = shader.join("Translation/Optimizations/Optimizer.cs");
    let mut source = crate::pinned(
        &path,
        "5a58c4ea9d863316ba846d0b1ff115412d40444ea014496f91336dc121e2953a",
    )?;
    let start = source
        .find("        // Resolve deferred unscaled f32 FMUL.RZ")
        .context("Missing FMUL narrowing")?;
    let end = source
        .find("        public static void RemoveNode(")
        .context("Missing optimizer removal method")?;
    source.replace_range(start..end, BRIDGE);
    source.insert_str(0, "using System.Runtime.InteropServices;\n");
    fs::write(path, source)?;
    Ok(())
}
