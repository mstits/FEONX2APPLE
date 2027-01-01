// SPDX-License-Identifier: MIT
//! Snapshot the conditional selects and their SSA dependencies for one
//! function per call. The managed IR owns the assignment and use links.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        private struct FloatBlock { public int Parent, End; }
        private struct FloatDef { public int Kind, Value, Inst, Arity, A, B, C; }
        private struct FloatUse { public int Dest, User; }
        private struct FloatEdit { public int Target, Slot, Source; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_float_opts")]
        private static extern int PlanFloatOpts(ref FloatDef defs, int length, ref FloatBlock blocks, int count,
            ref FloatUse uses, int edges, ref FloatEdit output, int capacity);

        private static bool OptimizeFloatPatterns(BasicBlock[] blocks)
        {
            const Instruction F = Instruction.FP32;
            List<(Operand Value, Operation Op)> rows = null;
            Span<FloatBlock> graph = blocks.Length <= 128
                ? stackalloc FloatBlock[blocks.Length] : new FloatBlock[blocks.Length];
            for (int i = 0; i < blocks.Length; i++)
            {
                foreach (INode node in blocks[i].Operations)
                {
                    // Neither rewrite changes a predicate's opcode.
                    if (node is Operation { Inst: Instruction.ConditionalSelect, Dest: not null } sel &&
                        sel.GetSource(0).AsgOp is Operation cond &&
                        (cond.Inst == Instruction.CompareEqual || cond.Inst == (F | Instruction.CompareLess)))
                    {
                        rows ??= [default]; // row zero represents an absent producer
                        rows.Add((sel.Dest, sel));
                    }
                }
                graph[i].End = rows == null ? 0 : rows.Count - 1;
            }
            if (rows == null) return false;

            int roots = rows.Count - 1;
            // A flush usually brings a distinct compare, absolute and two literals.
            int estimate = checked(5 * roots + 1);
            rows.EnsureCapacity(estimate);
            Dictionary<Operand, int> ids = new(estimate);
            for (int i = 1; i <= roots; i++) ids.Add(rows[i].Value, i);
            int Id(Operand v)
            {
                if (v == null) return 0;
                ref int id = ref CollectionsMarshal.GetValueRefOrAddDefault(ids, v, out bool found);
                if (!found)
                {
                    id = rows.Count;
                    rows.Add((v, v.AsgOp as Operation));
                }
                return id;
            }

            Dictionary<BasicBlock, int> indices = null;
            for (int i = 0; i < blocks.Length; i++)
            {
                BasicBlock parent = blocks[i].ImmediateDominator;
                int p = parent?.Index ?? -1;
                if (parent != null && ((uint)p >= blocks.Length || blocks[p] != parent))
                {
                    if (indices == null)
                    {
                        indices = new(blocks.Length);
                        for (int j = 0; j < blocks.Length; j++) indices[blocks[j]] = j;
                    }
                    if (!indices.TryGetValue(parent, out p)) p = i;
                }
                graph[i].Parent = p;
            }

            // Keep the order of the managed use set. Unrelated consumers
            // (including phis) only need a sentinel to block elision.
            List<FloatUse> uses = new(roots);
            for (int i = 1; i <= roots; i++)
            {
                foreach (INode use in rows[i].Value.UseOps)
                {
                    int user = 0;
                    if (use is Operation op)
                    {
                        if (op.Inst.IsComparison())
                        {
                            if (op.Dest?.AsgOp == op) user = Id(op.Dest);
                            else
                            {
                                user = rows.Count;
                                rows.Add((null, op));
                            }
                        }
                        else if (op.Dest != null) ids.TryGetValue(op.Dest, out user);
                    }
                    uses.Add(new FloatUse { Dest = i, User = user });
                }
            }

            // Iteratively intern only producers read by the proofs. Id may
            // extend rows, and preserves operand identity across blocks.
            List<FloatDef> defs = new(Math.Max(rows.Count, estimate)) { default };
            for (int i = 1; i < rows.Count; i++)
            {
                var (v, op) = rows[i];
                FloatDef d = default;
                if (v != null) { d.Kind = (int)v.Type; d.Value = v.Value; }
                if (op != null)
                {
                    d.Inst = (int)op.Inst;
                    d.Arity = op.SourcesCount;
                    int inputs = op.Inst switch
                    {
                        Instruction.ConditionalSelect or (F | Instruction.Clamp) => 3,
                        Instruction.BitwiseAnd or Instruction.BitwiseOr or Instruction.ShiftLeft or
                        (F | Instruction.Minimum) or (F | Instruction.Maximum) or
                        (F | Instruction.Add) or (F | Instruction.Multiply) => 2,
                        Instruction.Copy or (F | Instruction.Absolute) or (F | Instruction.Negate) or
                        (F | Instruction.SquareRoot) or (Instruction.FP64 | Instruction.Absolute) or
                        (Instruction.FP64 | Instruction.Negate) => 1,
                        _ => op.Inst.IsComparison() ? 2 : 0,
                    };
                    if (inputs >= 1 && d.Arity >= 1) d.A = Id(op.GetSource(0));
                    if (inputs >= 2 && d.Arity >= 2) d.B = Id(op.GetSource(1));
                    if (inputs >= 3 && d.Arity >= 3) d.C = Id(op.GetSource(2));
                }
                defs.Add(d);
            }

            int capacity = checked(roots + uses.Count);
            Span<FloatEdit> edits = capacity <= 128 ? stackalloc FloatEdit[capacity] : new FloatEdit[capacity];
            int size;
            while (true)
            {
                size = PlanFloatOpts(ref CollectionsMarshal.AsSpan(defs)[0], defs.Count,
                    ref graph[0], graph.Length, ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(uses)),
                    uses.Count, ref edits[0], edits.Length);
                if (size < 0) throw new InvalidOperationException("Invalid float optimization graph");
                if (size <= edits.Length) break;
                edits = new FloatEdit[size];
            }

            foreach (ref readonly FloatEdit e in edits[..size])
            {
                if (e.Slot == -2) throw new IndexOutOfRangeException();
                Operation op = rows[e.Target].Op;
                Operand value = rows[e.Source].Value;
                if (e.Slot < 0) op.TurnIntoCopy(value);
                else op.SetSource(e.Slot, value);
            }
            return size != 0;
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/Operand.cs",
            "b9a82b4d57695b7e19d85dc4a119878ceabe7e997e4d54848ad90024bf914507",
        ),
        (
            "IntermediateRepresentation/OperandType.cs",
            "ad0650f23e2d2abff90fcfbd7e55e301643f7ffea8e075c76c5a8278d5aaf25f",
        ),
        (
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    // After ryu_float_patterns, which already imports Runtime.InteropServices.
    let path = shader.join("Translation/Optimizations/Optimizer.cs");
    let mut source = crate::pinned(
        &path,
        "646c193166d8744da77224437833c97579e12fcfd82a4f509bc50cb8809f4e9e",
    )?;
    let start = source
        .find("        private static bool IsFP32Comparison(")
        .context("Missing float comparison predicate")?;
    let end = source
        .find("        private static void PropagateCopy(")
        .context("Missing copy propagation")?;
    ensure!(start < end, "Unexpected optimizer layout");
    source.replace_range(start..end, BRIDGE);
    fs::write(path, source)?;
    Ok(())
}
