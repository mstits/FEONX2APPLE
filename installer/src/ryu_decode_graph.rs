// SPDX-License-Identifier: MIT
//! Share graph materialization across both shader architectures after the
//! older decoder adapters have run. Rust owns flow and usage discovery.

use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_decode_graph")]
        private static extern int Graph(
            ref byte code, int bytes, ulong start, ref byte constants, int constantBytes,
            ref ushort slots, int slotCount, ref uint rows, int rowCount,
            ref ulong entries, int entryCount, ref int outputs, int outputCount, uint stage,
            int mode, ref ulong output, int capacity);

        public static DecodedProgram Decode(ShaderDefinitions definitions, IGpuAccessor gpuAccessor, ulong startAddress)
            => ReadGraph(definitions, gpuAccessor, startAddress, 0, [], null);

        private static DecodedProgram ReadGraph(ShaderDefinitions definitions, IGpuAccessor gpuAccessor,
            ulong startAddress, int mode, ulong[] entries, IReadOnlySet<ulong> anyHitEntries)
        {
            bool ampere = mode != 0;
            ReadOnlySpan<byte> code = ampere ? MemoryMarshal.AsBytes(gpuAccessor.GetCode(0, AmpereInstSize))
                                             : gpuAccessor.OfflineCode;
            ReadOnlySpan<byte> constants = gpuAccessor.OfflineConstants;
            ReadOnlySpan<ushort> slots = ampere ? AmpereTable.Index : InstTable.Index;
            ReadOnlySpan<uint> rows = ampere ? default : InstTable.Metadata;
            ReadOnlySpan<int> outputs = definitions.OutputWords;
            Span<ulong> graph = stackalloc ulong[512];
            while (true)
            {
                int length = Graph(ref MemoryMarshal.GetReference(code), code.Length, startAddress,
                    ref MemoryMarshal.GetReference(constants), constants.Length,
                    ref MemoryMarshal.GetReference(slots), slots.Length,
                    ref MemoryMarshal.GetReference(rows), rows.Length,
                    ref MemoryMarshal.GetArrayDataReference(entries), entries.Length,
                    ref MemoryMarshal.GetReference(outputs), outputs.Length, (uint)definitions.Stage,
                    mode, ref MemoryMarshal.GetReference(graph), graph.Length);
                if (length == -2) throw new ArgumentException("Can't split at right block address.");
                if (length == -3 && !ampere) throw new IndexOutOfRangeException();
                if (length == -7) throw new ArgumentException("RT decoding needs aligned native entry points.");
                if (length < 0) throw new InvalidOperationException(length switch
                {
                    -3 => "An RT instruction address is unaligned or overflowing.",
                    -4 => "An RT control-flow path reaches missing or truncated code.",
                    -5 => "An RT direct branch address overflows.",
                    -6 => "An RT direct branch target is unaligned.",
                    _ => ampere ? "Invalid Ampere graph." : "Invalid Maxwell graph."
                });
                if (length <= graph.Length) { graph = graph[..length]; break; }
                graph = new ulong[length];
            }

            int pos = 0;
            int cb1Size = (int)graph[pos++];
            int priorIndexing = ampere ? (int)graph[pos++] : 0;
            // Replay only the missing C1 words for accessor diagnostics.
            if (!ampere)
            {
                for (int n = (int)graph[pos++]; n > 0; n--)
                {
                    int offset = (int)graph[pos++];
                    for (int k = (int)graph[pos++]; k > 0; k--, offset += 4)
                        gpuAccessor.ConstantBuffer1Read(offset);
                }
            }
            DecodedFunction[] functions = new DecodedFunction[(int)graph[pos++]];
            Dictionary<ulong, DecodedFunction> byAddress = new(functions.Length);
            for (int i = 0; i < functions.Length; i++)
            {
                var function = new DecodedFunction(graph[pos++]);
                functions[i] = function;
                byAddress.Add(function.Address, function);
            }
            foreach (var function in functions)
            {
                bool anyHit = anyHitEntries?.Contains(function.Address) == true;
                for (int n = (int)graph[pos++]; n > 0; n--)
                    function.AddCaller(functions[(int)graph[pos++]]);
                Block[] blocks = new Block[(int)graph[pos++]];
                for (int i = 0; i < blocks.Length; i++) blocks[i] = new Block(graph[pos++]);
                for (int i = 0; i < blocks.Length; i++)
                {
                    Block b = blocks[(int)graph[pos++]];
                    b.EndAddress = graph[pos++];
                    ulong pc = graph[pos++];
                    ulong flags = graph[pos++];
                    b.FallsThrough = ((flags >> 32) & 1) != 0;
                    int count = (int)flags;
                    b.OpCodes.EnsureCapacity(count);
                    if (ampere)
                    {
                        for (int j = 0; j < count; j++, pc += AmpereInstSize)
                        {
                            var pair = MemoryMarshal.Cast<byte, ulong>(code.Slice((int)(startAddress + pc), AmpereInstSize));
                            var op = AmpereTable.GetOp(pc, pair[0], pair[1]);
                            if (mode == 2) RayTracingControlFlow.ValidateInstruction(op, anyHit);
                            b.OpCodes.Add(op);
                        }
                    }
                    else
                    {
                        for (int j = 0; j < count; j++, pc += 8)
                        {
                            if ((pc & 31) == 0) pc += 8;
                            ulong raw = BitConverter.ToUInt64(code[(int)(startAddress + pc)..]);
                            b.OpCodes.Add(InstTable.GetOp(pc, raw));
                        }
                        for (int n = (int)(flags >> 33); n > 0; n--)
                            b.PushOpCodes.Add(new PushOpInfo(b.OpCodes[(int)graph[pos++]]));
                    }
                    for (int n = (int)graph[pos++]; n > 0; n--)
                        b.Predecessors.Add(blocks[(int)graph[pos++]]);
                    for (int n = (int)graph[pos++]; n > 0; n--)
                        b.Successors.Add(blocks[(int)graph[pos++]]);
                }
                if (!ampere)
                {
                    for (int n = (int)graph[pos++]; n > 0; n--)
                    {
                        ulong source = graph[pos++];
                        PushOpInfo push = blocks[(int)(source >> 32)].PushOpCodes[(int)source];
                        Block consumer = blocks[(int)graph[pos++]];
                        consumer.SyncTargets.Add(push.Op.Address, new SyncTarget(push, consumer.SyncTargets.Count));
                        push.Consumers.Add(consumer, Local());
                    }
                }
                function.SetBlocks(blocks);
            }

            AttributeUsage usage = new(gpuAccessor);
            ulong summary = graph[pos++];
            int indexed = (int)(summary >> 40);
            if (((indexed | priorIndexing) & 1) != 0) definitions.EnableInputIndexing();
            if (((indexed | priorIndexing) & 2) != 0) definitions.EnableOutputIndexing();
            if ((indexed & 1) != 0) usage.SetAllInputUserAttributes();
            if ((indexed & 2) != 0) usage.SetAllOutputUserAttributes();
            for (int n = (int)graph[pos++]; n > 0; n--)
            {
                int bit = (int)graph[pos++];
                usage.SetInputUserAttribute(bit / 4, bit % 4);
            }
            for (int n = (int)graph[pos++]; n > 0; n--)
                usage.SetOutputUserAttribute((int)graph[pos++]);
            for (int n = (int)graph[pos++]; n > 0; n--)
                usage.SetInputUserAttributePerPatch((int)graph[pos++]);
            for (int n = (int)graph[pos++]; n > 0; n--)
                usage.SetOutputUserAttributePerPatch((int)graph[pos++]);
            if (pos != graph.Length) throw new InvalidOperationException("Invalid decoder graph extent.");
            return new DecodedProgram(functions[0], byAddress, usage, (FeatureFlags)(uint)summary,
                                      (byte)(summary >> 32), cb1Size);
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader/Decoders");
    let decoder = dir.join("Decoder.cs");
    let ampere = dir.join("DecoderAmpere.cs");
    let block = dir.join("Block.cs");
    let src = pinned(
        &decoder,
        "637eaa802a01769829688570808b58f7e104d5ea8f32831624ae9c3e6a8ba9b4",
    )?;
    let amp = pinned(
        &ampere,
        "e7c8c8b42acc431764f49b704f8f0aebbec8b02c8c91a131ba3c13e9ea7d8735",
    )?;
    let blocks = pinned(
        &block,
        "3740b94bb1944eeab6f036220a08516fe3a610b9cad64d8af8c4c7977dbcd7cc",
    )?;
    let header = src
        .split_once("        private class Context")
        .context("Decoder context")?
        .0
        .replace(
            "using System.Linq;\nusing System.Numerics;\nusing System.Runtime.CompilerServices;",
            "using Ryujinx.Graphics.Shader.Instructions;",
        );
    let tail = &src[src
        .find("        public static bool IsPopBranch")
        .context("Pop branch helper")?..];
    let mut amp = amp.replace(
        "using System.Runtime.InteropServices;\nusing Ryujinx.Graphics.Shader.Instructions;\n",
        "",
    );
    let start = amp
        .find("        [DllImport(")
        .context("Ampere graph import")?;
    let end = amp
        .find("        public static DecodedProgram DecodeAmpere(")
        .context("Ampere decoder")?;
    amp.replace_range(start..end, "");
    let start = amp
        .find("            if (returnToDriver")
        .context("Ampere graph body")?;
    let end = amp
        .find("        // The CALLs")
        .context("Ampere call helpers")?;
    amp.replace_range(start..end, "            return ReadGraph(definitions, gpuAccessor, startAddress, returnToDriver ? 2 : 1, entries, anyHitEntries);\n        }\n\n");
    amp.truncate(
        amp.find("        // Whether execution")
            .context("Ampere branch classifier")?,
    );
    amp.push_str("    }\n}\n");
    let mut blocks = blocks
        .split_once("        public bool HasNext()")
        .context("Block fallthrough")?
        .0
        .to_owned();
    blocks.push_str("        public bool FallsThrough { get; set; }\n        public bool HasNext() => FallsThrough;\n    }\n}\n");
    fs::write(decoder, format!("{header}{BRIDGE}{tail}"))?;
    fs::write(ampere, amp)?;
    fs::write(block, blocks)?;
    Ok(())
}
