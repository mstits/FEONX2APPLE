// SPDX-License-Identifier: MIT
//! Late bindless decisions from Ryujinx.Graphics.Shader's BindlessElimination.cs
//! and BindlessLocalMemory.cs. Copyright (c) Ryujinx Team and Contributors
//! and nxnative contributors.

use crate::{bindless, spills};
use std::{mem::MaybeUninit, sync::LazyLock};

// Instruction, SamplerType and OperandType in the pinned shader IR.
const AND: i32 = 20;
const OR: i32 = 23;
const CALL: i32 = 27;
const LOAD: i32 = 79;
const LOD: i32 = 80;
const MIN_U32: i32 = 93;
const SHR_U32: i32 = 106;
const STORE: i32 = 113;
const SAMPLES: i32 = 117;
const SIZE: i32 = 118;
const TEX_1D: i32 = 1;
const BUFFER: i32 = 2;
const TEX_2D: i32 = 3;
const CONSTANT: i32 = 1;
const CBUF: i32 = 2;

/// Preserve only the dependencies used by direct binding and provenance
/// analysis. Shuffle uses its value input regardless of its control operands.
#[unsafe(no_mangle)]
pub extern "C" fn feo_ryu_bindless_edges(op: i32, storage: i32, count: i32) -> i32 {
    const COPY: i32 = 53;
    const SHL: i32 = 104;
    const SHUFFLE: i32 = 107;
    const STORAGE_BUFFER: i32 = 6;
    match op {
        -1 => count,
        COPY | SHUFFLE => 1,
        AND | OR | SHL | SHR_U32 => 2,
        LOAD if storage == STORAGE_BUFFER && count == 3 => 3,
        _ => 0,
    }
}

pub(crate) fn shape(ty: i32) -> i32 {
    // Ignore shadow, preserve array and multisample, and only alias a bare
    // buffer to a bare 1D texture.
    match ty & 0x3ff {
        BUFFER => TEX_1D,
        other => other,
    }
}

/// Check a phi candidate against all accurate types known at this instruction.
///
/// # Safety
/// For positive counts, the caller pins `count` readable SamplerType values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_bindless_accept(ty: i32, known: *const i32, count: i32) -> i32 {
    if count <= 0 || known.is_null() {
        return i32::from(count == 0);
    }
    // SAFETY: The caller pins the resource manager's list for this call.
    let types = unsafe { std::slice::from_raw_parts(known, count as usize) };
    i32::from(types.iter().all(|&other| shape(other) == shape(ty)))
}

/// Return the replacement type and number of zero operands to insert at
/// source 2 (optional Y coordinate, then optional explicit LOD). Queries
/// adopt the sampled type directly, including LOD instructions on buffers.
///
/// # Safety
/// `ty` must point to an exclusive initialized SamplerType when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_bindless_retype(
    ty: *mut i32,
    inst: i32,
    sampled: i32,
    options: i32,
    expand: i32,
) -> i32 {
    if ty.is_null() {
        return -1;
    }
    let query = matches!(inst & 0xffff, LOD | SIZE | SAMPLES);
    if !query && sampled != TEX_1D {
        return 0;
    }
    let add_y = !query && expand != 0;
    let add_lod = !query && options & 2 != 0;
    // SAFETY: The managed local is pinned, exclusive and non-null.
    unsafe { *ty = if add_y { TEX_2D } else { sampled } };
    i32::from(add_y) + i32::from(add_lod)
}

// Use the array pass's four-word instructions for all late accesses. Inputs
// occupy registers 0..5, results start at 6. A binary RHS is either a raw
// i32 (z=-1) or another register (z=-2). Other z values select a register.
const IMM: i32 = -1;
const REG: i32 = -2;
const DIRECT: i32 = 4 << 28;
const QUERY_WORDS: usize = 18 * 4;
type Table = [[i32; QUERY_WORDS]; 6];

static QUERIES: LazyLock<Option<Table>> = LazyLock::new(|| {
    let mut table = [[0; QUERY_WORDS]; 6];
    let data = table.as_flattened_mut();
    // SAFETY: The fixed array contains all six complete query plans.
    if unsafe { bindless::feo_ryu_bindless_queries(data.as_mut_ptr(), data.len() as i32) } != 0 {
        return None;
    }
    // The original query plans start temporaries at 5, use complemented
    // literals, and use register zero only as a sentinel. Reserve it for
    // a fresh zero literal on each conditional select.
    let reg = |x: i32| x + i32::from(x >= 5);
    for row in &mut table {
        for op in row.as_chunks_mut::<4>().0 {
            let [inst, x, y, z] = *op;
            *op = match (inst, z) {
                (0, _) => break,
                (LOAD, _) => [inst, reg(x), 0, 0],
                (_, 0) if y < 0 => [inst, reg(x), !y, IMM],
                (_, 0) => [inst, reg(x), reg(y), REG],
                (_, -1) => [inst, reg(x), reg(y), 0],
                (_, z) if z > 0 => [inst, reg(x), reg(y), reg(z)],
                _ => return None,
            };
        }
    }
    Some(table)
});

fn query(row: &mut [MaybeUninit<i32>], inst: i32, axis: i32, pooled: i32, lod: i32) -> Option<()> {
    let kind = match inst {
        SAMPLES => 2,
        SIZE if axis == 3 => 1,
        SIZE => 0,
        _ => return None,
    };
    let code = QUERIES.as_ref()?.get(kind + 3 * pooled as usize)?;
    let count = code
        .as_chunks::<4>()
        .0
        .iter()
        .take_while(|op| op[0] != 0)
        .count();
    let (params, body) = row.get_mut(..4 + count * 4)?.split_at_mut(4);
    params.write_copy_of_slice(&[
        if kind == 0 { lod } else { -1 },
        axis.wrapping_add(pooled),
        1i32.wrapping_shl(axis as u32),
        count as i32,
    ]);
    body.write_copy_of_slice(&code[..count * 4]);
    Some(())
}

fn dynamic(row: &mut [MaybeUninit<i32>], textures: i32, samplers: i32) -> Option<()> {
    if textures < 1 || samplers < 0 {
        return None;
    }
    // Keep the shift even on an image access. The next optimization pass
    // owns dead code removal. Sampler and texture limits are independent.
    let separate = samplers != 0;
    let count = 3 + usize::from(separate);
    let code = [
        [DIRECT, 8, if separate { 9 } else { 0 }, count as i32],
        [AND, 0, 0xfffff, IMM],
        [SHR_U32, 0, 20, IMM],
        [MIN_U32, 6, textures - 1, IMM],
        [MIN_U32, 7, samplers - 1, IMM],
    ];
    row.get_mut(..(count + 1) * 4)?
        .write_copy_of_slice(code[..=count].as_flattened());
    Some(())
}

/// Emit one descriptor access. A zero texture array length requests a
/// metadata query, otherwise the plan splits and clamps the packed handle.
///
/// # Safety
/// The caller supplies exclusive writable space for `words` aligned i32s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_bindless_access(
    data: *mut i32,
    words: i32,
    inst: i32,
    axis: i32,
    pooled: i32,
    lod: i32,
    textures: i32,
    samplers: i32,
) -> i32 {
    if data.is_null() || words < 4 || !matches!(pooled, 0 | 1) {
        return -1;
    }
    // SAFETY: The caller pins its writable stack span during replay planning.
    let row =
        unsafe { std::slice::from_raw_parts_mut(data.cast::<MaybeUninit<i32>>(), words as usize) };
    let result = if textures == 0 && samplers == 0 {
        query(row, inst, axis, pooled, lod)
    } else {
        dynamic(row, textures, samplers)
    };
    if result.is_some() { 0 } else { -1 }
}

// The bridge sends only calls and local memory operations, plus CFG
// delimiters. A raw event contains instruction, load id, source count,
// producer instruction and five (type, value) pairs for the memory
// operation's three sources and its value producer's first two inputs.
const BLOCK: i32 = -1;
const EDGE: i32 = -2;
const READ: i32 = -3;
type Event = [i32; 14];
type Row = [i32; 5];

fn event(raw: Event) -> Option<Row> {
    let [
        op,
        id,
        n,
        producer,
        bank_type,
        bank,
        offset_type,
        offset,
        ty,
        value,
        left,
        x,
        right,
        y,
    ] = raw;
    // Tags here are spills::Row's compact reaching-definition vocabulary.
    match op {
        BLOCK => Some([0, id, 0, 0, 0]),
        EDGE => Some([1, id, 0, 0, 0]),
        READ => Some([10, id, 0, 0, 0]),
        CALL => Some([3, 0, 0, 0, 0]),
        LOAD if id >= 0 && n == 2 && bank_type == CONSTANT && offset_type == CONSTANT => {
            Some([2, bank, offset, id, 0])
        }
        LOAD => None,
        _ if bank_type != CONSTANT => Some([4, 0, 0, 0, 0]),
        _ if offset_type != CONSTANT => Some([5, bank, 0, 0, 0]),
        STORE if n == 3 && ty == CBUF => Some([7, bank, offset, value, 0]),
        STORE if n == 3 && producer == LOAD => Some([9, bank, offset, id, 0]),
        STORE if n == 3 && producer == OR && left == CBUF && right == CBUF => {
            Some([8, bank, offset, x, y])
        }
        _ => Some([6, bank, offset, 0, 0]),
    }
}

pub(crate) fn recover(data: &mut [i32]) -> Option<i32> {
    // Compact forward in the original span. A read row never overtakes
    // an unprocessed event, and extra predecessor loads carry id -1.
    let mut start = None;
    let mut used = 0;
    for i in (0..data.len()).step_by(14) {
        let raw = *data[i..].first_chunk::<14>()?;
        if raw[0] == READ {
            start.get_or_insert(used / 5);
        } else if start.is_some() {
            return None;
        }
        if let Some(row) = event(raw) {
            data[used..used + 5].copy_from_slice(&row);
            used += 5;
        }
    }
    let first = i32::try_from(start?).ok()?;
    let count = i32::try_from(used / 5).ok()?;
    // SAFETY: The compact prefix holds count complete, initialized rows.
    let rc = unsafe { spills::feo_ryu_spills(data.as_mut_ptr(), count) };
    (rc == 0).then_some(first)
}

/// Classify local accesses and resolve spills. Return the first compact
/// result row, or -1 if the graph is invalid.
///
/// # Safety
/// For positive counts the bridge pins `count` exclusive initialized events.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_bindless_spills(data: *mut i32, count: i32) -> i32 {
    if data.is_null() || count <= 0 {
        return -1;
    }
    // SAFETY: The managed events are 14 contiguous i32s with no padding.
    let data = unsafe { std::slice::from_raw_parts_mut(data, count as usize * 14) };
    recover(data).unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(
        row: &mut [i32],
        inst: i32,
        axis: i32,
        pool: i32,
        textures: i32,
        samplers: i32,
    ) -> i32 {
        // SAFETY: The output slice is exclusive and valid for its full length.
        unsafe {
            feo_ryu_bindless_access(
                row.as_mut_ptr(),
                row.len() as i32,
                inst,
                axis,
                pool,
                1,
                textures,
                samplers,
            )
        }
    }

    #[test]
    fn pooled_indices_clip_independently_and_respect_output_bounds() {
        for i in 0..512i32 {
            let textures = 2 + i * 191;
            let samplers = if i % 3 == 0 { 0 } else { 2 + i * 11 };
            let n = if samplers == 0 { 16 } else { 20 };
            let mut row = [123; 21];
            assert_eq!(access(&mut row[..n - 1], 116, 0, 0, textures, samplers), -1);
            assert_eq!(row, [123; 21]);
            assert_eq!(access(&mut row, 116, 0, 0, textures, samplers), 0);
            let handle = (i as u32).wrapping_mul(0x8100_aa93);
            let mut regs = [0; 10];
            regs[0] = handle;
            for (j, &[inst, src, rhs, z]) in row[4..n].as_chunks::<4>().0.iter().enumerate() {
                assert_eq!(z, IMM);
                let lhs = regs[src as usize];
                regs[6 + j] = match inst {
                    AND => lhs & rhs as u32,
                    SHR_U32 => lhs >> rhs,
                    MIN_U32 => lhs.min(rhs as u32),
                    _ => panic!("unexpected dynamic opcode"),
                };
            }
            assert_eq!(row[0], DIRECT);
            assert_eq!(
                regs[row[1] as usize],
                (handle & 0xfffff).min(textures as u32 - 1)
            );
            if samplers != 0 {
                assert_eq!(
                    regs[row[2] as usize],
                    (handle >> 20).min(samplers as u32 - 1)
                );
            }
            assert_eq!(row[n], 123);
        }
    }

    #[test]
    fn metadata_stream_preserves_all_cached_query_arguments() {
        let mut raw = [[0; QUERY_WORDS]; 6];
        let data = raw.as_flattened_mut();
        // SAFETY: All six rows are exclusively borrowed by this call.
        assert_eq!(
            unsafe { bindless::feo_ryu_bindless_queries(data.as_mut_ptr(), data.len() as i32) },
            0
        );
        let mut row = [0; QUERY_WORDS + 4];
        for i in 0..512i32 {
            let pooled = i & 1;
            let axis = (i >> 1) % 4;
            let kind = if i % 3 == 0 { 2 } else { i32::from(axis == 3) };
            let inst = if kind == 2 { SAMPLES } else { SIZE };
            assert_eq!(access(&mut row, inst, axis, pooled, 0, 0), 0);
            assert_eq!(
                row[..3],
                [if kind == 0 { 1 } else { -1 }, axis + pooled, 1 << axis]
            );
            let template = &raw[(kind + 3 * pooled) as usize];
            let query = template
                .as_chunks::<4>()
                .0
                .iter()
                .take_while(|op| op[0] != 0);
            assert_eq!(query.clone().count(), row[3] as usize);
            for (&expected, &[op, x, y, z]) in query.zip(row[4..].as_chunks::<4>().0) {
                let reg = |v: i32| if v >= 6 { v - 1 } else { v };
                let decoded = match (op, z) {
                    (LOAD, _) => [op, reg(x), 0, 0],
                    (_, IMM) => [op, reg(x), !y, 0],
                    (_, REG) => [op, reg(x), reg(y), 0],
                    (_, 0) => [op, reg(x), reg(y), !0],
                    _ => [op, reg(x), reg(y), reg(z)],
                };
                assert_eq!(decoded, expected);
            }
        }
        assert_eq!(access(&mut row[..75], SIZE, 1, 1, 0, 0), -1);
        assert_eq!(access(&mut row, SIZE, 1, 2, 0, 0), -1);
        assert_eq!(access(&mut row, 116, 1, 0, 0, 0), -1);
    }

    #[test]
    fn live_shapes_and_retyping_preserve_query_semantics() {
        for i in 0..1024i32 {
            let mut ty = BUFFER;
            let sampled = 1 + i % 5;
            let options = (i >> 3) & 3;
            let expand = (i >> 5) & 1;
            let query = i & 1 != 0;
            let inst = if query { LOD | (1 << 16) } else { 116 };
            // SAFETY: ty is an initialized local.
            let count = unsafe { feo_ryu_bindless_retype(&mut ty, inst, sampled, options, expand) };
            if query || sampled != TEX_1D {
                assert_eq!(count, 0);
                assert_eq!(ty, if query { sampled } else { BUFFER });
            } else {
                assert_eq!(ty, if expand == 1 { TEX_2D } else { TEX_1D });
                assert_eq!(count, expand + ((options >> 1) & 1));
            }
            let flags = (i & 7) << 8;
            let known = [BUFFER | flags, TEX_1D | (flags ^ 1024)];
            // SAFETY: Both sampler types are live for the duration of the call.
            let accept = unsafe { feo_ryu_bindless_accept(TEX_1D | flags, known.as_ptr(), 2) };
            assert_eq!(accept, i32::from(flags & 768 == 0));
        }
        for op in 0..256 {
            for n in 0..8 {
                let expected = match op {
                    53 | 107 => 1,
                    20 | 23 | 104 | 106 => 2,
                    79 if n == 3 => 3,
                    _ => 0,
                };
                assert_eq!(feo_ryu_bindless_edges(op, 6, n), expected);
                assert_eq!(feo_ryu_bindless_edges(-1, 0, n), n);
            }
        }
    }

    #[test]
    fn spill_compaction_preserves_reads_and_clobbers() {
        for i in 0..512i32 {
            let x = i * 153;
            let y = !x;
            let bank = i % 17;
            let mut events = [[0; 14]; 6];
            events[0][0] = BLOCK;
            events[1] = [
                STORE, -1, 3, OR, CONSTANT, bank, CONSTANT, i, 4, 0, CBUF, x, CBUF, y,
            ];
            events[2] = [
                STORE,
                -1,
                3,
                0,
                CONSTANT,
                bank,
                CONSTANT,
                i + 1,
                CBUF,
                x,
                0,
                0,
                0,
                0,
            ];
            let expected = match i % 5 {
                0 => {
                    events[2][7] = i;
                    [10, x, 0, 1, 0]
                }
                1 => {
                    events[2][6] = 4;
                    [10, 0, 0, 0, 0]
                }
                2 => {
                    events[2][0] = CALL;
                    [10, 0, 0, 0, 0]
                }
                3 => {
                    events[2][0] = LOAD;
                    [10, y, x, 2, 0]
                }
                _ => [10, y, x, 2, 0],
            };
            events[3][..8].copy_from_slice(&[LOAD, i, 2, 0, CONSTANT, bank, CONSTANT, i]);
            for row in &mut events[4..] {
                row[..2].copy_from_slice(&[READ, i]);
            }
            // SAFETY: Each event contains 14 initialized i32s, exclusively borrowed.
            let start =
                unsafe { feo_ryu_bindless_spills(events.as_mut_ptr().cast(), events.len() as i32) };
            assert_eq!(start, if i % 5 == 3 { 3 } else { 4 });
            let at = start as usize * 5;
            assert_eq!(
                events.as_flattened()[at..at + 10],
                *[expected; 2].as_flattened()
            );
        }
        assert_eq!(recover(&mut [0; 13]), None);
        assert_eq!(recover(&mut [0; 14]), None);
    }
}
