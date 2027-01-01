// SPDX-License-Identifier: MIT
//! Transfer the function's incoming edges once, after phi removal. The
//! managed code still owns operand identity, condition nodes and AST links.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const PLAN: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        private struct Scope
        {
            internal int Target, End, Pops, Tail, Reset;
            internal Exit Edge;
        }
        private enum Exit { None, If, Forward, Backward }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_scopes")]
        private static extern int Plan(ref Scope first, int count, ref int edges, int length);

        private Scope[] _scopes;
        private AstAssignment[] _labels;

"#;

const APPLY: &str = r#"        public void PrepareBlocks(BasicBlock[] blocks)
        {
            _labels = null;
            _scopes = new Scope[blocks.Length];
            if (blocks.Length == 0) return;
            int length = 0;
            foreach (var block in blocks) length = checked(length + block.Predecessors.Count);
            int[] edges = new int[System.Math.Max(1, length)];
            int pos = 0;
            for (int i = 0; i < blocks.Length; i++)
            {
                var block = blocks[i];
                if (block.Index != i)
                    throw new System.InvalidOperationException("Unexpected structured block index");
                foreach (var pred in block.Predecessors) edges[pos++] = pred.Index;
                _scopes[i].Target = block.Branch?.Index ?? -1;
                _scopes[i].End = pos;
            }
            if (Plan(ref _scopes[0], blocks.Length, ref edges[0], pos) != 0)
                throw new System.InvalidOperationException("Invalid structured control flow");
        }

        public void EnterBlock(BasicBlock[] blocks, int index)
        {
            ref var row = ref _scopes[index];
            for (int i = 0; i < row.Pops; i++) _currBlock = _currBlock.Parent;
            // Forward jumps reset outside the loop. A label needed only
            // by an additional back edge resets just inside its header.
            if (_labels?[index] is { } label) Reset(index, label);
            if (row.Tail >= 0) Push(AstBlockType.DoWhile, (Operation)blocks[row.Tail].GetLastOp());
            if (row.Reset != 0 && _labels?[index] == null) Reset(index, Label(index));
        }

        public void LeaveBlock(BasicBlock block, Operation op)
        {
            ref var row = ref _scopes[block.Index];
            if (row.Edge == Exit.None) return;
            if (row.Edge == Exit.If)
            {
                Push(AstBlockType.If, op);
                return;
            }
            var label = Label(row.Target);
            AddNode(Assign(label.Destination, GetBranchCond(AstBlockType.DoWhile, op)));
            AstOperation branch = new(op.Inst);
            AddNode(branch);
            _gotos.Add(new GotoStatement(branch, label, row.Edge == Exit.Backward));
        }

        private AstAssignment Label(int index)
        {
            _labels ??= new AstAssignment[_scopes.Length];
            return _labels[index] ??= Assign(NewTemp(AggregateType.Bool), Const(IrConsts.False));
        }

        private void Reset(int index, AstAssignment label)
        {
            AddNode(label);
            if (index != 0)
                CurrentFunction.MainBlock.AddFirst(Assign(label.Destination, Const(IrConsts.False)));
        }

        private void Push(AstBlockType type, Operation op)
        {
            AstBlock child = new(type, GetBranchCond(type, op));
            AddNode(child);
            _currBlock = child;
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/StructuredIr");
    let path = dir.join("StructuredProgramContext.cs");
    let entry = dir.join("StructuredProgram.cs");
    let mut context = pinned(
        &path,
        "5fdda24fa87ff5e2598508495771159bea60fe860c33f46cca680d49d0b1f415",
    )?;
    let program = pinned(
        &entry,
        "34d4a069958b53d0258c7ad1eb6c646c7e2ea08fdf05e704f14d0e892ffc72c1",
    )?;
    for (first, after, replacement) in [
        (
            "        private HashSet<BasicBlock>",
            "        private Dictionary<Operand",
            PLAN,
        ),
        (
            "        private Dictionary<int, AstAssignment>",
            "        private List<GotoStatement>",
            "",
        ),
        (
            "        private int _currEndIndex;",
            "        public StructuredFunction",
            "",
        ),
        (
            "            _loopTails = [];",
            "            _localsMap =",
            "",
        ),
        ("            _gotoTempAsgs =", "            _gotos =", ""),
        (
            "            _currEndIndex = blocksCount;",
            "            CurrentFunction =",
            "",
        ),
        (
            "        public void EnterBlock(",
            "        private IAstNode GetBranchCond(",
            APPLY,
        ),
    ] {
        let begin = context
            .find(first)
            .context("Missing scope field or function")?;
        let end = context.find(after).context("Missing scope boundary")?;
        ensure!(begin < end, "Unexpected structured scope layout");
        context.replace_range(begin..end, replacement);
    }
    context = context
        .replace(
            "using System.Linq;",
            "using System.Runtime.InteropServices;",
        )
        .replace("            int blocksCount,\n", "");
    let program = program
        .replace(
            "context.EnterFunction(blocks.Length, ",
            "context.EnterFunction(",
        )
        .replace(
            "PhiFunctions.Remove(blocks);",
            "PhiFunctions.Remove(blocks);\n                context.PrepareBlocks(blocks);",
        )
        .replace(
            "context.EnterBlock(block);",
            "context.EnterBlock(blocks, blkIndex);",
        );
    fs::write(path, context)?;
    fs::write(entry, program)?;
    Ok(())
}
