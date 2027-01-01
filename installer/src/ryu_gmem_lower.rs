// SPDX-License-Identifier: MIT
//! Materialize Rust global-memory site plans in managed shader blocks.
//! Based on nxnative and Ryujinx Team and Contributors (MIT).
use anyhow::{Context, Result};
use std::{fs, path::Path};

const LOWER: &str = r#"        private readonly record struct UnifiedHdr(Operand[] Words);
        private enum Site { Header, Invariant, Address, Window, Member, Inline, Helper, Offset }

        [System.Runtime.InteropServices.SuppressGCTransition]
        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem_lower")]
        private static extern int PlanSite(ref int input, int length, ref int output, int capacity);

        // Positive IDs name locals. Negative IDs preserve the identities of
        // live managed operands in the address, helper ABI and vector group.
        private static (Operand[] Values, LinkedListNode<INode> Last) EmitSite(
            Site site, LinkedListNode<INode> before, int binding = 0, BasicBlock block = null,
            Operation op = null, Operand lo = null, Operand hi = null, Operand dyn = null,
            UnifiedHdr? hdr = null, LoopInvBase inv = null, RawCoalesceGroup group = null,
            Operand[] address = null, int[] memory = null, int delta = 0, bool reconstruct = false,
            bool guarded = false, bool unaligned = false, LinkedListNode<INode>[] followers = null)
        {
            Operation alignment = site == Site.Address && dyn != null && group.DynMask == -1 &&
                PeelZeroAdd(dyn) is { Type: OperandType.LocalVariable, AsgOp: Operation def } ? def : null;
            Operand factor = alignment?.Inst switch
            {
                Instruction.ShiftLeft => alignment.GetSource(1),
                Instruction.Multiply or Instruction.BitwiseAnd =>
                    alignment.GetSource(1).Type == OperandType.Constant ? alignment.GetSource(1) : alignment.GetSource(0),
                _ => null
            };
            int flags = (reconstruct ? 1 : 0) | (hi is { Type: OperandType.Constant, Value: 0 } ? 2 : 0) |
                (dyn != null ? 4 : 0) | (hdr.HasValue ? 8 : 0) | (inv != null ? 16 : 0) |
                (op?.Dest != null ? 32 : 0) | (guarded ? 64 : 0) | (lo != null ? 128 : 0) |
                (unaligned ? 256 : 0);
            Span<int> request = stackalloc int[20]
            {
                (int)site, (int)(op?.Inst ?? 0), (int)(op?.StorageKind ?? 0), op?.SourcesCount ?? 0,
                binding, flags, followers?.Length ?? 0, group?.DynMask ?? -1, group?.MinOff ?? 0,
                group?.MaxOff ?? 0, group?.MaxEnd ?? 0, (int)(alignment?.Inst ?? 0),
                factor?.Type == OperandType.Constant ? factor.Value : 0, delta, 0, 0, 0, 0, 0, 0
            };
            if (memory != null) memory.AsSpan().CopyTo(request[14..]);
            Span<int> words = stackalloc int[128];
            int size = PlanSite(ref request[0], request.Length, ref words[0], words.Length);
            if (size < 1 || size > words.Length || (uint)words[0] > 32)
                throw new InvalidOperationException("Invalid global memory site plan");
            Operand[] values = new Operand[words[0]];
            LinkedListNode<INode> last = null;
            for (int p = 1; p < size;)
            {
                int code = words[p++], dst = words[p++];
                Operand[] inputs = new Operand[code >> 16];
                for (int i = 0; i < inputs.Length; i++)
                {
                    int id = words[p++];
                    inputs[i] = id switch
                    {
                        > 0 => values[id - 1],
                        0 => Const(words[p++]),
                        -1 => lo, -2 => hi, -3 => dyn,
                        >= -13 => hdr.Value.Words[-4 - id],
                        >= -20 => inv.Values[-14 - id],
                        >= -25 => group.Window[-21 - id],
                        >= -28 => address[-26 - id],
                        >= -31 => ((Operation)followers[-29 - id].Value).GetSource(2),
                        _ => op.GetSource(-32 - id)
                    };
                }
                if ((code & 255) == 0)
                {
                    values[dst - 1] = inputs[0];
                    continue;
                }
                Operand dest = dst == -1 ? op.Dest : dst == 0 ? null : (values[dst - 1] = Local());
                Operation added = new((Instruction)(code & 255), (StorageKind)((code >> 8) & 255), dest, inputs);
                if (before != null) last = before.List.AddBefore(before, added);
                else block.Append(added);
            }
            return (values, last);
        }

"#;

const HOIST: &str = r#"            UnifiedHdr hdr = EnsureHoistedUnifiedHdr(gtsContext, mapBinding, fallbackNode);
            int id = GetRawInvBaseFunction(gtsContext, resourceManager, mapBinding);
            invBase.Values = EmitSite(Site.Invariant, null, id, invBase.HoistBlock,
                lo: invBase.BaseLo, hi: invBase.BaseHi, hdr: hdr, memory: resourceManager.GetRawBaseMemory(),
                reconstruct: invBase.ReconstructBindlessBase).Values;
        }

        private static UnifiedHdr EnsureHoistedUnifiedHdr(GtsContext context, int mapBinding, LinkedListNode<INode> fallback)
        {
            if (context.HoistedUnifiedHdr is UnifiedHdr existing) return existing;
            BasicBlock entry = context.UnifiedHdrBlock ?? context.EntryBlock;
            LinkedListNode<INode> position = entry == null ? fallback : entry.Operations.First;
            if (entry != null)
                while (position?.Value is PhiNode) position = position.Next;
            UnifiedHdr header = new(EmitSite(Site.Header, position, mapBinding, entry).Values);
            context.HoistedUnifiedHdr = header;
            return header;
        }
"#;

const COALESCED: &str = r#"            if (g.Window == null)
            {
                LinkedListNode<INode> before = g.HoistBlock == null ? node : null;
                Operand[] address = EmitSite(Site.Address, before, block: g.HoistBlock,
                    lo: g.BaseLo, hi: g.BaseHi, dyn: g.DynOff, group: g, reconstruct: g.ReconstructBindlessBase).Values;
                UnifiedHdr hdr = EnsureHoistedUnifiedHdr(gtsContext, mapBinding, node);
                if (g.InvBase != null)
                    EnsureLoopInvBaseEmitted(gtsContext, resourceManager, mapBinding, g.InvBase, node);

                int id = GetRawBaseFunction(gtsContext, resourceManager, mapBinding, g.InvBase != null);
                g.Window = EmitSite(Site.Window, before, id, g.HoistBlock, hdr: hdr, inv: g.InvBase,
                    address: address, memory: resourceManager.GetRawBaseMemory()).Values;
            }

            int vectorCount = operation.StorageKind == StorageKind.GlobalMemory &&
                operation.GlobalVectorCount > 1 && operation.GlobalVectorWord == 0 ? operation.GlobalVectorCount : 1;
            bool guarded = g.MemberCount > 64;
            int offFn = GetRawOffLoadFunction(gtsContext, resourceManager, operation.StorageKind, vectorCount, guarded);
            Operand ret = EmitSite(Site.Member, node, offFn, op: operation, group: g, delta: member.Delta,
                hdr: gtsContext.HoistedUnifiedHdr, guarded: guarded).Values[0];
"#;

const CALL: &str = r#"            var (values, last) = EmitSite(Site.Helper, node, functionId, op: operation, lo: offset,
                hdr: extraHdr, inv: extraInvBase);
            if (operation.Dest != null)
            {
                operation.TurnIntoCopy(values[0]);
                return node;
            }
            Utils.DeleteNode(node, operation);
            return last;
        }

"#;

const FOLLOW: &str = r#"        [System.Runtime.InteropServices.SuppressGCTransition]
        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem_follow")]
        private static extern int MatchFollower(Instruction inst, StorageKind kind, int lanes, int group, int word,
            Instruction target, int count, int expectedGroup, int expectedWord);

        private static int Follower(Operation op, Operation head, Instruction target, int expected = 0) =>
            MatchFollower(op.Inst, op.StorageKind, op.GlobalVectorCount, op.GlobalVectorGroup,
                op.GlobalVectorWord, target, head.GlobalVectorCount, head.GlobalVectorGroup, expected);

        private static void ReplaceRawVectorFollowers(ResourceManager resources, LinkedListNode<INode> node, Operation operation)
        {
            int memory = resources.GetRawVectorMemory();
            var insert = node;
            for (var next = node.Next; next != null; next = next.Next)
            {
                if (next.Value is not Operation op) continue;
                int match = Follower(op, operation, Instruction.Load);
                if (match < 0) break;
                if (match == 0) continue;
                Operand word = Local();
                Operation load = new(Instruction.Load, StorageKind.LocalMemory, word, Const(memory), Const(op.GlobalVectorWord - 1));
                insert = insert.List.AddAfter(insert, load);
                // A fresh copy drops the global storage kind, preventing a second lowering.
                Operand dest = op.Dest;
                op.TurnIntoCopy(word);
                word.UseOps.Remove(op);
                op.Dest = null;
                next.Value = new Operation(Instruction.Copy, dest, word);
                if (op.GlobalVectorWord == operation.GlobalVectorCount - 1) break;
            }
        }

        private static bool TryFindRawVectorStoreFollowers(LinkedListNode<INode> node, Operation head,
            out LinkedListNode<INode>[] followers)
        {
            followers = new LinkedListNode<INode>[head.GlobalVectorCount - 1];
            int found = 0;
            for (var next = node.Next; next != null; next = next.Next)
            {
                if (next.Value is not Operation op) continue;
                int match = Follower(op, head, Instruction.Store, found + 1);
                if (match < 0) break;
                if (match == 0) continue;
                followers[found++] = next;
                if (found == followers.Length) return true;
            }
            return false;
        }

        private static LinkedListNode<INode> GenerateRawVectorStore(LinkedListNode<INode> node, Operation operation,
            LinkedListNode<INode>[] followers, int functionId, UnifiedHdr? extraHdr = null, LoopInvBase extraInvBase = null)
        {
            var call = EmitSite(Site.Helper, followers[^1], functionId, op: operation,
                hdr: extraHdr, inv: extraInvBase, followers: followers).Last;
            Utils.DeleteNode(node, operation);
            foreach (var follower in followers) Utils.DeleteNode(follower, (Operation)follower.Value);
            return call;
        }

"#;

const OFFSET: &str = r#"                if (storageUnaligned)
                {
                    offset = EmitSite(Site.Offset, node, lo: globalAddress, hi: Cbuf(result.SbCbSlot, result.SbCbOffset),
                        unaligned: true, delta: gpuAccessor.QueryHostStorageBufferOffsetAlignment()).Values[0];
                }
                else if (result.ConstOffset != 0)
                {
                    offset = EmitSite(Site.Offset, node, lo: offset, delta: result.ConstOffset).Values[0];
                }

"#;

const SELECT_BASE: &str = r#"            return SelectBase(base1.Type, base1.Value, base2.Type, base2.Value, gtsContext.HasEmbeddedConstants ? 1 : 0) switch
            {
                1 => new SearchResult(base1.GetCbufSlot(), base1.GetCbufOffset(), src2, constOffset, handle1),
                2 => new SearchResult(base2.GetCbufSlot(), base2.GetCbufOffset(), src1, constOffset, handle2),
                _ => SearchResult.NotFound
            };
        }

"#;

const SPILLS: &str = r#"        [System.Runtime.InteropServices.SuppressGCTransition]
        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem_descriptor")]
        private static extern int SelectBase(OperandType left, int a, OperandType right, int b, int embedded);

        [System.Runtime.InteropServices.SuppressGCTransition]
        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem_spill")]
        private static extern int SpillKey(StorageKind kind, OperandType offset, int shift,
            OperandType source, OperandType left, OperandType right);

        private static SearchResult GetBaseAddressCbWithOffset(GtsContext context, Operand address, Operand offset,
            int constOffset, bool handle = false) =>
            SelectBase(address.Type, address.Value, 0, 0, context.HasEmbeddedConstants ? 1 : 0) == 1
                ? new SearchResult(address.GetCbufSlot(), address.GetCbufOffset(), offset, constOffset, handle)
                : SearchResult.NotFound;

        private static bool TryGetMemoryOffsets(Operation op, out LsMemoryType type, out Operand baseOffset, out int constOffset)
        {
            type = default;
            baseOffset = null;
            constOffset = 0;
            if (op.Inst is not (Instruction.Load or Instruction.Store) ||
                op.StorageKind is not (StorageKind.LocalMemory or StorageKind.SharedMemory)) return false;

            Operand index = op.GetSource(1);
            Operation shift = op.StorageKind == StorageKind.SharedMemory &&
                index.AsgOp is Operation { Inst: Instruction.ShiftRightU32 } shr ? shr : null;
            Operand amount = shift?.GetSource(1), source = shift?.GetSource(0);
            Operation sum = source?.AsgOp is Operation { Inst: Instruction.Add } add ? add : null;
            Operand left = sum?.GetSource(0), right = sum?.GetSource(1);
            int key = SpillKey(op.StorageKind, index.Type, amount?.Type == OperandType.Constant ? amount.Value : -1,
                source?.Type ?? 0, left?.Type ?? 0, right?.Type ?? 0);
            type = op.StorageKind == StorageKind.SharedMemory ? LsMemoryType.Shared : LsMemoryType.Local;
            baseOffset = key switch { -2 or 2 => source, 3 => right, 4 => left, _ => null };
            constOffset = key switch { 1 => index.Value, 3 => left.Value, 4 => right.Value, _ => 0 };
            return key > 0;
        }
"#;

fn replace(text: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let from = text
        .find(start)
        .with_context(|| format!("Missing global memory start {start}"))?;
    let n = text[from..]
        .find(end)
        .with_context(|| format!("Missing global memory end {end}"))?;
    text.replace_range(from..from + n, body);
    Ok(())
}

pub fn apply(tree: &Path) -> Result<()> {
    let dir =
        tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/Optimizations");
    let path = dir.join("GlobalToStorage.cs");
    let helper = dir.join("GlobalToStorage.UnifiedGmem.cs");
    let mut main = crate::pinned(
        &path,
        "b1a65b3ff5117d74bf32b388c353090180e4fa962d5905fcacc7df13838b85e4",
    )?;
    let mut unified = crate::pinned(
        &helper,
        "6685c5e66d3be914bd6567b2093c152cd380e90b4a34b2a246c0d48d7a7fcb9a",
    )?;
    replace(
        &mut main,
        "            public Operand HoistedZbLo;",
        "            public GtsContext(",
        "\n",
    )?;
    replace(
        &mut main,
        "            public Operand H0Lo;",
        "            public RawCoalesceGroup(",
        "            public Operand[] Window;\n\n",
    )?;
    replace(
        &mut main,
        "                if (storageUnaligned)",
        "                if (CanUseInlineStorageOp(",
        OFFSET,
    )?;
    replace(
        &mut main,
        "        private static void ReplaceRawVectorFollowers(",
        "        private static bool TryGetRawVectorFunction(",
        FOLLOW,
    )?;
    replace(
        &mut main,
        "            Operand wordOffset = Local();",
        "        private static LinkedListNode<INode> GenerateCallStorageOp(",
        r#"            var last = EmitSite(Site.Inline, node, binding, op: operation, lo: offset).Last;
            Utils.DeleteNode(node, operation);
            return last;
        }

"#,
    )?;
    replace(
        &mut main,
        "            // Generate call to a helper function that will perform",
        "        private static bool TryGenerateSingleTargetStorageOp(",
        CALL,
    )?;
    replace(
        &mut main,
        "        private static uint KnownAlign(",
        "        private static bool IsPureRawLoad(",
        "",
    )?;
    replace(
        &mut main,
        "            if (g.Split == null)",
        "            operation.TurnIntoCopy(ret);",
        COALESCED,
    )?;
    replace(
        &mut main,
        "        private const int GmemMapLog2",
        "        // nxnative: the write log",
        "\n",
    )?;
    replace(
        &mut unified,
        "            public Operand PoolLoLo;",
        "            public LoopInvBase(",
        "            public Operand[] Values;\n            public bool Emitted => Values != null;\n\n",
    )?;
    replace(
        &mut unified,
        "            public void CopyTo(",
        "        [System.Runtime.InteropServices.DllImport",
        "        }\n\n",
    )?;
    replace(
        &mut unified,
        "        private readonly struct UnifiedHdr",
        "        // Pre-resolve a loop-invariant base address",
        LOWER,
    )?;
    replace(
        &mut unified,
        "            UnifiedHdr hdr = EnsureHoistedUnifiedHdr(",
        "\n    }\n}",
        HOIST,
    )?;
    replace(
        &mut main,
        "        private const int ShaderConstantsCb",
        "        private const int PushCb",
        "",
    )?;
    replace(
        &mut main,
        "            // If we have two possible results,",
        "        // nxnative: a bindless constant buffer read's address",
        SELECT_BASE,
    )?;
    replace(
        &mut main,
        "        // c1 supplied by the shader package",
        "\n    }\n}",
        SPILLS,
    )?;
    fs::write(path, main)?;
    fs::write(helper, unified)?;
    Ok(())
}
