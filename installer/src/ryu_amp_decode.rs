// SPDX-License-Identifier: MIT
//! Materialize the Rust Ampere graph in Ryujinx's existing emitter types.
//! Apply after ryu_decoder and ryu_ampere on the disposable pinned export.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_amp_decode")]
        private static extern int AmpereGraph(
            ref byte code, int bytes, ulong start, ref byte constants, int constantBytes,
            ref ushort slots, int slotCount, ref ulong entries, int count, int rt,
            ref ulong output, int capacity);

        public static DecodedProgram DecodeAmpere(
            ShaderDefinitions definitions, IGpuAccessor gpuAccessor, ulong startAddress,
            IReadOnlyList<ulong> entryPoints = null, bool returnToDriver = false,
            IReadOnlySet<ulong> anyHitEntries = null)
        {
            ulong[] entries = entryPoints as ulong[] ?? entryPoints?.ToArray() ?? [];
            if (returnToDriver && (entries.Length == 0 || entries.Any(x => (x & 15) != 0)))
                throw new ArgumentException("RT decoding needs aligned native entry points.");

            // The offline accessor exposes the entire contiguous code image.
            ReadOnlySpan<byte> code = MemoryMarshal.AsBytes(gpuAccessor.GetCode(0, AmpereInstSize));
            ReadOnlySpan<ushort> slots = AmpereTable.Index;
            int bytes = gpuAccessor.QueryConstantBuffer1Size();
            Span<byte> constants = bytes <= 1024 ? stackalloc byte[bytes] : new byte[bytes];
            for (int i = 0; i <= bytes - 4; i += 4)
                BitConverter.TryWriteBytes(constants[i..], gpuAccessor.ConstantBuffer1Read(i));
            if (bytes > 4 && (bytes & 3) != 0)
                BitConverter.TryWriteBytes(constants[^4..], gpuAccessor.ConstantBuffer1Read(bytes - 4));

            Span<ulong> graph = stackalloc ulong[256];
            while (true)
            {
                int length = AmpereGraph(ref MemoryMarshal.GetReference(code), code.Length, startAddress,
                    ref MemoryMarshal.GetReference(constants), bytes, ref MemoryMarshal.GetReference(slots), slots.Length,
                    ref MemoryMarshal.GetArrayDataReference(entries), entries.Length, returnToDriver ? 1 : 0,
                    ref MemoryMarshal.GetReference(graph), graph.Length);
                if (length == -2) throw new ArgumentException("Can't split at right block address.");
                if (length < 0) throw new InvalidOperationException(length switch
                {
                    -3 => "An RT instruction address is unaligned or overflowing.",
                    -4 => "An RT control-flow path reaches missing or truncated code.",
                    -5 => "An RT direct branch address overflows.",
                    -6 => "An RT direct branch target is unaligned.",
                    _ => "Invalid Ampere graph."
                });
                if (length <= graph.Length) { graph = graph[..length]; break; }
                graph = new ulong[length];
            }

            Context context = new(gpuAccessor);
            int pos = 0;
            int cb1Size = (int)graph[pos++];
            ulong indexed = graph[pos++];
            if ((indexed & 1) != 0) definitions.EnableInputIndexing();
            if ((indexed & 2) != 0) definitions.EnableOutputIndexing();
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
                // Blocks are addressed by sorted index but populated in scan order.
                for (int i = 0; i < blocks.Length; i++)
                {
                    Block b = blocks[(int)graph[pos++]];
                    b.EndAddress = graph[pos++];
                    ulong pc = graph[pos++];
                    int count = (int)graph[pos++];
                    b.OpCodes.EnsureCapacity(count);
                    for (int j = 0; j < count; j++, pc += AmpereInstSize)
                    {
                        var pair = MemoryMarshal.Cast<byte, ulong>(code.Slice((int)(startAddress + pc), AmpereInstSize));
                        var op = AmpereTable.GetOp(pc, pair[0], pair[1]);
                        if (returnToDriver) RayTracingControlFlow.ValidateInstruction(op, anyHit);
                        context.Record(definitions, true, pair[0], pair[1]);
                        b.OpCodes.Add(op);
                    }
                    for (int n = (int)graph[pos++]; n > 0; n--)
                        b.Predecessors.Add(blocks[(int)graph[pos++]]);
                    for (int n = (int)graph[pos++]; n > 0; n--)
                        b.Successors.Add(blocks[(int)graph[pos++]]);
                }
                function.SetBlocks(blocks);
            }
            if (pos != graph.Length) throw new InvalidOperationException("Invalid Ampere graph extent.");
            context.Finish(definitions, true);
            return new DecodedProgram(functions[0], byAddress, context.AttributeUsage, context.UsedFeatures,
                                      context.ClipDistancesWritten, cb1Size);
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let path = dir.join("Decoders/DecoderAmpere.cs");
    let src = pinned(
        &path,
        "9f603b26cb9786b144e185d4f711b158321b517a5a8d0abea4e08abb9bf8a236",
    )?;
    pinned(
        &dir.join("Decoders/Block.cs"),
        "6526b2eca36b2c521957cb5a3bcf019f36d0426bd49938218e30d153f233dae9",
    )?;
    let table = dir.join("Instructions/InstEmitAmpere.cs");
    let rows = pinned(
        &table,
        "15edc63e2d43abe49a83bb892a4b74a6382b9838495d35debc09b1e4175b50fe",
    )?;
    let old = "private static ReadOnlySpan<ushort> Index";
    ensure!(
        rows.matches(old).count() == 1,
        "Unexpected Ampere dispatch visibility"
    );
    let section = |start: &str, end: &str| -> Result<&str> {
        let at = src.find(start).context("Missing Ampere decoder method")?;
        let len = src[at..]
            .find(end)
            .context("Missing Ampere decoder boundary")?;
        Ok(&src[at..at + len])
    };
    let prefix = section(
        "using Ryujinx.",
        "        public static DecodedProgram DecodeAmpere(",
    )?;
    let jump = section(
        "        // The CALLs that are jumps",
        "        private static DecodedProgram DecodeAmpere(",
    )?;
    let helpers = section(
        "        // The target of BRA",
        "        private static void FillBlockAmpere(",
    )?;
    fs::write(
        table,
        rows.replace(old, "internal static ReadOnlySpan<ushort> Index"),
    )?;
    fs::write(
        path,
        format!(
            "using System.Runtime.InteropServices;\n{prefix}{BRIDGE}{jump}{helpers}    }}\n}}\n"
        ),
    )?;
    Ok(())
}
