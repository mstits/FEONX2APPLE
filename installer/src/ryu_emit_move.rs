//! Keep the managed IR objects and the special-register, predicate and
//! permutation helpers shared with Ampere. Rust emits the Maxwell IR.
use anyhow::{Context, Result, ensure};
use std::{fmt::Write, fs, path::Path};

const BRIDGE: &str = r#"
        // Each result lives at the one-based word offset of its definition.
        // Keep the larger stack frame off the common MOV/bitfield/shift path.
        [System.Runtime.CompilerServices.InlineArray(16)]
        private struct MoveValues { private Operand _first; }

        [System.Runtime.CompilerServices.InlineArray(80)]
        private struct LongMoveValues { private Operand _first; }

        private static void EmitMove(EmitterContext context)
        {
            MoveValues values = default;
            ApplyMove(context, values);
        }

        private static void EmitLongMove(EmitterContext context)
        {
            LongMoveValues values = default;
            ApplyMove(context, values);
        }

        private static void ApplyMove(EmitterContext context, Span<Operand> values)
        {
            static Operand Read(Span<Operand> slots, int id) =>
                id < 128 ? slots[id] : Const(id == 255 ? 255 : id - 128);

            ReadOnlySpan<int> words = context.Plan;
            for (int i = 0; i < words.Length; i++)
            {
                int word = words[i], dest = i + 1, data = word >> 8;
                int a = data & 255, b = (word >> 16) & 255, c = word >>> 24;
                var op = (Instruction)(word & 255);
                switch ((int)op)
                {
                    case 0: values[dest] = Const(data); break;
                    case 240: values[dest] = GetDest(data); break;
                    case 241: values[dest] = Cbuf(data >> 14, data & 0x3fff); break;
                    case 242: values[dest] = Register(data, RegisterType.Predicate); break;
                    case 243: values[dest] = Register(data, RegisterType.Flag); break;
                    case 244: values[dest] = EmitSReg(context, (SReg)data); break;
                    case 245:
                        if (b != 0 && context.TranslatorContext.Definitions.Stage == ShaderStage.Fragment)
                        {
                            context.Copy(GetDest(c), b == 2
                                ? context.Load(StorageKind.Input, IoVariable.SampleId)
                                : context.Load(StorageKind.Input, IoVariable.SampleMaskIn, null, Const(0)));
                        }
                        else
                            context.TranslatorContext.GpuAccessor.Log($"Shader instruction Pixld ({(PixMode)a}) is not implemented.");
                        break;
                    case 246: throw new InvalidOperationException($"Maxwell PRMT mode {data} is not supported.");
                    case 247: InstEmitAluHelper.SetZnFlags(context, values[a], true); break;
                    case 248: values[dest] = Const(words[++i]); break;
                    case 249: context.Copy(GetDest(a), values[b]); break;
                    case (int)Instruction.Copy: context.Copy(values[a], values[b]); break;
                    case (int)Instruction.BitfieldInsert:
                        values[dest] = context.BitfieldInsert(values[a], values[b], values[c], values[words[++i]]);
                        break;
                    default:
                        Operand x = Read(values, a);
                        values[dest] = c != 0 ? context.Add(op, Local(), x, Read(values, b), Read(values, c))
                            : b != 0 ? context.Add(op, Local(), x, Read(values, b))
                            : context.Add(op, Local(), x);
                        break;
                }
            }
        }

"#;

const SOURCES: [(&str, &str); 4] = [
    (
        "Move",
        "e13737292708a9591285fe873768daf245041ba2541e071136776fb9bc841b03",
    ),
    (
        "Shift",
        "85bcbf259052b35377e934eb162412e5f01687ae48e0fe510cac730967b37c9f",
    ),
    (
        "Bitfield",
        "53315251345b91deb0f6b094cc1cf0d343b0169d9a10573010cc0da96deed270",
    ),
    (
        "Permute",
        "4dbe663e070e60019033d481b523112253400eb7d5e237af6c0db0a7a021fca0",
    ),
];

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let shader = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    crate::pinned(
        &shader.join("Decoders/InstTable.cs"),
        "c7ce8221e232a12a1030ce75e3201e14599fbd8d831fa2a95c4929e1bf961d8e",
    )?;
    crate::pinned(
        &shader.join("Decoders/InstDecoders.cs"),
        "cda2bfea0bfb6e4e76b42b9db3331ed558628d3dfab1babfe29594a4524b18a8",
    )?;
    crate::pinned(
        &shader.join("IntermediateRepresentation/Instruction.cs"),
        "ac6703b26f0fc7df00353a91e507375cfa4310606aa25f0568182a7352261795",
    )?;
    let file = |family| shader.join(format!("Instructions/InstEmit{family}.cs"));
    let mut aliases = String::new();
    let mut output = String::new();
    let mut helpers = String::new();
    for (family, digest) in SOURCES {
        let source = crate::pinned(&file(family), digest)?;
        for signature in source
            .lines()
            .filter(|line| line.starts_with("        public static void "))
        {
            let long = signature.contains(" Prmt") || signature.contains(" R2p");
            let target = if long { "EmitLongMove" } else { "EmitMove" };
            writeln!(aliases, "{signature} => {target}(context);")?;
        }
        if family == "Move" {
            let head = source
                .split_once("        public static void MovR")
                .context("MOV entry")?
                .0;
            output.push_str("using System;\n");
            output.push_str(head);
            for (start, end) in [
                (
                    "        private static Operand EmitSReg",
                    "        public static void SelR",
                ),
                (
                    "        private static void EmitR2p",
                    "        private static void EmitSel",
                ),
            ] {
                let from = source.find(start).context("Ampere move helper")?;
                let to = source.find(end).context("Maxwell move entry")?;
                helpers.push_str(&source[from..to]);
            }
        } else if family == "Permute" {
            let from = source
                .find("        // PRMT byte permutation")
                .context("Ampere permutation helper")?;
            helpers.push_str(&source[from..]);
        }
    }
    ensure!(
        aliases.lines().count() == 39,
        "Unexpected Maxwell move count"
    );
    output.push_str(&aliases);
    output.push_str(BRIDGE);
    output.push_str(&helpers);
    fs::write(file("Move"), output)?;
    for (family, _) in &SOURCES[1..] {
        fs::remove_file(file(*family))?;
    }
    Ok(())
}
