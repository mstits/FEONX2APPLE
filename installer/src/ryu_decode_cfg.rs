// SPDX-License-Identifier: MIT
//! Materialize the Rust Maxwell graph in the pinned offline exporter.
//! Apply after ryu_decoder, ryu_job, ryu_opcode and ryu_amp_decode.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [DllImport("feo_ryu", EntryPoint = "feo_ryu_decode_cfg")]
        private static extern int MaxwellGraph(
            ref byte code, int bytes, ulong start, ref byte constants, int constantBytes,
            ref ushort slots, int slotCount, ref uint rows, int rowCount,
            ref ulong output, int capacity);

        public static DecodedProgram Decode(ShaderDefinitions definitions, IGpuAccessor gpuAccessor, ulong startAddress)
        {
            ReadOnlySpan<byte> code = gpuAccessor.OfflineCode;
            ReadOnlySpan<byte> constants = gpuAccessor.OfflineConstants;
            ReadOnlySpan<ushort> slots = InstTable.Index;
            ReadOnlySpan<uint> rows = InstTable.Metadata;
            Span<ulong> graph = stackalloc ulong[512];
            while (true)
            {
                int length = MaxwellGraph(ref MemoryMarshal.GetReference(code), code.Length, startAddress,
                    ref MemoryMarshal.GetReference(constants), constants.Length,
                    ref MemoryMarshal.GetReference(slots), slots.Length,
                    ref MemoryMarshal.GetReference(rows), rows.Length,
                    ref MemoryMarshal.GetReference(graph), graph.Length);
                if (length == -2) throw new ArgumentException("Can't split at right block address.");
                if (length == -3) throw new IndexOutOfRangeException();
                if (length < 0) throw new InvalidOperationException("Invalid Maxwell graph.");
                if (length <= graph.Length) { graph = graph[..length]; break; }
                graph = new ulong[length];
            }

            Context context = new(gpuAccessor);
            int pos = 0;
            int cb1Size = (int)graph[pos++];
            // Preserve accessor notes for missing constant-buffer words.
            for (int n = (int)graph[pos++]; n > 0; n--)
            {
                int offset = (int)graph[pos++];
                for (int k = (int)graph[pos++]; k > 0; k--, offset += 4)
                    gpuAccessor.ConstantBuffer1Read(offset);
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
                for (int n = (int)graph[pos++]; n > 0; n--)
                    function.AddCaller(functions[(int)graph[pos++]]);
                Block[] blocks = new Block[(int)graph[pos++]];
                for (int i = 0; i < blocks.Length; i++) blocks[i] = new Block(graph[pos++]);
                Dictionary<ulong, PushOpInfo> pushes = null;
                // Populate in scan order, using sorted indices for graph edges.
                for (int i = 0; i < blocks.Length; i++)
                {
                    Block b = blocks[(int)graph[pos++]];
                    b.EndAddress = graph[pos++];
                    ulong pc = graph[pos++];
                    int count = (int)graph[pos++];
                    b.OpCodes.EnsureCapacity(count);
                    for (int j = 0; j < count; j++, pc += 8)
                    {
                        if ((pc & 31) == 0) pc += 8;
                        ulong raw = BitConverter.ToUInt64(code[(int)(startAddress + pc)..]);
                        InstOp op = InstTable.GetOp(pc, raw);
                        context.Record(definitions, false, raw, (ulong)op.Name | (ulong)(op.Props & InstProps.TexB));
                        if (op.Name is InstName.Pbk or InstName.Pcnt or InstName.Ssy)
                        {
                            b.AddPushOp(op);
                            (pushes ??= new()).Add(pc, b.PushOpCodes[^1]);
                        }
                        b.OpCodes.Add(op);
                    }
                    for (int n = (int)graph[pos++]; n > 0; n--)
                        b.Predecessors.Add(blocks[(int)graph[pos++]]);
                    for (int n = (int)graph[pos++]; n > 0; n--)
                        b.Successors.Add(blocks[(int)graph[pos++]]);
                }
                for (int n = (int)graph[pos++]; n > 0; n--)
                {
                    PushOpInfo push = pushes[graph[pos++]];
                    Block consumer = blocks[(int)graph[pos++]];
                    consumer.SyncTargets.Add(push.Op.Address, new SyncTarget(push, consumer.SyncTargets.Count));
                    push.Consumers.Add(consumer, Local());
                }
                function.SetBlocks(blocks);
            }
            if (pos != graph.Length) throw new InvalidOperationException("Invalid Maxwell graph extent.");
            context.Finish(definitions, false);
            return new DecodedProgram(functions[0], byAddress, context.AttributeUsage, context.UsedFeatures,
                                      context.ClipDistancesWritten, cb1Size);
        }

"#;

const METADATA: &str = r#"        // Share exactly the same opcode classification with the native graph.
        internal static readonly uint[] Metadata = Array.ConvertAll(Rows,
            static row => (uint)row.Name | ((uint)row.Props << 8));

        internal static ReadOnlySpan<ushort> Index"#;

const SPANS: &str = r#"

        // The offline exporter overrides both with direct backing spans.
        ReadOnlySpan<byte> OfflineCode => System.Runtime.InteropServices.MemoryMarshal.AsBytes(GetCode(0, 0));
        ReadOnlySpan<byte> OfflineConstants
        {
            get
            {
                int length = QueryConstantBuffer1Size();
                if (length == 0) return default;
                byte[] data = new byte[length];
                for (int i = 0; i <= length - 4; i += 4)
                    BitConverter.TryWriteBytes(data.AsSpan(i), ConstantBuffer1Read(i));
                if (length > 4 && (length & 3) != 0)
                    BitConverter.TryWriteBytes(data.AsSpan(length - 4), ConstantBuffer1Read(length - 4));
                return data;
            }
        }"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let decoder = dir.join("Decoders/Decoder.cs");
    let src = pinned(
        &decoder,
        "f66b6205059b21eaeaab348d6cebc5239b061d47db19ebc31ae8c21128731b53",
    )?;
    let table = dir.join("Decoders/InstTable.cs");
    let rows = pinned(
        &table,
        "67cb02935573b69006456be1bcf75f5cc2e5b2c37986f35fbe2ae79a748ed84a",
    )?;
    let interface = dir.join("IGpuAccessor.cs");
    let api = pinned(
        &interface,
        "8bd84779d2b3b46acd02d472c983602933b62f59a12aeaaa8f0eb48725bb919d",
    )?;
    let accessor = tree.join("dm/gfx/tools/dmsh_xlate/Program.cs");
    let program = pinned(
        &accessor,
        "b57d08ea4bdc7ecb28459d7e269768adf010ef6ef53ab52bc0c1110fe9bec319",
    )?;
    // Neither Rust decoder needs the managed split helper. Verify the
    // Ampere replacement is in place before removing it.
    let block = dir.join("Decoders/Block.cs");
    let mut blocks = pinned(
        &block,
        "6526b2eca36b2c521957cb5a3bcf019f36d0426bd49938218e30d153f233dae9",
    )?;
    let split = blocks
        .find("        public void Split(")
        .context("Missing block split")?;
    let last = blocks
        .find("        public InstOp GetLastOp(")
        .context("Missing block accessor")?;
    ensure!(split < last, "Unexpected block method order");
    blocks.replace_range(split..last, "");
    // InstName, InstProps, RegisterConsts and InstDecoders are pinned by ryu_decoder.
    for (file, digest) in [
        (
            "Decoders/DecoderAmpere.cs",
            "e7c8c8b42acc431764f49b704f8f0aebbec8b02c8c91a131ba3c13e9ea7d8735",
        ),
        (
            "Decoders/InstOp.cs",
            "fbdc111a58fb7ebb48c430b28cdd54bc10e9243e057e26456713268ff7bca13e",
        ),
        (
            "Decoders/DecodedFunction.cs",
            "3a8d907bbc0185282e2f166542b57e6878575649be2c44a4e65cc1ce2ee722c9",
        ),
    ] {
        pinned(&dir.join(file), digest)?;
    }
    let part = |start: &str, end: &str| -> Result<&str> {
        let at = src.find(start).context("Missing Maxwell decoder method")?;
        let len = src[at..]
            .find(end)
            .context("Missing Maxwell decoder boundary")?;
        Ok(&src[at..at + len])
    };
    let prefix = part(
        "using System.Runtime.InteropServices;",
        "            public int Cb1DataSize",
    )?;
    let usage = part(
        "            [InlineArray(32)]",
        "        public static DecodedProgram Decode(",
    )?;
    let branch = part(
        "        public static bool IsUnconditionalBranch(",
        "        private static bool FindBrxTargets(",
    )?;
    let pop = part(
        "        public static bool IsPopBranch(",
        "        private static MergeType GetMergeTypeFromPush(",
    )?;
    let ctor = "            public Context(IGpuAccessor gpuAccessor) => AttributeUsage = new(gpuAccessor);";
    let index = "        private static ReadOnlySpan<ushort> Index";
    let api_anchor = "        ReadOnlySpan<ulong> GetCode(ulong address, int minimumSize);";
    let data_anchor = "        readonly byte[] _c1;";
    ensure!(
        rows.matches(index).count() == 1
            && api.matches(api_anchor).count() == 1
            && program.matches(data_anchor).count() == 1,
        "Unexpected Maxwell accessor layout"
    );
    let spans = format!("{api_anchor}{SPANS}");
    let buffers = format!(
        "{data_anchor}\n        public ReadOnlySpan<byte> OfflineCode => _code;\n        public ReadOnlySpan<byte> OfflineConstants => _c1;"
    );
    fs::write(block, blocks)?;
    fs::write(table, rows.replace(index, METADATA))?;
    fs::write(interface, api.replace(api_anchor, &spans))?;
    fs::write(accessor, program.replace(data_anchor, &buffers))?;
    fs::write(
        decoder,
        format!("{prefix}{ctor}\n\n{usage}{BRIDGE}{branch}{pop}    }}\n}}\n"),
    )?;
    Ok(())
}
