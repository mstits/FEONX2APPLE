// SPDX-License-Identifier: MIT
//! SSA register renaming and lazy phi materialization, adapted from
//! Ryujinx.Graphics.Shader/Translation/Ssa.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::ssa::feo_ryu_place_phis;
use std::collections::HashMap;

const DEST: u32 = 1 << 31;
const PHI: i32 = -1;
const ADD_SOURCE: i32 = -2;

// The packed Operand.Value carries RegisterType in the high byte.
// The local map and phi mask use GetKeyFromRegister, whereas reaching
// definitions use the actual Register. Round trip the key for writes:
// raw pseudo-registers such as R255 share a key with the next bank.
fn canonical(reg: u32) -> Option<u32> {
    let index = reg & 0xffffff;
    let base = *[262, 0, 255, 266, 329, 336].get((reg >> 24) as usize)?;
    let key = base + index;
    Some(match key {
        0..255 => (1 << 24) | key,
        255..262 => (2 << 24) | (key - 255),
        262..266 => key - 262,
        266..329 => (3 << 24) | (key - 266),
        329..336 => (4 << 24) | (key - 329),
        _ => (5 << 24) | (key - 336),
    })
}

struct Block<'a> {
    dominator: usize,
    predecessors: &'a [u32],
}

#[derive(Clone, Copy)]
struct Access {
    block: usize,
    register: u32,
    site: i32,
}

struct Frame {
    block: usize,
    phi: i32,
    next: usize,
}

struct Plan<'a> {
    blocks: Vec<Block<'a>>,
    // Only registers with a definition need a column. This also avoids
    // scaling the frontier masks with the highest shadow register index.
    columns: HashMap<u32, usize>,
    masks: Vec<u64>,
    stride: usize,
    definitions: HashMap<(usize, u32), i32>,
    stack: Vec<Frame>,
    words: Vec<i32>,
}

fn list<'a>(input: &mut &'a [u32]) -> Option<&'a [u32]> {
    let (&len, rest) = input.split_first()?;
    let (row, rest) = rest.split_at_checked(len as usize)?;
    *input = rest;
    Some(row)
}

impl<'a> Plan<'a> {
    fn new(n: usize) -> Self {
        Self {
            blocks: Vec::with_capacity(n),
            columns: HashMap::new(),
            masks: Vec::new(),
            stride: 0,
            definitions: HashMap::new(),
            stack: Vec::new(),
            words: vec![1], // size of the bridge's operand table, including slot zero
        }
    }

    fn fresh(&mut self) -> Option<i32> {
        let id = self.words[0];
        self.words[0] = id.checked_add(1)?;
        Some(id)
    }

    fn rename(mut self, mut data: &'a [u32], n: usize) -> Option<Vec<i32>> {
        let mut graph = vec![0; n + 1];
        let mut pending = Vec::new();
        let mut site = 0;
        for block in 0..n {
            let (&dom, rest) = data.split_first()?;
            data = rest;
            let predecessors = list(&mut data)?;
            let frontier = list(&mut data)?;
            if (dom != u32::MAX && dom as usize >= n)
                || predecessors
                    .iter()
                    .chain(frontier)
                    .any(|&id| id as usize >= n)
            {
                return None;
            }
            self.blocks.push(Block {
                dominator: dom as usize,
                predecessors,
            });
            graph[block] = graph.len() as u32;
            graph.extend_from_slice(frontier);

            for &access in list(&mut data)? {
                let register = access & !DEST;
                let key = canonical(register)?;
                if access & DEST != 0 {
                    let id = self.fresh()?;
                    self.words.extend([site, id]);
                    self.definitions.insert((block, key), id);
                    let next = self.columns.len();
                    self.columns.entry(key).or_insert(next);
                } else if let Some(&id) = self.definitions.get(&(block, key)) {
                    self.words.extend([site, id]);
                } else {
                    pending.push(Access {
                        block,
                        register,
                        site,
                    });
                }
                site += 1;
            }
        }
        if !data.is_empty() {
            return None;
        }
        if pending.is_empty() {
            return Some(self.words);
        }

        graph[n] = graph.len() as u32;
        self.place(&graph)?;
        // The pinned second pass caches the first global lookup of a key
        // within each block. A later write in that block is its outgoing
        // definition only, and must never satisfy a read before the write.
        let mut incoming = HashMap::new();
        let mut previous = None;
        for Access {
            block,
            register,
            site,
        } in pending
        {
            if previous != Some(block) {
                incoming.clear();
                previous = Some(block);
            }
            let key = canonical(register)?;
            let id = if let Some(&id) = incoming.get(&key) {
                id
            } else {
                let column = self.columns.get(&key).copied();
                let id = self.incoming(block, register, column)?;
                incoming.insert(key, id);
                id
            };
            self.words.extend([site, id]);
        }
        Some(self.words)
    }

    fn place(&mut self, graph: &[u32]) -> Option<()> {
        let n = self.blocks.len();
        if graph.len() == n + 1 || self.columns.is_empty() {
            return Some(());
        }
        self.stride = self.columns.len().div_ceil(64);
        let len = n.checked_mul(self.stride)?;
        let mask_len = i32::try_from(len).ok()?;
        self.masks.try_reserve_exact(len).ok()?;
        self.masks.resize(len, 0);
        for &(block, reg) in self.definitions.keys() {
            let bit = self.columns[&reg];
            self.masks[block * self.stride + bit / 64] |= 1 << (bit % 64);
        }
        // SAFETY: both vectors are disjoint, initialized, and held through
        // this synchronous call into the existing Rust frontier pass.
        let result = unsafe {
            feo_ryu_place_phis(
                graph.as_ptr(),
                i32::try_from(graph.len()).ok()?,
                self.masks.as_mut_ptr(),
                mask_len,
                n as i32,
            )
        };
        (result == 0).then_some(())
    }

    fn has_phi(&self, block: usize, column: Option<usize>) -> bool {
        self.stride != 0
            && column.is_some_and(|bit| {
                self.masks[block * self.stride + bit / 64] & (1 << (bit % 64)) != 0
            })
    }

    fn insert(&mut self, block: usize, reg: u32) -> Option<i32> {
        let phi = self.fresh()?;
        self.words.extend([PHI, block as i32, phi]);
        // Publish before traversing predecessors so loop back edges can
        // see this phi. A local write, if present, still wins at block exit.
        self.definitions.entry((block, reg)).or_insert(phi);
        self.stack.push(Frame {
            block,
            phi,
            next: 0,
        });
        Some(phi)
    }

    fn find(&mut self, start: usize, reg: u32, column: Option<usize>) -> Option<(usize, i32)> {
        let mut block = start;
        for _ in 0..self.blocks.len() {
            let dom = self.blocks.get(block)?.dominator;
            if let Some(&id) = self.definitions.get(&(block, reg)) {
                return Some((block, id));
            }
            if self.has_phi(block, column) {
                return Some((block, self.insert(block, reg)?));
            }
            if dom == block {
                // Undef belongs to the starting predecessor, even after a
                // multi-block walk up the immediate-dominator chain.
                return Some((start, -self.fresh()?));
            }
            block = dom;
        }
        None // a malformed dominator cycle
    }

    fn incoming(&mut self, block: usize, reg: u32, column: Option<usize>) -> Option<i32> {
        let dom = self.blocks[block].dominator;
        let id = if self.has_phi(block, column) {
            // FindDefinitionForCurr inserts even if an earlier walk created
            // a phi here. FindDefinition, in contrast, checks definitions first.
            self.insert(block, reg)?
        } else if block == dom {
            -self.fresh()?
        } else {
            self.find(dom, reg, column)?.1
        };

        // Model the recursive insertion order with an explicit stack.
        // The parent gains its source only after all child sources exist.
        while let Some(frame) = self.stack.last_mut() {
            let phi = frame.phi;
            let Some(&pred) = self.blocks[frame.block].predecessors.get(frame.next) else {
                let finished = frame.block;
                self.stack.pop();
                if let Some(parent) = self.stack.last() {
                    self.words
                        .extend([ADD_SOURCE, parent.phi, finished as i32, phi]);
                }
                continue;
            };
            frame.next += 1;
            let depth = self.stack.len();
            let (owner, value) = self.find(pred as usize, reg, column)?;
            if self.stack.len() == depth {
                self.words.extend([ADD_SOURCE, phi, owner as i32, value]);
            }
        }
        Some(id)
    }
}

/// Register assignments and lazy phi sources for a function in the native IR.
pub(crate) fn renames(input: &[u32], blocks: usize) -> Option<Vec<i32>> {
    Plan::new(blocks).rename(input, blocks)
}

/// Plan a complete function's register replacements and ordered phi edits.
/// Each block supplies its immediate dominator and three length-prefixed
/// lists of predecessors, frontier members and register accesses. The high
/// access bit denotes a write. The output starts with the operand table size,
/// then pairs of site and value, PHI/block/value or ADD_SOURCE/phi/block/value.
/// Negative values name distinct undefined operands. Returns the required
/// word count without writing if short, or -1 on malformed input.
///
/// # Safety
/// The caller pins an initialized input of `len` words and an exclusive,
/// disjoint output of `capacity` writable words for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_ssa_defs(
    data: *const u32,
    len: i32,
    blocks: i32,
    out: *mut i32,
    capacity: i32,
) -> i32 {
    if data.is_null() || out.is_null() || blocks <= 0 || blocks > len / 4 || capacity < 0 {
        return -1;
    }
    // SAFETY: the bridge pins its packed list for this call.
    let input = unsafe { std::slice::from_raw_parts(data, len as usize) };
    let n = blocks as usize;
    let Some(words) = renames(input, n) else {
        return -1;
    };
    let Ok(used) = i32::try_from(words.len()) else {
        return -1;
    };
    if used <= capacity {
        // SAFETY: the destination has enough space and cannot overlap this
        // newly allocated Rust vector.
        unsafe {
            std::ptr::copy_nonoverlapping(words.as_ptr(), out, words.len());
        }
    }
    used
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: u32 = 1 << 24;
    const W: u32 = DEST | R;

    fn block(data: &mut Vec<u32>, dom: u32, pred: &[u32], frontier: &[u32], access: &[u32]) {
        data.push(dom);
        for part in [pred, frontier, access] {
            data.push(part.len() as u32);
            data.extend(part);
        }
    }

    fn run(data: &[u32], blocks: i32, out: &mut [i32]) -> i32 {
        // SAFETY: the two slices are disjoint and their extents are passed unchanged.
        unsafe {
            feo_ryu_ssa_defs(
                data.as_ptr(),
                data.len() as i32,
                blocks,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        }
    }

    fn plan(data: &[u32], blocks: i32) -> Vec<i32> {
        let mut short = [123];
        let needed = run(data, blocks, &mut short);
        assert!(needed > 1);
        assert_eq!(short, [123]);
        let mut out = vec![456; needed as usize + 1];
        assert_eq!(run(data, blocks, &mut out), needed);
        assert_eq!(out.pop(), Some(456));
        out
    }

    #[test]
    fn ordered_diamond_plans_across_register_banks() {
        for seed in 0..512u32 {
            let reg = match seed % 6 {
                0 => seed % 3,
                1 => R + seed % 255,
                2 => (2 << 24) + seed % 7,
                3 => (3 << 24) + seed % 63,
                4 => (4 << 24) + seed % 7,
                _ => (5 << 24) + 0xffffff - seed,
            };
            let inherited = seed & 8 != 0;
            let alternate = if reg == R { R + 1 } else { R };
            let first = if inherited { reg } else { alternate };
            let order = if seed & 16 == 0 { [1, 2] } else { [2, 1] };
            let mut data = Vec::new();
            block(&mut data, 0, &[], &[], &[first | DEST, first, 3]);
            block(&mut data, 0, &[0], &[3], &[reg | DEST, reg | DEST, reg]);
            block(&mut data, 0, &[0], &[3], &[reg]);
            block(&mut data, 0, &order, &[], &[reg, reg, reg | DEST, reg]);

            // Four local assignments precede any global/use-before-write
            // resolution. The second read in block 3 reuses the same phi.
            let phi = if inherited { 6 } else { 7 };
            let second = if inherited { 1 } else { -6 };
            let mut expected = vec![if inherited { 7 } else { 9 }];
            expected.extend([0, 1, 1, 1, 3, 2, 4, 3, 5, 3, 9, 4, 10, 4]);
            expected.extend([2, -5, 6, second, PHI, 3, phi]);
            for predecessor in order {
                let (owner, id) = if predecessor == 1 {
                    (1, 3)
                } else if inherited {
                    (0, 1)
                } else {
                    (2, -8)
                };
                expected.extend([ADD_SOURCE, phi, owner, id]);
            }
            expected.extend([7, phi, 8, phi]);
            assert_eq!(plan(&data, 4), expected, "seed {seed}");
        }
    }

    #[test]
    fn lazy_loop_phi_uses_its_own_back_edge() {
        let mut data = Vec::new();
        block(&mut data, 0, &[], &[], &[W]);
        block(&mut data, 0, &[0, 3, 4], &[1], &[]);
        block(&mut data, 1, &[1], &[1], &[R]);
        block(&mut data, 2, &[2], &[1], &[W]);
        block(&mut data, 2, &[2], &[1], &[]);
        assert_eq!(
            plan(&data, 5),
            [
                4, 0, 1, 2, 2, PHI, 1, 3, ADD_SOURCE, 3, 0, 1, ADD_SOURCE, 3, 3, 2, ADD_SOURCE, 3,
                1, 3, 1, 3,
            ]
        );
    }

    #[test]
    fn recursive_then_direct_use_inserts_two_phis_in_order() {
        // Block 1 reads a register dominated by a higher-index join.
        // The join later reads the same register at its own entry.
        let mut data = Vec::new();
        block(&mut data, 0, &[], &[], &[W]);
        block(&mut data, 3, &[3], &[], &[R]);
        block(&mut data, 0, &[0], &[3], &[W]);
        block(&mut data, 0, &[2, 4], &[], &[R]);
        block(&mut data, 0, &[0], &[3], &[]);
        let mut expected = vec![5, 0, 1, 2, 2];
        for (phi, site) in [(3, 1), (4, 3)] {
            expected.extend([PHI, 3, phi, ADD_SOURCE, phi, 2, 2]);
            expected.extend([ADD_SOURCE, phi, 0, 1, site, phi]);
        }
        assert_eq!(plan(&data, 5), expected);
    }

    #[test]
    fn pseudo_register_and_predicate_share_local_key_only() {
        let mut data = Vec::new();
        let zero = R + 255;
        let predicate = 2 << 24;
        block(&mut data, 0, &[], &[], &[DEST | zero, predicate]);
        block(&mut data, 0, &[0], &[], &[zero, predicate]);
        block(&mut data, 0, &[0], &[], &[predicate]);
        assert_eq!(plan(&data, 3), [3, 0, 1, 1, 1, 2, -2, 3, -2, 4, 1]);
    }

    #[test]
    fn multiword_phi_columns_keep_all_destinations() {
        let mut data = Vec::new();
        let regs: Vec<_> = (R..R + 193).collect();
        let writes: Vec<_> = regs.iter().map(|&r| r | DEST).collect();
        block(&mut data, 0, &[], &[], &[]);
        block(&mut data, 0, &[0], &[3], &writes);
        block(&mut data, 0, &[0], &[3], &writes);
        block(&mut data, 0, &[1, 2], &[], &regs);
        let words = plan(&data, 4);
        assert_eq!(words[0], 580);
        for i in 0..193 {
            let pos = 1 + 386 * 2 + i * 13;
            let j = i as i32;
            let id = j + 387;
            assert_eq!(
                words[pos..pos + 13],
                [
                    PHI,
                    3,
                    id,
                    ADD_SOURCE,
                    id,
                    1,
                    j + 1,
                    ADD_SOURCE,
                    id,
                    2,
                    j + 194,
                    j + 386,
                    id,
                ]
            );
        }
    }

    #[test]
    fn deep_dependencies_use_an_explicit_stack() {
        let mut data = Vec::new();
        let n = 16384;
        block(&mut data, 0, &[], &[1], &[W]);
        for i in 1..n - 1 {
            block(&mut data, 0, &[i - 1], &[i + 1], &[]);
        }
        block(&mut data, 0, &[n - 2], &[], &[R]);
        let words = plan(&data, n as i32);
        assert_eq!(words.len(), 5 + (n as usize - 1) * 7);
        assert_eq!(words[0], n as i32 + 1);
        assert_eq!(&words[3..6], &[PHI, n as i32 - 1, 2]);
        assert_eq!(
            &words[words.len() - 6..],
            &[ADD_SOURCE, 2, n as i32 - 2, 3, 1, 2]
        );
    }

    #[test]
    fn invalid_inputs_leave_the_result_unmodified() {
        let mut output = [99; 64];
        for (blocks, data) in [
            (0, &[][..]),
            (1, &[2, 0, 0, 0]),
            (1, &[0, 3, 0, 0]),
            (1, &[0, 1, 1, 0, 0]),
            (1, &[0, 0, 1, 1, 0]),
            (1, &[0, 0, 0, 1, 6 << 24]),
            (1, &[0, 0, 0, 0, 1]),
            (2, &[1, 0, 0, 1, R, 0, 0, 0, 0]),
            (1, &[u32::MAX, 0, 0, 1, R]),
        ] {
            assert_eq!(run(data, blocks, &mut output), -1);
            assert_eq!(output, [99; 64]);
        }
    }
}
