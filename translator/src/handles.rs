// SPDX-License-Identifier: MIT
//! Bindless handle provenance and table selection, adapted from
//! Ryujinx.Graphics.Shader/Translation/Optimizations/BindlessElimination.cs.
//! Copyright (c) Ryujinx Team and Contributors and nxnative contributors.

use std::collections::HashSet;

// HandleKind in the managed bridge. Only phi, copy, AND and OR have edges.
// A copy with a storage kind is evidence of a load, not a transparent copy.
const CBUF: u32 = 1;
const CONSTANT: u32 = 2;
const UNDEFINED: u32 = 3;
const PHI: u32 = 4;
const COPY: u32 = 5;
const AND: u32 = 6;
const OR: u32 = 7;
const LOAD: u32 = 8;
const INPUT_OR_STORAGE: u32 = 9;
const LITERAL_LOAD: u32 = 10;
const MEMORY: u32 = 11;

const POOLED: u32 = 1;
const IMAGE: u32 = 2;
const STORE: u32 = 4;
const DEFER: u32 = 8;
const NONE: u32 = u32::MAX;
const TEXTURE_MASK: u32 = 0xfffff;
const SAMPLER_MASK: u32 = !TEXTURE_MASK;

// NVN handles occupy alternate words. The three slot arrays only cover
// the first 32 entries of each table. Candidate selection permits the
// whole texture region, including the unindexed image table.
const COMBINED: u32 = 0x20 / 4;
const TEXTURES: u32 = 0x168 / 4;
const SAMPLERS: u32 = 0x568 / 4;

#[derive(Clone, Copy)]
struct Node<'a> {
    kind: u32,
    value: u32,
    children: &'a [u32],
}

impl Node<'_> {
    fn bank(self) -> u32 {
        self.value >> 27
    }

    fn offset(self) -> u32 {
        self.value & ((1 << 27) - 1)
    }

    fn table(self, base: u32, end: u32) -> bool {
        self.kind == CBUF
            && self.bank() == 2
            && (base..end).contains(&self.offset())
            && self.offset() & 1 == 0
    }

    fn slot(self, base: u32) -> bool {
        self.table(base, base + 2 * 32)
    }

    fn texture(self) -> bool {
        self.table(COMBINED, SAMPLERS) || (self.kind == CBUF && (3..17).contains(&self.bank()))
    }

    fn sampler(self) -> bool {
        // Unlike the dynamic slot proof, this test accepts either word.
        self.kind == CBUF && self.bank() == 2 && (SAMPLERS..SAMPLERS + 256).contains(&self.offset())
    }

    fn loaded(self) -> bool {
        matches!(self.kind, LOAD | INPUT_OR_STORAGE | LITERAL_LOAD | MEMORY)
    }
}

struct Graph<'a> {
    nodes: Vec<Node<'a>>,
    pending: Vec<u32>,
    visited: Vec<u32>,
    generation: u32,
}

impl<'a> Graph<'a> {
    fn parse(mut input: &'a [u32]) -> Option<Self> {
        let mut nodes = Vec::new();
        while !input.is_empty() {
            let (&[kind, value, n], rest) = input.split_first_chunk::<3>()?;
            let (children, next) = rest.split_at_checked(n as usize)?;
            let valid = match kind {
                PHI => true,
                COPY => n == 1,
                AND | OR => n == 2,
                _ => kind <= MEMORY && n == 0,
            };
            if !valid {
                return None;
            }
            nodes.push(Node {
                kind,
                value,
                children,
            });
            input = next;
        }
        if nodes
            .iter()
            .any(|node| node.children.iter().any(|&id| id as usize >= nodes.len()))
        {
            return None;
        }
        Some(Self {
            visited: vec![0; nodes.len()],
            nodes,
            pending: Vec::new(),
            generation: 0,
        })
    }

    fn node(&self, id: u32) -> Node<'a> {
        self.nodes[id as usize]
    }

    // Follow only exact immediate masks. A cycle of copies or masks has
    // no table leaf, so after at most N hops it still fails the slot proof.
    fn strip(&self, mut id: u32, mask: u32) -> u32 {
        for _ in 0..self.nodes.len() {
            let node = self.node(id);
            let matches = |id| {
                let rhs = self.node(id);
                rhs.kind == CONSTANT && rhs.value == mask
            };
            id = match (node.kind, node.children) {
                (COPY, &[source]) => source,
                (AND, &[a, b]) if mask != 0 && matches(a) => b,
                (AND, &[a, b]) if mask != 0 && matches(b) => a,
                _ => break,
            };
        }
        id
    }

    // None follows phis alone. Some(0) additionally unwraps plain copies.
    // Push in source order and pop in reverse, retaining the original
    // candidate priority and the first operand identity for duplicates.
    fn leaves(&mut self, root: u32, mask: Option<u32>, out: &mut Vec<u32>) {
        out.clear();
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.visited.fill(0);
            self.generation = 1;
        }
        self.pending.push(root);
        while let Some(id) = self.pending.pop() {
            let id = mask.map_or(id, |m| self.strip(id, m));
            let node = self.node(id);
            if node.kind != PHI {
                out.push(id);
            } else if self.visited[id as usize] != self.generation {
                self.visited[id as usize] = self.generation;
                self.pending.extend_from_slice(node.children);
            }
        }
    }

    fn all_slots(&mut self, root: u32, mask: u32, base: u32, scratch: &mut Vec<u32>) -> bool {
        self.leaves(root, Some(mask), scratch);
        let mut any = false;
        for &id in scratch.iter() {
            let leaf = self.node(id);
            if leaf.kind == UNDEFINED {
                continue;
            }
            if !leaf.slot(base) {
                return false;
            }
            any = true;
        }
        any
    }

    fn slot_pair(&mut self, t: u32, s: u32, scratch: &mut Vec<u32>) -> bool {
        self.all_slots(t, TEXTURE_MASK, TEXTURES, scratch)
            && self.all_slots(s, SAMPLER_MASK, SAMPLERS, scratch)
    }

    fn c2_slots(&mut self, root: u32, leaves: &mut Vec<u32>, scratch: &mut Vec<u32>) -> bool {
        self.leaves(root, Some(0), leaves);
        let mut any = false;
        for &id in leaves.iter() {
            let leaf = self.node(id);
            if leaf.kind == UNDEFINED {
                continue;
            }
            let bare = self.node(self.strip(id, TEXTURE_MASK));
            if !bare.slot(COMBINED) && !bare.slot(TEXTURES) {
                let (OR, &[a, b]) = (leaf.kind, leaf.children) else {
                    return false;
                };
                if !self.slot_pair(a, b, scratch) && !self.slot_pair(b, a, scratch) {
                    return false;
                }
            }
            any = true;
        }
        any
    }

    fn candidates(&mut self, flags: u32, work: &mut Work) -> bool {
        let pooled = flags & POOLED != 0;
        for &id in &work.leaves {
            let leaf = self.node(id);
            if leaf.table(COMBINED, SAMPLERS) {
                work.found.add(self, id, NONE);
            } else if leaf.kind == OR && flags & IMAGE == 0 {
                self.leaves(leaf.children[0], None, &mut work.left);
                self.leaves(leaf.children[1], None, &mut work.right);
                if pooled
                    && work
                        .left
                        .iter()
                        .chain(&work.right)
                        .any(|&i| self.node(i).loaded())
                {
                    return false;
                }
                for &a in &work.left {
                    for &b in &work.right {
                        let (t, s) = if self.node(a).sampler() && !self.node(b).sampler() {
                            (b, a)
                        } else {
                            (a, b)
                        };
                        let texture = self.node(t);
                        let sampler = self.node(s);
                        if texture.texture()
                            && ((sampler.kind == CBUF && sampler.bank() == texture.bank())
                                || (sampler.kind == CONSTANT && sampler.value & TEXTURE_MASK == 0))
                        {
                            work.found.add(self, t, s);
                        }
                    }
                }
            } else if (pooled && leaf.loaded())
                || (!pooled && matches!(leaf.kind, LOAD | INPUT_OR_STORAGE))
            {
                return false;
            }
        }
        // A bare word also used in an OR represents a partially built
        // handle. Only the complete combination is a binding candidate.
        work.found
            .ids
            .retain(|&[t, s]| s != NONE || !work.found.combined.contains(&self.node(t).value));
        true
    }
}

#[derive(Default)]
struct Candidates {
    ids: Vec<[u32; 2]>,
    seen: HashSet<(u32, u32, u32)>,
    combined: HashSet<u32>,
}

impl Candidates {
    fn add(&mut self, graph: &Graph<'_>, texture: u32, sampler: u32) {
        let value = graph.node(texture).value;
        let key = if sampler == NONE {
            (value, NONE, 0)
        } else {
            let s = graph.node(sampler);
            self.combined.insert(value);
            if s.kind == CBUF {
                self.combined.insert(s.value);
            }
            (value, s.kind, s.value)
        };
        if self.seen.insert(key) {
            self.ids.push([texture, sampler]);
        }
    }
}

#[derive(Default)]
struct Work {
    leaves: Vec<u32>,
    left: Vec<u32>,
    right: Vec<u32>,
    found: Candidates,
}

pub(super) fn analyze(input: &[u32], count: usize) -> Option<Vec<u32>> {
    let (roots, nodes) = input.split_at_checked(count.checked_mul(2)?)?;
    let mut graph = Graph::parse(nodes)?;
    let mut result = vec![0; count * 3];
    let mut work = Work::default();
    for (i, &[root, flags]) in roots.as_chunks::<2>().0.iter().enumerate() {
        if root as usize >= graph.nodes.len() || flags & !15 != 0 {
            return None;
        }
        let pos = i * 3;
        if graph.c2_slots(root, &mut work.leaves, &mut work.left) {
            result[pos] = 2;
            continue;
        }
        graph.leaves(root, None, &mut work.leaves);
        if !work.leaves.is_empty()
            && work
                .leaves
                .iter()
                .all(|&id| matches!(graph.node(id).kind, CBUF | INPUT_OR_STORAGE))
        {
            result[pos] = 1;
            continue;
        }
        if !matches!(graph.node(root).kind, PHI | OR) {
            continue;
        }
        work.found.ids.clear();
        work.found.seen.clear();
        work.found.combined.clear();
        if !graph.candidates(flags, &mut work) || work.found.ids.is_empty() {
            continue;
        }
        if work.found.ids.len() > 1 {
            // Never duplicate a store. Other ambiguous accesses wait for
            // the second pass, after single bindings establish their shapes.
            if flags & STORE != 0 {
                continue;
            }
            if flags & DEFER != 0 {
                result[pos + 1] = NONE;
                continue;
            }
        }
        result[pos + 1] = u32::try_from(work.found.ids.len()).ok()?;
        result[pos + 2] = u32::try_from(result.len()).ok()?;
        result.extend_from_slice(work.found.ids.as_flattened());
    }
    Some(result)
}

/// Analyze the unresolved handles in a basic block. Input starts with
/// (operand ID, flags) pairs followed by (kind, value, arity, sources...)
/// records. Each result header contains access class (0 disallowed, 1
/// allowed, 2 proven c2), pair count (-1 deferred), and an absolute offset
/// to ordered (texture ID, sampler ID or -1) pairs. Return the required
/// word count without partial writes on short output, or -1 on bad input.
///
/// # Safety
/// Both pointers must be aligned and valid for their declared numbers of
/// u32s, with initialized input and a disjoint, exclusively writable output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_handle_graph(
    input: *const u32,
    words: i32,
    count: i32,
    output: *mut u32,
    capacity: i32,
) -> i32 {
    if input.is_null() || output.is_null() || words <= 0 || count <= 0 || capacity < 0 {
        return -1;
    }
    // SAFETY: The managed caller pins its lists for this call only.
    let input = unsafe { std::slice::from_raw_parts(input, words as usize) };
    let Some(result) = analyze(input, count as usize) else {
        return -1;
    };
    let Ok(required) = i32::try_from(result.len()) else {
        return -1;
    };
    if required <= capacity {
        // SAFETY: The private vector fits in the caller's exclusive output.
        unsafe { std::ptr::copy_nonoverlapping(result.as_ptr(), output, result.len()) };
    }
    required
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Batch {
        data: Vec<u32>,
        count: u32,
    }

    impl Batch {
        fn node(&mut self, kind: u32, value: u32, children: &[u32]) -> u32 {
            let id = self.count;
            self.count += 1;
            self.data.extend([kind, value, children.len() as u32]);
            self.data.extend(children);
            id
        }

        fn buffer(&mut self, slot: u32, offset: u32) -> u32 {
            self.node(CBUF, slot << 27 | offset, &[])
        }

        fn request(&self, roots: &[[u32; 2]]) -> Vec<u32> {
            let mut packet = roots.as_flattened().to_vec();
            packet.extend(&self.data);
            packet
        }

        fn run(&self, roots: &[[u32; 2]]) -> Vec<u32> {
            let packet = self.request(roots);
            let mut short = [0xdeadbeef; 2];
            let n = call(&packet, roots.len() as i32, &mut short);
            assert!(n >= 3);
            assert_eq!(short, [0xdeadbeef; 2]);
            let mut output = vec![0xfeedface; n as usize + 1];
            assert_eq!(call(&packet, roots.len() as i32, &mut output), n);
            assert_eq!(output.pop(), Some(0xfeedface));
            output
        }
    }

    fn call(data: &[u32], count: i32, output: &mut [u32]) -> i32 {
        // SAFETY: The slices are disjoint and the call uses their exact lengths.
        unsafe {
            feo_ryu_handle_graph(
                data.as_ptr(),
                data.len() as i32,
                count,
                output.as_mut_ptr(),
                output.len() as i32,
            )
        }
    }

    #[test]
    fn distinguish_dynamic_slots_from_the_full_texture_table() {
        for offset in 0..640 {
            let mut b = Batch::default();
            let word = b.buffer(2, offset);
            let undef = b.node(UNDEFINED, 0, &[]);
            let phi = b.node(PHI, 0, &[word, undef]);
            let copied = b.node(COPY, 0, &[phi]);
            let result = b.run(&[[word, 0], [phi, 0], [copied, 0]]);
            let slot = (0..32).any(|i| offset == 8 + 2 * i || offset == 90 + 2 * i);
            if slot {
                assert_eq!(result, [2, 0, 0, 2, 0, 0, 2, 0, 0]);
            } else if (8..346).step_by(2).any(|i| i == offset) {
                assert_eq!(result, [1, 0, 0, 0, 1, 9, 0, 0, 0, word, NONE]);
            } else {
                assert_eq!(result, [1, 0, 0, 0, 0, 0, 0, 0, 0]);
            }
        }
    }

    #[test]
    fn separate_slots_require_the_exact_mask_and_both_nonempty_sides() {
        for round in 0..1024 {
            let mut b = Batch::default();
            let t = b.buffer(2, 90 + 2 * (round % 35));
            let s = b.buffer(2, 346 + 2 * (round / 7 % 34));
            let undef = b.node(UNDEFINED, 0, &[]);
            let copied = b.node(COPY, 0, &[s]);
            let sampler = if round % 11 == 0 { undef } else { copied };
            let phi = b.node(PHI, 0, &[undef, sampler]);
            let bad_mask = u32::from(round % 5 == 0);
            let m1 = b.node(CONSTANT, 0xfffff ^ bad_mask, &[]);
            let m2 = b.node(CONSTANT, 0xfff00000, &[]);
            let left = b.node(AND, 0, &[m1, t]);
            let right = b.node(AND, 0, &[phi, m2]);
            let a = b.node(OR, 0, &[left, right]);
            let z = b.node(OR, 0, &[right, left]);
            let valid = round % 35 < 32 && round / 7 % 34 < 32 && bad_mask == 0 && sampler != undef;
            let class = if valid { 2 } else { 0 };
            assert_eq!(b.run(&[[a, 0], [z, POOLED]]), [class, 0, 0, class, 0, 0]);
        }
    }

    #[test]
    fn candidates_keep_reverse_phi_order_and_first_identity() {
        let mut b = Batch::default();
        let a = b.buffer(2, 8);
        let b0 = b.buffer(2, 10);
        let b1 = b.buffer(2, 10);
        let sampler = b.buffer(2, 347);
        let c = b.buffer(2, 12);
        let bad = b.node(0, 0, &[]);
        let separate = b.node(OR, 0, &[sampler, a]);
        let inner = b.node(PHI, 0, &[c, b0, bad, b1]);
        let root = b.node(PHI, 0, &[a, inner, separate, inner]);
        // The first visit to the shared phi selects b1, then c. The OR
        // suppresses the bare texture word a even though its ID appeared first.
        let result = b.run(&[
            [root, 0],
            [root, DEFER],
            [root, IMAGE | STORE | POOLED],
            [root, IMAGE | POOLED],
        ]);
        assert_eq!(&result[..12], &[0, 3, 12, 0, NONE, 0, 0, 0, 0, 0, 3, 18]);
        assert_eq!(&result[12..18], &[b1, NONE, c, NONE, a, sampler]);
        assert_eq!(&result[18..], &[b1, NONE, c, NONE, a, NONE]);
    }

    #[test]
    fn uniform_cross_products_use_same_bank_or_a_constant_sampler() {
        for bank in 0..32 {
            let mut b = Batch::default();
            let t0 = b.buffer(bank, 128);
            let t1 = b.buffer(bank, 130);
            let sampler = b.buffer(bank, 0);
            let other = b.buffer((bank + 1) % 32, 0);
            let constant = b.node(CONSTANT, 0, &[]);
            let invalid = b.node(CONSTANT, 0x10400001, &[]);
            let textures = b.node(PHI, 0, &[t1, t0]);
            let samplers = b.node(PHI, 0, &[other, invalid, constant, sampler]);
            let root = b.node(OR, 0, &[textures, samplers]);
            let result = b.run(&[[root, POOLED]]);
            if (2..=16).contains(&bank) {
                assert_eq!(
                    result,
                    [
                        0, 4, 3, t0, sampler, t0, constant, t1, sampler, t1, constant
                    ]
                );
            } else {
                assert_eq!(result, [0, 0, 0]);
            }
        }
    }

    #[test]
    fn loaded_paths_distinguish_pools_and_buffer_textures() {
        for kind in [INPUT_OR_STORAGE, LOAD, LITERAL_LOAD, MEMORY] {
            let mut b = Batch::default();
            let t = b.buffer(2, 8);
            let loaded = b.node(kind, 0, &[]);
            let other = b.node(0, 0, &[]);
            let phi = b.node(PHI, 0, &[other, t, loaded]);
            let s = b.node(CONSTANT, 0x10400000, &[]);
            let or = b.node(OR, 0, &[phi, s]);
            let result = b.run(&[[phi, POOLED], [or, POOLED], [or, 0], [phi, 0]]);
            assert_eq!(&result[..9], &[0, 0, 0, 0, 0, 0, 0, 1, 12]);
            assert_eq!(&result[12..14], &[t, s]);
            if kind == LITERAL_LOAD || kind == MEMORY {
                assert_eq!(&result[9..12], &[0, 1, 14]);
                assert_eq!(&result[14..], &[t, NONE]);
            } else {
                assert_eq!(&result[9..12], &[0, 0, 0]);
            }
        }
    }

    #[test]
    fn cyclic_phis_and_copies_terminate_without_recursing() {
        let mut b = Batch::default();
        let t = b.buffer(2, 8);
        for id in 1..32768 {
            b.node(PHI, 0, &[id + 1]);
        }
        b.node(PHI, 0, &[1, t]);
        let cycle = b.node(COPY, 0, &[32769]);
        assert_eq!(b.run(&[[1, 0], [cycle, 0]]), [2, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn invalid_graphs_leave_output_untouched() {
        let mut output = [42; 8];
        for packet in [
            &[][..],
            &[0, 0],
            &[1, 0, CBUF, 0, 0],
            &[0, 16, CBUF, 0, 0],
            &[0, 0, 12, 0, 0],
            &[0, 0, PHI, 0, 2, 0],
            &[0, 0, COPY, 0, 0],
            &[0, 0, AND, 0, 1, 0],
            &[0, 0, OR, 0, 2, 0, 1],
            &[0, 0, PHI, 0, NONE],
        ] {
            assert_eq!(call(packet, 1, &mut output), -1);
        }
        assert_eq!(call(&[0, 0, CBUF, 0, 0], 0, &mut output), -1);
        assert_eq!(output, [42; 8]);
    }
}
