//! Batch branch elimination and constant-branch pruning in the pinned translator.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    sealed class BranchElimination
    {
        [StructLayout(LayoutKind.Sequential)]
        private struct Row
        {
            public int Next, Branch, Dom, Head, Tail, Value, First, End, Action, Offset;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct Phi { public int Start, Count; }

        [StructLayout(LayoutKind.Sequential)]
        private struct Guard { public int Phi, Incoming, Path; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_branches")]
        private static extern int Plan(int mode, ref Row rows, int n, ref Phi phis, int p,
                                       ref int sources, int s, ref Guard guards, int capacity);

        private readonly Row[] _rows;
        private readonly List<Phi> _phis = [];
        private readonly List<LinkedListNode<INode>> _nodes = [];
        private readonly List<int> _sources = [];
        private readonly Dictionary<Operand, int> _labels = [];
        private Guard[] _guards = [];
        private bool _prepared;

        public BranchElimination(int size) => _rows = new Row[size];

        private int Label(Operand label)
        {
            if (label == null) return 0;
            if (!_labels.TryGetValue(label, out int id))
                _labels.Add(label, id = _labels.Count + 1);
            return id;
        }

        private int Plan(BasicBlock[] blocks, bool fold)
        {
            _phis.Clear();
            _nodes.Clear();
            _sources.Clear();
            _labels.Clear();
            for (int i = 0; i < blocks.Length; i++)
            {
                BasicBlock block = blocks[i];
                ref Row row = ref _rows[i];
                row = default;
                row.Next = block.Next?.Index ?? -1;
                row.Branch = block.Branch?.Index ?? -1;
                row.Dom = block.ImmediateDominator?.Index ?? -1;
                if (!fold)
                {
                    row.Head = block.Operations.First?.Value switch
                    {
                        null => -2,
                        Operation { Inst: Instruction.Branch } jump => Label(jump.Dest),
                        _ => -1
                    };
                    if (block.HasBranch) row.Tail = Label(block.GetLastOp()?.Dest);
                }
                else if (block.GetLastOp() is Operation op)
                {
                    if (op.Inst == Instruction.Branch) row.Tail = (int)op.Inst;
                    if (op.Inst is Instruction.BranchIfTrue or Instruction.BranchIfFalse &&
                        op.GetSource(0).Type == OperandType.Constant)
                    {
                        row.Tail = (int)op.Inst;
                        row.Value = op.GetSource(0).Value;
                    }
                }

                row.First = _phis.Count;
                for (var node = block.Operations.First; node != null; node = node.Next)
                {
                    if (node.Value is not PhiNode phi)
                    {
                        if (fold) break;
                        continue;
                    }
                    _nodes.Add(node);
                    _phis.Add(new Phi { Start = _sources.Count, Count = phi.SourcesCount });
                    for (int j = 0; j < phi.SourcesCount; j++)
                    {
                        BasicBlock source = phi.GetBlock(j);
                        // A retained definition from a prior prune can have
                        // the same old index as a different, compacted block.
                        int id = source?.Index ?? -1;
                        _sources.Add((uint)id < blocks.Length && blocks[id] == source ? id : -1);
                    }
                }
                row.End = _phis.Count;
            }

            // Forward, adjacent fallthrough paths cannot overlap. A source
            // slot therefore needs at most one guard in a complete sweep.
            if (!fold && _guards.Length < _sources.Count)
                _guards = new Guard[_sources.Count];
            int result = Plan(fold ? 1 : 0, ref _rows[0], blocks.Length,
                              ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(_phis)), _phis.Count,
                              ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(_sources)), _sources.Count,
                              ref MemoryMarshal.GetArrayDataReference(_guards), _guards.Length);
            if (result < 0) throw new InvalidOperationException("Invalid shader branch graph");
            return result;
        }

        public void Prepare(BasicBlock[] blocks)
        {
            _prepared = false;
            foreach (BasicBlock block in blocks)
            {
                if (block.HasBranch && block.Next != null &&
                    block.Next.Operations.First?.Value is null or Operation { Inst: Instruction.Branch })
                {
                    Plan(blocks, false);
                    _prepared = true;
                    break;
                }
            }
        }

        public bool RunPass(BasicBlock block)
        {
            if (!_prepared) return false;
            ref Row row = ref _rows[block.Index];
            if (row.Action == -2)
                throw new InvalidOperationException("Found a bogus empty block that \"ends with a branch\".");
            if (row.Action < 0) return false;
            // Earlier propagation can remove a phi or replace operands.
            // Compare the current values at the original mutation point.
            foreach (Guard g in _guards.AsSpan(row.Offset, row.Action))
            {
                var node = _nodes[g.Phi];
                if (node.List == null) continue;
                var phi = (PhiNode)node.Value;
                if (g.Incoming < 0 || phi.GetSource(g.Incoming) is not Operand a ||
                    phi.GetSource(g.Path) is not Operand b || !Utils.IsSameOperand(a, b))
                    return false;
            }
            block.Branch = null;
            return true;
        }

        public bool Fold(ref BasicBlock[] blocks)
        {
            int live = 0;
            foreach (BasicBlock candidate in blocks)
            {
                if (candidate.GetLastOp() is Operation { Inst: Instruction.BranchIfTrue or Instruction.BranchIfFalse } op &&
                    op.GetSource(0).Type == OperandType.Constant)
                {
                    live = Plan(blocks, true);
                    break;
                }
            }
            if (live == 0) return false;
            for (int i = 0; i < blocks.Length; i++)
            {
                BasicBlock block = blocks[i];
                switch (_rows[i].Action & 3)
                {
                    case 1:
                        Optimizer.RemoveNode(block, block.Operations.Last);
                        block.Branch = null;
                        break;
                    case 2:
                        Operand label = block.GetLastOp().Dest;
                        Optimizer.RemoveNode(block, block.Operations.Last);
                        block.Operations.AddLast(new Operation(Instruction.Branch, label));
                        block.Next = null;
                        break;
                }
            }
            for (int i = 0; i < blocks.Length; i++)
            {
                if (_rows[i].Offset >= 0) continue;
                BasicBlock block = blocks[i];
                foreach (INode node in block.Operations)
                    for (int j = 0; j < node.SourcesCount; j++)
                        if (node.GetSource(j) is { Type: OperandType.LocalVariable } src)
                            src.UseOps.Remove(node);
                block.Operations.Clear();
                block.Next = null;
                block.Branch = null;
            }

            HashSet<BasicBlock> keep = [];
            BasicBlock[] compact = live == blocks.Length ? blocks : new BasicBlock[live];
            for (int i = 0; i < blocks.Length; i++)
            {
                ref Row row = ref _rows[i];
                if (row.Offset < 0) continue;
                BasicBlock block = blocks[i];
                for (int j = row.First; j < row.End; j++)
                {
                    var node = _nodes[j];
                    var phi = (PhiNode)node.Value;
                    if ((row.Action & 8) != 0)
                    {
                        Operand undef = OperandHelper.Undef();
                        foreach (INode use in new List<INode>(phi.Dest.UseOps))
                            for (int k = 0; k < use.SourcesCount; k++)
                                if (use.GetSource(k) == phi.Dest) use.SetSource(k, undef);
                        Optimizer.RemoveNode(block, node);
                    }
                    else
                    {
                        keep.Clear();
                        for (int k = 0; k < phi.SourcesCount; k++)
                            if (_sources[_phis[j].Start + k] != 0) keep.Add(phi.GetBlock(k));
                        if (keep.Count != 0) phi.RetainBlocks(keep);
                    }
                }
                compact[row.Offset] = block;
                block.Index = row.Offset;
            }

            int originalCount = blocks.Length;
            blocks = compact;
            Dominance.Analyze(blocks, full: false);
            foreach (ref Row row in _rows.AsSpan(0, originalCount))
            {
                if ((row.Action & 4) == 0) continue;
                BasicBlock block = blocks[row.Offset];
                block.Operations.RemoveLast();
                block.Branch = null;
                block.Next = blocks[row.Offset + 1];
            }
            return true;
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    crate::pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    let dir = shader.join("Translation/Optimizations");
    let branch = dir.join("BranchElimination.cs");
    crate::pinned(
        &branch,
        "f2e8433138798dbffb19e2906f53ba8fbb64f3babf76b7e59d734eee76ddc229",
    )?;
    // After the CFG and constant-folding adapters.
    let opt = dir.join("Optimizer.cs");
    let mut source = crate::pinned(
        &opt,
        "e53b8efa53829b5b7a358cc4d3030e935ceadd8052a7624854442b1aa96e5bed",
    )?;
    let start = source
        .find("        // nxnative: fold constant-condition branches")
        .context("Missing branch folding pass")?;
    let end = source
        .find("        private static void PropagateCopy(")
        .context("Missing copy propagation")?;
    ensure!(start < end, "Unexpected optimizer layout");
    source.replace_range(start..end, "");
    for (from, to) in [
        (
            "ConstantFolding folding = default;",
            "ConstantFolding folding = default;\n            BranchElimination branches = new(blocks.Length);",
        ),
        (
            "modified = false;\n\n                for (int blkIndex",
            "modified = false;\n                branches.Prepare(blocks);\n\n                for (int blkIndex",
        ),
        (
            "BranchElimination.RunPass(block)",
            "branches.RunPass(block)",
        ),
        (
            "FoldConstantBranches(ref blocks)",
            "branches.Fold(ref blocks)",
        ),
    ] {
        ensure!(
            source.matches(from).count() == 1,
            "Missing optimizer branch call site {from}"
        );
        source = source.replace(from, to);
    }
    fs::write(branch, BRIDGE)?;
    fs::write(opt, source)?;
    Ok(())
}
