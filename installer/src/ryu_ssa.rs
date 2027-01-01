// SPDX-License-Identifier: MIT
//! Install the whole-function Rust SSA renamer into the disposable export.
//! Adapted from Ryujinx Team and Contributors and nxnative (MIT).

use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Translation
{
    static class Ssa
    {
        [DllImport("feo_ryu", EntryPoint = "feo_ryu_ssa_defs")]
        private static extern int Plan(ref int input, int length, int blocks, ref int output, int capacity);

        public static void Rename(BasicBlock[] blocks)
        {
            List<int> input = new(checked(8 * blocks.Length));
            List<(Operation Op, int Slot)> sites = [];
            foreach (var block in blocks)
            {
                input.Add(block.ImmediateDominator?.Index ?? -1);
                input.Add(block.Predecessors.Count);
                foreach (var pred in block.Predecessors) input.Add(pred.Index);
                input.Add(block.DominanceFrontiers.Count);
                foreach (var join in block.DominanceFrontiers) input.Add(join.Index);
                int start = input.Count;
                input.Add(0);
                foreach (var node in block.Operations)
                {
                    if (node is not Operation op) continue;
                    for (int i = 0; i < op.SourcesCount; i++)
                    {
                        Operand src = op.GetSource(i);
                        if (src?.Type == OperandType.Register)
                        {
                            sites.Add((op, i));
                            input.Add(src.Value);
                        }
                        else if (src?.Type == OperandType.LocalVariable)
                        {
                            // Refresh existing links as in the original first pass.
                            op.SetSource(i, src);
                        }
                    }
                    for (int i = 0; i < op.DestsCount; i++)
                    {
                        Operand dst = op.GetDest(i);
                        if (dst?.Type == OperandType.Register)
                        {
                            sites.Add((op, ~i));
                            input.Add(dst.Value | int.MinValue);
                        }
                    }
                }
                input[start] = input.Count - start - 1;
            }
            if (sites.Count == 0) return;

            // Two words per replacement. A dense phi graph can require more
            // space than our initial allowance, so size it before mutating IR.
            int capacity = checked(1 + 2 * sites.Count + 8 * blocks.Length);
            Span<int> output = capacity <= 512 ? stackalloc int[capacity] : new int[capacity];
            ref int first = ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(input));
            int used = Plan(ref first, input.Count, blocks.Length, ref output[0], output.Length);
            if (used > output.Length)
            {
                output = new int[used];
                used = Plan(ref first, input.Count, blocks.Length, ref output[0], output.Length);
            }
            if (used < 1 || used > output.Length)
                throw new InvalidOperationException("Invalid SSA register graph");

            Operand[] values = new Operand[output[0]];
            Operand Read(int id) => id < 0 ? (values[-id] ??= Undef()) : values[id];
            int pos = 1;
            while (pos < used)
            {
                int action = output[pos++];
                int arg = output[pos++];
                if (action == -1)
                {
                    BasicBlock block = blocks[arg];
                    Operand dest = values[output[pos++]] = Local();
                    PhiNode phi = new(block, dest);
                    var node = block.Operations.First;
                    while (node?.Next?.Value is PhiNode) node = node.Next;
                    if (node?.Value is PhiNode) block.Operations.AddAfter(node, phi);
                    else block.Operations.AddFirst(phi);
                }
                else if (action == -2)
                {
                    PhiNode phi = (PhiNode)values[arg].AsgOp;
                    phi.AddSource(blocks[output[pos++]], Read(output[pos++]));
                }
                else
                {
                    var (op, slot) = sites[action];
                    if (slot < 0) op.SetDest(~slot, values[arg] = Local());
                    else op.SetSource(slot, Read(arg));
                }
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "Decoders/RegisterType.cs",
            "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
        (
            "IntermediateRepresentation/Operand.cs",
            "b9a82b4d57695b7e19d85dc4a119878ceabe7e997e4d54848ad90024bf914507",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    let path = shader.join("Translation/Ssa.cs");
    crate::pinned(
        &path,
        "6f872f0a9281616caa6577adaa159f67938308c4cff8e8964406f27c80dd3a61",
    )?;
    fs::write(path, BRIDGE)?;
    Ok(())
}
