// SPDX-License-Identifier: MIT
//! Shader CFG postorder and dominance, adapted from Ryujinx.Graphics.Shader
//! Translation/{ControlFlowGraph,Dominance}.cs.
//! Copyright (c) Ryujinx Team and Contributors.
//! Cooper, Harvey and Kennedy, "A Simple, Fast Dominance Algorithm".

use std::mem::MaybeUninit;

const NONE: usize = usize::MAX;

#[derive(Clone, Copy)]
struct Block {
    // Half-open range in the contiguous table of incoming edges.
    start: usize,
    end: usize,
    rank: usize,
    dom: usize,
    last_frontier: usize,
}

const EMPTY: Block = Block {
    start: 0,
    end: 0,
    rank: NONE,
    dom: NONE,
    last_frontier: NONE,
};

// The managed translator records Next before Branch. Discover the second
// edge only after returning from the first, including when they share a child.
fn postorder(edges: &[[u32; 2]], blocks: &mut [Block], work: &mut [usize]) -> usize {
    let mut depth = 1;
    let mut count = 0;
    work[0] = 0;
    blocks[0].rank = 0;
    while depth != 0 {
        let node = work[depth - 1];
        let child = edges[node]
            .into_iter()
            .find(|&to| to != u32::MAX && blocks[to as usize].rank == NONE);
        if let Some(to) = child {
            blocks[to as usize].rank = 0;
            work[depth] = to as usize;
            depth += 1;
        } else {
            depth -= 1;
            blocks[node].rank = count;
            work[blocks.len() + count] = node;
            count += 1;
        }
    }
    count
}

fn intersect(mut a: usize, mut b: usize, blocks: &[Block]) -> usize {
    while a != b {
        if blocks[a].rank < blocks[b].rank {
            a = blocks[a].dom;
        } else {
            b = blocks[b].dom;
        }
    }
    a
}

fn dominators(blocks: &mut [Block], order: &[usize], incoming: &[usize]) {
    blocks[0].dom = 0;
    loop {
        let mut changed = false;
        for &node in order.iter().rev().skip(1) {
            let b = blocks[node];
            let mut dom = NONE;
            for &pred in &incoming[b.start..b.end] {
                if blocks[pred].dom != NONE {
                    dom = if dom == NONE {
                        pred
                    } else {
                        intersect(pred, dom, blocks)
                    };
                }
            }
            if b.dom != dom {
                blocks[node].dom = dom;
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

// Emit in block order to preserve HashSet insertion order in the SSA pass.
// Once an ancestor has been visited for this join, so have all its parents.
fn frontiers(blocks: &mut [Block], incoming: &[usize], mut emit: impl FnMut(usize)) {
    for join in 0..blocks.len() {
        let b = blocks[join];
        if b.end - b.start < 2 {
            continue;
        }
        for &pred in &incoming[b.start..b.end] {
            let mut owner = pred;
            while owner != b.dom && owner != NONE && blocks[owner].last_frontier != join {
                blocks[owner].last_frontier = join;
                emit(owner);
                emit(join);
                owner = blocks[owner].dom;
            }
        }
    }
}

fn analyze(
    edges: &[[u32; 2]],
    full: bool,
    output: &mut [MaybeUninit<i32>],
    blocks: &mut [Block],
    work: &mut [usize],
) -> i32 {
    for &to in edges.as_flattened() {
        if to != u32::MAX {
            let Some(target) = blocks.get_mut(to as usize) else {
                return -1;
            };
            target.start += 1;
        }
    }
    let n = blocks.len();
    let (dfs, incoming) = work.split_at_mut(n * 2);
    let count = postorder(edges, blocks, dfs);
    let order = &dfs[n..n + count];

    // Convert predecessor counts into range ends. Filling backwards
    // leaves each start at the beginning of its range. The intersection
    // is independent of predecessor order.
    let mut end = 0;
    for b in blocks.iter_mut() {
        end += b.start;
        b.start = end;
        b.end = end;
    }
    for (from, pair) in edges.iter().enumerate() {
        for &to in pair {
            if to != u32::MAX {
                let b = &mut blocks[to as usize];
                b.start -= 1;
                incoming[b.start] = from;
            }
        }
    }
    dominators(blocks, order, incoming);

    let mut used = 0;
    let mut emit = |value: usize| {
        if let Some(word) = output.get_mut(used) {
            word.write(value as i32);
        }
        used += 1;
    };
    for b in blocks.iter() {
        emit(b.dom);
    }
    if full {
        emit(count);
        for &node in order {
            emit(node);
        }
        frontiers(blocks, incoming, emit);
    }
    i32::try_from(used).unwrap_or(-1)
}

/// Analyze one CFG. Return the required output length in i32 words, or -1
/// on invalid input. Output starts with one immediate dominator per block
/// (-1 for unreachable). A full analysis appends a count, that many postorder
/// indices, then (owner, frontier) pairs. Discard short output and retry.
///
/// # Safety
/// The caller pins `count` readable pairs of aligned i32 indices and a
/// disjoint, writable output span of `capacity` aligned i32s for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_analyze_cfg(
    edges: *const [u32; 2],
    count: i32,
    full: i32,
    output: *mut MaybeUninit<i32>,
    capacity: i32,
) -> i32 {
    if edges.is_null() || output.is_null() || count <= 0 || capacity < 0 || !matches!(full, 0 | 1) {
        return -1;
    }
    let n = count as usize;
    // SAFETY: The managed bridge borrows the two disjoint spans synchronously.
    let edges = unsafe { std::slice::from_raw_parts(edges, n) };
    // SAFETY: The result may be stack-allocated and need not be initialized.
    let output = unsafe { std::slice::from_raw_parts_mut(output, capacity as usize) };

    // No allocator traffic for typical small shader functions. Large graphs
    // use the same iterative walk, with bounded stack usage even for deep CFGs.
    const SMALL: usize = 64;
    if n <= SMALL {
        let mut blocks = [EMPTY; SMALL];
        let mut work = [0; 4 * SMALL];
        analyze(
            edges,
            full != 0,
            output,
            &mut blocks[..n],
            &mut work[..4 * n],
        )
    } else {
        analyze(
            edges,
            full != 0,
            output,
            &mut vec![EMPTY; n],
            &mut vec![0; 4 * n],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const END: u32 = u32::MAX;

    fn run(edges: &[[u32; 2]], full: bool, out: &mut [i32]) -> i32 {
        // SAFETY: The lengths describe the two borrowed, disjoint slices.
        unsafe {
            feo_ryu_analyze_cfg(
                edges.as_ptr(),
                edges.len() as i32,
                full as i32,
                out.as_mut_ptr().cast(),
                out.len() as i32,
            )
        }
    }

    // Independent oracle for small CFGs. A node dominates every block
    // that becomes unreachable after removing the node from the graph.
    fn visit(edges: &[[u32; 2]], node: u32, seen: &mut u128, order: &mut Vec<i32>) {
        if node != END && *seen & (1 << node) == 0 {
            *seen |= 1 << node;
            for to in edges[node as usize] {
                visit(edges, to, seen, order);
            }
            order.push(node as i32);
        }
    }

    #[test]
    fn compare_with_node_removal_on_512_graphs() {
        let mut rng = 17u32;
        for round in 0..512 {
            let n = round % 97 + 1;
            // A spine reaches every block. Mix in loops, cross-edges,
            // duplicate edges and either orientation of branch/fallthrough.
            let edges: Vec<_> = (0..n)
                .map(|i| {
                    rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                    let a = if i + 1 < n { i as u32 + 1 } else { END };
                    let b = match rng >> 29 {
                        0 => END,
                        1 => a,
                        _ => rng % n as u32,
                    };
                    if rng & 0x100 != 0 { [a, b] } else { [b, a] }
                })
                .collect();
            let mut order = Vec::new();
            visit(&edges, 0, &mut 0, &mut order);

            let mut dom = vec![0u128; n];
            let mut incoming = vec![Vec::new(); n];
            for (i, pair) in edges.iter().enumerate() {
                for &to in pair {
                    if to != END {
                        incoming[to as usize].push(i);
                    }
                }
                let mut seen = 1u128 << i;
                visit(&edges, 0, &mut seen, &mut Vec::new());
                for (j, set) in dom.iter_mut().enumerate() {
                    if i == j || seen & (1 << j) == 0 {
                        *set |= 1 << i;
                    }
                }
            }
            let mut out = vec![0; 1 + 2 * n + 2 * n * n];
            let used = run(&edges, true, &mut out);
            assert_eq!(out[0], 0);
            for i in 1..n {
                let closest = (0..n)
                    .filter(|&j| j != i && dom[i] & (1 << j) != 0)
                    .max_by_key(|&j| dom[j].count_ones())
                    .unwrap();
                assert_eq!(out[i], closest as i32);
            }
            assert_eq!(out[n], n as i32);
            assert_eq!(&out[n + 1..2 * n + 1], order);
            let mut actual = vec![Vec::new(); n];
            for pair in out[2 * n + 1..used as usize].as_chunks::<2>().0 {
                actual[pair[0] as usize].push(pair[1] as usize);
            }
            assert!(actual[0].is_empty());
            for (owner, list) in actual.iter().enumerate().skip(1) {
                let mask = 1u128 << owner;
                let expected: Vec<_> = (0..n)
                    .filter(|&join| {
                        incoming[join].len() >= 2
                            && (join == owner || dom[join] & mask == 0)
                            && incoming[join].iter().any(|&p| dom[p] & mask != 0)
                    })
                    .collect();
                assert_eq!(*list, expected, "round {round}, owner {owner}");
            }
            let mut pruned = vec![-2; n];
            assert_eq!(run(&edges, false, &mut pruned), n as i32);
            assert_eq!(pruned, &out[..n]);
        }
    }

    #[test]
    fn disconnected_cycle_and_short_output() {
        let edges = [[1, 2], [3, END], [3, END], [END, END], [5, END], [4, END]];
        let expected = [0, 0, 0, 0, -1, -1, 4, 3, 1, 2, 0, 2, 3, 1, 3];
        for capacity in 0..=expected.len() {
            let mut out = [-9; 16];
            assert_eq!(
                run(&edges, true, &mut out[..capacity]),
                expected.len() as i32
            );
            assert_eq!(&out[..capacity], &expected[..capacity]);
            assert!(out[capacity..].iter().all(|&v| v == -9));
        }
    }

    #[test]
    fn invalid_graphs_do_not_write() {
        let mut out = [-9; 4];
        assert_eq!(run(&[], true, &mut out), -1);
        assert_eq!(run(&[[END, 1]], true, &mut out), -1);
        assert_eq!(run(&[[END - 1, 0]], true, &mut out), -1);
        assert_eq!(out, [-9; 4]);
    }

    #[test]
    fn very_deep_walk_uses_no_recursion() {
        let mut edges: Vec<_> = (1..=32768).map(|i| [i, END]).collect();
        edges.last_mut().unwrap()[0] = 0;
        let mut out = vec![0; edges.len()];
        assert_eq!(run(&edges, false, &mut out), edges.len() as i32);
        for (index, &parent) in out.iter().enumerate() {
            assert_eq!(parent, index.saturating_sub(1) as i32);
        }
    }
}
