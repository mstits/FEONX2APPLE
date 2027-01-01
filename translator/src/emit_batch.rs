// SPDX-License-Identifier: MIT
//! Plan Maxwell and Ampere instructions together by decoded function. The
//! offset table has one entry even for a skipped predicate or a managed-only
//! instruction. Replay can therefore keep the original program order.
use std::{ptr, slice};

const AMPERE: u64 = u64::MAX;
const LAST_ROW: u64 = 294;

type Input = [u64; 3];

fn emit([row, lo, hi]: Input, words: &mut Vec<i32>) -> Option<()> {
    if row == AMPERE {
        let code = lo & 0xfff;
        let begin = words.len();
        // Exact 12-bit registrations take precedence over the 9-bit ALU
        // families, including transfers that intentionally emit no words.
        match code {
            0x23c | 0x237 | 0x3a1 | 0x3c4 => crate::tensor_lower::plan_ampere(lo, hi, words),
            0x947 | 0x949 | 0x958 | 0x94d | 0x95b | 0x944 | 0x950 => {
                crate::amp_control::plan(0, lo, hi, words)
            }
            0x3d0..=0x3d3 => crate::amp_ttu::plan(0, lo, hi, words),
            0x83b | 0x23a => crate::amp_tensor_more::plan(0, lo, hi, words),
            0x805 | 0x919 | 0x9c3 | 0x804 | 0x204 | 0x806 | 0x886 | 0x389 | 0x589 | 0x989
            | 0xf89 => crate::emit_special::plan(0, lo, hi, words),
            _ => {
                crate::emit_amp_mem::plan(0, lo, hi, words);
                if words.len() == begin {
                    match code & 511 {
                        0x016 | 0x096 => crate::emit_special::plan(0, lo, hi, words),
                        family => {
                            if matches!(family, 0x033 | 0x034 | 0x040) {
                                crate::amp_tensor_more::plan(0, lo, hi, words);
                            } else {
                                crate::emit_amp_alu::plan(0, lo, hi, words);
                            }
                            crate::amp_control::attach_sources(lo, hi, &mut words[begin..]);
                        }
                    }
                }
            }
        }
        return Some(());
    }
    if row > LAST_ROW || hi != 0 {
        return None;
    }
    // InstTable.Rows is pinned at install time. Use the index already
    // selected by Maxwell decode, including I/C/R variants and aliases.
    let row = row as u32;
    match row {
        221 | 232 | 285 => crate::emit_special::plan(row, lo, 0, words),
        9 | 18..=21 | 26..=28 | 33 | 50 | 162 | 182 | 195..=196 | 216 | 239 | 260 => {
            crate::flow_lower::plan(row, lo, 0, words)
        }
        1..=6 | 147..=148 | 164..=167 | 189..=191 | 215 | 241..=242 | 244 => {
            crate::emit_memory::plan(row, lo, 0, words)
        }
        10..=16
        | 73..=75
        | 183..=186
        | 198
        | 200..=202
        | 204..=207
        | 211..=213
        | 223..=225
        | 228..=231
        | 233..=238 => crate::emit_move::plan(row, lo, 0, words),
        30..=32 | 34..=43 | 57..=60 | 68..=72 | 76..=82 | 92..=104 => {
            crate::emit_float::plan(row, lo, 0, words)
        }
        44..=49 | 64..=67 | 83..=88 | 105..=110 | 124..=127 | 153..=158 => {
            crate::emit_compare::plan(row, lo, 0, words)
        }
        51..=56 | 111..=116 | 192..=194 | 208..=209 | 283..=284 | 288 => {
            crate::emit_convert::plan(row, lo, 0, words)
        }
        117..=123 | 131..=135 | 140..=146 | 149..=152 | 168..=172 | 175..=181 | 291..=294 => {
            crate::emit_integer::plan(row, lo, 0, words)
        }
        245..=259 | 261..=274 | 276..=279 => crate::emit_texture::plan(row, lo, 0, words),
        _ => crate::maxwell_fields::plan(row, lo, words),
    }
    Some(())
}

pub(crate) fn build(ops: &[Input]) -> Option<Vec<i32>> {
    let mut words = Vec::with_capacity(1 + ops.len() * 17);
    words.resize(ops.len() + 1, 0);
    for (i, &op) in ops.iter().enumerate() {
        words[i] = i32::try_from(words.len()).ok()?;
        emit(op, &mut words)?;
    }
    words[ops.len()] = i32::try_from(words.len()).ok()?;
    Some(words)
}

/// Returns the exact number of words required. A negative value means an
/// invalid request. Nothing is written if the destination is too small.
///
/// # Safety
/// The caller pins count initialized triples and a separate writable buffer
/// for capacity i32s. Both buffers must remain valid for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_emit_batch(
    ops: *const Input,
    count: i32,
    output: *mut i32,
    capacity: i32,
) -> i32 {
    if count <= 0
        || count > i32::MAX / 3
        || ops.is_null()
        || !ops.is_aligned()
        || capacity < 0
        || (capacity != 0 && (output.is_null() || !output.is_aligned()))
    {
        return -1;
    }
    // SAFETY: positive i32 counts of input triples fit in an arm64 slice.
    let Some(words) = build(unsafe { slice::from_raw_parts(ops, count as usize) }) else {
        return -1;
    };
    if words.len() <= capacity as usize {
        // SAFETY: the caller's destination is large enough and does not alias words.
        unsafe { ptr::copy_nonoverlapping(words.as_ptr(), output, words.len()) };
    }
    words.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(input: &[Input], out: &mut [i32]) -> i32 {
        // SAFETY: the buffers are disjoint borrowed slices, alive for this call.
        unsafe {
            feo_ryu_emit_batch(
                input.as_ptr(),
                input.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        }
    }

    #[test]
    fn short_batches_are_atomic_and_retry_exactly() {
        let input = [[9, 3 << 32, 0], [188, 42, 0], [20, 44 << 8, 0], [182, 0, 0]];
        let mut result = [0xa1; 10];
        for cap in 0..8 {
            assert_eq!(call(&input, &mut result[..cap]), 8);
            assert_eq!(result, [0xa1; 10]);
        }
        assert_eq!(call(&input, &mut result[..8]), 8);
        assert_eq!(result, [5, 6, 6, 7, 8, 3, 44, 74, 0xa1, 0xa1]);
        for invalid in [[9, 3, 1], [295, 0, 0], [u64::MAX - 1, 0, 0]] {
            let snapshot = result;
            assert_eq!(call(&[input[0], invalid], &mut result), -1);
            assert_eq!(snapshot, result);
        }
    }

    #[test]
    fn replay_offsets_match_individual_planners() {
        let mut seed = 17u64;
        for _ in 0..256 {
            let mut ops = Vec::new();
            for row in 0..=LAST_ROW {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                ops.push([row, seed, 0]);
            }
            // Include staged predicate skips and all families in one vector.
            let result = build(&ops).unwrap();
            assert_eq!(result[0] as usize, ops.len() + 1);
            assert_eq!(result[ops.len()] as usize, result.len());
            let mut expected = Vec::new();
            for (i, [row, lo, _]) in ops.into_iter().enumerate() {
                expected.clear();
                let row = row as u32;
                for plan in [
                    crate::emit_memory::plan,
                    crate::emit_move::plan,
                    crate::flow_lower::plan,
                    crate::emit_integer::plan,
                    crate::emit_compare::plan,
                    crate::emit_convert::plan,
                    crate::emit_texture::plan,
                    crate::emit_float::plan,
                ] {
                    plan(row, lo, 0, &mut expected);
                }
                if row != 0 {
                    crate::emit_special::plan(row, lo, 0, &mut expected);
                }
                crate::maxwell_fields::plan(row, lo, &mut expected);
                let actual = &result[result[i] as usize..result[i + 1] as usize];
                assert_eq!(actual, expected, "Maxwell row {row}");
            }
        }
    }

    #[test]
    fn ampere_variants_never_concatenate_alu_and_memory_plans() {
        let mut actual = vec![];
        let mut expected = vec![];
        for code in 0..4096 {
            for bits in [0, 0x1234_5678_90ab_cdef, u64::MAX] {
                let lo = (bits & !4095) | code;
                let hi = bits.rotate_left(23);
                actual.clear();
                expected.clear();
                emit([AMPERE, lo, hi], &mut actual).unwrap();
                crate::tensor_lower::plan_ampere(lo, hi, &mut expected);
                if expected.is_empty() {
                    crate::emit_amp_mem::plan(0, lo, hi, &mut expected);
                }
                if expected.is_empty() {
                    crate::emit_special::plan(0, lo, hi, &mut expected);
                }
                if expected.is_empty() {
                    crate::amp_control::plan(0, lo, hi, &mut expected);
                }
                if expected.is_empty() && !matches!(code, 0x950) {
                    if matches!(code, 0x3d0..=0x3d3) {
                        crate::amp_ttu::plan(0, lo, hi, &mut expected);
                    } else {
                        crate::amp_tensor_more::plan(0, lo, hi, &mut expected);
                        if expected.is_empty() {
                            crate::emit_amp_alu::plan(0, lo, hi, &mut expected);
                        }
                        if !matches!(code, 0x83b | 0x23a) {
                            crate::amp_control::attach_sources(lo, hi, &mut expected);
                        }
                    }
                }
                assert_eq!(actual, expected, "Ampere {code:#x}");
            }
        }
    }
}
