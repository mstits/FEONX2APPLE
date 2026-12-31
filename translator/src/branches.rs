// SPDX-License-Identifier: MIT
//! Redundant branches and constant edge pruning from Ryujinx.Graphics.Shader
//! Translation/Optimizations/{BranchElimination,Optimizer}.cs.
//! Copyright (c) Ryujinx Team and Contributors.

use std::{mem::MaybeUninit, ops::Range, slice};

const NONE: i32 = -1;
const EMPTY: i32 = -2;
const JUMP: i32 = 24;
const IF_FALSE: i32 = 25;
const IF_TRUE: i32 = 26;
const DROP: i32 = 1;
const TAKE: i32 = 2;
const TRIVIAL: i32 = 4;
const UNDEF: i32 = 8;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Block {
    next: i32,
    branch: i32,
    dom: i32,
    // Before local rewrites: first unconditional and last branch label IDs.
    // For folding: tail is the constant branch opcode, value its condition.
    head: i32,
    tail: i32,
    value: i32,
    first: i32,
    end: i32,
    action: i32,
    offset: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Phi {
    start: i32,
    count: i32,
}

impl Phi {
    fn range(self) -> Range<usize> {
        self.start as usize..self.start as usize + self.count as usize
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guard {
    phi: i32,
    incoming: i32,
    path: i32,
}

// Forward fallthroughs and dominators stay fixed. Propagation can replace
// operands or remove whole phis during it, so resolve *slots*, not values.
// The adapter tests those slots in the live graph just before committing.
fn eliminate(
    blocks: &mut [Block],
    phis: &[Phi],
    sources: &[i32],
    guards: &mut [MaybeUninit<Guard>],
) -> Option<i32> {
    let mut used = 0;
    for i in 0..blocks.len() {
        let b = blocks[i];
        blocks[i].action = NONE;
        if b.branch == NONE || b.next == NONE {
            continue;
        }
        let mut last = b.next;
        while last != NONE && blocks[last as usize].head == EMPTY {
            let empty = blocks[last as usize];
            if empty.branch != NONE {
                // Defer the managed exception to the original block visit.
                blocks[i].action = EMPTY;
                break;
            }
            last = empty.next;
        }
        if last == NONE || blocks[last as usize].head < 0 || blocks[last as usize].head != b.tail {
            continue;
        }

        let join = blocks[b.branch as usize];
        let start = used;
        for id in join.first..join.end {
            let src = &sources[phis[id as usize].range()];
            let mut incoming = None;
            for (slot, &owner) in src.iter().enumerate() {
                // Create and compact both preserve adjacent fallthroughs.
                if !(b.next..=last).contains(&owner) {
                    continue;
                }
                let current = incoming.get_or_insert_with(|| {
                    nearest(blocks, i as i32, |dom| src.iter().position(|&v| v == dom))
                        .map_or(NONE, |j| j as i32)
                });
                guards.get_mut(used)?.write(Guard {
                    phi: id,
                    incoming: *current,
                    path: slot as i32,
                });
                used += 1;
            }
        }
        blocks[i].offset = start as i32;
        blocks[i].action = (used - start) as i32;
    }
    Some(used as i32)
}

// A phi entry names its defining block, which may dominate the predecessor.
fn nearest(blocks: &[Block], mut dom: i32, lookup: impl Fn(i32) -> Option<usize>) -> Option<usize> {
    for _ in 0..blocks.len() {
        if dom == NONE {
            break;
        }
        if let Some(index) = lookup(dom) {
            return Some(index);
        }
        let parent = blocks[dom as usize].dom;
        if parent == dom {
            break;
        }
        dom = parent;
    }
    None
}

fn fold(blocks: &mut [Block], phis: &[Phi], sources: &mut [i32]) -> i32 {
    let mut changed = false;
    for b in blocks.iter_mut() {
        b.offset = NONE;
        b.action = 0;
        if matches!(b.tail, IF_FALSE | IF_TRUE) {
            if (b.tail == IF_TRUE) != (b.value != 0) {
                b.branch = NONE;
                b.action = DROP;
            } else if b.branch != NONE {
                b.next = NONE;
                b.tail = JUMP;
                b.action = TAKE;
            }
            changed |= b.action != 0;
        }
    }
    if !changed {
        return 0;
    }

    // Use offset as the visited bit, then replace it with the compact index.
    // Link reachable predecessors by original (block, edge) slot. Duplicate
    // edges are permitted and dead blocks must not contribute any sources.
    let n = blocks.len();
    let mut head = vec![usize::MAX; n];
    let mut links = vec![usize::MAX; n * 2];
    let mut work = vec![0];
    blocks[0].offset = 0;
    while let Some(i) = work.pop() {
        let b = blocks[i];
        for (side, child) in [b.next, b.branch].into_iter().enumerate() {
            if child != NONE {
                let to = child as usize;
                let edge = 2 * i + side;
                links[edge] = head[to];
                head[to] = edge;
                if blocks[to].offset == NONE {
                    blocks[to].offset = 0;
                    work.push(to);
                }
            }
        }
    }

    let mut count = 0;
    let mut previous: Option<usize> = None;
    let mut slot = vec![usize::MAX; n];
    for i in 0..n {
        let b = blocks[i];
        if b.offset == NONE {
            continue;
        }
        blocks[i].offset = count;
        count += 1;
        if let Some(prev) = previous {
            let p = &mut blocks[prev];
            if p.next == NONE && p.branch == i as i32 && p.tail == JUMP {
                p.action |= TRIVIAL;
            }
        }
        previous = Some(i);
        if head[i] == usize::MAX {
            blocks[i].action |= UNDEF;
            continue;
        }
        for phi in &phis[b.first as usize..b.end as usize] {
            // Ranges are disjoint, so a slot outside this phi is stale.
            // All-zero output tells the bridge to preserve the original
            // sources if no predecessor has a matching definition.
            let range = phi.range();
            for j in range.clone() {
                if sources[j] != NONE {
                    slot[sources[j] as usize] = j;
                }
                sources[j] = 0;
            }
            let mut edge = head[i];
            while edge != usize::MAX {
                if let Some(j) = nearest(blocks, (edge / 2) as i32, |dom| {
                    let j = slot[dom as usize];
                    range.contains(&j).then_some(j)
                }) {
                    sources[j] = 1;
                }
                edge = links[edge];
            }
        }
    }
    count
}

/// Plan one optimizer sweep (mode 0) or fold constant branches and plan
/// pruning (mode 1). Return guard count or live block count respectively,
/// zero for an unchanged fold, and -1 for malformed input.
///
/// # Safety
/// Each pointer must refer to the stated count of aligned elements in
/// disjoint, pinned memory for this call. Zero-length spans may be null.
/// Blocks and sources must be writable. Guards are output only.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_branches(
    mode: i32,
    blocks: *mut Block,
    n: i32,
    phis: *const Phi,
    p: i32,
    sources: *mut i32,
    s: i32,
    guards: *mut MaybeUninit<Guard>,
    capacity: i32,
) -> i32 {
    if !matches!(mode, 0 | 1)
        || n <= 0
        || blocks.is_null()
        || p < 0
        || (p != 0 && phis.is_null())
        || s < 0
        || (s != 0 && sources.is_null())
        || capacity < 0
        || (capacity != 0 && guards.is_null())
    {
        return -1;
    }
    // SAFETY: All nonempty slices borrow distinct buffers from the bridge.
    let blocks = unsafe { slice::from_raw_parts_mut(blocks, n as usize) };
    let phis = if p == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(phis, p as usize) }
    };
    let sources = if s == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(sources, s as usize) }
    };
    let guards = if capacity == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(guards, capacity as usize) }
    };

    let mut end = 0;
    for (i, b) in blocks.iter().enumerate() {
        if [b.next, b.branch, b.dom]
            .iter()
            .any(|&id| !(NONE..n).contains(&id))
            || (b.next != NONE && b.next != i as i32 + 1)
            || b.first != end
            || !(end..=p).contains(&b.end)
        {
            return -1;
        }
        end = b.end;
    }
    if end != p {
        return -1;
    }
    end = 0;
    for phi in phis {
        if phi.start != end || !(0..=s - end).contains(&phi.count) {
            return -1;
        }
        end += phi.count;
    }
    if end != s || sources.iter().any(|&id| !(NONE..n).contains(&id)) {
        return -1;
    }
    if mode == 0 {
        eliminate(blocks, phis, sources, guards).unwrap_or(-1)
    } else {
        fold(blocks, phis, sources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLANK: Block = Block {
        next: NONE,
        branch: NONE,
        dom: NONE,
        head: NONE,
        tail: NONE,
        value: 0,
        first: 0,
        end: 0,
        action: 0,
        offset: 0,
    };

    fn run(
        mode: i32,
        blocks: &mut [Block],
        phis: &[Phi],
        sources: &mut [i32],
        guards: &mut [Guard],
    ) -> i32 {
        // SAFETY: All spans are disjoint and pinned for this synchronous call.
        unsafe {
            feo_ryu_branches(
                mode,
                blocks.as_mut_ptr(),
                blocks.len() as i32,
                phis.as_ptr(),
                phis.len() as i32,
                sources.as_mut_ptr(),
                sources.len() as i32,
                guards.as_mut_ptr().cast(),
                guards.len() as i32,
            )
        }
    }

    #[test]
    fn abi_and_invalid_inputs() {
        assert_eq!(size_of::<Block>(), 40);
        assert_eq!(size_of::<Phi>(), 8);
        assert_eq!(size_of::<Guard>(), 12);
        assert_eq!(run(0, &mut [], &[], &mut [], &mut []), -1);
        for b in [
            Block { next: 0, ..BLANK },
            Block { branch: 1, ..BLANK },
            Block {
                dom: EMPTY,
                ..BLANK
            },
            Block { end: 1, ..BLANK },
            Block { first: -1, ..BLANK },
        ] {
            assert_eq!(run(0, &mut [b], &[], &mut [], &mut []), -1);
        }
        let b = Block { end: 1, ..BLANK };
        for (start, count, src) in [(0, -1, 0), (1, 1, 0), (0, i32::MAX, 0), (0, 1, 1)] {
            assert_eq!(
                run(1, &mut [b], &[Phi { start, count }], &mut [src], &mut []),
                -1
            );
        }
        let mut input = [BLANK; 3];
        input[0].branch = 2;
        input[0].next = 1;
        input[0].tail = 7;
        input[1].branch = 2;
        input[1].head = EMPTY;
        assert_eq!(run(0, &mut input, &[], &mut [], &mut []), 0);
        assert_eq!(input[0].action, EMPTY);
        input[1].head = 7;
        input[2].end = 1;
        assert_eq!(
            run(
                0,
                &mut input,
                &[Phi { start: 0, count: 1 }],
                &mut [1],
                &mut []
            ),
            -1
        );
    }

    #[test]
    fn guards_cover_every_fallthrough_source_in_512_graphs() {
        for round in 0..512i32 {
            let current = 1 + round % 7;
            let jump = current + 1 + round / 7 % 9;
            let join = jump + 1;
            let mut blocks = vec![BLANK; join as usize + 1];
            for (i, b) in blocks.iter_mut().enumerate().take(jump as usize) {
                b.dom = i.saturating_sub(1) as i32;
                b.next = i as i32 + 1;
                if i as i32 > current {
                    b.head = EMPTY;
                }
            }
            blocks[current as usize].tail = 43;
            blocks[current as usize].branch = join;
            blocks[jump as usize].head = if round % 5 == 0 { 42 } else { 43 };
            blocks[jump as usize].branch = join;
            blocks[join as usize].end = 2;
            let mut sources = Vec::new();
            let mut phis = Vec::new();
            let mut expected = Vec::new();
            for id in 0..2 {
                let start = sources.len();
                // Mix direct, dominating, missing and detached definitions.
                sources.extend(
                    (NONE..=join)
                        .rev()
                        .filter(|&i| (i * 13 + round * 7 + id).rem_euclid(11) < 3 + id),
                );
                let entries = &sources[start..];
                phis.push(Phi {
                    start: start as i32,
                    count: entries.len() as i32,
                });
                let incoming = entries
                    .iter()
                    .position(|&i| (0..=current).contains(&i))
                    .map_or(NONE, |i| i as i32);
                for (path, &owner) in entries.iter().enumerate() {
                    if (current + 1..=jump).contains(&owner) {
                        expected.push(Guard {
                            phi: id,
                            incoming,
                            path: path as i32,
                        });
                    }
                }
            }
            let mut guards = vec![
                Guard {
                    phi: -2,
                    incoming: -2,
                    path: -2
                };
                sources.len()
            ];
            let used = run(0, &mut blocks, &phis, &mut sources, &mut guards);
            let b = blocks[current as usize];
            if round % 5 == 0 {
                assert_eq!((used, b.action), (0, NONE));
            } else {
                assert_eq!((used, b.action, b.offset), (expected.len() as i32, used, 0));
                assert_eq!(guards[..used as usize], expected);
            }
        }
    }

    #[test]
    fn compare_pruning_with_reachability_fixed_point_on_512_graphs() {
        let mut seed = 17u32;
        let mut random = |limit: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 4) % limit
        };
        for round in 0..512 {
            let n = 1 + round % 64;
            let mut blocks = Vec::new();
            let mut phis = Vec::new();
            let mut sources = Vec::new();
            let mut edges = Vec::new();
            let mut flags = Vec::new();
            for i in 0..n {
                let tail = match random(5) {
                    0 => JUMP,
                    1 => NONE,
                    2 => IF_FALSE,
                    _ => IF_TRUE,
                };
                let value = [0, 0, i32::MIN, 1, -1][random(5) as usize];
                let next = if i + 1 < n && tail != JUMP {
                    i + 1
                } else {
                    NONE
                };
                let branch = if random(9) == 0 {
                    NONE
                } else {
                    random(n as u32) as i32
                };
                let dom = if i == 0 { 0 } else { random(i as u32) as i32 };
                blocks.push(Block {
                    next,
                    branch,
                    dom,
                    tail,
                    value,
                    first: i,
                    end: i + 1,
                    ..BLANK
                });
                let start = sources.len();
                sources.extend((NONE..n).filter(|_| random(4) == 0));
                phis.push(Phi {
                    start: start as i32,
                    count: (sources.len() - start) as i32,
                });
                let take = match tail {
                    IF_TRUE => Some(value != 0),
                    IF_FALSE => Some(value == 0),
                    _ => None,
                };
                let (edge, action) = match take {
                    Some(true) if branch != NONE => ([NONE, branch], TAKE),
                    Some(false) => ([next, NONE], DROP),
                    _ => ([next, branch], 0),
                };
                edges.push(edge);
                flags.push(action);
            }
            let original = blocks.clone();
            let defs = sources.clone();
            let count = run(1, &mut blocks, &phis, &mut sources, &mut []);
            if flags.iter().all(|&a| a == 0) {
                assert_eq!(count, 0);
                continue;
            }
            let mut live = vec![false; blocks.len()];
            live[0] = true;
            loop {
                let old = live.clone();
                for (i, pair) in edges.iter().enumerate() {
                    if old[i] {
                        for &to in pair {
                            if to != NONE {
                                live[to as usize] = true;
                            }
                        }
                    }
                }
                if old == live {
                    break;
                }
            }
            let order: Vec<_> = (0..blocks.len()).filter(|&i| live[i]).collect();
            assert_eq!(count as usize, order.len());
            for (i, b) in blocks.iter().enumerate() {
                if !live[i] {
                    assert_eq!((b.offset, b.action), (NONE, flags[i]));
                    continue;
                }
                let index = order.iter().position(|&j| j == i).unwrap();
                assert_eq!(b.offset, index as i32);
                if let Some(&after) = order.get(index + 1)
                    && edges[i] == [NONE, after as i32]
                    && (original[i].tail == JUMP || flags[i] == TAKE)
                {
                    flags[i] |= TRIVIAL;
                }
                let pred: Vec<_> = order
                    .iter()
                    .copied()
                    .filter(|&p| edges[p].contains(&(i as i32)))
                    .collect();
                if pred.is_empty() {
                    flags[i] |= UNDEF;
                } else {
                    let owners = &defs[phis[i].range()];
                    let mut keep = vec![0; owners.len()];
                    for mut p in pred {
                        loop {
                            if let Some(k) = owners.iter().position(|&o| o == p as i32) {
                                keep[k] = 1;
                                break;
                            }
                            if p == 0 {
                                break;
                            }
                            p = original[p].dom as usize;
                        }
                    }
                    assert_eq!(sources[phis[i].range()], keep, "round {round}, block {i}");
                }
                assert_eq!(b.action, flags[i], "round {round}, block {i}");
            }
        }
    }
}
