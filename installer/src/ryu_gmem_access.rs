// SPDX-License-Identifier: MIT
//! Install after ryu_gmem_plan. Adapted from nxnative and Ryujinx Team
//! and Contributors (MIT). Preserve the managed IR objects and bindings.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const ACCESS: &str = r#"        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem_access")]
        private static extern int PlanGlobalAccess(ref int input, int length, ref int output, int capacity);

        private static void BuildRawCoalesceGroups(GtsContext gtsContext, BasicBlock[] blocks, bool enabled = true)
        {
            gtsContext.UnifiedHdrBlock = gtsContext.EntryBlock;
            if (blocks.Length == 0) return;
            Dictionary<Operand, int> ids = [];
            List<Operand> values = [null];
            List<Operation> ops = [];
            List<int> accesses = [];
            int Id(Operand value)
            {
                if (value == null) return 0;
                if (!ids.TryGetValue(value, out int id))
                {
                    ids.Add(value, id = values.Count);
                    values.Add(value);
                }
                return id;
            }

            foreach (BasicBlock block in blocks)
            {
                foreach (INode node in block.Operations)
                {
                    if (node is not Operation op || !IsGlobalMemory(op.StorageKind)) continue;
                    Operand lo = op.GetSource(0), hi = op.GetSource(1);
                    bool load = op.Inst == Instruction.Load;
                    bool vector = op.Inst is Instruction.Load or Instruction.Store &&
                        op.StorageKind == StorageKind.GlobalMemory && op.GlobalVectorCount > 1;
                    bool raw = gtsContext.RawOnly ||
                        !FindUniqueBaseAddressCb(gtsContext, block, lo, needsOffset: false, hi).Found;
                    bool pure = enabled && load && (gtsContext.RawOnly || IsPureRawLoad(gtsContext, block, op));
                    accesses.Add(block.Index);
                    accesses.Add((pure ? 1 : 0) | (raw ? 2 : 0) | (vector ? 4 : 0) | (load ? 8 : 0));
                    accesses.Add(Id(lo));
                    accesses.Add(Id(hi));
                    accesses.Add(RawAccessBytes(op.StorageKind, vector && op.GlobalVectorWord == 0 ? op.GlobalVectorCount : 1));
                    accesses.Add(op.GlobalVectorGroup);
                    accesses.Add(op.GlobalVectorWord);
                    ops.Add(op);
                }
            }
            if (ops.Count == 0) return;

            List<int> input = new() { blocks.Length };
            foreach (BasicBlock block in blocks) input.Add(block.ImmediateDominator?.Index ?? -1);
            foreach (BasicBlock block in blocks)
            {
                input.Add(block.Predecessors.Count);
                foreach (BasicBlock pred in block.Predecessors) input.Add(pred.Index);
            }
            input.Add(gtsContext.Ampere ? 1 : 0);
            input.Add(enabled ? 1 : 0);
            int count = input.Count;
            input.Add(0);

            // Follow address expressions iteratively, preserving identity
            // through shared subexpressions. Phi results are opaque leaves.
            for (int i = 0; i < values.Count; i++)
            {
                Operand v = values[i];
                Operation op = v?.Type == OperandType.LocalVariable ? v.AsgOp as Operation : null;
                input.Add(v == null ? 0 : (int)v.Type);
                input.Add(v?.Value ?? 0);
                input.Add(op == null ? 0 : (int)op.Inst);
                int n = op?.Inst switch
                {
                    Instruction.Copy => 1,
                    Instruction.ConditionalSelect => 3,
                    Instruction.Add or Instruction.BitwiseAnd or Instruction.BitwiseOr or
                    Instruction.Multiply or Instruction.ShiftLeft or Instruction.ShiftRightU32 or
                    Instruction.CompareLessU32 or Instruction.CompareNotEqual => 2,
                    _ => 0
                };
                for (int j = 0; j < 3; j++) input.Add(j < n ? Id(op.GetSource(j)) : 0);
                input.Add(v?.Type == OperandType.LocalVariable ? -2 : -1);
            }
            input[count] = values.Count;
            if (blocks[0].ImmediateDominator != null)
            {
                foreach (BasicBlock block in blocks)
                    foreach (INode node in block.Operations)
                        if (node.Dest?.Type == OperandType.LocalVariable && ids.TryGetValue(node.Dest, out int id))
                            input[count + 7 * (id + 1)] = block.Index;
            }
            input.AddRange(accesses);

            Span<int> data = System.Runtime.InteropServices.CollectionsMarshal.AsSpan(input);
            int[] output = new int[checked(1 + 17 * ops.Count)];
            int length = PlanGlobalAccess(ref data[0], data.Length, ref output[0], output.Length);
            if (length < 1 || length > output.Length || (length - 1) % 17 != 0)
                throw new InvalidOperationException("Invalid raw address plan");
            if (output[0] >= 0) gtsContext.UnifiedHdrBlock = blocks[output[0]];

            Operand Value(int id) => id < 0 ? Const(0) : values[id];
            Dictionary<int, LoopInvBase> bases = [];
            RawCoalesceGroup group = null;
            for (int i = 1; i < length; i += 17)
            {
                int index = output[i], anchor = output[i+1];
                Operation op = ops[index];
                bool bindless = output[i+11] != 0;
                if (anchor >= 0)
                {
                    if (anchor == index)
                    {
                        int hoist = output[i+10];
                        group = new(Value(output[i+2]), Value(output[i+3]), Value(output[i+4]), output[i+5],
                            output[i+6], output[i+7], output[i+8], op, blocks[accesses[7 * index]],
                            hoist < 0 ? null : blocks[hoist], bindless) { MemberCount = output[i+9] };
                    }
                    gtsContext.RawCoalesced[op] = new(group, output[i+12]);
                }
                int key = output[i+13];
                if (key < 0) continue;
                if (!bases.TryGetValue(key, out LoopInvBase inv))
                {
                    inv = new(Value(output[i+15]), Value(output[i+16]), blocks[output[i+14]], bindless);
                    bases.Add(key, inv);
                }
                if (anchor < 0) gtsContext.RawInvBaseByOp[op] = inv;
                else group.InvBase = inv;
            }
        }

"#;

const STORAGE: &str = r#"            return TryBuildStorageHelper(gtsContext, resourceManager, null, targetLanguage,
                operation, targetCbs, result, -1, out functionId);
        }

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem_storage")]
        private static extern int PlanStorage(ref int input, int length, ref int output, int capacity);

        private static bool TryBuildStorageHelper(GtsContext gts, ResourceManager resources,
            IGpuAccessor gpu, TargetLanguage language, Operation op, List<uint> targets,
            SearchResult? single, int fallback, out int functionId)
        {
            bool multi = !single.HasValue;
            bool cached = gts.TryGetFunctionId(op, multi, targets, out functionId);
            if (cached && !op.GlobalCoherent) return true;

            bool store = op.Inst == Instruction.Store;
            bool returns = multi ? op.Dest != null : !store;
            int count = targets.Count - (fallback >= 0 ? 1 : 0);
            int size = checked(4 + 5 * count);
            Span<int> input = size <= 192 ? stackalloc int[size] : new int[size];
            input[0] = (int)op.Inst;
            input[1] = (int)op.StorageKind;
            input[2] = (multi ? 1 : 0) | (language == TargetLanguage.Spirv ? 2 : 0) | (returns ? 4 : 0);
            input[3] = fallback;
            int p = 4;
            foreach (uint target in targets)
            {
                if (target == RawFallbackTag) continue;
                (int slot, int offset) = multi ? UnpackCbSlotAndOffset(target) :
                    (single.Value.SbCbSlot, single.Value.SbCbOffset);
                int alignment = multi && !cached ? gpu.QueryHostStorageBufferOffsetAlignment() : 0;
                if (!resources.TryGetStorageBufferBinding(slot, offset, store || op.Inst.IsAtomic(), out int binding))
                {
                    if (cached) continue;
                    functionId = 0;
                    return false;
                }
                if (op.GlobalCoherent) resources.Properties.CoherentStorageBuffers.Add(binding);
                if (cached) continue;
                if (op.Inst.IsAtomic() && IsSmallInt(op.StorageKind)) throw new NotImplementedException();
                input[p++] = slot;
                input[p++] = offset;
                input[p++] = IsHandleTarget(target) ? 1 : 0;
                input[p++] = binding;
                input[p++] = alignment;
            }
            if (cached) return true;

            // A target needs at most one range test, an atomic loop and a return.
            int capacity = checked(32 + 192 * count);
            Span<int> words = capacity <= 1024 ? stackalloc int[capacity] : new int[capacity];
            int length = PlanStorage(ref input[0], p, ref words[0], words.Length);
            if (length < 2 || length > words.Length)
                throw new InvalidOperationException("Invalid storage helper plan");
            Function function = MaterializeGmem(GetFunctionName(op, multi, targets), returns, words[..length]);
            functionId = gts.AddFunction(op, multi, targets, function);
            return true;
        }

"#;

const SITES: &str = r#"        // A pointer can be formed from an earlier lowered storage load.
        // Snapshot live definitions here, before the pass mutates more nodes.
        private sealed class PointerBatch
        {
            private readonly List<int> _input = [];
            private readonly Dictionary<Operand, int> _ids = [];
            private readonly List<(Operand, int)> _nodes = [];
            private int _count;

            private int Id(Operand v, int depth)
            {
                if (v == null) return 0;
                if (!_ids.TryGetValue(v, out int id))
                {
                    _ids.Add(v, id = _nodes.Count + 1);
                    _nodes.Add((v, depth));
                }
                return id;
            }

            public void Add(ResourceManager resources, IGpuAccessor gpu, Operation op)
            {
                if (resources.PointerSites.Count >= 64) return;
                _ids.Clear();
                _nodes.Clear();
                int start = _input.Count;
                _input.Add(0);
                _input.Add(Id(op.GetSource(0), 0));
                _input.Add(Id(op.GetSource(1), 0));
                bool hasRead = false;
                for (int i = 0; i < _nodes.Count; i++)
                {
                    var (v, depth) = _nodes[i];
                    if (v.Type == OperandType.Constant)
                    {
                        _input.Add(-2);
                        _input.Add(v.Value);
                        continue;
                    }
                    // The pointer expression and the constant word index
                    // each have a 16-deep search plus their final operand.
                    INode source = v.Type == OperandType.LocalVariable && depth < 34 ? v.AsgOp : null;
                    int code = source is PhiNode ? -1 : source is Operation o ? (int)o.Inst : 0;
                    if (source is Operation { Inst: Instruction.Load, StorageKind: StorageKind.StorageBuffer, SourcesCount: 3 } read &&
                        read.GetSource(0).Type == OperandType.Constant)
                    {
                        hasRead = true;
                        int binding = read.GetSource(0).Value;
                        bool valid = resources.TryGetStorageBufferDescriptor(binding, out int slot, out int index);
                        _input.Add(code);
                        _input.Add(binding);
                        _input.Add(valid ? slot : -1);
                        _input.Add(index);
                        _input.Add(Id(read.GetSource(2), depth + 1));
                        continue;
                    }
                    if (code != -1 && (Instruction)code is not (Instruction.Copy or Instruction.Add or Instruction.Subtract or
                        Instruction.Multiply or Instruction.ShiftLeft or Instruction.ShiftRightU32 or Instruction.BitwiseAnd or Instruction.BitwiseOr))
                    {
                        code = 0;
                        source = null;
                    }
                    _input.Add(code);
                    int n = source?.SourcesCount ?? 0;
                    _input.Add(n);
                    for (int j = 0; j < n; j++) _input.Add(Id(source.GetSource(j), depth + 1));
                }
                if (hasRead)
                {
                    _input[start] = _nodes.Count;
                    _count++;
                    if (_input.Count >= 65536) Flush(resources, gpu);
                }
                else _input.RemoveRange(start, _input.Count - start);
            }

            [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem_sites")]
            private static extern int PlanSites(ref int input, int length, ref int output, int capacity);

            public void Flush(ResourceManager resources, IGpuAccessor gpu)
            {
                if (_count == 0) return;
                Span<int> data = System.Runtime.InteropServices.CollectionsMarshal.AsSpan(_input);
                int[] output = new int[3 * _count];
                int n = PlanSites(ref data[0], data.Length, ref output[0], output.Length);
                if (n < 0 || n > output.Length || n % 3 != 0) throw new InvalidOperationException("Invalid pointer site plan");
                var sites = resources.PointerSites;
                for (int i = 0; i < n && sites.Count < 64; i += 3)
                {
                    int slot = output[i], offset = output[i+1], bytes = output[i+2], site = sites.Count;
                    if (sites.TryAdd((slot, offset, bytes), site))
                        gpu.Log($"gptr site {site}: c{slot}[{offset}] +{bytes}");
                }
                _input.Clear();
                _count = 0;
            }
        }

"#;

fn replace(text: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let from = text
        .find(start)
        .with_context(|| format!("Missing global access start {start}"))?;
    let len = text[from..]
        .find(end)
        .with_context(|| format!("Missing global access end {end}"))?;
    text.replace_range(from..from + len, body);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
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
        crate::pinned(
            &shader.join("IntermediateRepresentation").join(file),
            digest,
        )?;
    }
    let dir = shader.join("Translation/Optimizations");
    let path = dir.join("GlobalToStorage.cs");
    let helper = dir.join("GlobalToStorage.UnifiedGmem.cs");
    let mut main = crate::pinned(
        &path,
        "4434ae112f41685928605300e02041844a5a8e3cbac30b05c9cf7517f56d6454",
    )?;
    let mut unified = crate::pinned(
        &helper,
        "99aeb2ef75534771bd01730306745fd1fd99435533972b31aca8f2319cd14cad",
    )?;
    replace(
        &mut main,
        "            if (gpuAccessor.QueryAmpereStageMemory() == null)",
        "\n\n            foreach (BasicBlock block in blocks)",
        "            BuildRawCoalesceGroups(gtsContext, blocks, gpuAccessor.QueryAmpereStageMemory() == null);",
    )?;
    for (start, end) in [
        (
            "        // nxnative: same-base raw global load coalescing.\n",
            "        private static bool SameOperand(",
        ),
        (
            "        private static int OperandHash(",
            "        // nxnative: Ampere bindless constant-buffer loads",
        ),
        (
            "        private static RawBaseKey MakeRawBaseKey(",
            "        private static Operand PeelCopy(",
        ),
        (
            "        private static Operand PeelZeroCarry(",
            "        private static uint KnownAlign(",
        ),
        (
            "        private static bool IsAlignMask(",
            "        private static bool IsPureRawLoad(",
        ),
        (
            "        private static void ExtractCandidateBase(",
            "        private static int RawAccessBytes(",
        ),
    ] {
        replace(&mut main, start, end, "")?;
    }
    replace(
        &mut main,
        "        private static void BuildRawCoalesceGroups(",
        "        // Resolve (startLo, startHi, maxNeed)",
        ACCESS,
    )?;
    replace(
        &mut unified,
        "        [System.Runtime.InteropServices.DllImport(\"feo_ryu\", EntryPoint = \"feo_ryu_gmem_plan\")]",
        "        // Pre-resolve a loop-invariant base address",
        "",
    )?;
    replace(
        &mut main,
        "            if (gtsContext.TryGetFunctionId(operation, isMultiTarget: false, targetCbs, out functionId))",
        "        private static bool TryGenerateMultiTargetStorageOp(",
        STORAGE,
    )?;
    replace(
        &mut main,
        "            if (gtsContext.TryGetFunctionId(operation, isMultiTarget: true, targetCbs, out functionId))",
        "        // nxnative: the memory pool table the host binds",
        r#"            return TryBuildStorageHelper(gtsContext, resourceManager, gpuAccessor, targetLanguage,
                operation, targetCbs, null, rawFallback, out functionId);
        }

"#,
    )?;
    replace(
        &mut main,
        "        private static bool TryGenerateStorageOp(",
        "        private static SearchResult FindUniqueBaseAddressCb(",
        "",
    )?;
    replace(
        &mut unified,
        "            words = words[..length];",
        "            int argc = words[0];",
        r#"            return MaterializeGmem(name, returns, words[..length]);
        }

        private static Function MaterializeGmem(string name, bool returns, ReadOnlySpan<int> words)
        {
            int length = words.Length;
"#,
    )?;
    replace(
        &mut unified,
        "                int dst = words[p++];",
        "                Operand dest = dst < 0",
        r#"                int dst = words[p++];
                if (code < 0)
                {
                    slots[dst] = code == -1 ? Argument(words[p++]) : Cbuf(words[p++], words[p++]);
                    continue;
                }
"#,
    )?;
    replace(
        &mut main,
        "        // nxnative: a raw load's pointer source for host-side pool discovery.",
        "        private static uint PackCbSlotAndOffset(",
        SITES,
    )?;
    main = main.replace(
        "            public BasicBlock EntryBlock;",
        "            public BasicBlock EntryBlock;\n            public PointerBatch Sites;",
    ).replace(
        "FindPointerSite(resourceManager, gpuAccessor, operation);",
        "(gtsContext.Sites ??= new()).Add(resourceManager, gpuAccessor, operation);",
    ).replace(
        "        }\n\n        private static bool IsGlobalMemory(",
        "            gtsContext.Sites?.Flush(resourceManager, gpuAccessor);\n        }\n\n        private static bool IsGlobalMemory(",
    );
    fs::write(path, main)?;
    fs::write(helper, unified)?;
    Ok(())
}
