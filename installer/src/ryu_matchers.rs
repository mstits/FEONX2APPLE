// SPDX-License-Identifier: MIT
//! Marshal the pinned Maxwell interlock pass in a single native call.
//! Adapted from Ryujinx Team and Contributors (MIT).

use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using Ryujinx.Graphics.Shader.Decoders;
using System;
using System.Linq;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace Ryujinx.Graphics.Shader.Translation
{
    static class FunctionMatch
    {
        // Expanded size of the largest pattern. See matchers.rs.
        private const int MaxNodes = 19;

        private struct Function
        {
            public ulong Address, Target;
            public int End;
            public byte Main, Generated, FirstCall;
            public FunctionType Result;
        }

        private struct Instruction
        {
            public ulong Raw, Address;
            public InstProps Props;
            public InstName Name;
            public byte Label;
        }

        [DllImport("feo_ryu", EntryPoint = "feo_ryu_match_functions")]
        private static extern int Match(ref Function functions, int count, int functionSize,
            ref Instruction rows, int length, int rowSize);

        private static int Collect(Block[] blocks, Span<Instruction> rows)
        {
            int length = 0;
            foreach (var block in blocks)
            {
                length = checked(length + block.OpCodes.Count + (block.Predecessors.Count > 1 ? 1 : 0));
                if (length > MaxNodes) return 0;
            }

            int i = 0;
            foreach (var block in blocks)
            {
                if (block.Predecessors.Count > 1)
                    rows[i++] = new Instruction { Address = block.Address, Label = 1 };
                foreach (var op in block.OpCodes)
                    rows[i++] = new Instruction { Raw = op.RawOpCode, Address = op.Address, Props = op.Props, Name = op.Name };
            }
            return length;
        }

        public static void RunPass(DecodedProgram program)
        {
            int count = program.Count();
            if (count < 2) return;

            Span<Function> functions = count <= 8 ? stackalloc Function[count] : new Function[count];
            int capacity = checked(count * MaxNodes);
            Span<Instruction> rows = count <= 8 ? stackalloc Instruction[capacity] : new Instruction[capacity];
            int i = 0, length = 0;
            foreach (var function in program)
            {
                var blocks = function.Blocks;
                length += Collect(blocks, rows.Slice(length));
                InstOp last = blocks.Length == 0 ? default : blocks[0].GetLastOp();
                functions[i++] = new Function
                {
                    Address = function.Address,
                    Target = last.GetAbsoluteAddress(),
                    End = length,
                    Main = (byte)(function == program.MainFunction ? 1 : 0),
                    Generated = (byte)(function.IsCompilerGenerated ? 1 : 0),
                    FirstCall = (byte)(last.Name == InstName.Cal ? 1 : 0)
                };
            }

            int result = Match(ref MemoryMarshal.GetReference(functions), count, Unsafe.SizeOf<Function>(),
                ref MemoryMarshal.GetReference(rows), length, Unsafe.SizeOf<Instruction>());
            if (result < 0) throw new InvalidOperationException("Invalid Maxwell function batch");
            if (result == 0) return;

            i = 0;
            foreach (var function in program)
            {
                ref readonly var change = ref functions[i++];
                if (change.Result == FunctionType.User) continue;
                if (change.Result != FunctionType.Unused)
                    program.GetFunctionByAddress(change.Target).RemoveCaller(function);
                function.Type = change.Result;
            }
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (file, digest) in [
        (
            "Decoders/InstName.cs",
            "20c1c2e313d8dba3d71f5e2e2bd5f6741ac758c4f70071ae728727a93800b03f",
        ),
        (
            "Decoders/InstProps.cs",
            "db17a53d511e0c989b97ea75d3a9b6d9f2d305a23178aade4530a248e445cccb",
        ),
        (
            "Decoders/InstDecoders.cs",
            "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
        ),
        (
            "Decoders/RegisterConsts.cs",
            "b0a9ab9cbfb0e9b84d1cca8a0222115b7d203f5a1fd9ccac53d4411671a063d6",
        ),
        (
            "Decoders/InstOp.cs",
            "fbdc111a58fb7ebb48c430b28cdd54bc10e9243e057e26456713268ff7bca13e",
        ),
        (
            "Decoders/FunctionType.cs",
            "c2417f5d78a5a9bfcccaf9322a73ec2cbda6c1f201860cb0f4b076460b4f73b9",
        ),
    ] {
        crate::pinned(&shader.join(file), digest)?;
    }
    let path = shader.join("Translation/FunctionMatch.cs");
    crate::pinned(
        &path,
        "f5bb20c8bdb05d2f432de15908468bc2197a585339cc365940aea6b952d6357a",
    )?;
    fs::write(path, BRIDGE)?;
    Ok(())
}
