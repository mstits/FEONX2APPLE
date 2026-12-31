// SPDX-License-Identifier: MIT
//! Replace both decoder feature scans in the pinned Ryujinx export.
//! Collect instructions in decode order, before blocks can split or move.

use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const BRIDGE: &str = r#"            [InlineArray(32)]
            private struct Order { private byte _index; }
            private struct PatchSet { public uint Mask; public Order Indices; }
            private struct Usage
            {
                public ulong Inputs0, Inputs1;
                public uint Outputs;
                public FeatureFlags Features;
                public PatchSet PatchInputs, PatchOutputs;
                public byte Clip, Indexed;
            }
            [InlineArray(128)]
            private struct Batch { private ulong _word; }
            private Batch _batch;
            private int _length;
            private Usage _usage;

            [DllImport("feo_ryu", EntryPoint = "feo_ryu_decoder_usage")]
            private static extern int Scan(uint stage, int ampere, ref ulong pairs, int count,
                ref int outputs, int outputCount, ref Usage usage, int size);

            public void Record(ShaderDefinitions definitions, bool ampere, ulong lo, ulong hi)
            {
                _batch[_length++] = lo;
                _batch[_length++] = hi;
                if (_length == 128) Flush(definitions, ampere);
            }

            private void Flush(ShaderDefinitions definitions, bool ampere)
            {
                if (_length == 0) return;
                int[] words = definitions.OutputWords;
                if (Scan((uint)definitions.Stage, ampere ? 1 : 0, ref _batch[0], _length / 2,
                         ref MemoryMarshal.GetArrayDataReference(words), words.Length,
                         ref _usage, Unsafe.SizeOf<Usage>()) != 0)
                    throw new InvalidOperationException("Invalid decoder usage batch");
                _length = 0;
            }

            public void Finish(ShaderDefinitions definitions, bool ampere)
            {
                Flush(definitions, ampere);
                UsedFeatures = _usage.Features;
                ClipDistancesWritten = _usage.Clip;
                if ((_usage.Indexed & 1) != 0)
                {
                    AttributeUsage.SetAllInputUserAttributes();
                    definitions.EnableInputIndexing();
                }
                if ((_usage.Indexed & 2) != 0)
                {
                    AttributeUsage.SetAllOutputUserAttributes();
                    definitions.EnableOutputIndexing();
                }
                UInt128 components = ((UInt128)_usage.Inputs1 << 64) | _usage.Inputs0;
                for (; components != 0; components &= components - 1)
                {
                    int bit = (int)UInt128.TrailingZeroCount(components);
                    AttributeUsage.SetInputUserAttribute(bit / 4, bit % 4);
                }
                for (uint bits = _usage.Outputs; bits != 0; bits &= bits - 1)
                    AttributeUsage.SetOutputUserAttribute(BitOperations.TrailingZeroCount(bits));
                for (int i = 0; i < BitOperations.PopCount(_usage.PatchInputs.Mask); i++)
                    AttributeUsage.SetInputUserAttributePerPatch(_usage.PatchInputs.Indices[i]);
                for (int i = 0; i < BitOperations.PopCount(_usage.PatchOutputs.Mask); i++)
                    AttributeUsage.SetOutputUserAttributePerPatch(_usage.PatchOutputs.Indices[i]);
            }
"#;

fn section(src: &mut String, start: &str, end: &str, new: &str) -> Result<()> {
    let at = src.find(start).context("Missing decoder scan")?;
    let len = src[at..].find(end).context("Missing decoder scan end")?;
    src.replace_range(at..at + len, new);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Ryujinx.Graphics.Shader");
    let maxwell = dir.join("Decoders/Decoder.cs");
    let ampere = dir.join("Decoders/DecoderAmpere.cs");
    let mut first = pinned(
        &maxwell,
        "a57629d79791d7924bd549023299a000ab7348640c1b14f84a18c448c35147de",
    )?;
    let mut second = pinned(
        &ampere,
        "35f90650d604adc81bc46de7ba11db2f832aa419833a9bfe420673240b993efd",
    )?;
    // Pin the numeric ABI and field layouts alongside the decoder bodies.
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
            "Decoders/AmpereOp.cs",
            "7c18fec6e7a7b5327a2a17ab131f66ee793327d448369b8242afe22eb5197975",
        ),
        (
            "Instructions/InstEmitAmpere.cs",
            "784f3b77f14f22fb6d78a34678de30072df409b3d31086f9f965dd6883805e2a",
        ),
        (
            "Translation/AttributeConsts.cs",
            "b791b5a5145f2868b7207b458d8680981f1ee50cf6bbd024aaa4a3e60d65c3a9",
        ),
        (
            "Translation/FeatureFlags.cs",
            "e09cb2fe8190a95b1df31fb5083a25ec5fceb2b1fa4ba760da86868600f790f7",
        ),
        (
            "ShaderStage.cs",
            "638b5c4b3c28b3ac4268ac4f2fb067d82eef662866b81f56bd83d062363709ed",
        ),
    ] {
        pinned(&dir.join(file), digest)?;
    }

    first.insert_str(0, "using System.Runtime.InteropServices;\n");
    section(
        &mut first,
        "            public void SetUsedFeature(",
        "        }\n\n        public static DecodedProgram Decode(",
        BRIDGE,
    )?;
    section(
        &mut first,
        "                if (op.Props.HasFlag(InstProps.TexB))",
        "                block.OpCodes.Add(op);",
        r#"                context.Record(definitions, false, opCode, (ulong)op.Name | (ulong)(op.Props & InstProps.TexB));
                if (op.Name is InstName.Pbk or InstName.Pcnt or InstName.Ssy)
                    block.AddPushOp(op);

"#,
    )?;
    section(
        &mut first,
        "        // nxnative: a hull shader that reads",
        "        public static bool IsUnconditionalBranch(",
        "",
    )?;
    section(
        &mut second,
        "                AmpereOp a = new(op);",
        "                block.OpCodes.Add(op);",
        r#"                if (returnToDriver) RayTracingControlFlow.ValidateInstruction(op, anyHit);
                context.Record(definitions, true, op.RawOpCode, op.RawOpCodeHi);

"#,
    )?;
    for (source, mode) in [(&mut first, false), (&mut second, true)] {
        let ret = "            return new DecodedProgram(";
        ensure!(
            source.matches(ret).count() == 1,
            "Unexpected decoder return"
        );
        let at = source.find(ret).context("Missing decoder return")?;
        source.insert_str(
            at,
            &format!("            context.Finish(definitions, {mode});\n"),
        );
    }
    fs::write(maxwell, first)?;
    fs::write(ampere, second)?;
    Ok(())
}
