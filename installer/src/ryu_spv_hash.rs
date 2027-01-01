// SPDX-License-Identifier: MIT
//! Install the SPIR-V dictionary hash bridge only in the verified export.
//! Keep virtual object hashing and string equality on the managed side.
//! Install after ryu_spirv and ryu_spv_operands, which expose literal Bits.
use anyhow::Result;
use std::{fs, path::Path};

const BRIDGE: &str = r#"using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace Spv.Generator
{
    internal static class DeterministicHashCode
    {
        [DllImport("feo_ryu"), SuppressGCTransition]
        private static extern int feo_spv_hash0();
        [DllImport("feo_ryu"), SuppressGCTransition]
        private static extern int feo_spv_hash1(int a);
        [DllImport("feo_ryu"), SuppressGCTransition]
        private static extern int feo_spv_hash2(int a, int b);
        [DllImport("feo_ryu"), SuppressGCTransition]
        private static extern int feo_spv_hash3(int a, int b, int c);
        [DllImport("feo_ryu"), SuppressGCTransition]
        private static extern int feo_spv_hash4(int a, int b, int c, int d);

        [DllImport("feo_ryu"), SuppressGCTransition]
        private static extern int feo_spv_hash_literals(int type, int count, ulong a, ulong b);

        [DllImport("feo_ryu")]
        private static extern int feo_spv_hash_words(ref int words, int count);
        [DllImport("feo_ryu")]
        private static extern int feo_spv_hash_text(ref ushort chars, int count);

        [DllImport("feo_ryu", EntryPoint = "feo_spv_hash_text"), SuppressGCTransition]
        private static extern int HashShortText(ref ushort chars, int count);

        public static int GetHashCode(string value)
        {
            ref ushort text = ref MemoryMarshal.GetReference(MemoryMarshal.Cast<char, ushort>(value.AsSpan()));
            return value.Length <= 64 ? HashShortText(ref text, value.Length) : feo_spv_hash_text(ref text, value.Length);
        }

        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        private static int Word<T>(T value) => value?.GetHashCode() ?? 0;

        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        public static int Combine<T1, T2>(T1 value1, T2 value2) =>
            feo_spv_hash2(Word(value1), Word(value2));

        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        public static int Combine<T1, T2, T3>(T1 value1, T2 value2, T3 value3) =>
            feo_spv_hash3(Word(value1), Word(value2), Word(value3));

        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        public static int Combine<T1, T2, T3, T4>(T1 value1, T2 value2, T3 value3, T4 value4) =>
            feo_spv_hash4(Word(value1), Word(value2), Word(value3), Word(value4));

        public static int Combine<T>(ReadOnlySpan<T> values) => values.Length switch
        {
            0 => feo_spv_hash0(),
            1 when values[0] is LiteralInteger x && x.GetType() == typeof(LiteralInteger) =>
                feo_spv_hash_literals((int)OperandType.Number, 1, x.Bits, 0),
            2 when values[0] is LiteralInteger a && a.GetType() == typeof(LiteralInteger) &&
                   values[1] is LiteralInteger b && b.GetType() == typeof(LiteralInteger) =>
                feo_spv_hash_literals((int)OperandType.Number, 2, a.Bits, b.Bits),
            1 => feo_spv_hash1(Word(values[0])),
            2 => feo_spv_hash2(Word(values[0]), Word(values[1])),
            3 => feo_spv_hash3(Word(values[0]), Word(values[1]), Word(values[2])),
            4 => feo_spv_hash4(Word(values[0]), Word(values[1]), Word(values[2]), Word(values[3])),
            _ => LongSpan(values),
        };

        private static int LongSpan<T>(ReadOnlySpan<T> values)
        {
            Span<int> words = values.Length <= 64 ? stackalloc int[values.Length] : new int[values.Length];
            for (int i = 0; i < words.Length; i++)
                words[i] = Word(values[i]);
            return feo_spv_hash_words(ref words[0], words.Length);
        }
    }
}
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let dir = tree.join("dm/third_party/ryujinx/src/Spv.Generator");
    let hash = dir.join("DeterministicHashCode.cs");
    crate::pinned(
        &hash,
        "14dba287fd4f951272fb45ae34e114bdedc049ccd425163e9f90b1deb6d63839",
    )?;
    crate::pinned(
        &dir.join("DeterministicStringKey.cs"),
        "a09fd8305c113f320f7fd9451343d0449382b7c7c6dcba73b9deddb6c8ec50a0",
    )?;
    // The fused scalar paths depend on the exact LiteralInteger.GetHashCode
    // implementation as well as the bit accessor in the staged generator.
    crate::pinned(
        &dir.join("LiteralInteger.cs"),
        "30c82e0b528c9ef2d8a8f1df6dc50083ea89a8de1a0f2076685eb8dec627ccef",
    )?;
    fs::write(hash, BRIDGE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the pinned Ryujinx generator"]
    fn literal_fusion_requires_verified_operands() -> Result<()> {
        let generator = "dm/third_party/ryujinx/src/Spv.Generator";
        let pin = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine")
            .join(generator);
        let stage = tempfile::tempdir()?;
        let dir = stage.path().join(generator);
        fs::create_dir_all(&dir)?;
        for file in [
            "DeterministicHashCode.cs",
            "DeterministicStringKey.cs",
            "Module.cs",
            "Instruction.cs",
            "IOperand.cs",
            "LiteralInteger.cs",
            "LiteralString.cs",
        ] {
            fs::copy(pin.join(file), dir.join(file))?;
        }
        let hash = dir.join("DeterministicHashCode.cs");
        let original = fs::read(&hash)?;
        crate::ryu_spirv::apply(stage.path())?;
        assert!(apply(stage.path()).is_err());
        crate::ryu_spv_operands::apply(stage.path())?;

        for file in ["DeterministicStringKey.cs", "LiteralInteger.cs"] {
            let target = dir.join(file);
            let expected = fs::read(&target)?;
            fs::write(&target, b"drift")?;
            assert!(apply(stage.path()).is_err());
            assert_eq!(fs::read(&hash)?, original);
            fs::write(target, expected)?;
        }
        apply(stage.path())?;
        assert_eq!(fs::read_to_string(&hash)?, BRIDGE);
        assert!(apply(stage.path()).is_err());
        Ok(())
    }
}
