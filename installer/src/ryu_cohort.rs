// SPDX-License-Identifier: MIT
//! Marshal Ryujinx's IR and structured AST for the Rust loop exit cohort pass.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.StructuredIr
{
    static class LoopExitCohort
    {
        // The two passes share a three-word record. No managed reference crosses the ABI.
        // Block kinds 0 through 5 retain the pinned AstBlockType values.
        const int Assignment = 6, Constant = 7, Boolean = 8, Op = 9, SubgroupCall = 10, Other = 11, Definition = 12;
        readonly record struct Row(int Owner, int Kind, int Value = 0);
        readonly record struct Edit(int Target, int Label, int BreakIf, int RemoveBreak);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_subgroup_functions")]
        static extern int Analyze(ref Row rows, int count, ref byte flags, int functions);

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_loop_exit_cohort")]
        static extern int Plan(ref Row rows, int count, ref Edit edits, int capacity);

        public static bool[] SubgroupFunctions(IReadOnlyList<Function> functions)
        {
            bool[] result = new bool[functions.Count];
            List<Row> rows = [];
            // Each function needs one entry per distinct opcode plus its call edges.
            Span<byte> seen = stackalloc byte[(int)Instruction.Count];
            for (int i = 0; i < functions.Count; i++)
            {
                seen.Clear();
                foreach (var block in functions[i].Blocks)
                foreach (var node in block.Operations)
                {
                    if (node is not Operation op) continue;
                    int inst = (int)(op.Inst & Instruction.Mask);
                    if (inst == (int)Instruction.Call)
                    {
                        if (op.GetSource(0) is { Type: OperandType.Constant } callee)
                            rows.Add(new(i, inst, callee.Value));
                    }
                    else if ((uint)inst < seen.Length && seen[inst] == 0)
                    {
                        seen[inst] = 1;
                        rows.Add(new(i, inst));
                    }
                }
            }
            if (rows.Count != 0 && Analyze(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(rows)),
                rows.Count, ref MemoryMarshal.GetReference(MemoryMarshal.AsBytes(result.AsSpan())), result.Length) != 0)
                throw new InvalidOperationException("Invalid shader subgroup call graph");
            return result;
        }

        static int CountLoops(AstBlock block, ref int statements)
        {
            int count = 0;
            statements += block.Count;
            for (var node = block.First; node != null; node = AstHelper.Next(node))
                if (node is AstBlock child)
                    count += (child.Type == AstBlockType.DoWhile ? 1 : 0) + CountLoops(child, ref statements);
            return count;
        }

        public static void Apply(AstBlock mainBlock, Func<int, bool> calleeHasSubgroupOps)
        {
            int statements = 0;
            int capacity = CountLoops(mainBlock, ref statements);
            if (capacity == 0) return;

            List<Row> rows = new(statements);
            List<IAstNode> nodes = new(statements);
            Dictionary<AstOperand, int> locals = [];
            Dictionary<AstOperation, List<int>> outputs = [];
            // Preorder. The first child of a block always represents its condition.
            void Visit(int parent, IAstNode node)
            {
                int id = nodes.Count;
                nodes.Add(node);
                switch (node)
                {
                    case AstBlock block:
                        rows.Add(new(parent, (int)block.Type));
                        Visit(id, block.Condition);
                        foreach (var child in block) Visit(id, child);
                        break;
                    case AstAssignment assign:
                        rows.Add(new(parent, Assignment));
                        Visit(id, assign.Destination);
                        Visit(id, assign.Source);
                        break;
                    case AstOperand { Type: OperandType.Constant } constant:
                        rows.Add(new(parent, Constant, constant.Value));
                        break;
                    case AstOperand { Type: OperandType.LocalVariable, VarType: AggregateType.Bool } local:
                        if (locals.TryAdd(local, id))
                            foreach (var def in local.Defs)
                                if (def is AstOperation output)
                                {
                                    if (!outputs.TryGetValue(output, out var ids)) outputs.Add(output, ids = []);
                                    ids.Add(id);
                                }
                        rows.Add(new(parent, Boolean, locals[local]));
                        break;
                    case AstOperation op:
                        bool subgroupCall = (op.Inst & Instruction.Mask) == Instruction.Call && op.SourcesCount != 0 &&
                            op.GetSource(0) is AstOperand { Type: OperandType.Constant } callee && calleeHasSubgroupOps(callee.Value);
                        rows.Add(new(parent, subgroupCall ? SubgroupCall : Op, (int)op.Inst));
                        for (int i = 0; i < op.SourcesCount; i++) Visit(id, op.GetSource(i));
                        break;
                    default:
                        rows.Add(new(parent, Other));
                        break;
                }
            }

            Visit(-1, mainBlock);
            // Defs is authoritative for out arguments, including shared operations.
            if (outputs.Count != 0)
                for (int i = 0; i < nodes.Count; i++)
                    if (nodes[i] is AstOperation op && outputs.TryGetValue(op, out var ids))
                        foreach (int id in ids) rows.Add(new(i, Definition, id));

            Edit[] edits = new Edit[capacity];
            int count = Plan(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(rows)), rows.Count,
                             ref MemoryMarshal.GetArrayDataReference(edits), capacity);
            if ((uint)count > capacity) throw new InvalidOperationException("Invalid shader loop exit plan");
            foreach (var edit in edits.AsSpan(0, count))
            {
                var target = (AstBlock)nodes[edit.Target];
                var label = nodes[edit.Label];
                var branch = (AstBlock)nodes[edit.BreakIf];
                var exit = branch.First;
                for (var child = target.First; child != null;)
                {
                    var next = AstHelper.Next(child);
                    if (child != label)
                    {
                        target.Remove(child);
                        branch.AddBefore(exit, child);
                    }
                    child = next;
                }
                if (edit.RemoveBreak != 0) branch.Remove(exit);
                var parent = target.Parent;
                target.Remove(label);
                parent.AddBefore(target, label);
                parent.Remove(target);
                target.Condition = null;
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, hash) in [
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/IrConsts.cs",
            "57dbca01e0d4e81d23d3ce398ff90c79fb1548afad5c23a5c4cac55f4d56517e",
        ),
        (
            "StructuredIr/AstBlockType.cs",
            "52bcd07c80afe49fdc9e4ab08ae09fe66f9bbd982647c74daad8675f7fdc8ffc",
        ),
        (
            "StructuredIr/LoopExitCohort.cs",
            "80eb0d4cc32f59e4beeeb3ac79ffbac55e4f4cc14e5f5f505c6610ad29142ee7",
        ),
    ] {
        crate::pinned(&shader.join(name), hash)?;
    }
    fs::write(shader.join("StructuredIr/LoopExitCohort.cs"), BRIDGE)?;
    Ok(())
}
