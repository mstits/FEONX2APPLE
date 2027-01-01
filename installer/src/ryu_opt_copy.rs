// SPDX-License-Identifier: MIT
//! Install the Rust propagation policy after ryu_float_opts. Keep IR edits
//! between folding, simplification and branch pruning in the same order.
//! Adapted from Ryujinx Team and Contributors and nxnative (MIT).
use anyhow::{Context, Result};
use std::{fs, path::Path};

const SWEEP: &str = r#"                        INode current = node.Value;
                        int shape = OutputFacts(current);
                        Decision action = Select(current, shape);
                        bool remove = (action.Flags & Drop) != 0;
                        if (!remove)
                        {
                            if (current is Operation op)
                            {
                                Instruction before = op.Inst;
                                folding.RunPass(resourceManager, op, nextNode);
                                modified |= Simplification.RunPass(block, node, op);
                                if (op.Inst != before) action = Select(op, shape);
                            }
                            if (((action.Flags & Forward) != 0 || action.End != 0) && Propagate(current, action))
                            {
                                modified = true;
                                remove = (action.Flags & Forward) != 0 || (OutputFacts(current) & Live) == 0;
                            }
                        }
                        if (remove)
                        {
                            RemoveNode(block, node);
                            modified = true;
                        }
                        node = nextNode;
                    }

"#;

const PROPAGATION: &str = r#"        private const int Live = 1, External = 2, Qualified = 4;
        private const byte Drop = 1, Follow = 2, Forward = 4, RequireEqual = 8;

        [StructLayout(LayoutKind.Sequential)]
        private struct Decision { public byte Flags, First, End, FloatInputs, RzInputs; }

        [StructLayout(LayoutKind.Sequential)]
        private struct Rewrite
        {
            public Instruction User, Result;
            public int Lane, Bound, Mask;
            public uint Picks;
        }

        private static readonly Decision[] Decisions = new Decision[((int)Instruction.Count + 1) * 8];
        private static readonly Rewrite[] Rewrites = new Rewrite[3];

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_opt_copy_rules")]
        private static extern int BuildRules(ref Decision actions, int count, int actionSize,
            ref Rewrite rewrites, int rules, int ruleSize);

        static Optimizer()
        {
            if (BuildRules(ref Decisions[0], Decisions.Length, Unsafe.SizeOf<Decision>(),
                ref Rewrites[0], Rewrites.Length, Unsafe.SizeOf<Rewrite>()) != 0)
                throw new InvalidOperationException("Invalid shader propagation tables");
        }

        private static int OutputFacts(INode node)
        {
            int shape = node.DestsCount == 0 ? External : 0;
            for (int i = 0; i < node.DestsCount; i++)
            {
                Operand dest = node.GetDest(i);
                if (dest == null) continue;
                if (dest.Type != OperandType.LocalVariable) shape |= External;
                if (dest.UseOps.Count != 0) shape |= Live;
            }
            return shape;
        }

        private static Decision Select(INode node, int shape)
        {
            int code = node is PhiNode ? (int)Instruction.Count : 0;
            if (node is Operation op)
            {
                code = (int)(op.Inst & Instruction.Mask);
                if (code >= (int)Instruction.Count) code = 0;
                if (code != (int)op.Inst) shape |= Qualified;
            }
            return Decisions[code * 8 + shape];
        }

        private static int Inputs(Instruction inst, bool rz = false)
        {
            int code = (int)(inst & Instruction.Mask);
            if (code >= (int)Instruction.Count) return 0;
            ref readonly Decision d = ref Decisions[code * 8];
            int shift = 2 * (int)Math.Min((uint)inst >> 16, 3u);
            return ((rz ? d.RzInputs : d.FloatInputs) >> shift) & 3;
        }

        private static bool Literal(Operand value, int bits) =>
            value.Type == OperandType.Constant && value.Value == bits;

        private static bool Propagate(INode producer, Decision action)
        {
            if ((action.Flags & RequireEqual) != 0 && !Utils.AreAllSourcesTheSameOperand(producer))
                return false;
            Operand dest = producer.Dest;
            if ((action.Flags & Forward) != 0)
            {
                Operand src = producer.GetSource(0);
                foreach (INode use in dest.UseOps.ToArray())
                    for (int j = 0; j < use.SourcesCount; j++)
                        if (use.GetSource(j) == dest) use.SetSource(j, src);
                return true;
            }

            for (int i = action.First; i < action.End; i++)
            {
                ref readonly Rewrite rule = ref Rewrites[i];
                if (rule.Lane != 0)
                {
                    Operand lane = producer.GetSource(1), bound = producer.GetSource(2);
                    if (!Literal(lane, rule.Lane) || !Literal(bound, rule.Bound)) continue;
                }
                Operand a = producer.GetSource(0), b = producer.GetSource(1);
                bool changed = false;
                foreach (INode use in dest.UseOps.ToArray())
                {
                    if (use is not Operation op || op.Inst != rule.User) continue;
                    int facts = (op.GetSource(0) == dest ? 1 : 0) | (op.Index == 1 ? 2 : 0);
                    if (rule.Mask != 0)
                    {
                        if (op.GetSource(1) == a) facts |= 4;
                        if (Literal(op.GetSource(2), rule.Mask)) facts |= 8;
                    }
                    uint pick = (rule.Picks >> (2 * facts)) & 3;
                    if (pick == 0) continue;
                    op.TurnInto(rule.Result, pick == 1 ? a : b);
                    changed = true;
                }
                return changed;
            }
            return false;
        }

        public static bool MatchDdxOrDdy(Operation operation)
        {
            Debug.Assert(operation.Inst == Instruction.ShuffleXor);
            return Propagate(operation, Select(operation, Live));
        }

        private struct Arm
        {
            public int Inst, Arity, LeftKind, LeftValue, LeftInst, LeftStorage;
            public int RightInst, RightStorage, RightArity, VariableKind, Variable, ElementKind, Element;
        }
        private struct Product { public Arm Left, Right; public int Choice; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_fragment_products")]
        private static extern int PlanProducts(ref Product rows, int count, int stride);

        private static Arm Describe(Operand source)
        {
            const Instruction F = Instruction.FP32;
            if (source.AsgOp is not Operation op ||
                op.Inst is not ((F | Instruction.Multiply) or (F | Instruction.Divide))) return default;
            Arm arm = new() { Inst = (int)op.Inst, Arity = op.SourcesCount };
            if (arm.Arity < 2) return arm;
            Operand x = op.GetSource(0);
            arm.LeftKind = (int)x.Type;
            arm.LeftValue = x.Value;
            if (x.AsgOp is Operation a)
            {
                arm.LeftInst = (int)a.Inst;
                arm.LeftStorage = (int)a.StorageKind;
            }
            if (op.GetSource(1).AsgOp is Operation b)
            {
                arm.RightInst = (int)b.Inst;
                arm.RightStorage = (int)b.StorageKind;
                arm.RightArity = b.SourcesCount;
                if (b is { Inst: Instruction.Load, SourcesCount: 2 })
                {
                    Operand v = b.GetSource(0), e = b.GetSource(1);
                    arm.VariableKind = (int)v.Type;
                    arm.Variable = v.Value;
                    arm.ElementKind = (int)e.Type;
                    arm.Element = e.Value;
                }
            }
            return arm;
        }

        private static void EliminateMultiplyByFragmentCoordW(BasicBlock block)
        {
            const Instruction Mul = Instruction.FP32 | Instruction.Multiply;
            List<Operation> roots = null;
            foreach (var node in block.Operations)
            {
                if (node is Operation { Inst: Mul } op &&
                    (op.GetSource(0).AsgOp is Operation { Inst: Mul } || op.GetSource(1).AsgOp is Operation { Inst: Mul }))
                    (roots ??= []).Add(op);
            }
            if (roots == null) return;
            Span<Product> rows = roots.Count <= 24 ? stackalloc Product[roots.Count] : new Product[roots.Count];
            for (int i = 0; i < roots.Count; i++)
                rows[i] = new Product { Left = Describe(roots[i].GetSource(0)), Right = Describe(roots[i].GetSource(1)) };
            if (PlanProducts(ref rows[0], rows.Length, Unsafe.SizeOf<Product>()) != 0)
                throw new InvalidOperationException("Invalid fragment product batch");
            for (int i = 0; i < roots.Count; i++)
            {
                int choice = rows[i].Choice;
                if (choice < 0) throw new IndexOutOfRangeException();
                if (choice != 0) roots[i].TurnIntoCopy(roots[i].GetSource(choice - 1).AsgOp.GetSource(0));
            }
        }

"#;

const RZ_INPUTS: &str = r#"                    if (op.Inst == Instruction.Load && op.StorageKind == StorageKind.Input)
                        d = op.SourcesCount == 2
                            ? new RzDef { Inst = -2, A = Id(op.GetSource(0)), B = Id(op.GetSource(1)) }
                            : new RzDef { Inst = -3 };
                    else if (op.Inst != Instruction.Copy || v.Type == OperandType.LocalVariable)
                    {
                        int count = Inputs(op.Inst, rz: true);
                        if (count > 0)
                            d = new RzDef { Inst = (int)op.Inst, A = Id(op.GetSource(0)),
                                B = count == 2 ? Id(op.GetSource(1)) : 0 };
                    }
"#;

const REMOVE: &str = r#"        public static void RemoveNode(BasicBlock block, LinkedListNode<INode> llNode)
        {
            block.Operations.Remove(llNode);
            Queue<INode> pending = null;
            INode node = llNode.Value;
            do
            {
                for (int i = 0; i < node.SourcesCount; i++)
                {
                    Operand src = node.GetSource(i);
                    if (src.Type != OperandType.LocalVariable || !src.UseOps.Remove(node) || src.UseOps.Count != 0)
                        continue;
                    INode producer = src.AsgOp;
                    Debug.Assert(producer != null);
                    if ((Select(producer, OutputFacts(producer)).Flags & Follow) != 0)
                        (pending ??= new()).Enqueue(producer);
                }
            }
            while (pending != null && pending.TryDequeue(out node));
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let root = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, digest) in [
        (
            "Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
        (
            "StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
    ] {
        crate::pinned(&root.join("IntermediateRepresentation").join(name), digest)?;
    }
    let path = root.join("Translation/Optimizations/Optimizer.cs");
    let mut source = crate::pinned(
        &path,
        "bd377d19a7f9e75dfd530a35ae8416543107d4df53baf3d09ab59cf9d964aef5",
    )?;
    let end = source
        .find("        public static void RemoveNode(")
        .context("Missing optimizer removal")?;
    source.replace_range(end.., REMOVE);
    for (start, end, bridge) in [
        (
            "                    int inputs = op.Inst switch",
            "                    if (inputs >= 1",
            "                    int inputs = Inputs(op.Inst);\n",
        ),
        (
            "                    const Instruction F = Instruction.FP32;\n                    switch (op.Inst)",
            "                }\n                defs.Add(d);",
            RZ_INPUTS,
        ),
        (
            "                        bool isUnused = IsUnused(",
            "                    if (branches.RunPass(",
            SWEEP,
        ),
        (
            "        private static void PropagateCopy(",
            "        private struct RzDef",
            PROPAGATION,
        ),
    ] {
        let begin = source.find(start).context("Missing optimizer pass")?;
        let span = source[begin..]
            .find(end)
            .context("Missing optimizer pass end")?;
        source.replace_range(begin..begin + span, bridge);
    }
    source.insert_str(0, "using System.Runtime.CompilerServices;\n");
    fs::write(path, source)?;
    Ok(())
}
