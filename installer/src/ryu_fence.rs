// SPDX-License-Identifier: MIT
//! Pack the shared-memory events for an entire shader into one native call.
//! Adapted from SharedMemoryFence.cs, Copyright (c) Ryujinx Team and
//! Contributors and Copyright (c) 2026 nxnative contributors.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Translation.Transforms
{
    static class SharedMemoryFence
    {
        // Nonnegative events are function IDs. The Rust pass also uses
        // these codes for helpers whose MSL bodies replace the IR.
        private const int Order = -1, Write = -2, Read = -3, Atomic = -4;

        [StructLayout(LayoutKind.Sequential)]
        private struct Body { public int First, End, Kind; }

        [StructLayout(LayoutKind.Sequential)]
        private struct Block { public int First, End, Next, Branch; }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_fence")]
        private static extern int Plan(ref Body bodies, int count, int ownCount, ref Block blocks,
                                       int blockCount, ref int events, int eventCount);

        private static int? Event(Operation op)
        {
            Instruction inst = op.Inst & Instruction.Mask;
            if (inst == Instruction.Call)
            {
                int target = op.GetSource(0).Value;
                return target < 0 ? Atomic : target;
            }
            if (inst is Instruction.Barrier or Instruction.GroupMemoryBarrier or
                        Instruction.MemoryBarrier or Instruction.SubgroupBarrier) return Order;
            if (inst == Instruction.MatrixLoad) return Read;
            if (op.StorageKind is StorageKind.SharedMemory or StorageKind.SharedMemory8 or StorageKind.SharedMemory16)
            {
                if (inst == Instruction.Load) return Read;
                if (inst == Instruction.Store) return Write;
                if (inst.IsAtomic()) return Atomic;
            }
            return null;
        }

        private static int Kind(Function f)
        {
            if (f == null) return Atomic;
            if (f.Blocks.Length == 0) return 0;
            if (f.Name == HelperFunctionManager.SharedFenceName) return Order;
            if (f.Name.StartsWith("dmsh_shared_store")) return Write;
            if (f.Name.StartsWith("dmsh_hmma")) return Read;
            return 0;
        }

        private static int Edge(BasicBlock[] body, BasicBlock target)
        {
            if (target == null) return -1;
            int i = target.Index;
            if ((uint)i < body.Length && body[i] == target) return i;
            // A non-null edge outside the body does not count as a return.
            i = Array.IndexOf(body, target);
            return i < 0 ? -2 : i;
        }

        public static void RunPass(List<Function> functions, int ownCount, HelperFunctionManager hfm, ShaderStage stage, FeatureFlags usedFeatures)
        {
            if (stage != ShaderStage.Compute || !usedFeatures.HasFlag(FeatureFlags.SharedMemory)) return;

            Body[] bodies = new Body[functions.Count];
            List<Block> blocks = [];
            List<int> events = [];
            List<LinkedListNode<INode>> nodes = [];
            for (int i = 0; i < functions.Count; i++)
            {
                Function f = functions[i];
                ref Body body = ref bodies[i];
                body.First = body.End = blocks.Count;
                body.Kind = Kind(f);
                // Replaced helpers need only their effect at each call site.
                if (f == null || (i >= ownCount && body.Kind != 0)) continue;

                foreach (BasicBlock b in f.Blocks)
                {
                    int first = events.Count;
                    for (var node = b.Operations.First; node != null; node = node.Next)
                    {
                        if (node.Value is not Operation op || Event(op) is not int code) continue;
                        events.Add(code);
                        if (i < ownCount) nodes.Add(node);
                    }
                    blocks.Add(new Block { First = first, End = events.Count,
                                           Next = Edge(f.Blocks, b.Next), Branch = Edge(f.Blocks, b.Branch) });
                }
                body.End = blocks.Count;
            }

            if (nodes.Count == 0) return;
            int n = Plan(ref bodies[0], bodies.Length, ownCount,
                         ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(blocks)), blocks.Count,
                         ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(events)), events.Count);
            if (n < 0 || n > nodes.Count) throw new InvalidOperationException("Invalid shader fence graph");
            if (n == 0) return;
            int id = hfm.GetOrCreateFunctionId(HelperFunctionName.SharedFence);
            foreach (int index in CollectionsMarshal.AsSpan(events)[..n])
            {
                var node = nodes[index];
                node.List.AddBefore(node, new Operation(Instruction.Call, 0, (Operand)null, Const(id)));
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join(
        "dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Translation/Transforms/SharedMemoryFence.cs",
    );
    crate::pinned(
        &path,
        "5a0ec41b358a6d80bfd8f68c4daff83cc01aca13b9a4514c9759c06728bc53eb",
    )?;
    fs::write(path, BRIDGE)?;
    Ok(())
}
