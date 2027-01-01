// SPDX-License-Identifier: MIT
//! Bind the pinned current-hit pass to the Rust SSA analyzer. Managed code
//! owns node identity, validates snapshots and applies the completed plan.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"            [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_hit")]
            static extern int Analyze(ref int input, int words, ref int live, int slots, ref int edits, int count);

            public int[] Run(int state, int fault, int[] live, ClosestEntrySeed? seed = null)
            {
                Dictionary<Operand, int> ids = new();
                List<Operand> operands = new();
                int Id(Operand op)
                {
                    if (ids.TryAdd(op, operands.Count)) operands.Add(op);
                    return ids[op];
                }
                Dictionary<BasicBlock, int> positions = new();
                for (int i = 0; i < Blocks.Length; i++) positions.Add(Blocks[i], i);
                int BlockId(BasicBlock b) => b != null && positions.TryGetValue(b, out int i) ? i : -1;

                List<int> words = new(Nodes.Count * 10);
                words.AddRange([state, fault, Blocks.Length, Nodes.Count, 0, -1, -1, -1]);
                for (int i = 0; i < live.Length; i++) words.Add(Id(Imports[i]));
                if (seed is ClosestEntrySeed s)
                {
                    if (!Imports.TryGetValue(s.RootLowSlot, out var low) ||
                        !Imports.TryGetValue(s.RootHighSlot, out var high) ||
                        !Imports.TryGetValue(s.InstanceIndexSlot, out var instance) ||
                        low == high || low == instance || high == instance)
                        throw Unsupported("missing or aliased closest entry seeds");
                    words[5] = Id(low);
                    words[6] = Id(high);
                    words[7] = Id(instance);
                }

                int index = 0;
                foreach (var block in Blocks)
                {
                    words.Add(BlockId(block.Next));
                    words.Add(BlockId(block.Branch));
                    words.Add(block.Predecessors.Count);
                    words.Add(_blockOrder[block].Length);
                    foreach (var pred in block.Predecessors) words.Add(BlockId(pred));
                    foreach (var _ in _blockOrder[block])
                    {
                        var (value, inst, sources, dests) = _snapshot[index++];
                        words.Add(value is PhiNode ? -1 : (int)inst);
                        words.Add(value is Operation op ? (int)op.StorageKind : 0);
                        words.Add(sources.Length);
                        words.Add(value.DestsCount);
                        words.Add(dests.Length);
                        foreach (var src in sources) words.Add(Id(src));
                        foreach (var dest in dests) words.Add(Id(dest));
                        if (value is PhiNode phi)
                            for (int i = 0; i < sources.Length; i++) words.Add(BlockId(phi.GetBlock(i)));
                    }
                }
                words[4] = operands.Count;
                foreach (var operand in operands)
                {
                    words.Add((int)operand.Type);
                    words.Add(operand.Value);
                }
                int[] edits = seed.HasValue ? new int[Nodes.Count] : [];
                int status = Analyze(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(words)), words.Count,
                    ref live[0], live.Length, ref MemoryMarshal.GetArrayDataReference(edits), edits.Length);
                if (status != 0) throw Unsupported(status switch
                {
                    1 => "ambiguous typed pointer pair",
                    2 => "pointer analysis did not converge",
                    3 => "closest body transfers through a native call",
                    4 => "unrecognized AS-derived observable operation",
                    >= 5 => $"AS-derived boundary slot {status - 5} is live in a successor",
                    _ => "invalid current-hit SSA graph",
                });
                return edits;
            }
        }

"#;

const APPLY: &str = r#"            int[] live = new int[NativeFunctionState.Words];
            foreach (FunctionCfg successor in successors.Entries)
            {
                ValidateClosure(successor);
                GetGraph(successor.Blocks).Run(stateMemoryId, successors.FaultMemoryId, live);
            }
            Graph entry = GetGraph(closest);
            if (entry.Imports.Count != NativeFunctionState.Words) throw Unsupported("incomplete closest entry import bank");
            int[] edits = entry.Run(stateMemoryId, successors.FaultMemoryId, live, seed);

            // Never commit a partial proof or apply it to different SSA nodes.
            foreach (Graph graph in graphs.Values) graph.ValidateUnchanged();
            int ids = 0, matrices = 0;
            SortedSet<int> removed = new();
            for (int i = 0; i < edits.Length; i++)
            {
                var (block, node) = entry.Nodes[i];
                int word = edits[i];
                if (word == -1 || word <= -3)
                {
                    if (word <= -3) removed.Add(-3 - word);
                    Optimizer.RemoveNode(block, node);
                }
                else if (word > 0)
                {
                    if (word == 5) ids++; else matrices++;
                    Operation old = (Operation)node.Value;
                    foreach (Operand source in Sources(old))
                        if (source.Type == OperandType.LocalVariable) source.UseOps.Remove(old);
                    node.Value = new Operation(Instruction.Load, StorageKind.LocalMemory, old.Dest, Const(hitMemoryId), Const(word));
                }
            }
            // Remove the pure address cone only after rewiring all hit loads.
            for (int i = 0; i < edits.Length; i++)
            {
                var (block, node) = entry.Nodes[i];
                if (edits[i] == -2 && node.List == block.Operations) Optimizer.RemoveNode(block, node);
            }
            return new Result(ids, matrices, removed.ToArray());
        }
    }
}
"#;

const SCHEDULER: &str = r#"        readonly record struct StageInfo(int Id, int Owner, int Stage);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_schedule")]
        static extern int Schedule(ref int parameters, ref StageInfo entries, int count,
                                   ref Step steps, int length, out IntPtr result);
        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ray_release")]
        static extern void Release(IntPtr result, int words);

        public static Operation[] Emit(RayTracingProgram program, RayTracingResources resources, DecodedProgram decoded)
        {
            Step[] steps = Dispatch(program, decoded);
            StageInfo[] entries = new StageInfo[program.Entries.Count];
            for (int i = 0; i < entries.Length; i++)
            {
                var entry = program.Entries[i];
                entries[i] = new(entry.LogicalId, entry.OwnerId, (int)entry.Stage);
            }
            Span<int> config = stackalloc int[] {
                resources.Registers, resources.Hit, resources.Fault, program.CoreOffset, NativeFunctionState.Words,
                program.LocalMemoryBias + program.LocalMemoryBytes, program.LocalMemoryBias + program.ContinuationBytes
            };
            int length = Schedule(ref config[0], ref entries[0], entries.Length, ref steps[0], steps.Length, out IntPtr ptr);
            if (length < 2) throw new InvalidOperationException("Invalid ray scheduler plan.");
            int[] data;
            try
            {
                data = new int[length];
                Marshal.Copy(ptr, data, 0, length);
            }
            finally
            {
                Release(ptr, length);
            }

            // Preserve operand and label identity, and let Operation register
            // each use and definition on the same managed objects as before.
            int pos = 0;
            Operand[] values = new Operand[data[^2]];
            for (int i = 0; i < values.Length; i++)
            {
                var type = (OperandType)data[pos++];
                int value = data[pos++];
                values[i] = type == OperandType.ConstantBuffer ? Cbuf(3, value) : new Operand(type, value);
            }
            Operation[] code = new Operation[data[^1]];
            for (int i = 0; i < code.Length; i++)
            {
                var inst = (Instruction)data[pos++];
                var storage = (StorageKind)data[pos++];
                int dest = data[pos++];
                Operand[] args = new Operand[data[pos++]];
                for (int j = 0; j < args.Length; j++) args[j] = values[data[pos++]];
                code[i] = new Operation(inst, storage, dest < 0 ? null : values[dest], args);
            }
            if (pos != length - 2) throw new InvalidOperationException("Invalid ray scheduler extent.");
            return code;
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, hash) in [
        (
            "Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
    ] {
        pinned(&shader.join("IntermediateRepresentation").join(name), hash)?;
    }
    let path = shader.join("Translation/RayTracingHitContext.cs");
    let mut source = pinned(
        &path,
        "c015efa1da2bca948be5b5ede50edfe6e2971043762e53668595954ef82d019f",
    )?;
    for (start, end, body) in [
        (
            "        // Native current-instance accessors",
            "        public readonly record struct ClosestEntrySeed",
            "",
        ),
        (
            "            private readonly HashSet<INode> _terminalFaultFlushes",
            "            private readonly List<(INode Value",
            "",
        ),
        (
            "                    // Checked native memory",
            "                }\n                foreach (var (_, node) in Nodes)",
            "",
        ),
        (
            "            public HashSet<Operand> Needed(",
            "        private static Operand[] Sources(",
            BRIDGE,
        ),
        (
            "        private static bool TryEvalConst(",
            "        public static Result Lower(",
            "\n",
        ),
        (
            "                _ = graph.LiveInputs(",
            "                foreach (var (_, node) in graph.Nodes)",
            "                if (graph.Imports.Count != NativeFunctionState.Words) throw Unsupported(\"incomplete native entry import bank\");\n",
        ),
    ] {
        let from = source
            .find(start)
            .with_context(|| format!("Missing hit-context anchor {start}"))?;
        let len = source[from..]
            .find(end)
            .with_context(|| format!("Missing hit-context boundary {end}"))?;
        source.replace_range(from..from + len, body);
    }
    let tail = source
        .find("            HashSet<int> live = new();")
        .context("Missing hit-context liveness")?;
    source.truncate(tail);
    for (from, to) in [
        (
            "Graph(BasicBlock[] blocks, int stateMemory, int faultMemory)",
            "Graph(BasicBlock[] blocks, int stateMemory)",
        ),
        (
            "new(blocks, stateMemoryId, successors.FaultMemoryId)",
            "new(blocks, stateMemoryId)",
        ),
    ] {
        ensure!(
            source.matches(from).count() == 1,
            "Unexpected hit graph constructor"
        );
        source = source.replace(from, to);
    }
    source.insert_str(0, "using System.Runtime.InteropServices;\n");
    source.push_str(APPLY);
    // The preceding ray_control adapter supplies Dispatch and its ordered steps.
    pinned(
        &shader.join("Translation/RayTracingProgram.cs"),
        "03d2a7c7253c7c7e7d4ba363f5d7ac3423cdd8b15181d3555943c4b0ae06925c",
    )?;
    pinned(
        &shader.join("IntermediateRepresentation/IoVariable.cs"),
        "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
    )?;
    let driver = shader.join("Translation/RayTracingDriver.cs");
    let code = pinned(
        &driver,
        "d5e9b4a32558c855d0809c918ac8b4b4bca7c9c9914a9fd30063ed48b5ffc48c",
    )?;
    let (prefix, _) = code
        .split_once("        public static Operation[] Emit(")
        .context("Missing ray scheduler")?;
    fs::write(path, source)?;
    fs::write(driver, format!("{prefix}{SCHEDULER}"))?;
    Ok(())
}
