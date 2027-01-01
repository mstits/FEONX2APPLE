// SPDX-License-Identifier: MIT
//! Install the function-wide tensor planner after ryu_tensor. Keep live IR
//! object access, lowering and diagnostic enum formatting in Ryujinx.
//! Copyright (c) Ryujinx Team and Contributors and 2026 nxnative contributors.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        private struct Value { public int Kind, Bits, Def, Split, Header, Why; }

        [StructLayout(LayoutKind.Sequential)]
        private struct Edit { public int Flags, Address, M0, M1, M2, M3, Stride, B0, B1; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_tensor_lower")]
        private static extern int Plan(ref int graph, int length, ref Value values, int count, ref Edit edits, int mmas);

        public static void Prepare(TransformContext context)
        {
            int count = 0;
            foreach (BasicBlock block in context.Blocks)
                foreach (INode node in block.Operations)
                    if (node is Operation { Inst: Instruction.MatrixMultiplyAdd }) count++;
            if (count == 0) return;

            List<(Operation Op, int Block, int Ordinal)> calls = new(count);
            List<BasicBlock> blocks = new(context.Blocks);
            Dictionary<BasicBlock, int> labels = new(blocks.Count);
            for (int i = 0; i < blocks.Count; i++) labels[blocks[i]] = i;
            int Label(BasicBlock b)
            {
                if (b == null) return -1;
                if (!labels.TryGetValue(b, out int id))
                {
                    labels.Add(b, id = blocks.Count);
                    blocks.Add(b);
                }
                return id;
            }

            Dictionary<INode, int> nodes = [];
            Dictionary<Operand, int> ids = [];
            List<Operand> operands = [null];
            int Id(Operand x)
            {
                if (x == null) return 0;
                if (!ids.TryGetValue(x, out int id))
                {
                    ids.Add(x, id = operands.Count);
                    operands.Add(x);
                }
                return id;
            }

            int active = blocks.Count;
            List<int> graph = [context.Definitions.ComputeLocalSizeX, context.Definitions.ComputeLocalSizeY, active, 0];
            void Emit(INode node)
            {
                nodes.Add(node, nodes.Count);
                Operation op = node as Operation;
                graph.Add(op == null ? -1 : (int)op.Inst);
                graph.Add(op == null ? 0 : (int)op.StorageKind);
                graph.Add(node.SourcesCount);
                for (int s = 0; s < node.SourcesCount; s++) graph.Add(Id(node.GetSource(s)));
                graph.Add(node.DestsCount);
                for (int d = 0; d < node.DestsCount; d++) graph.Add(Id(node.GetDest(d)));
            }

            // Preserve edge identity and predecessor order even after block compaction.
            for (int i = 0; i < blocks.Count; i++)
            {
                BasicBlock b = blocks[i];
                graph.Add(Label(b.Next));
                graph.Add(Label(b.Branch));
                graph.Add(Label(b.ImmediateDominator));
                graph.Add(b.Predecessors.Count);
                foreach (BasicBlock pred in b.Predecessors) graph.Add(Label(pred));
                graph.Add(b.Operations.Count);
                int ordinal = 0;
                foreach (INode node in b.Operations)
                {
                    Emit(node);
                    if (i < active && node is Operation { Inst: Instruction.MatrixMultiplyAdd } op)
                        calls.Add((op, i, ordinal++));
                }
            }
            graph[3] = blocks.Count;

            // Detached definitions can still supply an operand. They do not
            // participate in the current function's divergence fixed point.
            int extra = graph.Count, first = nodes.Count;
            graph.Add(0);
            for (int i = 1; i < operands.Count; i++)
                if (operands[i].AsgOp is INode def && !nodes.ContainsKey(def)) Emit(def);
            graph[extra] = nodes.Count - first;
            foreach (var call in calls)
                for (int d = 0; d < 2; d++)
                {
                    var uses = call.Op.GetDest(d).UseOps;
                    graph.Add(uses.Count);
                    foreach (INode use in uses) graph.Add(nodes.GetValueOrDefault(use, -1));
                }

            Value[] values = new Value[operands.Count];
            values[0].Def = -1;
            for (int i = 1; i < operands.Count; i++)
            {
                Operand x = operands[i];
                values[i] = new Value { Kind = (int)x.Type, Bits = x.Value, Def = x.AsgOp == null ? -1 : nodes[x.AsgOp] };
            }
            Edit[] edits = new Edit[count];
            if (Plan(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(graph)), graph.Count,
                     ref values[0], values.Length, ref edits[0], edits.Length) != 0)
                throw new InvalidOperationException("Invalid tensor function graph");

            // The pinned trace records each phi's explanation during its first
            // visit. A branch description sees only divergences known by then.
            string Describe(Operand x, int depth = 0, int before = int.MaxValue)
            {
                if (x.Type == OperandType.Constant) return x.Value.ToString();
                if (x.Type != OperandType.LocalVariable) return x.Type.ToString();
                Value v = values[ids[x]];
                if (v.Split == 0 || v.Split >= before) return "U";
                if (depth > 8) return "…";
                string name;
                if (x.AsgOp is PhiNode)
                {
                    int header = blocks[v.Header].Index;
                    string why;
                    if (v.Why == 0) why = $"paths meet in block {header}";
                    else if (v.Why == 1) why = $"a divergent source in loop {header}";
                    else
                    {
                        BasicBlock branch = blocks[Math.Abs(v.Why) - 2];
                        string action = v.Why > 0 ? "leaves" : "has several back edges and branches";
                        why = $"loop {header} {action} in block {branch.Index} on " + Describe(branch.GetLastOp().GetSource(0), 0, v.Def + 1);
                    }
                    name = "phi[" + why + "]";
                }
                else if (x.AsgOp is Operation op) name = op.Inst + (op.Inst == Instruction.Load ? "/" + op.StorageKind : "");
                else return "?";
                string[] args = new string[x.AsgOp.SourcesCount];
                for (int i = 0; i < args.Length; i++) args[i] = Describe(x.AsgOp.GetSource(i), depth + 1, before);
                return name + "(" + string.Join(", ", args) + ")";
            }

            for (int i = 0; i < count; i++)
            {
                var (op, block, ordinal) = calls[i];
                ref Edit e = ref edits[i];
                if (Trace && (e.Flags & FlagADirect) == 0 && (e.Address >= 0 || (e.Flags & FlagAReuse) == 0))
                {
                    string reason = e.Address switch
                    {
                        -1 => "A not the matrices of one LDSM: " + DescribeA(op),
                        -2 => "A read by an LDSM in another block",
                        -3 => "A read before a shared memory write",
                        _ when (e.Flags & FlagAGather) != 0 => "A gathered, its LDSM rows are not U + f(lane) with f strided: " + Describe(operands[e.Address]),
                        _ => "A's LDSM rows are not U + f(lane) with f strided, and A is not its four matrices: " + Describe(operands[e.Address])
                    };
                    Console.Error.WriteLine($"[tensor] block {blocks[block].Index} HMMA {ordinal}: {reason}");
                }
                Operand addr = (e.Flags & (FlagADirect | FlagAGather)) != 0 ? operands[e.Address] : Const(0);
                op.AppendSources([Const(e.Flags), addr, Const(e.M0), Const(e.M1), Const(e.M2), Const(e.M3),
                                  Const(e.Stride), operands[e.B0] ?? Const(0), operands[e.B1] ?? Const(0)]);
            }
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let ir = shader.join("IntermediateRepresentation");
    for (name, pin) in [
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
        (
            "IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
    ] {
        crate::pinned(&ir.join(name), pin)?;
    }
    let path = shader.join("Translation/Transforms/TensorPass.cs");
    let mut source = crate::pinned(
        &path,
        "6193f72380794ad617f222adc18793170fd3291a7f5d9ccea3a745de5f7f21eb",
    )?;
    let start = source
        .find("        [StructLayout(")
        .context("Missing tensor row")?;
    let end = source
        .find("        public static LinkedListNode<INode> RunPass")
        .context("Missing tensor lowering")?;
    let tail = source
        .find("        // Whether an operation may write shared memory")
        .context("Missing tensor memory analysis")?;
    ensure!(start < end && end < tail, "Unexpected tensor pass layout");
    source.replace_range(tail.., "    }\n}\n");
    source.replace_range(start..end, BRIDGE);
    install_emitter(&shader)?;
    fs::write(path, source)?;
    Ok(())
}

// Rust has already expanded the per-lane operation stream. Resolve only
// managed operands and context-dependent features during replay.
const REPLAY: &str = r#"        public static void ARedux(EmitterContext context) => EmitTensor(context);
        public static void AMatch(EmitterContext context) => EmitTensor(context);
        public static void AImma(EmitterContext context) => EmitTensor(context);

        private static void EmitTensor(EmitterContext context)
        {
            var p = context.Plan;
            if (p[0] < 0)
            {
                AmpereOp x = new(context.CurrOp);
                throw AFail(context, p[0] switch
                {
                    -1 => $"REDUX operation {x.Bits(78, 81)}",
                    -2 => $"HMMA size {x.Bits(75, 76) | (x.Bits(78, 79) << 1)} source type {x.Bits(82, 84)}",
                    -3 => $"IMMA size {x.Bits(75, 76) | (x.Bits(85, 87) << 1)} 4-bit sources {x.Bits(83, 85)}",
                    _ => $"IMMA with fields 40..63 = 0x{x.Bits(40, 64):x}, 72..74 = {x.Bits(72, 75)}, 77 = {(x.Bit(77) ? 1 : 0)}, 79..81 = {x.Bits(79, 82)}, 87..91 = 0x{x.Bits(87, 92):x}"
                });
            }

            Operand[] values = new Operand[p.Length / 2];
            Operand Get(int id) => id switch
            {
                < 256 => AGpr(id),
                < 512 => Const(id - 256),
                < 544 => Const(1 << (id - 512)),
                544 => Const(-1),
                545 => Const(int.MaxValue),
                546 => Const(0xffff),
                547 => Const(~3),
                _ => values[id - 1024]
            };

            for (int i = 0; i < values.Length; i++)
            {
                int a = p[2 * i + 1], b = p[2 * i + 2];
                int code = a & 65535, x = a >>> 16, y = b & 65535, z = b >>> 16;
                if (code == 0) values[i] = ALaneId(context);
                else if (code == 0x500) values[i] = Get(x);
                else if (code >= 0x400) ASetPred(context, code & 255, Get(x));
                else if (code >= 0x200)
                    context.Copy(Register(code & 255, code >= 0x300 ? RegisterType.Uniform : RegisterType.Gpr), Get(x));
                else
                {
                    Instruction inst = (Instruction)(code & 255);
                    if (inst == Instruction.FusedMultiplyAdd) inst |= Instruction.FP32;
                    Operand[] args = z != 65535 ? [Get(x), Get(y), Get(z)] : y != 65535 ? [Get(x), Get(y)] : [Get(x)];
                    context.Add(new Operation(inst, code >> 8, values[i] = Local(), args));
                }
            }
        }

"#;

const HMMA: &str = r#"        // The hardware compute helper needs the live workgroup size and scratch allocation.
        public static void AHmma(EmitterContext context)
        {
            if (context.Plan[0] == 1 && context.TranslatorContext.Definitions.Stage == ShaderStage.Compute)
            {
                AmpereOp x = new(context.CurrOp);
                ShaderDefinitions defs = context.TranslatorContext.Definitions;
"#;

fn install_emitter(shader: &Path) -> Result<()> {
    let path = shader.join("Instructions/InstEmitAmpereTensor.cs");
    let mut source = crate::pinned(
        &path,
        "6d328735e7d35e282a103772331362215e0f1e43195e33778ed15e6d11acd63d",
    )?;
    for (start, end, replacement) in [
        (
            "        // REDUX URd",
            "        public static void RegisterAmpereHalfCompare",
            REPLAY,
        ),
        (
            "        // The low (0) or high (1) half",
            "                int threads = defs.ComputeLocalSizeX",
            HMMA,
        ),
        (
            "            int k = size == 1 ? 16 : 8;",
            "        // LDSM.16.M88.n",
            "            EmitTensor(context);\n        }\n\n",
        ),
    ] {
        let from = source.find(start).context("Missing Ampere tensor start")?;
        let to = source.find(end).context("Missing Ampere tensor end")?;
        ensure!(from < to, "Unexpected Ampere tensor layout");
        source.replace_range(from..to, replacement);
    }
    fs::write(path, source)?;
    Ok(())
}
