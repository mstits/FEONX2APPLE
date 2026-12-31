// SPDX-License-Identifier: MIT
//! Install the block-level bindless array pass in the pinned shader export.
//! Adapted from Ryujinx Team and Contributors and nxnative (MIT).
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    static class BindlessToArray
    {
        public const int MinimumArrayLength = 2;
        private const int Words = 36;

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_bindless_arrays")]
        private static extern int Lower(ref int rows, int words, int ogl);

        private readonly record struct Candidate(LinkedListNode<INode> Node, Operation Load, int Slot, Operand Sampler);
        [InlineArray(14)] private struct Slots { private Operand _first; }

        public static void RunPassOgl(BasicBlock block, ResourceManager resources) =>
            Convert(block, resources, null, true);

        public static void RunPass(BasicBlock block, ResourceManager resources, IGpuAccessor gpu) =>
            Convert(block, resources, gpu, false);

        private static void Convert(BasicBlock block, ResourceManager resources, IGpuAccessor gpu, bool ogl)
        {
            // Resolve managed SSA references once. Editing a texture changes only
            // its binding and handle source, never a candidate LDC or its address.
            List<Candidate> work = null;
            for (var node = block.Operations.First; node != null; node = node.Next)
            {
                if (node.Value is not TextureOperation tex || (tex.Flags & TextureFlags.Bindless) == 0)
                    continue;
                Operand handle = tex.GetSource(0);
                if (!ogl) handle = Utils.FindLastOperation(handle, block);
                Operand sampler = null;
                if (!ogl && handle.AsgOp is Operation { Inst: Instruction.BitwiseOr } orOp)
                {
                    Operand x = Utils.FindLastOperation(orOp.GetSource(0), block);
                    Operand y = Utils.FindLastOperation(orOp.GetSource(1), block);
                    if (x.Type == OperandType.ConstantBuffer) (handle, sampler) = (y, x);
                    else if (y.Type == OperandType.ConstantBuffer) (handle, sampler) = (x, y);
                }
                if (handle.AsgOp is not Operation { Inst: Instruction.Load, StorageKind: StorageKind.ConstantBuffer, SourcesCount: 4 } load ||
                    load.GetSource(0) is not { Type: OperandType.Constant } binding ||
                    !resources.TryGetConstantBufferSlot(binding.Value, out int slot) ||
                    load.GetSource(1) is not { Type: OperandType.Constant, Value: 0 } ||
                    (!ogl && (load.GetSource(2).Type != OperandType.LocalVariable || load.GetSource(3).Type != OperandType.LocalVariable)))
                    continue;
                (work ??= []).Add(new(node, load, slot, sampler));
            }
            if (work == null) return;
            int size = checked(work.Count * Words);
            Span<int> rows = work.Count <= 8 ? stackalloc int[size] : new int[size];
            rows.Clear();
            for (int i = 0; i < work.Count; i++)
                Gather(work[i], rows.Slice(i * Words, Words), gpu, ogl);
            if (Lower(ref rows[0], size, ogl ? 1 : 0) != 0)
                throw new InvalidOperationException("Invalid bindless array batch");
            for (int i = 0; i < work.Count; i++)
                Apply(work[i], rows.Slice(i * Words, Words), resources);
        }

        private static void Gather(Candidate c, Span<int> row, IGpuAccessor gpu, bool ogl)
        {
            row[0] = c.Slot;
            row[1] = c.Sampler?.GetCbufSlot() ?? -1;
            row[2] = c.Sampler?.GetCbufOffset() ?? 0;
            if (!ogl)
            {
                var tex = (TextureOperation)c.Node.Value;
                bool image = tex.Inst.IsImage();
                int[] layout = c.Slot == 0 ? gpu.QueryAmpereComputeC0Layout() : null;
                bool native = layout is { Length: >= 5 } && !image;
                row[3] = gpu.QueryTextureArrayLengthFromBuffer(native ? 2 : c.Slot);
                row[4] = image || (tex.Type & SamplerType.Mask) == SamplerType.TextureBuffer ? 1 : 0;
                row[5] = native ? 1 : 0;
                if (native) layout.AsSpan(0, Math.Min(8, layout.Length)).CopyTo(row[6..14]);
            }

            Operand value = c.Load.GetSource(2);
            for (int p = 14; p < 26 && value.AsgOp is Operation op && op.SourcesCount >= 2; p += 3)
            {
                Operand rhs = op.GetSource(1);
                row[p] = (int)op.Inst;
                row[p + 1] = rhs.Type == OperandType.Constant ? 1 : 0;
                row[p + 2] = rhs.Value;
                value = op.GetSource(0);
            }
        }

        private static void Apply(Candidate c, ReadOnlySpan<int> row, ResourceManager resources)
        {
            int count = row[3];
            if (count == 0) return;
            var tex = (TextureOperation)c.Node.Value;
            tex.TurnIntoArray(resources.GetTextureOrImageBinding(tex.Inst, tex.Type, tex.Format,
                tex.Flags & ~TextureFlags.Bindless, row[0], row[1], row[2]));

            Slots slots = default;
            slots[0] = c.Load.GetSource(2);
            slots[1] = c.Load.GetSource(3);
            // A rebased plan names the original byte index by its depth.
            if (row[5] >= 2)
            {
                Operand source = slots[0];
                for (int j = 2; j <= row[5]; j++) source = source.AsgOp.GetSource(0);
                slots[row[5]] = source;
            }
            for (int i = 0; i < count; i++)
            {
                int p = 4 + 4 * i;
                Instruction inst = (Instruction)row[p];
                Operand dst = slots[6 + i] = Local();
                Operand x = slots[row[p + 1]];
                int y = row[p + 2], z = row[p + 3];
                Operation op = z switch
                {
                    -1 => new(inst, dst, x, Const(y)),
                    -2 => new(inst, dst, x, slots[y]),
                    _ => new(inst, dst, x, slots[y], slots[z])
                };
                c.Node.List.AddBefore(c.Node, op);
            }
            tex.SetSource(0, slots[5 + count]);
        }
    }
}
"#;

const QUERIES: &str = r#"        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_bindless_queries")]
        private static extern int BuildQueries(ref int plans, int words);
        private const int QueryWords = 18 * 4;
        private static readonly int[] QueryPlans = GetQueries();

        private static int[] GetQueries()
        {
            int[] plans = new int[6 * QueryWords];
            if (BuildQueries(ref plans[0], plans.Length) != 0)
                throw new InvalidOperationException("Invalid texture metadata query plans");
            return plans;
        }

        [System.Runtime.CompilerServices.InlineArray(23)]
        private struct QuerySlots { private Operand _first; }

        private static void LowerMetadataQuery(BasicBlock block, LinkedListNode<INode> node,
            TextureOperation query, Operand binding, Operand handle, int lodSourceIndex)
        {
            int kind = query.Inst == Instruction.TextureQuerySamples ? 2 : query.Index == 3 ? 1 : 0;
            int start = (kind + (handle == null ? 0 : 3)) * QueryWords;
            QuerySlots regs = default;
            regs[1] = handle;
            if (kind == 0)
            {
                regs[2] = query.GetSource(lodSourceIndex);
                regs[3] = OperandHelper.Const(query.Index + (handle == null ? 0 : 1));
                regs[4] = OperandHelper.Const(1 << query.Index);
            }
            Operand Arg(int i) => i < 0 ? OperandHelper.Const(~i) : regs[i];
            int dst = 5;
            for (int p = start; p < start + QueryWords && QueryPlans[p] != 0; p += 4)
            {
                var inst = (Instruction)QueryPlans[p];
                int x = QueryPlans[p + 1], y = QueryPlans[p + 2], z = QueryPlans[p + 3];
                Operand result = regs[dst++] = OperandHelper.Local();
                Operation op = inst == Instruction.Load
                    ? new(inst, StorageKind.StorageBuffer, result, binding, OperandHelper.Const(0), Arg(x))
                    : z == 0 ? new(inst, result, Arg(x), Arg(y)) : new(inst, result, Arg(x), Arg(y), Arg(z));
                block.Operations.AddBefore(node, op);
            }
            block.Operations.AddBefore(node, new Operation(Instruction.Copy, query.Dest, regs[dst - 1]));
            Utils.DeleteNode(node, query);
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    crate::pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    crate::pinned(
        &shader.join("TextureHandle.cs"),
        "e72ac096d6dddcb57db0831fbf2e6d1269708f6e08446cc5f0ac5b9815c931d3",
    )?;
    let path = shader.join("Translation/Optimizations/BindlessToArray.cs");
    crate::pinned(
        &path,
        "6af6c7ae572893b53ef6c2603bbab7faea2ba584b1b8491b74cbab71dede670e",
    )?;
    let elimination = shader.join("Translation/Optimizations/BindlessElimination.cs");
    let mut source = crate::pinned(
        &elimination,
        "d495df3e982381216ae46dc0f60bcbf747cc2776e3d1f69e18bd16b5f6fc484c",
    )?;
    let start = source
        .find("        private static void LowerMetadataQuery(")
        .context("Missing texture metadata lowering")?;
    let end = source
        .find("        private static bool IsBindlessHandleAllowed(")
        .context("Missing texture handle check")?;
    source.replace_range(start..end, QUERIES);
    fs::write(elimination, source)?;
    fs::write(path, BRIDGE)?;
    Ok(())
}
