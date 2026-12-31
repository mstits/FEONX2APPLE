//! Send each pre-SSA function's graph and ordered register accesses to Rust.
//! Keep Ryujinx's IR constructors and call-site fixups on the managed side.
use anyhow::{Context, Result};
use std::{fs, path::Path};

const PASS: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_register_usage")]
        static extern int Analyze(ref int data, int length, int blocks, ref int output, int capacity);

        static Register[] ReadRegisters(ReadOnlySpan<int> words, ref int pos)
        {
            Register[] regs = new Register[words[pos++]];
            for (int i = 0; i < regs.Length; i++)
            {
                int value = words[pos++];
                regs[i] = new Register(value & 0xffffff, (RegisterType)(value >> 24));
            }
            return regs;
        }

        public static FunctionRegisterUsage RunPass(ControlFlowGraph cfg)
        {
            int n = cfg.Blocks.Length;
            List<int> data = new(checked(16 * n));
            data.Add(cfg.PostOrderBlocks.Length);
            foreach (var block in cfg.PostOrderBlocks)
                data.Add(block.Index);

            int entries = 0;
            foreach (var block in cfg.Blocks)
            {
                data.Add(block.Next?.Index ?? -1);
                data.Add(block.Branch?.Index ?? -1);
                data.Add(EndsWithReturn(block) ? 1 : 0);
                data.Add(block.Predecessors.Count);
                foreach (var pred in block.Predecessors)
                    data.Add(pred.Index);
                if (block.Predecessors.Count == 0) entries++;

                int start = data.Count;
                data.Add(0);
                foreach (var op in block.Operations)
                {
                    for (int i = 0; i < op.SourcesCount; i++)
                    {
                        Operand src = op.GetSource(i);
                        if (src.Type == OperandType.Register) data.Add(src.Value);
                    }
                    for (int i = 0; i < op.DestsCount; i++)
                    {
                        Operand dst = op.GetDest(i);
                        if (dst?.Type == OperandType.Register) data.Add(dst.Value | int.MinValue);
                    }
                }
                data[start] = data.Count - start - 1;
            }

            // One shared output list and one input list per entry. Each can
            // hold eight 64-bit masks' worth of registers plus a count.
            Span<int> result = entries <= 1 ? stackalloc int[1026] : new int[checked(513 * (entries + 1))];
            int used = Analyze(ref MemoryMarshal.GetReference(CollectionsMarshal.AsSpan(data)), data.Count,
                               n, ref MemoryMarshal.GetReference(result), result.Length);
            if (used <= 0 || used > result.Length)
                throw new InvalidOperationException("Invalid shader register graph");
            result = result[..used];
            int pos = 0;
            Register[] outputs = ReadRegisters(result, ref pos);
            Register[] inputs = [];
            foreach (var block in cfg.Blocks)
            {
                if (block.Predecessors.Count == 0)
                {
                    Register[] regs = ReadRegisters(result, ref pos);
                    if (inputs.Length == 0) inputs = regs;
                    for (int i = regs.Length - 1; i >= 0; i--)
                        block.Operations.AddFirst(new Operation(Instruction.Copy,
                            OperandHelper.Register(regs[i]), OperandHelper.Argument(i)));
                }
                if (EndsWithReturn(block))
                {
                    for (int i = 0; i < outputs.Length; i++)
                        block.Operations.AddBefore(block.Operations.Last, new Operation(Instruction.Copy,
                            OperandHelper.Argument(inputs.Length + i), OperandHelper.Register(outputs[i])));
                }
            }
            return new FunctionRegisterUsage(inputs, outputs);
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    // Operand.Value carries the packed register class and index across the ABI.
    crate::pinned(
        &shader.join("IntermediateRepresentation/Operand.cs"),
        "b9a82b4d57695b7e19d85dc4a119878ceabe7e997e4d54848ad90024bf914507",
    )?;
    crate::pinned(
        &shader.join("Decoders/RegisterType.cs"),
        "60cc2d9b2a29a34b91937d1be79c3f70f215a7d32c0be90523fa66c815327a4e",
    )?;
    let path = shader.join("Translation/RegisterUsage.cs");
    let source = crate::pinned(
        &path,
        "5df21df3ffcfa7c2cf4a6828f5a70ba5222a09e362071709057c7fd37de520c1",
    )?;
    let at = |name: &str| {
        source
            .find(name)
            .context("Missing register usage declaration")
    };
    let mut bridge = source[..at("        private const int RegsCount")?].replace(
        "using System.Numerics;",
        "using System.Runtime.InteropServices;",
    );
    bridge.push_str(
        &source[at("        public readonly struct FunctionRegisterUsage")?
            ..at("        public static FunctionRegisterUsage RunPass")?],
    );
    bridge.push_str(PASS);
    bridge.push_str(
        &source[at("        public static void FixupCalls")?
            ..at("        private static bool StartsWith")?],
    );
    bridge.push_str(&source[at("        private static bool EndsWithReturn")?..]);
    fs::write(path, bridge)?;
    Ok(())
}
