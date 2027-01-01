// SPDX-License-Identifier: MIT
//! Marshal the pinned TensorPass HMMA blocks to the Rust slot and row planner.
//! Copyright (c) Ryujinx Team and Contributors and 2026 nxnative contributors.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const ABI: &str = r#"        [StructLayout(LayoutKind.Sequential)]
        private struct Row
        {
            public int First, End, D0, D1, Uses0, Uses1, Lanes, M0, M1, M2, M3, Flags, Stride;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_tensor")]
        private static extern int Plan(ref Row rows, int count, ref int words, int length);

        private static void TraceRow(BasicBlock block, Operation op, int i, Row row,
                                     Dictionary<Operation, int> epochAt, Uniformity uniformity)
        {
            if (row.Lanes == -2)
            {
                if ((row.Flags & FlagAReuse) != 0) return;
                Operation[] loads = LoadsOfA(op);
                Console.Error.WriteLine($"[tensor] block {block.Index} HMMA {i}: A {(loads == null ? "not the matrices of one LDSM: " + DescribeA(op) : Array.TrueForAll(loads, epochAt.ContainsKey) ? "read before a shared memory write" : "read by an LDSM in another block")}");
            }
            else if ((row.Flags & FlagADirect) == 0)
            {
                Operand rows = op.GetSource(3).AsgOp.GetSource(2);
                if ((row.Flags & FlagAGather) != 0)
                    Console.Error.WriteLine($"[tensor] block {block.Index} HMMA {i}: A gathered, its LDSM rows are not U + f(lane) with f strided: " + uniformity.Describe(rows, 0));
                else
                    Console.Error.WriteLine($"[tensor] block {block.Index} HMMA {i}: A's LDSM rows are not U + f(lane) with f strided, and A is not its four matrices: " + uniformity.Describe(rows, 0));
            }
        }

"#;

const PLAN: &str = r#"                // Intern references by identity and constants by value, reserving 0 for Const(0).
                // IDs 1..n identify the producing HMMA for each local D0.
                Dictionary<INode, int> index = new(mmas.Count);
                Dictionary<Operand, int> ids = new(mmas.Count);
                for (int i = 0; i < mmas.Count; i++)
                {
                    Operation op = mmas[i];
                    index[op] = i;
                    Operand d = op.GetDest(0);
                    if (d.Type == OperandType.LocalVariable && d.AsgOp == op) ids[d] = i + 1;
                }
                Dictionary<int, int> literals = [];
                int Id(Operand x)
                {
                    if (x.Type == OperandType.Constant)
                    {
                        if (x.Value == 0) return 0;
                        if (!literals.TryGetValue(x.Value, out int literal))
                            literals.Add(x.Value, literal = -1 - literals.Count);
                        return literal;
                    }
                    if (!ids.TryGetValue(x, out int id)) ids.Add(x, id = checked(mmas.Count + ids.Count + 1));
                    return id;
                }

                Row[] rows = new Row[mmas.Count];
                List<int> words = new(checked(mmas.Count * 14));
                for (int i = 0; i < mmas.Count; i++)
                {
                    Operation op = mmas[i];
                    ref Row row = ref rows[i];
                    Operand d0 = op.GetDest(0), d1 = op.GetDest(1);
                    row.D0 = Id(d0);
                    row.D1 = Id(d1);
                    row.Uses0 = d0.UseOps.Count;
                    row.Uses1 = d1.UseOps.Count;
                    row.First = words.Count;
                    for (int s = 0; s < op.SourcesCount; s++) words.Add(Id(op.GetSource(s)));
                    row.End = words.Count;
                    foreach (INode use in d0.UseOps) words.Add(index.GetValueOrDefault(use, -1));
                    foreach (INode use in d1.UseOps) words.Add(index.GetValueOrDefault(use, -1));

                    if (MovedFrom(op.GetSource(7)) != null && MovedFrom(op.GetSource(8)) != null)
                        row.Flags = FlagBMovm;

                    row.Lanes = -2;
                    Operation[] loads = LoadsOfA(op);
                    if (loads == null || !Array.TrueForAll(loads, l => epochAt.TryGetValue(l, out int e) && e == epochAt[op]))
                        continue;

                    uniformity ??= new Uniformity(context, Trace);
                    int[] lanes = uniformity.RowLanes(loads[0].GetSource(2));
                    row.Lanes = lanes == null ? -1 : words.Count;
                    if (lanes != null) words.AddRange(lanes);
                    if (loads[0].GetSource(1).Value == 1) row.Flags |= FlagATrans;
                    row.M0 = loads[0].GetSource(3).Value;
                    row.M1 = loads[1].GetSource(3).Value;
                    row.M2 = loads[2].GetSource(3).Value;
                    row.M3 = loads[3].GetSource(3).Value;
                }

                if (Plan(ref rows[0], rows.Length, ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(words)), words.Count) != 0)
                    throw new InvalidOperationException("Invalid shader tensor block");

                for (int i = 0; i < mmas.Count; i++)
                {
                    Operation op = mmas[i];
                    ref Row r = ref rows[i];
                    if (Trace) TraceRow(block, op, i, r, epochAt, uniformity);
                    Operand addr = (r.Flags & (FlagADirect | FlagAGather)) != 0 ? op.GetSource(3).AsgOp.GetSource(2) : Const(0);
                    bool moved = (r.Flags & FlagBMovm) != 0;
                    op.AppendSources([Const(r.Flags), addr, Const(r.M0), Const(r.M1), Const(r.M2), Const(r.M3),
                                      Const(r.Stride), moved ? MovedFrom(op.GetSource(7)) : Const(0),
                                      moved ? MovedFrom(op.GetSource(8)) : Const(0)]);
                }
            }
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join(
        "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/Transforms/TensorPass.cs",
    );
    let mut source = crate::pinned(
        &path,
        "b73c558d7fcda82ac19ed0731d9bed8eb5d6e9c28a72fba1c49dc373024c0f73",
    )?;
    source.insert_str(0, "using System.Runtime.InteropServices;\n");
    let at = source
        .find("        // Before any other transform:")
        .context("Missing tensor preparation")?;
    source.insert_str(at, ABI);
    for (start, end, replacement) in [
        (
            "                // Chains: a call whose C",
            "        public static LinkedListNode<INode> RunPass",
            PLAN,
        ),
        (
            "        private static bool IsZero(",
            "        // The register a MatrixMove",
            "",
        ),
        (
            "        // A's four registers are four different",
            "        // The MatrixLoads of A's",
            "",
        ),
        (
            "            // Lane L's row of an LDSM",
            "            // An operand as text",
            "            public int[] RowLanes(Operand x) => Form(x, 0)?.Lanes;\n\n",
        ),
    ] {
        let from = source
            .find(start)
            .context("Missing tensor planning start")?;
        let to = source.find(end).context("Missing tensor planning end")?;
        ensure!(from < to, "Unexpected tensor planning layout");
        source.replace_range(from..to, replacement);
    }
    fs::write(path, source)?;
    Ok(())
}
