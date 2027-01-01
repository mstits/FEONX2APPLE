// SPDX-License-Identifier: MIT
//! Phi predecessor pruning from Ryujinx.Graphics.Shader/IntermediateRepresentation/PhiNode.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! A local used on multiple incoming edges has just one entry for this phi
//! in its use set. Discover surviving locals before issuing any unlinks.
//! Each edge is visited twice, regardless of operand or predecessor order.

const DROP: i32 = -1;
const UNLINK: i32 = -2;

fn retain(rows: &mut [i32]) -> Option<i32> {
    let mut small = [0_u64; 2];
    let mut large;
    let marked = if rows.len() <= 128 {
        &mut small[..]
    } else {
        large = vec![0_u64; rows.len().div_ceil(64)];
        &mut large[..]
    };

    // IDs are one-based. Zero represents every nonlocal, which carries
    // no use link. A dead predecessor complements the entire ID.
    for &row in rows.iter() {
        let id = if row < 0 { !row } else { row } as usize;
        if id > rows.len() {
            return None;
        }
        if row > 0 {
            let bit = id - 1;
            marked[bit / 64] |= 1 << (bit % 64);
        }
    }

    let mut kept = 0;
    for row in rows {
        if *row >= 0 {
            *row = kept;
            kept += 1;
        } else if *row != DROP {
            let bit = (!*row) as usize - 1;
            let word = &mut marked[bit / 64];
            let mask = 1 << (bit % 64);
            *row = if *word & mask == 0 { UNLINK } else { DROP };
            // Subsequent removed edges for the same local need no action.
            *word |= mask;
        }
    }
    Some(kept)
}

/// Replace predecessor IDs with stable destination indices, -1 (drop),
/// or -2 (drop and unlink). Return the survivor count, or -1 for invalid
/// arguments without modifying any rows.
///
/// # Safety
/// For positive counts, a non-null pointer must address `count` initialized,
/// aligned i32 values exclusively borrowed for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_phi_retain(rows: *mut i32, count: i32) -> i32 {
    if count == 0 {
        return 0;
    }
    if count < 0 || rows.is_null() {
        return -1;
    }
    // SAFETY: The caller pins the int span for this call. The byte length
    // of any positive i32 count fits isize on the 64-bit target.
    let rows = unsafe { std::slice::from_raw_parts_mut(rows, count as usize) };
    retain(rows).unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(rows: &mut [i32]) -> i32 {
        // SAFETY: The pointer and length come from one exclusive slice.
        unsafe { feo_ryu_phi_retain(rows.as_mut_ptr(), rows.len() as i32) }
    }

    #[test]
    fn repeated_locals_and_nonlocals() {
        let mut rows = [!2, !1, 0, !0, 2, !1, !6, 2, !2];
        assert_eq!(apply(&mut rows), 3);
        assert_eq!(rows, [DROP, UNLINK, 0, DROP, 1, DROP, UNLINK, 2, DROP]);
    }

    #[test]
    fn compare_with_searching_survivors_for_each_removed_local() {
        for seed in 0..512_u32 {
            let count = match seed % 8 {
                0..=3 => (seed % 243) as i32,
                i => [64, 127, 128, 129][(i - 4) as usize],
            };
            let mut state = seed;
            let input: Vec<_> = (0..count)
                .map(|index| {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    let id = match index % 5 {
                        0 => 0,
                        1 => count,
                        _ => (state % count as u32) as i32 + 1,
                    };
                    if state >> 31 == 0 { id } else { !id }
                })
                .collect();

            // As in the pinned method, a removed local remains linked
            // exactly when the surviving sources still reference it.
            let mut expected = input.clone();
            let mut dest = 0;
            for (index, row) in expected.iter_mut().enumerate() {
                if *row >= 0 {
                    *row = dest;
                    dest += 1;
                } else if *row == !0 || input.contains(&!*row) || input[..index].contains(row) {
                    *row = DROP;
                } else {
                    *row = UNLINK;
                }
            }
            let mut actual = input;
            assert_eq!(apply(&mut actual), dest);
            assert_eq!(actual, expected, "seed {seed}");
        }
    }

    #[test]
    fn large_fan_in_unlinks_each_identity_once() {
        let mut rows: Vec<_> = (1..=65_536).flat_map(|id| [!id, !id]).collect();
        assert_eq!(apply(&mut rows), 0);
        let (pairs, remainder) = rows.as_chunks::<2>();
        assert!(remainder.is_empty());
        assert!(pairs.iter().all(|&pair| pair == [UNLINK, DROP]));
    }

    #[test]
    fn invalid_ids_do_not_partially_commit() {
        for bad in [4, !4, i32::MAX, i32::MIN] {
            let mut rows = [2, !1, bad];
            assert_eq!(apply(&mut rows), -1);
            assert_eq!(rows, [2, !1, bad]);
        }
        // SAFETY: A null buffer is explicitly handled before dereferencing.
        unsafe {
            assert_eq!(feo_ryu_phi_retain(std::ptr::null_mut(), 0), 0);
            assert_eq!(feo_ryu_phi_retain(std::ptr::null_mut(), 1), -1);
            assert_eq!(feo_ryu_phi_retain(std::ptr::null_mut(), -1), -1);
        }
    }
}
