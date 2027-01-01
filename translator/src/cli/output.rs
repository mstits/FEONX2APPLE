// SPDX-License-Identifier: MIT
//! SPIR-V output for dmsh_xlate. Adapted from nxnative Program.cs
//! (Copyright (c) 2026 nxnative contributors) and VertexCounterLowering
//! (Copyright (c) 2026 MacNativeGames contributors).

use crate::program;
use anyhow::{Result, anyhow};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, slice};

/// Apple silicon and the SPIR-V files have the same byte order. Share the
/// backend allocation across inspection, optional rewriting and the write.
pub(super) fn bytes(words: &[u32]) -> &[u8] {
    const {
        assert!(cfg!(target_endian = "little"));
    }
    // SAFETY: u32 has no padding and a byte slice has no stricter alignment.
    // The returned borrow cannot outlive the immutable input.
    unsafe { slice::from_raw_parts(words.as_ptr().cast(), size_of_val(words)) }
}

pub(super) fn has_double(words: &[u32]) -> Result<bool> {
    program::uses_float64(bytes(words).as_chunks().0)
        .map_err(|_| anyhow!("InvalidOperationException: invalid SPIR-V instruction stream"))
}

// Only the analyzed vertex program can use singleton subgroups. This test
// is on the complete input image, before decoding or any optimizations.
const COUNTER: [u8; 32] = [
    0xf5, 0xf4, 0xd2, 0x31, 0x49, 0x56, 0x5a, 0xcd, 0x85, 0x2f, 0x6b, 0x70, 0x91, 0xf6, 0x4c, 0xc8,
    0xcb, 0x3a, 0xa0, 0x19, 0xcc, 0xb3, 0x3b, 0xa3, 0xf8, 0x8c, 0xed, 0x62, 0xc6, 0xd1, 0xff, 0x7b,
];

pub(super) fn binary<'a>(
    code: &[u8],
    stage: &str,
    words: &'a [u32],
    notes: &mut Vec<String>,
) -> Result<Cow<'a, [u8]>> {
    let input = bytes(words);
    if stage != "vs" || Sha256::digest(code)[..] != COUNTER {
        return Ok(Cow::Borrowed(input));
    }
    // Fifteen inserted words, less at least one from replacing the ballot.
    let mut output = vec![0; input.len() + 14 * size_of::<u32>()];
    let size = program::lower(input.as_chunks().0, output.as_chunks_mut().0).map_err(|e| {
        let message = match e {
            program::Error::Shape => "SPIR-V shape changed",
            program::Error::Predicate => "ballot predicate changed",
            program::Error::Lane => "lane id use changed",
            _ => "invalid SPIR-V instruction stream",
        };
        anyhow!("InvalidOperationException: visibility counter: {message}")
    })?;
    output.truncate(size);
    notes.push(
        "visibility counter lowered to singleton groups (one atomic add per passing vertex)"
            .to_owned(),
    );
    Ok(Cow::Owned(output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_programs_borrow_words_and_detect_only_real_double_types() {
        for i in 0..256u32 {
            let width = if i.is_multiple_of(3) { 64 } else { 32 };
            let mut shader = vec![
                0x0723_0203,
                0x10300,
                0,
                i + 4,
                0,
                3 << 16 | 22,
                i + 1,
                width,
                5 << 16 | 43,
                i + 1,
                i + 2,
                3 << 16 | 22,
                64,
            ];
            assert_eq!(has_double(&shader).unwrap(), width == 64);
            let mut notes = Vec::new();
            let bytes = binary(&i.to_le_bytes(), "vs", &shader, &mut notes).unwrap();
            assert!(matches!(bytes, Cow::Borrowed(_)));
            assert_eq!(
                bytes.as_ref(),
                shader
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .collect::<Vec<_>>()
            );
            assert!(notes.is_empty());
            shader[5] = (16 + i) << 16 | 22;
            assert!(has_double(&shader).is_err());
        }
    }
}
