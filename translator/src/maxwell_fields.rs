// SPDX-License-Identifier: MIT
//! Maxwell special math and range reduction planning.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/InstEmit*.cs and
//! Decoders/InstDecoders.cs. Copyright (c) Ryujinx Team and Contributors.
//!
//! The instruction family planners read raw operands directly. The former
//! intermediate 16-byte decode record is no longer needed.

pub(crate) fn plan(row: u32, lo: u64, out: &mut Vec<i32>) {
    let bits = |pos: u32, mask: i32| (lo >> pos) as i32 & mask;
    let dest = bits(0, 255);
    let a = bits(8, 255);
    let b = bits(20, 255);
    match row {
        89 => out.extend([dest, a, b, bits(28, 255), bits(47, 1)]), // FSWZADD
        187 => out.extend([dest, a, bits(46, 1), bits(48, 1), b & 15, bits(50, 1)]), // MUFU
        217..=219 => {
            // RRO's split floating immediate occupies bits 31..12.
            let src = match row {
                217 => b,
                218 => (bits(56, 1) << 31) | (bits(20, 0x7ffff) << 12),
                _ => bits(20, 0x3fff),
            };
            out.extend([dest, src, bits(34, 31), bits(49, 1), bits(45, 1)]);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rro_preserves_the_split_immediate_sign() {
        for reg in 0..256 {
            let raw = (reg as u64) << 20 | (reg as u64) << 39;
            let mut words = Vec::new();
            plan(218, raw | (1 << 56), &mut words);
            assert_eq!(words[1], i32::MIN | (reg << 12));
            words.clear();
            plan(218, raw, &mut words);
            assert_eq!(words[1], reg << 12);
        }
    }
}
