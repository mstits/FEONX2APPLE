// SPDX-License-Identifier: MIT
//! Bind the pinned nxnative/Ryujinx raw-memory helpers to the Rust emitter.
//! Adapted from Ryujinx Team and Contributors (MIT).
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_gmem")]
        private static extern int PlanGmem(ref int request, int size, ref int output, int capacity);

        private enum GmemHelper { Raw, Find, Base, Invariant, Offset }

        // Materialize a whole Rust helper. Use the ordinary Operation constructors
        // so assignments, uses and the four-result leaf load retain IR identity.
        private static Function GmemFunction(GmemHelper helper, string name,
            int map = 0, int find = 0, int[] memory = null, int flags = 0,
            Instruction inst = 0, StorageKind kind = 0, int lanes = 1,
            int vector = 0, int log = 0, bool returns = true)
        {
            Span<int> request = stackalloc int[15]
            {
                (int)helper, (int)inst, (int)kind, lanes, flags, map, log, find, vector,
                0, 0, 0, 0, 0, 0
            };
            if (memory != null) memory.AsSpan().CopyTo(request[9..]);
            Span<int> words = stackalloc int[2048];
            int length = PlanGmem(ref request[0], request.Length, ref words[0], words.Length);
            if (length < 2 || length > words.Length)
                throw new InvalidOperationException("Invalid raw memory helper plan");
            words = words[..length];
            int argc = words[0];
            Operand[] slots = new Operand[words[1] + 1];
            for (int i = 0; i < argc; i++) slots[i + 1] = Argument(i);
            EmitterContext context = new();
            for (int p = 2; p < length;)
            {
                int code = words[p++];
                int dst = words[p++];
                Operand dest = dst < 0 ? (slots[-dst] ??= Label())
                    : dst == 0 ? null : (slots[dst] ??= Local());
                Operand[] sources = new Operand[(code >> 16) & 255];
                for (int i = 0; i < sources.Length; i++)
                {
                    int id = words[p++];
                    sources[i] = id == 0 ? Const(words[p++]) : slots[id];
                }
                Operation op = new((Instruction)(code & 255), (StorageKind)((code >> 8) & 255), dest, sources);
                if ((code & (1 << 24)) != 0)
                    op.AppendDests([slots[dst + 1] = Local(), slots[dst + 2] = Local(), slots[dst + 3] = Local()]);
                context.Add(op);
            }
            return new(ControlFlowGraph.Create(context.GetOperations()).Blocks, name, returns, argc, 0);
        }

"#;

fn replace(text: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let from = text
        .find(start)
        .with_context(|| format!("Missing raw memory start {start}"))?;
    let len = text[from..]
        .find(end)
        .with_context(|| format!("Missing raw memory end {end}"))?;
    text.replace_range(from..from + len, body);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    // Numeric IR ordinals cross the native boundary in both directions.
    for (file, digest) in [
        (
            "Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
    ] {
        crate::pinned(
            &shader.join("IntermediateRepresentation").join(file),
            digest,
        )?;
    }
    let dir = shader.join("Translation/Optimizations");
    let main = dir.join("GlobalToStorage.cs");
    let unified = dir.join("GlobalToStorage.UnifiedGmem.cs");
    let mut source = crate::pinned(
        &main,
        "7e6418bc136f2a4453bee2d3e001d35055c8e64aea504d6183608cb209491fbe",
    )?;
    let mut helpers = crate::pinned(
        &unified,
        "c343dbc2070d6ff163b0d42a46ae941c03df3ec40ab970f3e02f0a6a0f557752",
    )?;
    replace(
        &mut source,
        "            int baseArgs = 2;",
        "            functionId = hoistedHdr",
        r#"            bool returnsValue = operation.Dest != null;
            int flags = (fastInvBase ? 1 : 0) | (hoistedHdr ? 2 : 0) | (returnsValue ? 4 : 0);
            string rawSuffix = (vectorCount > 1 ? $"RawV{vectorCount}" : "Raw") + (fastInvBase ? "F" : string.Empty) + (hoistedHdr ? "H" : string.Empty);
            Function function = GmemFunction(GmemHelper.Raw,
                GetFunctionName(operation, isMultiTarget: true, []) + rawSuffix,
                mapBinding, GetRawFindFunction(gtsContext, mapBinding),
                flags: flags, inst: operation.Inst, kind: operation.StorageKind, lanes: vectorCount,
                vector: operation.Inst == Instruction.Load && vectorCount > 1 ? resourceManager.GetRawVectorMemory() : 0,
                log: logBinding, returns: returnsValue);

"#,
    )?;
    replace(
        &mut source,
        "            EmitterContext context = new();\n\n            Operand addrLow = Argument(0);\n            Operand addrHigh = Argument(1);\n            Operand radixWordOff",
        "            return gtsContext.RawFindFunction =",
        "            Function function = GmemFunction(GmemHelper.Find, \"dmsh_raw_find\", mapBinding);\n",
    )?;
    replace(
        &mut source,
        "            EmitterContext context = new();\n            Operand startLo = Argument(0);",
        "            int fnId = gtsContext.AddRawHelperFunction(function);",
        r#"            Function function = GmemFunction(GmemHelper.Base,
                fastInvBase ? "dmsh_raw_base_fast" : "dmsh_raw_base",
                map: mapBinding, memory: resourceManager.GetRawBaseMemory(),
                find: GetRawFindFunction(gtsContext, mapBinding), flags: fastInvBase ? 1 : 0);
"#,
    )?;
    replace(
        &mut source,
        "        private static Operand EmitSmallIntExtract(",
        "        // Zero-call inline load helper",
        "",
    )?;
    replace(
        &mut source,
        "            bool isSmall = IsSmallInt(kind);\n            int accessBytes = RawAccessBytes(kind, vectorCount);",
        "            id = gtsContext.AddRawHelperFunction(function);",
        r#"            string name = "LoadRawOff" + RawKindSuffix(kind, vectorCount) + (guarded ? "_g" : string.Empty);
            Function function = GmemFunction(GmemHelper.Offset, name, kind: kind, lanes: vectorCount,
                flags: guarded ? 8 : 0, vector: vectorCount > 1 ? resourceManager.GetRawVectorMemory() : 0);
"#,
    )?;
    replace(
        &mut helpers,
        "        private static Operand LoadMapWord(",
        "        private readonly struct UnifiedHdr",
        BRIDGE,
    )?;
    replace(
        &mut helpers,
        "            public Operand L1BaseLo =>",
        "            public UnifiedHdr(",
        "\n",
    )?;
    replace(
        &mut helpers,
        "        private static UnifiedHdr LoadUnifiedHdr(",
        "        private static (Operand Lo, Operand Hi) EmitReconstructBindlessBase(",
        "",
    )?;
    replace(
        &mut helpers,
        "        private static void StoreRawBaseMem(",
        "        private static (Operand V0,",
        "",
    )?;
    replace(
        &mut helpers,
        "        // Bit-exact check",
        "        // Detect natural loops",
        "",
    )?;
    replace(
        &mut helpers,
        "            EmitterContext context = new();\n            Operand baseLo = Argument(0);",
        "            return gtsContext.RawInvBaseFunction =",
        r#"            Function function = GmemFunction(GmemHelper.Invariant, "dmsh_raw_inv_base",
                map: mapBinding, memory: resourceManager.GetRawBaseMemory(),
                find: GetRawFindFunction(gtsContext, mapBinding));
"#,
    )?;
    fs::write(main, source)?;
    fs::write(unified, helpers)?;
    Ok(())
}
