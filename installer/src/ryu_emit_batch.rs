// SPDX-License-Identifier: MIT
//! Pass independent instruction words to Rust once per decoded function.
//! Advance the replay cursor before any predicate can skip an instruction.
use anyhow::{Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"
        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_emit_batch")]
        private static extern int EmitBatch(ref ulong ops, int count, ref int output, int capacity);

        private int[] _plans;
        private int _index;
        public ReadOnlySpan<int> Plan => _plans.AsSpan(_plans[_index], _plans[_index + 1] - _plans[_index]);
        public void AdvancePlan() => _index++;

        public void PreparePlans(Block[] blocks)
        {
            int count = 0;
            foreach (var block in blocks) count = checked(count + block.OpCodes.Count);
            if (count == 0) return;
            _index = -1;
            ulong[] rented = null;
            Span<ulong> input = count <= 96 ? stackalloc ulong[3 * count]
                : (rented = ArrayPool<ulong>.Shared.Rent(checked(3 * count)));
            try
            {
                int i = 0;
                foreach (var block in blocks)
                foreach (var op in block.OpCodes)
                {
                    input[i++] = op.IsAmpere ? ulong.MaxValue : op.Row;
                    input[i++] = op.RawOpCode;
                    input[i++] = op.RawOpCodeHi;
                }
                int size = checked(17 * count + 1);
                while (true)
                {
                    _plans = ArrayPool<int>.Shared.Rent(size);
                    size = EmitBatch(ref input[0], count, ref _plans[0], _plans.Length);
                    if (size <= count) throw new InvalidOperationException("Invalid shader instruction batch.");
                    if (size <= _plans.Length) break;
                    ReleasePlans();
                }
            }
            finally
            {
                if (rented != null) ArrayPool<ulong>.Shared.Return(rented);
            }
        }

        public void ReleasePlans()
        {
            if (_plans != null) ArrayPool<int>.Shared.Return(_plans);
            _plans = null;
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let root = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (name, pin) in [
        (
            "InstOp",
            "fbdc111a58fb7ebb48c430b28cdd54bc10e9243e057e26456713268ff7bca13e",
        ),
        (
            "InstTable",
            "c7ce8221e232a12a1030ce75e3201e14599fbd8d831fa2a95c4929e1bf961d8e",
        ),
        (
            "Block",
            "3740b94bb1944eeab6f036220a08516fe3a610b9cad64d8af8c4c7977dbcd7cc",
        ),
        (
            "DecodedFunction",
            "3a8d907bbc0185282e2f166542b57e6878575649be2c44a4e65cc1ce2ee722c9",
        ),
    ] {
        crate::pinned(&root.join(format!("Decoders/{name}.cs")), pin)?;
    }
    let translator = root.join("Translation/Translator.cs");
    let context = root.join("Translation/EmitterContext.cs");
    let mut src = crate::pinned(
        &translator,
        "10eec118bb278e84057e618a8043ea182eac123189f165d43d5acfb2b3bbc5e7",
    )?;
    let mut bridge = crate::pinned(
        &context,
        "f48bf1c6a568fd3f00f64dab95bffd214a2695b9f40e6203e67f63efd2403fcf",
    )?;
    let begin = "                foreach (Block block in function.Blocks)\n                {\n                    context.CurrBlock";
    let end = "                functions[index] = new(context.GetOperations());";
    let cursor = "                InstOp op = block.OpCodes[opIndex];";
    let anchor = "        public int OperationsCount => _operations.Count;";
    ensure!(
        src.matches(begin).count() == 1
            && src.matches(end).count() == 1
            && src.matches(cursor).count() == 2
            && bridge.matches(anchor).count() == 1,
        "Unexpected shader emission loop"
    );
    let start = src.find(begin).unwrap();
    let stop = src.find(end).unwrap();
    ensure!(start < stop, "Unexpected shader emission order");
    let mut blocks = String::from(
        "                try\n                {\n                    context.PreparePlans(function.Blocks);\n",
    );
    for line in src[start..stop].trim_end().lines() {
        if !line.is_empty() {
            blocks.push_str("    ");
        }
        blocks.push_str(line);
        blocks.push('\n');
    }
    blocks.push_str("                }\n                finally\n                {\n                    context.ReleasePlans();\n                }\n\n");
    src.replace_range(start..stop, &blocks);
    src = src.replace(
        cursor,
        &format!("{cursor}\n                context.AdvancePlan();"),
    );
    bridge = bridge.replace(anchor, &format!("{anchor}\n{BRIDGE}"));
    let get = bridge
        .find("        public T GetOp<T>()")
        .ok_or_else(|| anyhow::anyhow!("Missing raw Maxwell cast"))?;
    let add = bridge
        .find("        public Operand Add(Instruction")
        .ok_or_else(|| anyhow::anyhow!("Missing IR emitter"))?;
    ensure!(get < add, "Unexpected Maxwell emitter order");
    bridge.replace_range(get..add, "");
    bridge = bridge.replace("using System.Runtime.CompilerServices;\n", "");
    bridge.insert_str(0, "using System.Buffers;\n");
    fs::write(context, bridge)?;
    fs::write(translator, src)?;
    Ok(())
}
