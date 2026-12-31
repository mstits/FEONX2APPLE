//! Batch the pinned Ryujinx constant folder without reordering the
//! interleaved simplification, DCE and propagation passes.
use anyhow::{Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.IntermediateRepresentation;
using System;
using System.Collections.Generic;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using static Ryujinx.Graphics.Shader.IntermediateRepresentation.OperandHelper;

namespace Ryujinx.Graphics.Shader.Translation.Optimizations
{
    struct ConstantFolding
    {
        private const int Width = 16;

        [StructLayout(LayoutKind.Sequential)]
        private struct Row
        {
            public Instruction Inst;
            public int X, Y, Z, W, Links, Result;

            public readonly bool Matches(in Row key) =>
                Inst == key.Inst && X == key.X && Y == key.Y && Z == key.Z && W == key.W;
        }

        [InlineArray(Width)] private struct Rows { private Row _first; }
        [InlineArray(Width)] private struct Destinations { private Operand _first; }
        private Rows _rows;
        private int _next, _count;

        [SuppressGCTransition]
        [DllImport("feo_ryu", EntryPoint = "feo_ryu_fold_constants")]
        private static extern int Evaluate(ref Row first, int count);

        private static int Arity(Instruction inst) => inst switch
        {
@ARITIES@
            _ => 0
        };

        private static bool Read(Operation op, ReadOnlySpan<Operand> earlier, out Row row)
        {
            row = default;
            int n = Arity(op.Inst);
            if (n == 0 || (op.Inst == Instruction.Load &&
                (op.StorageKind != StorageKind.ConstantBuffer || op.SourcesCount != 4)))
                return false;

            row.Inst = op.Inst;
            row.W = op.Index;
            for (int i = 0; i < op.SourcesCount; i++)
            {
                Operand src = op.GetSource(i);
                if (src == null && !earlier.IsEmpty) return false;
                int value = src.Value;
                if (src.Type != OperandType.Constant)
                {
                    if (src.Type != OperandType.LocalVariable || i >= n) return false;
                    value = earlier.Length - 1;
                    while (value >= 0 && earlier[value] != src) value--;
                    if (value < 0) return false;
                    row.Links |= 1 << i;
                }
                if (i >= n) continue;
                switch (i)
                {
                    case 0: row.X = value; break;
                    case 1: row.Y = value; break;
                    case 2: row.Z = value; break;
                    case 3: row.W = value; break;
                }
            }
            if (op.SourcesCount >= n) return true;
            if (!earlier.IsEmpty) return false;
            throw new IndexOutOfRangeException();
        }

        // Predict short local chains as well as independent folds. Native
        // code replaces links with the exact input bits of each prediction.
        private void Fill(Operation op, in Row first, LinkedListNode<INode> next)
        {
            Destinations dest = default;
            dest[0] = op.Dest;
            _rows[0] = first;
            _count = 1;
            _next = 0;
            for (int i = 1; i < Width && next != null; i++, next = next.Next)
            {
                if (next.Value is Operation candidate && Read(candidate, dest[.._count], out Row row))
                {
                    dest[_count] = candidate.Dest;
                    _rows[_count++] = row;
                }
            }
            if (Evaluate(ref _rows[0], _count) != 0)
                throw new InvalidOperationException("Invalid shader folding batch");
        }

        public void RunPass(ResourceManager resources, Operation op, LinkedListNode<INode> next)
        {
            // Intervening rewrites can change or eliminate a candidate.
            // Recheck the actual inputs before committing any result or error.
            if (op.SourcesCount > 0 && op.GetSource(0).Type != OperandType.Constant) return;
            if (!Read(op, default, out Row key)) return;
            if (_next == _count || !_rows[_next].Matches(key)) Fill(op, key, next);
            ref Row row = ref _rows[_next++];
            if (row.Links == -1) throw new OverflowException();
            if (row.Links == -2)
            {
                // Reproduce the runtime's localized invalid-bounds exception.
                if (row.Inst == Instruction.Clamp) Math.Clamp(0, row.Y, row.Z);
                else if (row.Inst == Instruction.ClampU32) Math.Clamp(0u, (uint)row.Y, (uint)row.Z);
                else Math.Clamp(0f, BitConverter.Int32BitsToSingle(row.Y), BitConverter.Int32BitsToSingle(row.Z));
                throw new InvalidOperationException("Inconsistent shader clamp status");
            }
            if (op.Inst == Instruction.Load)
            {
                if (resources.TryGetConstantBufferSlot(row.X, out int slot) && row.Y == 0)
                    op.TurnIntoCopy(row.Result < 0 ? Const(0) : Cbuf(slot, row.Result));
            }
            else op.TurnIntoCopy(Const(row.Result));
        }
    }
}
"#;

// Keep the managed filter tied to the exact switch, including FP32 flags.
// This skips all other instructions before inspecting any of their sources.
fn bridge(source: &str) -> Result<String> {
    let mut groups = [const { Vec::new() }; 4];
    for name in source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("case ")?.strip_suffix(':'))
    {
        let base = name.rsplit('.').next().unwrap_or_default();
        let arity = match base {
            "BitCount" | "BitwiseNot" | "IsNan" | "Negate" | "UnpackHalf2x16" => 1,
            "BitfieldExtractS32" | "BitfieldExtractU32" | "Clamp" | "ClampU32" => 3,
            "Load" => 4,
            _ => 2,
        };
        groups[arity - 1].push(format!("({name})"));
    }
    ensure!(
        groups.iter().map(Vec::len).sum::<usize>() == 47,
        "Unexpected shader constant-folding instruction set"
    );
    let arms = groups
        .iter()
        .enumerate()
        .map(|(i, group)| {
            format!(
                "            {} => {},",
                group.join(" or\n            "),
                i + 1
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(BRIDGE.replace("@ARITIES@", &arms))
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    crate::pinned(
        &dir.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    crate::pinned(
        &dir.join("Constants.cs"),
        "935cb3ad5c0023e3441c9d0845090ed4be7bfff8fbdba58287929cc3c61a0c5e",
    )?;
    let opt = dir.join("Translation/Optimizations");
    let folding = opt.join("ConstantFolding.cs");
    let pass = crate::pinned(
        &folding,
        "ef28888748dceac6d9484577ec0ff1bd762db6ef846990140fe5c64643e784f3",
    )?;
    let optimizer = opt.join("Optimizer.cs");
    // Runs after ryu_optimizer has installed its dominance refresh.
    let source = crate::pinned(
        &optimizer,
        "8086292fc95717d9e84daf8bdbfb68a77dc63d892b8a357596993879a54dac7e",
    )?;
    let start = "bool modified;\n\n            do";
    let call = "ConstantFolding.RunPass(resourceManager, operation);";
    ensure!(
        source.matches(start).count() == 1 && source.matches(call).count() == 1,
        "Unexpected constant folding call site"
    );
    let source = source
        .replace(
            start,
            &format!("ConstantFolding folding = default;\n            {start}"),
        )
        .replace(
            call,
            "folding.RunPass(resourceManager, operation, nextNode);",
        );
    fs::write(folding, bridge(&pass)?)?;
    fs::write(optimizer, source)?;
    Ok(())
}
