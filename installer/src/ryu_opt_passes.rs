// SPDX-License-Identifier: MIT
//! Marshal the live SSA slice for guarded phi resolution in Rust.
//! Adapted from Ryujinx Team and Contributors and nxnative (MIT).

use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        private struct Link { public int Dom, Prev, Next, Branch, Inst, Condition; }
        private struct Definition { public int Kind, Value, Producer, Inst, Storage, Merge, First, Count; }
        private struct Input { public int Block, Value; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_last_operation")]
        private static extern int Resolve(ref Link graph, int blocks, ref Definition defs, int values,
            ref Input edges, int inputs, int current, int recurse);

        // Object identity matters even when basic-block indices have changed
        // during pruning. Only numeric IDs cross the native boundary.
        private sealed class Slice
        {
            private readonly Dictionary<object, int> _ids = new(ReferenceEqualityComparer.Instance);
            private readonly List<Operand> _values = [];
            private readonly List<BasicBlock> _blocks = [];
            private readonly List<Definition> _defs = [];
            private readonly List<Link> _graph = [];
            private readonly List<Input> _inputs = [];
            private readonly List<int> _conditions = [];

            private int Value(Operand value)
            {
                if (value == null) return 0;
                ref int id = ref CollectionsMarshal.GetValueRefOrAddDefault(_ids, value, out bool found);
                if (!found)
                {
                    id = _values.Count;
                    _values.Add(value);
                    _defs.Add(new Definition { Kind = (int)value.Type, Value = value.Value });
                }
                return id;
            }

            private int Block(BasicBlock block)
            {
                if (block == null) return 0;
                ref int id = ref CollectionsMarshal.GetValueRefOrAddDefault(_ids, block, out bool found);
                if (!found)
                {
                    id = _blocks.Count;
                    _blocks.Add(block);
                    _graph.Add(new Link { Next = -1 });
                }
                return id;
            }

            private void Successors(int id)
            {
                Link row = _graph[id];
                if (row.Next >= 0) return;
                row.Next = Block(_blocks[id].Next);
                row.Branch = Block(_blocks[id].Branch);
                _graph[id] = row;
            }

            private void Describe(int id, INode node)
            {
                Definition d = _defs[id];
                ref int producer = ref CollectionsMarshal.GetValueRefOrAddDefault(_ids, node, out bool found);
                if (!found) producer = id;
                d.Producer = producer;
                d.First = _inputs.Count;
                d.Count = node.SourcesCount;
                PhiNode phi = node as PhiNode;
                if (phi != null)
                {
                    d.Inst = -1;
                    d.Merge = Block(phi.Block);
                }
                else if (node is Operation op)
                {
                    d.Inst = (int)op.Inst;
                    d.Storage = (int)op.StorageKind;
                }
                CollectionsMarshal.SetCount(_inputs, checked(d.First + d.Count));
                Span<Input> inputs = CollectionsMarshal.AsSpan(_inputs).Slice(d.First);
                for (int i = 0; i < inputs.Length; i++)
                    inputs[i] = new Input { Block = Block(phi?.GetBlock(i)), Value = Value(node.GetSource(i)) };
                if (d.Count != 0 && (Instruction)d.Inst is Instruction.Copy or Instruction.LogicalNot or Instruction.BitwiseNot)
                    _conditions.Add(inputs[0].Value);
                _defs[id] = d;
            }

            public Operand Find(Operand source, BasicBlock current, bool recurse)
            {
                _values.Add(null);
                _blocks.Add(null);
                _defs.Add(default);
                _graph.Add(default);
                _inputs.Add(default);
                int block = Block(current);
                Value(source);
                for (int i = 1; i < _values.Count; i++)
                    if (_values[i].AsgOp is PhiNode phi) Describe(i, phi);
                for (int i = 1; i < _blocks.Count; i++)
                    _graph[i] = new Link { Dom = Block(_blocks[i].ImmediateDominator), Next = -1 };

                // Gather guards only for phi inputs, merges and dominators.
                int count = _blocks.Count;
                for (int i = 1; i < count; i++)
                {
                    var predecessors = _blocks[i].Predecessors;
                    if (predecessors.Count != 1 || predecessors[0].GetLastOp() is not Operation op ||
                        op.Inst is not (Instruction.BranchIfTrue or Instruction.BranchIfFalse)) continue;
                    Successors(i);
                    Link row = _graph[i];
                    row.Prev = Block(predecessors[0]);
                    Successors(row.Prev);
                    row.Inst = (int)op.Inst;
                    row.Condition = Value(op.GetSource(0));
                    _conditions.Add(row.Condition);
                    _graph[i] = row;
                }
                for (int i = 0; i < _conditions.Count; i++)
                {
                    int id = _conditions[i];
                    if (_defs[id].Producer == 0 && _values[id]?.AsgOp is Operation op) Describe(id, op);
                }

                int Query() => Resolve(ref CollectionsMarshal.AsSpan(_graph)[0], _graph.Count,
                    ref CollectionsMarshal.AsSpan(_defs)[0], _defs.Count,
                    ref CollectionsMarshal.AsSpan(_inputs)[0], _inputs.Count, block, recurse ? 1 : 0);

                int result = Query();
                if (result == -2)
                {
                    // A competing definition requires paths beyond this slice.
                    for (int i = 1; i < _blocks.Count; i++) Successors(i);
                    result = Query();
                }
                if (result <= 0) throw new InvalidOperationException("Invalid shader phi graph");
                return _values[result];
            }

            public void Clear()
            {
                _ids.Clear();
                _blocks.Clear();
                _values.Clear();
                _graph.Clear();
                _defs.Clear();
                _inputs.Clear();
                _conditions.Clear();
            }
        }

        [ThreadStatic] private static Slice _slice;

        public static Operand FindLastOperation(Operand source, BasicBlock block, bool recurse = true)
        {
            if (source.AsgOp is not PhiNode) return source;
            Slice slice = _slice ??= new();
            try { return slice.Find(source, block, recurse); }
            finally { slice.Clear(); }
        }

"#;

pub fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "Instruction",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "OperandType",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
        (
            "StorageKind",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
    ] {
        crate::pinned(
            &shader.join(format!("IntermediateRepresentation/{file}.cs")),
            digest,
        )?;
    }
    let path = shader.join("Translation/Optimizations/Utils.cs");
    let mut source = crate::pinned(
        &path,
        "8e96da45686624109a345fb70355c8b2f2f396fc19859ee814a47407dde44af5",
    )?;
    for (start, end, body) in [
        (
            "        private static bool AreAllSourcesEqual(",
            "        public static bool AreAllSourcesTheSameOperand(",
            "",
        ),
        (
            "        // nxnative: extract the canonical guard",
            "        public static void DeleteNode(",
            BRIDGE,
        ),
    ] {
        let from = source.find(start).context("Missing SSA resolution code")?;
        let to = source[from..]
            .find(end)
            .context("Missing SSA resolution boundary")?;
        source.replace_range(from..from + to, body);
    }
    source.insert_str(0, "using System;\nusing System.Runtime.InteropServices;\n");
    fs::write(path, source)?;
    Ok(())
}
