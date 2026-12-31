// SPDX-License-Identifier: MIT
//! Recover spilled buffer texture handles before bindless lowering.
//! Adapted from Ryujinx.Graphics.Shader/Translation/Optimizations/BindlessLocalMemory.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use std::collections::{HashMap, HashSet};

// Block headers carry the original block index. Edges use array positions.
// Memory events carry (bank, offset, load id or raw packed CBUF word, second word).
type Row = [i32; 5];
const BLOCK: i32 = 0;
const EDGE: i32 = 1;
const LOAD: i32 = 2;
const CALL: i32 = 3;
const UNKNOWN_BANK: i32 = 4;
const UNKNOWN_OFFSET: i32 = 5;
const UNKNOWN_VALUE: i32 = 6;
const WORD: i32 = 7;
const PAIR: i32 = 8;
const RELOAD: i32 = 9;
const READ: i32 = 10;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Scan {
    end: usize,
    bank: i32,
    offset: i32,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Handle {
    Word(i32),
    Pair(i32, i32),
}

struct Graph<'a> {
    rows: &'a [Row],
    ends: Vec<usize>,
    loads: HashMap<i32, Scan>,
}

impl<'a> Graph<'a> {
    fn parse(rows: &'a [Row]) -> Option<Self> {
        if rows.first()?[0] != BLOCK {
            return None;
        }
        let mut ends = Vec::new();
        let mut loads = HashMap::new();
        let mut edges_allowed = true;
        for (end, &[kind, bank, offset, id, _]) in rows.iter().enumerate() {
            match kind {
                BLOCK if end != 0 => ends.push(end),
                BLOCK => {}
                EDGE if edges_allowed => {}
                LOAD => {
                    if loads.insert(id, Scan { end, bank, offset }).is_some() {
                        return None;
                    }
                }
                CALL | UNKNOWN_BANK | UNKNOWN_OFFSET | UNKNOWN_VALUE | WORD | PAIR | RELOAD => {}
                _ => return None,
            }
            edges_allowed = matches!(kind, BLOCK | EDGE);
        }
        ends.push(rows.len());
        Some(Self { rows, ends, loads })
    }

    // Keep the address in the visited key. A reload can return to a block
    // already walked while looking for a different local word.
    fn resolve(&self, load: i32) -> Option<Handle> {
        let mut common = None;
        let mut visited = HashSet::new();
        let mut pending = vec![*self.loads.get(&load)?];
        while let Some(scan) = pending.pop() {
            if !visited.insert(scan) {
                continue;
            }
            let mut incoming = false;
            for &[kind, bank, offset, x, y] in self.rows[..scan.end].iter().rev() {
                match kind {
                    BLOCK => {
                        if bank == 0 || !incoming {
                            return None;
                        }
                        break;
                    }
                    EDGE => {
                        incoming = true;
                        pending.push(Scan {
                            end: *self.ends.get(bank as usize)?,
                            ..scan
                        });
                    }
                    LOAD => {}
                    CALL | UNKNOWN_BANK => return None,
                    _ if bank != scan.bank => {}
                    UNKNOWN_OFFSET => return None,
                    _ if offset != scan.offset => {}
                    RELOAD => {
                        pending.push(*self.loads.get(&x)?);
                        break;
                    }
                    WORD | PAIR => {
                        // Packed constant-buffer identifiers compare as signed
                        // ints, and an OR of two equal words is still a pair.
                        let handle = if kind == WORD {
                            Handle::Word(x)
                        } else {
                            Handle::Pair(x.min(y), x.max(y))
                        };
                        if common.is_some_and(|old| old != handle) {
                            return None;
                        }
                        common = Some(handle);
                        break;
                    }
                    // A matching store with no recognized source, or any
                    // other write to this word, kills the reaching definition.
                    _ => return None,
                }
            }
        }
        common
    }
}

fn plan(rows: &mut [Row]) -> Option<()> {
    let start = rows.iter().position(|row| row[0] == READ)?;
    let (events, reads) = rows.split_at_mut(start);
    let graph = Graph::parse(events)?;
    if reads.iter().any(|row| row[0] != READ) {
        return None;
    }
    let mut cache = HashMap::new();
    for row in reads {
        let id = row[1];
        *row = match *cache.entry(id).or_insert_with(|| graph.resolve(id)) {
            None => [READ, 0, 0, 0, 0],
            Some(Handle::Word(x)) => [READ, x, 0, 1, 0],
            Some(Handle::Pair(x, y)) => [READ, x, y, 2, 0],
        };
    }
    Some(())
}

/// Resolve all candidate reads of a function in one invocation. The final
/// read rows receive (first word, second word, word count, reserved).
///
/// # Safety
/// For a positive count, the bridge must pin an exclusive, initialized
/// span of that many consecutive five-i32 rows for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_spills(data: *mut i32, count: i32) -> i32 {
    if data.is_null() || count <= 0 {
        return -1;
    }
    // SAFETY: Row has i32 alignment and layout. The caller provides the rows.
    let rows = unsafe { std::slice::from_raw_parts_mut(data.cast::<Row>(), count as usize) };
    if plan(rows).is_some() { 0 } else { -1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: Row = [BLOCK, 0, 0, 0, 0];
    const UNCHANGED: Row = [READ, 0, 0, 0, 0];

    fn run(rows: &mut [Row]) -> i32 {
        // SAFETY: The vector or array owns all five words of each row.
        unsafe { feo_ryu_spills(rows.as_mut_ptr().cast(), rows.len() as i32) }
    }

    #[test]
    fn signed_pairs_agree_across_diamonds_only_when_both_words_match() {
        for n in 0i32..512 {
            let x = n.wrapping_mul(7919);
            let y = !x;
            let mut rows = [
                ENTRY,
                [PAIR, 1, n, x, y],
                [BLOCK, 1, 0, 0, 0],
                [PAIR, 1, n, y, x + (n & 1)],
                [BLOCK, 2, 0, 0, 0],
                [EDGE, 1, 0, 0, 0],
                [EDGE, 0, 0, 0, 0],
                [UNKNOWN_OFFSET, 2, 0, 0, 0],
                [UNKNOWN_VALUE, 1, n + 1, 0, 0],
                [LOAD, 1, n, 0, 0],
                [READ, 0, 0, 0, 0],
                [READ, 0, 0, 0, 0],
            ];
            assert_eq!(run(&mut rows), 0);
            let expected = if n & 1 == 0 {
                [READ, y, x, 2, 0]
            } else {
                UNCHANGED
            };
            assert_eq!(rows[10..], [expected; 2]);
        }
    }

    #[test]
    fn deep_spills_follow_the_load_position_and_do_not_recurse() {
        let mut rows = vec![ENTRY, [WORD, 3, 0, i32::MIN, 0]];
        for n in 0..4096 {
            rows.push([LOAD, 3, n, n, 0]);
            rows.push([CALL, 0, 0, 0, 0]);
            rows.push([RELOAD, 3, n + 1, n, 0]);
        }
        rows.push([LOAD, 3, 4096, 4096, 0]);
        rows.push([READ, 4096, 0, 0, 0]);
        assert_eq!(run(&mut rows), 0);
        assert_eq!(rows.last(), Some(&[READ, i32::MIN, 0, 1, 0]));
    }

    #[test]
    fn loop_needs_a_definition_and_an_unclobbered_path() {
        for (event, resolves) in [
            ([CALL, 0, 0, 0, 0], false),
            ([UNKNOWN_BANK, 0, 0, 0, 0], false),
            ([UNKNOWN_OFFSET, 7, 0, 0, 0], false),
            ([UNKNOWN_VALUE, 7, 8, 0, 0], false),
            ([UNKNOWN_OFFSET, 8, 0, 0, 0], true),
            ([UNKNOWN_VALUE, 7, 9, 0, 0], true),
        ] {
            let mut rows = [
                ENTRY,
                [WORD, 7, 8, 4, 0],
                [BLOCK, 1, 0, 0, 0],
                [EDGE, 0, 0, 0, 0],
                [EDGE, 1, 0, 0, 0],
                [LOAD, 7, 8, 1, 0],
                event,
                [READ, 1, 0, 0, 0],
            ];
            assert_eq!(run(&mut rows), 0);
            assert_eq!(
                rows[7],
                if resolves {
                    [READ, 4, 0, 1, 0]
                } else {
                    UNCHANGED
                }
            );
            rows[3] = [EDGE, 1, 0, 0, 0];
            rows[7] = [READ, 1, 0, 0, 0];
            assert_eq!(run(&mut rows), 0);
            assert_eq!(rows[7], UNCHANGED);
        }
    }

    #[test]
    fn malformed_records_are_rejected_before_rewriting() {
        let mut rows = [ENTRY, [READ, 55, 0, 0, 0], ENTRY];
        let before = rows;
        assert_eq!(run(&mut rows), -1);
        assert_eq!(rows, before);
        assert_eq!(run(&mut []), -1);
        // SAFETY: Null is rejected before constructing the borrowed slice.
        assert_eq!(unsafe { feo_ryu_spills(std::ptr::null_mut(), 1) }, -1);
        assert_eq!(run(&mut [ENTRY, [77, 0, 0, 0, 0], UNCHANGED]), -1);
        assert_eq!(
            run(&mut [ENTRY, [LOAD, 0, 0, 1, 0], [LOAD, 0, 0, 1, 0], UNCHANGED]),
            -1
        );
    }
}
