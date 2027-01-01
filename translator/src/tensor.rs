// SPDX-License-Identifier: MIT
//! HMMA.16816 argument planning from Ryujinx.Graphics.Shader
//! Translation/Transforms/TensorPass.cs. Copyright (c) Ryujinx Team and
//! Contributors and Copyright (c) 2026 nxnative contributors.
//!
//! These bit fields form part of the Metal helper's calling convention.
use std::slice;

const A_REUSE: i32 = 1;
const C_SLOT: i32 = 2;
const D_SLOT: i32 = 4;
const C_ZERO: i32 = 8;
const DIRECT: i32 = 16;
const TRANSPOSE: i32 = 32;
const GATHER: i32 = 64;
const FROM_D: i32 = 128;
const KEEP: i32 = 1 << 11;
const KEEP_ONLY: i32 = 1 << 27;
const B_MOVED: i32 = 1 << 28;

const NO_LOAD: i32 = -2;
const UNKNOWN_ROWS: i32 = -1;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Row {
    pub(crate) first: i32,
    pub(crate) end: i32,
    pub(crate) dest: [i32; 2],
    pub(crate) uses: [i32; 2],
    pub(crate) lanes: i32,
    // Input matrix indices become byte offsets for a direct load.
    pub(crate) offsets: [i32; 4],
    pub(crate) flags: i32,
    pub(crate) stride: i32,
}

impl Row {
    fn sources(self, words: &[i32]) -> &[i32] {
        &words[self.first as usize..self.end as usize]
    }

    fn load(&mut self, words: &[i32]) {
        let transpose = self.flags & TRANSPOSE;
        self.flags &= B_MOVED;
        self.stride = 0;
        if self.lanes >= 0 {
            let start = self.lanes as usize;
            let lanes = &words[start..start + 32];
            // The helper receives this difference even if the layout
            // check fails. Arithmetic follows unchecked shader integers.
            self.stride = lanes[1].wrapping_sub(lanes[0]);
            let count = self.offsets.into_iter().max().unwrap() as usize + 1;
            if self.stride > 0
                && self.stride % 16 == 0
                && lanes.as_chunks::<8>().0[..count].iter().all(|matrix| {
                    matrix[0].wrapping_sub(lanes[0]) % 16 == 0
                        && matrix
                            .windows(2)
                            .all(|pair| pair[1].wrapping_sub(pair[0]) == self.stride)
                })
            {
                self.flags |= DIRECT | transpose;
                self.offsets = self
                    .offsets
                    .map(|m| lanes[8 * m as usize].wrapping_sub(lanes[0]));
                return;
            }
        }
        if self.lanes != NO_LOAD && self.offsets.iter().fold(0, |mask, m| mask | (1 << m)) == 15 {
            self.flags |= GATHER | transpose;
        } else {
            self.offsets = [0; 4];
        }
    }
}

// Only D0 of a local HMMA gets the ID (producer index + 1). Check
// the complete pair because the high half may come from a different op.
fn producer(pair: &[i32], rows: &[Row], before: usize) -> Option<usize> {
    let j = (pair[0] as usize).wrapping_sub(1);
    (j < before && rows[j].dest == pair).then_some(j)
}

// Chains share one of eight accumulator slots. If all slots are busy,
// break only this link so the following instruction can begin a new chain.
fn chains(rows: &mut [Row], words: &[i32]) {
    let mut prev = vec![None; rows.len()];
    let mut next = vec![None; rows.len()];
    for i in 0..rows.len() {
        let src = rows[i].sources(words);
        let c = &src[9..11];
        if let Some(j) = producer(c, rows, i)
            && c[0] != c[1]
            && rows[j].uses == [1, 1]
            && !src[..9].iter().chain(&src[11..]).any(|v| c.contains(v))
        {
            prev[i] = Some(j);
            next[j] = Some(i);
        }
    }
    let mut busy = [false; 8];
    for i in 0..rows.len() {
        let src = rows[i].sources(words);
        rows[i].load(words);
        if i > 0 && src[3..7] == rows[i - 1].sources(words)[3..7] {
            rows[i].flags |= A_REUSE;
        }
        if let Some(j) = prev[i] {
            let slot = (rows[j].flags >> 8) & 7;
            rows[i].flags |= C_SLOT | (slot << 8);
            if next[i].is_none() {
                busy[slot as usize] = false;
            } else {
                rows[i].flags |= D_SLOT;
            }
        } else {
            if src[9..11] == [0, 0] {
                rows[i].flags |= C_ZERO;
            }
            if let Some(j) = next[i] {
                if let Some(slot) = busy.iter().position(|&b| !b) {
                    busy[slot] = true;
                    rows[i].flags |= D_SLOT | ((slot as i32) << 8);
                } else {
                    prev[j] = None;
                }
            }
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Keep {
    pair: Option<[usize; 2]>,
    last: Option<usize>,
    slot: Option<i32>,
    taken: bool,
    from_d: bool,
}

fn keep_destinations(rows: &mut [Row], words: &[i32]) {
    let mut live = vec![Keep::default(); rows.len()];
    for (i, row) in rows.iter().enumerate() {
        if row.flags & (A_REUSE | DIRECT | GATHER) != 0 {
            continue;
        }
        let src = row.sources(words);
        if let Some(x) = producer(&src[3..5], rows, i)
            && let Some(y) = producer(&src[5..7], rows, i)
            && (rows[x].flags | rows[y].flags) & D_SLOT == 0
        {
            live[i].pair = Some([x, y]);
            live[x].last = Some(i);
            live[y].last = Some(i);
        }
    }

    // The last consumer still reads the old value at its own instruction.
    // Allocate before resolving pairs, including slots whose partner spills.
    let mut until = [None; 24];
    for (i, value) in live.iter_mut().enumerate() {
        if let Some(last) = value.last
            && let Some(slot) = until.iter().position(|end| end.is_none_or(|e| e < i))
        {
            value.slot = Some(slot as i32);
            until[slot] = Some(last);
        }
    }

    for (i, row) in rows.iter_mut().enumerate() {
        if let Some([x, y]) = live[i].pair
            && let (Some(a), Some(b)) = (live[x].slot, live[y].slot)
        {
            row.flags |= FROM_D | a << 12 | b << 17;
            live[x].taken = true;
            live[y].taken = true;
            live[i].from_d = true;
        } else if i > 0 && row.flags & A_REUSE != 0 {
            live[i].from_d = live[i - 1].from_d;
        }
    }

    // Follow the actual IR use sets. Even a single external user or a
    // mixed A/B use requires writing the D registers as well as the slot.
    for (i, value) in live.iter().enumerate() {
        if !value.taken {
            continue;
        }
        let row = rows[i];
        rows[i].flags |= KEEP | value.slot.unwrap() << 22;
        let mut cursor = row.end as usize;
        let only_a = row.dest.into_iter().zip(row.uses).all(|(d, count)| {
            let start = cursor;
            cursor += count as usize;
            words[start..cursor].iter().all(|&user| {
                if user < 0 || !live[user as usize].from_d {
                    return false;
                }
                let src = rows[user as usize].sources(words);
                !src[..3].contains(&d) && !src[7..].contains(&d)
            })
        });
        if only_a {
            rows[i].flags |= KEEP_ONLY;
        }
    }
}

/// Plan one entire HMMA block. Zero means success, -1 invalid input.
/// Operand IDs are positive for references and nonpositive for interned
/// constants, with zero reserved for the integer zero.
///
/// # Safety
/// Nonempty spans must be initialized, aligned, disjoint and pinned until
/// return. The rows must be uniquely writable. Empty spans may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_tensor(
    rows: *mut Row,
    n: i32,
    words: *const i32,
    len: i32,
) -> i32 {
    if n == 0 && len == 0 {
        return 0;
    }
    if n <= 0 || len < 11 || rows.is_null() || words.is_null() {
        return -1;
    }
    // SAFETY: The adapter pins the two disjoint spans during this call.
    let rows = unsafe { slice::from_raw_parts_mut(rows, n as usize) };
    let words = unsafe { slice::from_raw_parts(words, len as usize) };
    let mut cursor = 0;
    for row in rows.iter() {
        if row.first != cursor
            || row.end > len
            || row.end < 11
            || row.end - 11 < cursor
            || row.uses.iter().any(|&v| v < 0)
            || row.flags & !(B_MOVED | TRANSPOSE) != 0
            || row.lanes < NO_LOAD
            || (row.lanes != NO_LOAD && row.offsets.iter().any(|m| !(0..4).contains(m)))
        {
            return -1;
        }
        cursor = row.end;
        for count in row.uses {
            if count > len - cursor {
                return -1;
            }
            cursor += count;
        }
        if words[row.end as usize..cursor as usize]
            .iter()
            .any(|user| !(-1..n).contains(user))
        {
            return -1;
        }
        if row.lanes != NO_LOAD && row.lanes != UNKNOWN_ROWS {
            if row.lanes != cursor || len - cursor < 32 {
                return -1;
            }
            cursor += 32;
        }
    }
    if cursor != len {
        return -1;
    }
    chains(rows, words);
    keep_destinations(rows, words);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn run(rows: &mut [Row], words: &[i32]) -> i32 {
        unsafe {
            feo_ryu_tensor(
                rows.as_mut_ptr(),
                rows.len() as i32,
                words.as_ptr(),
                words.len() as i32,
            )
        }
    }

    fn dest(i: usize) -> [i32; 2] {
        [i as i32 + 1, i as i32 + 1001]
    }

    // Construct the exact IR user lists, including escapes and multiple
    // appearances of one value in the same consuming operation.
    fn block(src: &[[i32; 11]], escapes: &[i32]) -> Vec<Row> {
        let mut words = Vec::new();
        let mut rows = Vec::new();
        for (i, op) in src.iter().enumerate() {
            let mut row = Row {
                first: words.len() as i32,
                dest: dest(i),
                lanes: NO_LOAD,
                ..Row::default()
            };
            words.extend(op);
            row.end = words.len() as i32;
            for (k, d) in row.dest.into_iter().enumerate() {
                let first = words.len();
                for (u, reader) in src.iter().enumerate() {
                    if reader.contains(&d) {
                        words.push(u as i32);
                    }
                }
                if escapes.contains(&d) {
                    words.push(-1);
                }
                row.uses[k] = (words.len() - first) as i32;
            }
            rows.push(row);
        }
        assert_eq!(run(&mut rows, &words), 0);
        rows
    }

    #[test]
    fn eight_accumulators_spill_and_restart() {
        for trial in 0..512 {
            let width = 1 + trial % 20;
            let mut ops = vec![[0; 11]; width * 2];
            let mut escapes = Vec::new();
            let mut expected = vec![A_REUSE; 2 * width];
            expected[0] = 0;
            let mut slot = 0;
            for j in 0..width {
                expected[j] |= C_ZERO;
                let c = dest(j);
                let i = 2 * width - j - 1;
                ops[i][9..].copy_from_slice(&c);
                if (j * 3 + trial) % 13 == 0 {
                    ops[i][7] = c[1];
                } else if (j + trial * 5) % 17 == 0 {
                    escapes.push(c[0]);
                } else if slot < 8 {
                    expected[j] |= D_SLOT | slot << 8;
                    expected[i] |= C_SLOT | slot << 8;
                    slot += 1;
                }
            }
            let rows = block(&ops, &escapes);
            assert_eq!(
                rows.iter().map(|r| r.flags).collect::<Vec<_>>(),
                expected,
                "trial {trial}"
            );
        }

        // Nine overlapping chains. The ninth spills, then starts again
        // when the first eight have already released their slots.
        let mut ops = vec![[0; 11]; 19];
        for i in 0..9 {
            ops[9 + i][9..].copy_from_slice(&dest(i));
        }
        ops[18][9..].copy_from_slice(&dest(17));
        let rows = block(&ops, &[]);
        assert_eq!(rows[8].flags, A_REUSE | C_ZERO);
        assert_eq!(rows[17].flags, A_REUSE | D_SLOT);
        assert_eq!(rows[18].flags, A_REUSE | C_SLOT);
    }

    #[test]
    fn keep_pairs_reuse_mixed_sources_and_escapes() {
        for trial in 0..512 {
            let width = 2 + trial % 39;
            let mut ops = vec![[0; 11]; width * 3];
            let mut escapes = Vec::new();
            let mut expected = vec![C_ZERO; 3 * width];
            let mut only = vec![true; width];
            for j in 0..width {
                ops[j][3] = -1 - j as i32;
                if (trial + j) % 7 == 0 {
                    escapes.push(dest(j)[0]);
                    only[j] = false;
                }
                let y = (j + trial / 5) % width;
                let k = width + 2 * j;
                ops[k][3..5].copy_from_slice(&dest(j));
                ops[k][5..7].copy_from_slice(&dest(y));
                ops[k + 1] = ops[k];
                expected[k + 1] |= A_REUSE;
                if (j * 5 + trial) % 11 == 0 {
                    ops[k + 1][7] = dest(y)[1];
                    only[y] = false;
                }
                // Every live interval begins before any consumer. Exactly
                // the first 24 destinations can be assigned slots.
                if j < 24 && y < 24 {
                    expected[j] |= KEEP | (j as i32) << 22;
                    expected[y] |= KEEP | (y as i32) << 22;
                    expected[k] |= FROM_D | (j as i32) << 12 | (y as i32) << 17;
                } else {
                    only[j] = false;
                    only[y] = false;
                }
            }
            for j in 0..width {
                if only[j] && expected[j] & KEEP != 0 {
                    expected[j] |= KEEP_ONLY;
                }
            }
            let rows = block(&ops, &escapes);
            assert_eq!(
                rows.iter().map(|r| r.flags).collect::<Vec<_>>(),
                expected,
                "trial {trial}"
            );
        }
    }

    #[test]
    fn direct_and_gather_offsets_with_wrapping_lane_addresses() {
        for trial in 0..512 {
            let matrix = if trial % 3 == 0 {
                [1, 0, 1, 0]
            } else {
                [3, 0, 2, 1]
            };
            let stride = [0, 8, 16, 48, 64, -16, 128, i32::MAX - 15][trial % 8];
            let mode = if trial & 8 != 0 { TRANSPOSE } else { 0 };
            let mut words = vec![0; 11];
            for i in 0i32..32 {
                let off = i / 8 * 80 + if trial & 16 != 0 && i >= 16 { 1 } else { 0 };
                let skew = i32::from(trial & 32 != 0 && i == 7);
                words.push(
                    (i32::MAX - trial as i32)
                        .wrapping_add(off + skew)
                        .wrapping_add((i % 8).wrapping_mul(stride)),
                );
            }
            let mut row = Row {
                end: 11,
                lanes: 11,
                flags: mode | B_MOVED,
                offsets: matrix,
                ..Row::default()
            };
            assert_eq!(run(slice::from_mut(&mut row), &words), 0);
            let direct = stride > 0
                && stride % 16 == 0
                && trial & 32 == 0
                && (trial & 16 == 0 || trial % 3 == 0);
            let (flag, offsets) = if direct {
                (DIRECT | mode, matrix.map(|m| m * 80))
            } else if trial % 3 != 0 {
                (GATHER | mode, matrix)
            } else {
                (0, [0; 4])
            };
            assert_eq!(
                (row.flags, row.offsets, row.stride),
                (B_MOVED | C_ZERO | flag, offsets, stride),
                "trial {trial}"
            );
        }
    }

    #[test]
    fn malformed_spans_do_not_rewrite_rows() {
        assert_eq!(size_of::<Row>(), 52);
        unsafe {
            assert_eq!(feo_ryu_tensor(ptr::null_mut(), 0, ptr::null(), 0), 0);
            assert_eq!(feo_ryu_tensor(ptr::null_mut(), 1, ptr::null(), 11), -1);
        }
        let ok = Row {
            end: 11,
            lanes: NO_LOAD,
            flags: B_MOVED,
            ..Row::default()
        };
        for mut bad in [
            Row { first: -1, ..ok },
            Row { end: 9, ..ok },
            Row { lanes: 11, ..ok },
            Row { uses: [1, 0], ..ok },
            Row {
                uses: [-1, 0],
                ..ok
            },
            Row {
                lanes: UNKNOWN_ROWS,
                offsets: [0, 1, 2, 4],
                ..ok
            },
        ] {
            assert_eq!(run(slice::from_mut(&mut bad), &[0; 11]), -1);
            assert_eq!(bad.flags, B_MOVED);
        }
        let mut bad = Row { uses: [1, 0], ..ok };
        let mut words = [0; 12];
        words[11] = 1;
        assert_eq!(run(slice::from_mut(&mut bad), &words), -1);
    }
}
