// SPDX-License-Identifier: MIT
//! SSA phi placement adapted from Ryujinx.Graphics.Shader/Translation/Ssa.cs.
//! Copyright (c) Ryujinx Team and Contributors.

// A definition contributes to every block reachable by one or more frontier
// edges. Only the final masks are observable: the second SSA pass still
// materializes each phi on demand, in operand and predecessor order.
fn place(graph: &[u32], masks: &mut [u64], pending: &mut [u64], stack: &mut [usize]) {
    let stride = masks.len() / pending.len();
    for word in 0..stride {
        let mut depth = 0;
        // Seed up to 64 registers per block. A definition is not itself a
        // phi, unless the frontier walk comes back to its defining block.
        for (block, row) in masks.chunks_exact_mut(stride).enumerate() {
            let defs = std::mem::take(&mut row[word]);
            if defs != 0 {
                pending[block] = defs;
                stack[depth] = block;
                depth += 1;
            }
        }

        while depth != 0 {
            depth -= 1;
            let block = stack[depth];
            let bits = std::mem::take(&mut pending[block]);
            for &join in &graph[graph[block] as usize..graph[block + 1] as usize] {
                let join = join as usize;
                let placed = &mut masks[join * stride + word];
                let fresh = bits & !*placed;
                if fresh == 0 {
                    continue;
                }
                *placed |= fresh;
                // Each block is on the stack iff it has pending bits.
                if pending[join] == 0 {
                    stack[depth] = join;
                    depth += 1;
                }
                pending[join] |= fresh;
            }
        }
    }
}

/// Replace per-block register definitions with iterated dominance-frontier
/// masks. The graph starts with blocks + 1 absolute offsets into its trailing
/// array of frontier indices. Each block has the same number of mask words.
/// Returns 0 on success, or -1 with masks untouched for malformed input.
///
/// # Safety
/// The caller pins disjoint, aligned buffers of `graph_len` readable u32s
/// and `mask_len` exclusively borrowed, initialized u64s for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_place_phis(
    graph: *const u32,
    graph_len: i32,
    masks: *mut u64,
    mask_len: i32,
    blocks: i32,
) -> i32 {
    if graph.is_null()
        || masks.is_null()
        || blocks <= 0
        || graph_len <= blocks
        || mask_len <= 0
        || mask_len % blocks != 0
    {
        return -1;
    }
    let n = blocks as usize;
    // SAFETY: The managed bridge passes both pinned spans synchronously.
    let graph = unsafe { std::slice::from_raw_parts(graph, graph_len as usize) };
    if graph[0] as usize != n + 1
        || graph[n] != graph_len as u32
        || graph[..=n].windows(2).any(|p| p[0] > p[1])
        || graph[n + 1..].iter().any(|&index| index as usize >= n)
    {
        return -1;
    }
    // SAFETY: The bridge owns an initialized, disjoint array of long masks.
    let masks = unsafe { std::slice::from_raw_parts_mut(masks, mask_len as usize) };
    const SMALL: usize = 64;
    if n <= SMALL {
        place(graph, masks, &mut [0; SMALL][..n], &mut [0; SMALL][..n]);
    } else {
        place(graph, masks, &mut vec![0; n], &mut vec![0; n]);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(graph: &[u32], masks: &mut [u64], n: usize) -> i32 {
        // SAFETY: All buffer extents are taken from the disjoint slices.
        unsafe {
            feo_ryu_place_phis(
                graph.as_ptr(),
                graph.len() as i32,
                masks.as_mut_ptr(),
                masks.len() as i32,
                n as i32,
            )
        }
    }

    #[test]
    fn compare_512_batches_with_transitive_closure() {
        let mut state = 17u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            state ^ (state >> 23)
        };
        for round in 0..512 {
            let n = 1 + round % 97;
            let stride = 1 + round % 16;
            let mut graph = vec![0; n + 1];
            let mut reach = vec![0u128; n];
            for owner in 0..n {
                graph[owner] = graph.len() as u32;
                for _ in 0..(next() % 5) {
                    let target = next() as usize % n;
                    graph.push(target as u32);
                    reach[owner] |= 1 << target;
                }
            }
            graph[n] = graph.len() as u32;

            // Warshall's algorithm on frontier edges only. Do not make
            // reachability reflexive: only cycles produce a phi at the seed.
            for via in 0..n {
                for owner in 0..n {
                    if reach[owner] & (1 << via) != 0 {
                        reach[owner] |= reach[via];
                    }
                }
            }
            let mut actual = vec![u64::MAX; n * stride + 2];
            let defs = &mut actual[1..=n * stride];
            for bits in defs.iter_mut() {
                *bits = match round % 4 {
                    0 => next(),
                    1 => 1 << (next() % 64),
                    2 if next() & 7 == 0 => next(),
                    _ => 0,
                };
            }
            let mut expected = vec![0; n * stride];
            for (owner, &targets) in reach.iter().enumerate() {
                let mut todo = targets;
                while todo != 0 {
                    let target = todo.trailing_zeros() as usize;
                    todo &= todo - 1;
                    for word in 0..stride {
                        expected[target * stride + word] |= defs[owner * stride + word];
                    }
                }
            }
            assert_eq!(run(&graph, defs, n), 0);
            assert_eq!(defs, expected, "round {round}");
            assert_eq!(actual[0], u64::MAX);
            assert_eq!(actual[n * stride + 1], u64::MAX);
        }
    }

    #[test]
    fn diamond_then_self_loop_preserves_high_bit_and_shadow_word() {
        // 0 -> {1,2}, {1,2} -> 3, 3 -> 3.
        let graph = [5, 7, 8, 9, 10, 1, 2, 3, 3, 3];
        let hi = 1u64 << 63;
        let mut masks = [0; 48];
        masks[0] = hi;
        masks[23] = 1;
        masks[35] = 2;
        masks[47] = 4;
        assert_eq!(run(&graph, &mut masks, 4), 0);
        let mut expected = [0; 48];
        expected[12] = hi;
        expected[24] = hi;
        expected[36] = hi;
        expected[47] = 7;
        assert_eq!(masks, expected);
    }

    #[test]
    fn large_cycle_is_iterative() {
        let n = 32768;
        let mut graph: Vec<_> = (n + 1..=2 * n + 1).collect();
        graph.extend(1..n);
        graph.push(0);
        let mut masks = vec![0; n as usize];
        masks[0] = 1;
        assert_eq!(run(&graph, &mut masks, n as usize), 0);
        assert!(masks.iter().all(|&bits| bits == 1));
    }

    #[test]
    fn malformed_inputs_do_not_change_masks() {
        let mut masks = [1, 2, 3, 4];
        for graph in [
            &[][..],
            &[3, 3],
            &[2, 3, 3],
            &[3, 4, 3],
            &[3, 3, 5, 0],
            &[3, 4, 4, 2],
            &[3, 4, 4, u32::MAX],
        ] {
            assert_eq!(run(graph, &mut masks, 2), -1);
        }
        assert_eq!(run(&[3, 3, 3], &mut masks[..3], 2), -1);
        assert_eq!(run(&[3, 3, 3], &mut masks, 0), -1);
        assert_eq!(run(&[3, 3, 3], &mut [], 2), -1);
        assert_eq!(masks, [1, 2, 3, 4]);
    }
}
