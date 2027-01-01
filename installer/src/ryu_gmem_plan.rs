// SPDX-License-Identifier: MIT
//! Plan whole-function raw memory groups and loop placement after ryu_gmem.
//! Based on nxnative and Ryujinx Team and Contributors (MIT).
use anyhow::{Context, Result};
use std::{fs, path::Path};

const GROUPS: &str = r#"            // Serialize buckets in insertion order. The sign distinguishes
            // bindless handles. Members keep their block and instruction order.
            List<int> input = GmemTree(blocks);
            input.EnsureCapacity(checked(input.Count + candidates.Count * 9));
            List<RawBaseKey> keys = [];
            candidates.Clear();
            foreach ((RawBaseKey key, List<RawLoadCandidate> list) in byKey)
            {
                if (list.Count < 2) continue;
                keys.Add(key);
                int bucket = key.IsBindlessHandle ? -keys.Count : keys.Count;
                foreach (RawLoadCandidate item in list)
                {
                    ExtractCandidateBase(key, item, out Operand lo, out Operand hi, out Operand dyn, out _);
                    candidates.Add(item);
                    input.Add(bucket);
                    input.Add(item.BlockIndex);
                    input.Add(item.Offset);
                    input.Add(item.AccessBytes);
                    input.Add(DefinitionBlock(lo, defBlock));
                    input.Add(DefinitionBlock(hi, defBlock));
                    input.Add(DefinitionBlock(dyn, defBlock));
                    input.Add(DefinitionBlock(key.BaseLo, defBlock));
                    input.Add(DefinitionBlock(key.BaseHi, defBlock));
                }
            }
            if (candidates.Count > 0)
            {
                int[] plan = new int[checked(8 * candidates.Count)];
                int length = GmemPlan(0, input, plan);
                RawCoalesceGroup group = null;
                for (int i = 0; i < length; i += 8)
                {
                    RawLoadCandidate item = candidates[plan[i]];
                    if (plan[i] == plan[i+1])
                    {
                        int bucket = input[1 + blocks.Length + plan[i] * 9];
                        RawBaseKey key = keys[Math.Abs(bucket) - 1];
                        ExtractCandidateBase(key, item, out Operand lo, out Operand hi, out Operand dyn, out int mask);
                        bool reconstruct = plan[i+3] != 0;
                        group = new(reconstruct ? key.BaseLo : lo, reconstruct ? key.BaseHi : hi,
                            dyn, mask, plan[i+4], plan[i+5], plan[i+6], item.Op, item.Block,
                            plan[i+2] < 0 ? null : blocks[plan[i+2]], reconstruct) { MemberCount = plan[i+7] };
                    }
                    gtsContext.RawCoalesced[item.Op] = new(group, item.Offset);
                }
            }

"#;

const LOOPS: &str = r#"        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem_plan")]
        private static extern int PlanRawMemory(int mode, ref int input, int length, ref int output, int capacity);

        private static int GmemPlan(int mode, List<int> data, int[] result)
        {
            Span<int> words = System.Runtime.InteropServices.CollectionsMarshal.AsSpan(data);
            int length = PlanRawMemory(mode, ref words[0], words.Length, ref result[0], result.Length);
            if (length < 0 || length > result.Length || (mode == 0 && length % 8 != 0))
                throw new InvalidOperationException("Invalid raw shader memory plan");
            return length;
        }

        private static List<int> GmemTree(BasicBlock[] blocks)
        {
            List<int> result = new(blocks.Length + 1) { blocks.Length };
            foreach (BasicBlock block in blocks) result.Add(block.ImmediateDominator?.Index ?? -1);
            return result;
        }

        private static int DefinitionBlock(Operand value, Dictionary<Operand, BasicBlock> definitions)
        {
            if (value?.Type != OperandType.LocalVariable) return -1;
            return definitions != null && definitions.TryGetValue(value, out BasicBlock block) ? block.Index : -2;
        }

        private static void OptimizeLoopRawHoisting(GtsContext gtsContext, BasicBlock[] blocks,
            Dictionary<Operand, BasicBlock> defBlock, bool hasDom)
        {
            gtsContext.UnifiedHdrBlock = gtsContext.EntryBlock;
            if (!hasDom || blocks.Length == 0) return;

            List<int> data = GmemTree(blocks);
            data.EnsureCapacity(checked(1 + 6 * blocks.Length));
            List<int> rows = [];
            Dictionary<Operand,int> ids = [];
            List<Operand> values = [];
            List<Operation> ops = [];
            HashSet<RawCoalesceGroup> unique = [];
            foreach (RawCoalesceMember member in gtsContext.RawCoalesced.Values) unique.Add(member.Group);
            List<RawCoalesceGroup> groups = [.. unique];

            int Id(Operand value)
            {
                if (!ids.TryGetValue(value, out int index))
                {
                    ids.Add(value, index = values.Count);
                    values.Add(value);
                }
                return index;
            }
            void Add(int target, BasicBlock block, int count, Operand lo, Operand hi, Operand dyn, int flags)
            {
                rows.Add(target);
                rows.Add(block.Index);
                rows.Add(count);
                rows.Add(Id(lo));
                rows.Add(Id(hi));
                rows.Add(DefinitionBlock(dyn, defBlock));
                rows.Add(flags);
            }

            for (int i = 0; i < groups.Count; i++)
            {
                RawCoalesceGroup g = groups[i];
                Add(i, g.HoistBlock ?? g.AnchorBlock, g.MemberCount, g.BaseLo, g.BaseHi, g.DynOff,
                    (g.DynOff != null ? 1 : 0) | (g.ReconstructBindlessBase ? 2 : 0));
            }

            // Only functions with a backward edge can have a natural loop.
            // Avoid inspecting extra address expressions just to place the header.
            bool mayLoop = false;
            if (defBlock != null && blocks.Length > 1)
            {
                foreach (BasicBlock block in blocks)
                {
                    foreach (BasicBlock pred in block.Predecessors)
                        if (pred.Index >= block.Index) { mayLoop = true; break; }
                    if (mayLoop) break;
                }
            }
            bool hasSite = false;
            foreach (BasicBlock block in blocks)
            {
                int count = 0;
                bool site = false;
                HashSet<int> heads = null;
                foreach (INode node in block.Operations)
                {
                    if (!mayLoop && site) break;
                    if (node is not Operation op || !IsGlobalMemory(op.StorageKind)) continue;
                    count++;
                    if (gtsContext.RawCoalesced.ContainsKey(op))
                    {
                        site = true;
                        continue;
                    }
                    bool follower = false;
                    if (op.Inst is Instruction.Load or Instruction.Store && op.StorageKind == StorageKind.GlobalMemory && op.GlobalVectorCount > 1)
                    {
                        if (op.GlobalVectorWord == 0) (heads ??= []).Add(op.GlobalVectorGroup);
                        else follower = heads?.Contains(op.GlobalVectorGroup) == true;
                    }
                    if (FindUniqueBaseAddressCb(gtsContext, block, op.GetSource(0), needsOffset: false, op.GetSource(1)).Found)
                        continue;
                    site = true;
                    if (follower || !mayLoop) continue;
                    Operand lo = PeelCopy(op.GetSource(0));
                    Operand hi = PeelZeroCarry(op.GetSource(1), lo);
                    if (TryExtractAddConst(lo, out Operand peeled, out int k) &&
                        TryMatchHiCarry(hi, lo, peeled, Const(k), out Operand high))
                    {
                        lo = peeled;
                        hi = high;
                    }
                    if (lo.Type != OperandType.LocalVariable) continue;
                    int target = groups.Count + ops.Count;
                    ops.Add(op);
                    Add(target, block, 0, lo, hi, null, 1);
                    if (lo.AsgOp is Operation { Inst: Instruction.Add } sum)
                    {
                        Operand a = PeelCopy(sum.GetSource(0));
                        Operand b = PeelCopy(sum.GetSource(1));
                        if (TryMatchHiCarry(hi, lo, a, b, out Operand baseHi))
                        {
                            Add(target, block, 0, a, baseHi, null, 1);
                            Add(target, block, 0, b, baseHi, null, 1);
                        }
                    }
                }
                hasSite |= site;
                data.Add(count);
                data.Add(site ? 1 : 0);
                data.Add(block.Predecessors.Count);
                foreach (BasicBlock pred in block.Predecessors) data.Add(pred.Index);
            }
            if (!hasSite) return;
            data.Add(values.Count);
            foreach (Operand value in values) data.Add(DefinitionBlock(value, defBlock));
            int targets = checked(groups.Count + ops.Count);
            data.Add(targets);
            data.AddRange(rows);
            int[] result = new int[checked(1 + 5 * targets)];
            if (GmemPlan(1, data, result) != result.Length)
                throw new InvalidOperationException("Incomplete raw memory hoist plan");

            if (result[0] >= 0) gtsContext.UnifiedHdrBlock = blocks[result[0]];
            Dictionary<int, LoopInvBase> bases = [];
            for (int i = 0; i < targets; i++)
            {
                int p = 1 + i * 5;
                RawCoalesceGroup group = i < groups.Count ? groups[i] : null;
                if (result[p] >= 0) group.HoistBlock = blocks[result[p]];
                int index = result[p+1];
                if (index < 0) continue;
                if (!bases.TryGetValue(index, out LoopInvBase inv))
                {
                    inv = new(values[result[p+3]], values[result[p+4]], blocks[result[p+2]],
                        group?.ReconstructBindlessBase == true);
                    bases.Add(index, inv);
                }
                if (group != null) group.InvBase = inv;
                else gtsContext.RawInvBaseByOp[ops[i - groups.Count]] = inv;
            }
        }

"#;

fn replace(text: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let from = text
        .find(start)
        .with_context(|| format!("Missing raw memory start {start}"))?;
    let len = text[from..]
        .find(end)
        .with_context(|| format!("Missing raw memory end {end}"))?;
    text.replace_range(from..from + len, body);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir =
        tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/Optimizations");
    let path = dir.join("GlobalToStorage.cs");
    let helper = dir.join("GlobalToStorage.UnifiedGmem.cs");
    let mut main = crate::pinned(
        &path,
        "ca7722e18b59b0c72a66a53c65cb9091dcc246a00b3cf5b2601b2d827b276b48",
    )?;
    let mut unified = crate::pinned(
        &helper,
        "56360010c36acbf4f76186848bb31f64fd42e0efa991f6ce25cd88e85957a343",
    )?;
    replace(
        &mut main,
        "            ComputeUnifiedHdrBlock(gtsContext, blocks);",
        "\n\n            foreach (BasicBlock block in blocks)",
        r#"            else
            {
                // Task and mesh stages still need header placement without raw coalescing.
                OptimizeLoopRawHoisting(gtsContext, blocks, null, blocks.Length > 0 && blocks[0].ImmediateDominator != null);
            }"#,
    )?;
    replace(
        &mut main,
        "        private static bool Dominates(",
        "        private static void ExtractCandidateBase(",
        "",
    )?;
    replace(
        &mut main,
        "        private static bool TryResolveHoistBase(",
        "        private static int RawAccessBytes(",
        "",
    )?;
    replace(
        &mut main,
        "            foreach ((RawBaseKey key, List<RawLoadCandidate> list) in byKey)",
        "            OptimizeLoopRawHoisting(gtsContext, blocks, defBlock, hasDom);",
        GROUPS,
    )?;
    replace(
        &mut unified,
        "        // Detect natural loops",
        "        // Pre-resolve a loop-invariant base address",
        LOOPS,
    )?;
    fs::write(path, main)?;
    fs::write(helper, unified)?;
    Ok(())
}
