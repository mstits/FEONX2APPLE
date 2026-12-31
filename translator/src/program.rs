// SPDX-License-Identifier: MIT
//! SPIR-V passes for the Mac translator. Adapted from nxnative's dmsh_xlate
//! (Copyright (c) 2026 nxnative contributors) and VertexCounterLowering
//! (Copyright (c) 2026 MacNativeGames contributors, MIT).
//!
//! Managed arrays stay pinned for one call. Words have byte alignment so
//! the decoder never needs an aligned allocation or a native copy.
use std::slice;

type Word = [u8; 4];
const HEADER: usize = 5;
const TYPE_FLOAT: u32 = 22;
const FUNCTION: u32 = 54;
const LOAD: u32 = 61;
const COPY: u32 = 83;
const BALLOT: u32 = 339;

#[derive(Debug, PartialEq)]
#[repr(i32)]
enum Error {
    Invalid = -1,
    Shape = -2,
    Predicate = -3,
    Lane = -4,
    Capacity = -5,
}

fn word(v: Word) -> u32 {
    u32::from_le_bytes(v)
}

fn body(module: &[Word]) -> Result<&[Word], Error> {
    if module.len() < HEADER || word(module[0]) != 0x0723_0203 || word(module[3]) == 0 {
        return Err(Error::Invalid);
    }
    Ok(&module[HEADER..])
}

fn next<'a>(rest: &mut &'a [Word]) -> Result<(u32, &'a [Word]), Error> {
    let tag = word(*rest.first().ok_or(Error::Invalid)?);
    let count = (tag >> 16) as usize;
    if count == 0 || count > rest.len() {
        return Err(Error::Invalid);
    }
    let (inst, tail) = rest.split_at(count);
    *rest = tail;
    Ok((tag & 0xffff, inst))
}

fn uses_float64(module: &[Word]) -> Result<bool, Error> {
    let mut rest = body(module)?;
    while !rest.is_empty() {
        let (op, inst) = next(&mut rest)?;
        if op == TYPE_FLOAT && inst.len() == 3 && word(inst[2]) == 64 {
            return Ok(true);
        }
    }
    Ok(false)
}

// This pass is only called after the existing stage and code identity check.
// A lane load and a ballot(true) become copies of 0 and uvec4(1, 0, 0, 0).
// Save the three splice points and copy the unchanged spans in bulk.
fn lower(module: &[Word], out: &mut [Word]) -> Result<usize, Error> {
    let mut rest = body(module)?;
    let bound = word(module[3]);
    let mut lane = 0;
    let mut uint = 0;
    let mut truth = 0;
    let mut function = None;
    let mut load = None;
    let mut ballot = None;
    while !rest.is_empty() {
        let at = module.len() - rest.len();
        let (op, inst) = next(&mut rest)?;
        match op {
            71 if inst.len() >= 4 && word(inst[2]) == 11 && word(inst[3]) == 41 => {
                lane = word(inst[1]);
            }
            21 if inst.len() == 4 && word(inst[2]) == 32 && word(inst[3]) == 0 => {
                uint = word(inst[1]);
            }
            41 if inst.len() == 3 => truth = word(inst[2]),
            FUNCTION if function.is_none() => function = Some(at),
            LOAD if inst.len() >= 4 && lane != 0 && word(inst[3]) == lane => {
                if load.is_some() {
                    return Err(Error::Lane);
                }
                load = Some((at, inst));
            }
            BALLOT => {
                if inst.len() != 5 || ballot.replace((at, inst)).is_some() {
                    return Err(Error::Shape);
                }
                if truth == 0 || word(inst[4]) != truth {
                    return Err(Error::Predicate);
                }
            }
            _ => {}
        }
    }
    let (b, group) = ballot.ok_or(Error::Shape)?;
    let vector = word(group[1]);
    if [uint, vector, lane, truth]
        .iter()
        .any(|&id| id == 0 || id >= bound)
    {
        return Err(Error::Shape);
    }
    let start = function.ok_or(Error::Lane)?;
    let (l, read) = load.ok_or(Error::Lane)?;
    if start >= l.min(b) {
        return Err(Error::Lane);
    }
    let new_bound = bound.checked_add(3).ok_or(Error::Invalid)?;
    let (zero, one, mask) = (bound, bound + 1, bound + 2);
    let constants = [
        (4 << 16) | 43,
        uint,
        zero,
        0,
        (4 << 16) | 43,
        uint,
        one,
        1,
        (7 << 16) | 44,
        vector,
        mask,
        one,
        zero,
        zero,
        zero,
    ];
    let required = module.len() - read.len() - group.len() + constants.len() + 8;
    if out.len() < required {
        return Err(Error::Capacity);
    }
    out[..start].copy_from_slice(&module[..start]);
    out[3] = new_bound.to_le_bytes();
    out[start..start + constants.len()].copy_from_slice(&constants.map(u32::to_le_bytes));
    let mut edits = [(l, read, zero), (b, group, mask)];
    if b < l {
        edits.swap(0, 1);
    }
    let (mut src, mut dst) = (start, start + constants.len());
    for (at, inst, value) in edits {
        let n = at - src;
        out[dst..dst + n].copy_from_slice(&module[src..at]);
        dst += n;
        let copy = [(4 << 16) | COPY, word(inst[1]), word(inst[2]), value];
        out[dst..dst + 4].copy_from_slice(&copy.map(u32::to_le_bytes));
        dst += 4;
        src = at + inst.len();
    }
    out[dst..required].copy_from_slice(&module[src..]);
    Ok(required * 4)
}

/// # Safety
/// Input must be readable and immutable for `bytes` bytes for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_uses_float64(input: *const u8, bytes: i32) -> i32 {
    if input.is_null() || bytes < 0 || bytes % 4 != 0 {
        return Error::Invalid as i32;
    }
    // SAFETY: borrowed for this call only, Word has alignment 1.
    let module = unsafe { slice::from_raw_parts(input.cast::<Word>(), bytes as usize / 4) };
    uses_float64(module).map_or_else(|e| e as i32, i32::from)
}

/// # Safety
/// The caller owns disjoint arrays of the stated byte lengths. The first
/// is immutable and the second is exclusively writable for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_lower_counter(
    input: *const u8,
    bytes: i32,
    output: *mut u8,
    capacity: i32,
) -> i32 {
    if input.is_null() || output.is_null() || bytes < 0 || bytes % 4 != 0 || capacity < 0 {
        return Error::Invalid as i32;
    }
    // SAFETY: both arrays are pinned and disjoint with byte alignment.
    let module = unsafe { slice::from_raw_parts(input.cast::<Word>(), bytes as usize / 4) };
    let out = unsafe { slice::from_raw_parts_mut(output.cast::<Word>(), capacity as usize / 4) };
    // The result fits within the caller's nonnegative i32 capacity.
    lower(module, out).map_or_else(|e| e as i32, |used| used as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(op: u32, n: u32) -> u32 {
        (n << 16) | op
    }

    #[test]
    fn singleton_groups_keep_other_instructions_and_ids() {
        for k in 0..256 {
            let id = k + 1;
            let bound = id + 15;
            let mut prefix = vec![
                0x0723_0203,
                0x0001_0300,
                0,
                bound,
                0,
                inst(71, 4),
                id,
                11,
                41,
                inst(21, 4),
                id + 1,
                32,
                0,
                inst(41, 3),
                id + 2,
                id + 3,
            ];
            let float_bits = [16, 32, 64, 32][k as usize % 4];
            prefix.extend([inst(TYPE_FLOAT, 3), id + 4, float_bits]);
            let function = [inst(FUNCTION, 5), id + 5, id + 6, 0, id + 7];
            let group = [inst(BALLOT, 5), id + 8, id + 9, id + 10, id + 3];
            let mut load = vec![inst(LOAD, 4), id + 1, id + 11, id];
            if k % 3 == 0 {
                load[0] = inst(LOAD, 6);
                load.extend([2, 4]);
            }
            let mut input = prefix.clone();
            input.extend(function);
            prefix[3] += 3;
            let mut expected = prefix;
            expected.extend([
                inst(43, 4),
                id + 1,
                bound,
                0,
                inst(43, 4),
                id + 1,
                bound + 1,
                1,
                inst(44, 7),
                id + 8,
                bound + 2,
                bound + 1,
                bound,
                bound,
                bound,
            ]);
            expected.extend(function);
            for first in [true, false] {
                if first == (k % 2 == 0) {
                    input.extend(group);
                    expected.extend([inst(COPY, 4), id + 8, id + 9, bound + 2]);
                } else {
                    input.extend(&load);
                    expected.extend([inst(COPY, 4), id + 1, id + 11, bound]);
                }
                // A literal that resembles a type declaration is not an opcode.
                let unrelated = [inst(62, 3), inst(TYPE_FLOAT, 3), 64];
                input.extend(unrelated);
                expected.extend(unrelated);
            }
            input.extend([inst(253, 1), inst(56, 1)]);
            expected.extend([inst(253, 1), inst(56, 1)]);
            let input: Vec<_> = input.into_iter().map(u32::to_le_bytes).collect();
            let mut out = vec![[0; 4]; expected.len()];
            assert_eq!(uses_float64(&input), Ok(float_bits == 64));
            assert_eq!(lower(&input, &mut out[1..]), Err(Error::Capacity));
            assert!(out.iter().all(|&v| word(v) == 0));
            assert_eq!(lower(&input, &mut out), Ok(out.len() * 4));
            assert!(out.into_iter().map(word).eq(expected));
        }
    }

    #[test]
    fn malformed_counts_never_write_a_partial_module() {
        let mut dst = [[0x55; 4]; 32];
        for n in 0..256 {
            let count = if n == 0 { 0 } else { n + 3 };
            let data = [
                0x0723_0203,
                0x0001_0300,
                0,
                16,
                0,
                inst(TYPE_FLOAT, count),
                1,
                64,
            ]
            .map(u32::to_le_bytes);
            assert_eq!(uses_float64(&data), Err(Error::Invalid));
            assert_eq!(lower(&data, &mut dst), Err(Error::Invalid));
            assert_eq!(dst, [[0x55; 4]; 32]);
        }
    }
}
