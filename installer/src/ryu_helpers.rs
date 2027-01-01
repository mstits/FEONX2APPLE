// SPDX-License-Identifier: MIT
//! Keep Ryujinx's managed helper cache and CFG construction. Rust emits the
//! complete ordered body once on each miss, including shared-memory retries.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"        public const string SharedFenceName = "dmsh_tg_fence";

        [System.Runtime.InteropServices.DllImport("feo_ryu", EntryPoint = "feo_ryu_helper")]
        private static extern int EmitHelper(int mode, int kind, int stage, int id, ref int words, int capacity);

        private Function GenerateFunction(HelperFunctionName name) => Build(0, name, 0);
        private Function GenerateFunction(HelperFunctionName name, int id) => Build(1, name, id);
        private Function GenerateShuffleFunction(HelperFunctionName name, int size) => Build(2, name, size);

        private Function Build(int mode, HelperFunctionName kind, int id)
        {
            Span<int> words = stackalloc int[kind == HelperFunctionName.Hmma16816F16 ? 2048 : 192];
            int length = EmitHelper(mode, (int)kind, (int)_stage, id, ref words[0], words.Length);
            if (length == -1) throw new ArgumentException($"Invalid function name {kind}");
            if (length < 5 || length > words.Length) throw new InvalidOperationException("Invalid shader helper plan");
            words = words[..length];
            int inputs = words[0], outputs = words[1];
            if (kind == HelperFunctionName.Hmma16816F16 && inputs != TensorPass.HmmaInArguments)
                throw new InvalidOperationException("Invalid tensor helper arity");
            Operand[] slots = new Operand[words[3] + 1];
            for (int i = 0; i < inputs + outputs; i++) slots[i + 1] = Argument(i);
            Operation[] operations = new Operation[words[4]];
            int pos = 5;
            for (int i = 0; i < operations.Length; i++)
            {
                int code = words[pos++], dst = words[pos++];
                var inst = (Instruction)(code & 0x300ff);
                var storage = (StorageKind)((code >> 8) & 255);
                Operand dest = dst < 0 ? (slots[-dst] ??= Label()) : dst == 0 ? null : (slots[dst] ??= Local());
                Operand[] sources = new Operand[code >> 20];
                for (int j = 0; j < sources.Length; j++)
                {
                    int value = words[pos++];
                    sources[j] = value == 0 ? Const(words[pos++]) : value < 0 ? Argument(-value - 1) : slots[value];
                }
                operations[i] = (code & (1 << 18)) == 0
                    ? new Operation(inst, storage, dest, sources)
                    : new Operation(inst, 1, dest, sources);
            }
            if (pos != length) throw new InvalidOperationException("Invalid shader helper extent");
            // The Metal rewrite recognizes these exact helper names.
            string name = kind switch
            {
                HelperFunctionName.SharedAtomicMaxS32 => $"SharedAtomicMax_{id}",
                HelperFunctionName.SharedAtomicMinS32 => $"SharedAtomicMin_{id}",
                HelperFunctionName.SharedStore8 => $"dmsh_shared_store8_{id}",
                HelperFunctionName.SharedStore16 => $"dmsh_shared_store16_{id}",
                HelperFunctionName.Hmma16816F16 => "dmsh_hmma16816_f16",
                HelperFunctionName.SharedFence => SharedFenceName,
                _ => kind.ToString(),
            };
            return new Function(ControlFlowGraph.Create(operations).Blocks, name, words[2] != 0, inputs, outputs);
        }

"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    for (path, pin) in [
        (
            "Translation/HelperFunctionName.cs",
            "3d056d48a1253f8fd8d4241d0920736fe694f2bdf9214b6e20141ab0d2372821",
        ),
        (
            "Translation/EmitterContextInsts.cs",
            "65164c9653884e4edf59fcdd5239b75ba80b059503c51e1aef4d0214c91e7fc9",
        ),
        (
            "SupportBuffer.cs",
            "c34c4a966fe2a2fd2867d35c28675a362a33e00640b53031523c3cbf179195ca",
        ),
        (
            "ShaderStage.cs",
            "638b5c4b3c28b3ac4268ac4f2fb067d82eef662866b81f56bd83d062363709ed",
        ),
        (
            "IntermediateRepresentation/Instruction.cs",
            "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
        ),
        (
            "IntermediateRepresentation/StorageKind.cs",
            "a64a5d7df5e72a0a52fca0c711a9cf50d155fae0a17a7ba15593b8eac95036e4",
        ),
        (
            "IntermediateRepresentation/IoVariable.cs",
            "1140a39f1aed25d2944196d3967418484cb89802d1928d4aeb134dba8d472bc2",
        ),
    ] {
        crate::pinned(&shader.join(path), pin)?;
    }
    let path = shader.join("Translation/HelperFunctionManager.cs");
    let mut text = crate::pinned(
        &path,
        "8dd2aeda155902aeb376c33a57f94af17ef26333fe25d674a38a7d3cafdcc41d",
    )?;
    let start = text
        .find("        private Function GenerateFunction(")
        .context("Missing shader helper generator")?;
    let offset = text
        .find("        public static Operand GetBitOffset(")
        .context("Missing shared bit offset")?;
    let tail = text
        .find("        private static Operand GenerateSharedAtomicCasLoop(")
        .context("Missing shared retry loop")?;
    ensure!(
        start < offset && offset < tail,
        "Unexpected shader helper order"
    );
    text.truncate(tail);
    text.replace_range(start..offset, BRIDGE);
    text.push_str("    }\n}\n");
    fs::write(path, text)?;
    Ok(())
}
