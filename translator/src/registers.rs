// SPDX-License-Identifier: MIT
//! Shader function register usage, adapted from Ryujinx.Graphics.Shader
//! Translation/RegisterUsage.cs. Copyright (c) Ryujinx Team and Contributors.

use std::{
    array,
    mem::MaybeUninit,
    ops::{BitAnd, BitOr, Not},
};

const NONE: u32 = u32::MAX;
const DEST: u32 = 1 << 31;
// Operand.PackRegInfo stores RegisterType in the high byte.
const FLAG: u32 = 0;
const GPR: u32 = 1;
const PRED: u32 = 2;
const UNIFORM: u32 = 3;
const UNIFORM_PRED: u32 = 4;
const SHADOW: u32 = 5;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Mask([u64; 8]);

impl BitOr for Mask {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(array::from_fn(|i| self.0[i] | rhs.0[i]))
    }
}

impl BitAnd for Mask {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self {
        Self(array::from_fn(|i| self.0[i] & rhs.0[i]))
    }
}

impl Not for Mask {
    type Output = Self;

    fn not(self) -> Self {
        Self(self.0.map(|bits| !bits))
    }
}

impl Mask {
    // The mask order defines the function ABI, independent of enum order.
    fn emit(self, put: &mut impl FnMut(u32)) {
        put(self.0.iter().map(|word| word.count_ones()).sum());
        for (lane, mut word) in self.0.into_iter().enumerate() {
            let class = [GPR, GPR, GPR, GPR, PRED, FLAG, UNIFORM, UNIFORM_PRED][lane];
            let base = if lane < 4 { lane as u32 * 64 } else { 0 };
            while word != 0 {
                put((class << 24) | (base + word.trailing_zeros()));
                word &= word - 1;
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Block<'a> {
    successors: [u32; 2],
    returns: bool,
    predecessors: &'a [u32],
    reads: Mask,
    writes: Mask,
    inputs: Mask,
    outputs: Mask,
    common: Mask,
}

fn list<'a>(data: &mut &'a [u32]) -> Option<&'a [u32]> {
    let (&length, rest) = data.split_first()?;
    let (values, rest) = rest.split_at_checked(length as usize)?;
    *data = rest;
    Some(values)
}

fn decode<'a>(mut data: &'a [u32], blocks: &mut [Block<'a>]) -> Option<&'a [u32]> {
    let n = blocks.len() as u32;
    let order = list(&mut data)?;
    if order.is_empty() || order.len() > blocks.len() || order.iter().any(|&id| id >= n) {
        return None;
    }
    for b in blocks {
        let (&[next, branch, returns], rest) = data.split_first_chunk()?;
        data = rest;
        b.successors = [next, branch];
        b.returns = returns == 1;
        b.predecessors = list(&mut data)?;
        if returns > 1
            || b.successors.iter().any(|&id| id != NONE && id >= n)
            || b.predecessors.iter().any(|&id| id >= n)
        {
            return None;
        }

        // Sources precede destinations, including read-modify-write operations.
        for &access in list(&mut data)? {
            let index = access & 0xffffff;
            let lane = match (access & !DEST) >> 24 {
                GPR if index < 256 => index as usize / 64,
                PRED => 4,
                FLAG => 5,
                UNIFORM => 6,
                UNIFORM_PRED => 7,
                SHADOW => continue, // Deferred Ampere writes never leave this block.
                _ => return None,
            };
            let bit = 1u64 << (index & 63);
            if access & DEST != 0 {
                b.writes.0[lane] |= bit;
            } else {
                b.reads.0[lane] |= bit & !b.writes.0[lane];
            }
        }
    }
    data.is_empty().then_some(order)
}

fn analyze(blocks: &mut [Block<'_>], order: &[u32], mut put: impl FnMut(u32)) {
    let mut outputs = Mask::default();
    // The pinned constructor defaults its two uniform masks to zero. Even
    // unconditional writes to these registers require an incoming argument.
    let mut common = Mask([!0, !0, !0, !0, !0, !0, 0, 0]);
    let mut first = true;
    loop {
        let mut changed = false;
        for &id in order.iter().rev() {
            let i = id as usize;
            let mut written = blocks[i].writes;
            if let Some((&head, tail)) = blocks[i].predecessors.split_first() {
                let p = &blocks[head as usize];
                let mut must = p.writes | p.common;
                let mut may = p.outputs;
                for &pred in tail {
                    let p = &blocks[pred as usize];
                    must = must & (p.writes | p.common);
                    may = may | p.outputs;
                }
                let b = &mut blocks[i];
                // As in RunPass, join inputs are added before narrowing the
                // common set. Only the backward pass tests inputs for changes.
                b.inputs = b.inputs | (may & !must);
                if !first {
                    must = must & b.common;
                }
                if b.returns {
                    common = common & (must | b.writes);
                }
                changed |= b.common != must;
                b.common = must;
                written = written | may | b.outputs;
            }
            let b = &mut blocks[i];
            if written != b.outputs {
                b.outputs = written;
                outputs = outputs | written;
                changed = true;
            }
        }
        for &id in order {
            let i = id as usize;
            let mut needed = blocks[i].reads;
            for to in blocks[i].successors {
                if to != NONE {
                    needed = needed | blocks[to as usize].inputs;
                }
            }
            let b = &mut blocks[i];
            let inputs = b.inputs | (needed & !b.common);
            changed |= b.inputs != inputs;
            b.inputs = inputs;
        }
        if !changed {
            break;
        }
        first = false;
    }

    if blocks.iter().any(|b| b.returns) {
        outputs.emit(&mut put);
    } else {
        put(0);
    }
    for b in blocks {
        if b.predecessors.is_empty() {
            (b.inputs | (outputs & !common)).emit(&mut put);
        }
    }
}

/// One call per function. A counted postorder list precedes each block's
/// (next, branch, return flag), counted predecessors and counted accesses.
/// Accesses use packed Operand.Value with bit 31 set for writes. Emit counted
/// output registers, then counted input registers for each entry in block
/// order. Return required word count, or -1 for malformed data.
///
/// # Safety
/// The caller pins disjoint, aligned spans of `length` initialized input
/// words and `capacity` writable output words for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_register_usage(
    data: *const u32,
    length: i32,
    count: i32,
    output: *mut MaybeUninit<u32>,
    capacity: i32,
) -> i32 {
    if data.is_null() || output.is_null() || count <= 0 || count > length / 5 || capacity < 0 {
        return -1;
    }
    // SAFETY: The synchronous bridge pins both buffers. Stack-allocated
    // results do not need to be initialized by the caller.
    let data = unsafe { std::slice::from_raw_parts(data, length as usize) };
    // SAFETY: The output buffer is writable and separate from the input.
    let output = unsafe { std::slice::from_raw_parts_mut(output, capacity as usize) };
    let n = count as usize;
    const SMALL: usize = 16;
    let mut stack;
    let mut heap;
    let blocks = if n <= SMALL {
        stack = [Block::default(); SMALL];
        &mut stack[..n]
    } else {
        heap = vec![Block::default(); n];
        &mut heap[..]
    };
    let Some(order) = decode(data, blocks) else {
        return -1;
    };
    let mut used = 0;
    analyze(blocks, order, |word| {
        if let Some(cell) = output.get_mut(used) {
            cell.write(word);
        }
        used += 1;
    });
    i32::try_from(used).unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(data: &[u32], n: i32, output: &mut [u32]) -> i32 {
        // SAFETY: Both spans and lengths are taken from disjoint slices.
        unsafe {
            feo_ryu_register_usage(
                data.as_ptr(),
                data.len() as i32,
                n,
                output.as_mut_ptr().cast(),
                output.len() as i32,
            )
        }
    }

    fn block(
        data: &mut Vec<u32>,
        next: u32,
        branch: u32,
        returns: bool,
        preds: &[u32],
        accesses: &[u32],
    ) {
        data.extend([next, branch, u32::from(returns), preds.len() as u32]);
        data.extend(preds);
        data.push(accesses.len() as u32);
        data.extend(accesses);
    }

    #[test]
    fn compare_512_branches_with_path_enumeration() {
        // Exhaust all combinations of read, write, both or neither in
        // four blocks. Join before return or take two independent exits.
        for case in 0..512 {
            let reg = (GPR << 24) | (case & 255);
            let mut ops = [const { Vec::new() }; 4];
            for (i, accesses) in ops.iter_mut().enumerate() {
                if case & (1 << (2 * i)) != 0 {
                    accesses.push(reg);
                }
                if case & (2 << (2 * i)) != 0 {
                    accesses.push(reg | DEST);
                }
            }
            let join = case < 256;
            let mut graph = vec![4, 3, 1, 2, 0];
            block(&mut graph, 1, 2, false, &[], &ops[0]);
            block(&mut graph, 3, NONE, false, &[0], &ops[1]);
            block(
                &mut graph,
                if join { 3 } else { NONE },
                NONE,
                !join,
                &[0],
                &ops[2],
            );
            block(
                &mut graph,
                NONE,
                NONE,
                true,
                if join { &[1, 2] } else { &[1] },
                &ops[3],
            );

            // A conditional write needs the incoming value on the other
            // path, even if the joined block overwrites it before use.
            let mut read = false;
            let mut written = [false; 2];
            for (path, wrote) in written.iter_mut().enumerate() {
                for i in [0, path + 1] {
                    read |= !*wrote && ops[i].contains(&reg);
                    *wrote |= ops[i].contains(&(reg | DEST));
                }
                if !join && path == 0 {
                    read |= !*wrote && ops[3].contains(&reg);
                    *wrote |= ops[3].contains(&(reg | DEST));
                }
            }
            let input =
                read || written[0] != written[1] || (join && !written[0] && ops[3].contains(&reg));
            let output = written[0] || written[1] || (join && ops[3].contains(&(reg | DEST)));
            let mut expected = Vec::new();
            for present in [output, input] {
                expected.push(u32::from(present));
                if present {
                    expected.push(reg);
                }
            }
            let mut actual = [NONE; 4];
            let used = run(&graph, 4, &mut actual);
            assert_eq!(&actual[..used as usize], expected, "case {case}");
        }
    }

    #[test]
    fn loop_and_short_buffers_match_pinned_pass() {
        // A back edge constrains the common set on the first pass.
        let a = GPR << 24;
        let x = a | 64;
        let y = FLAG << 24;
        let z = (UNIFORM_PRED << 24) | 2;
        let mut graph = vec![4, 2, 3, 1, 0];
        block(&mut graph, 1, NONE, false, &[], &[DEST | a]);
        block(&mut graph, 2, 3, false, &[0, 2], &[a, DEST | x]);
        block(&mut graph, 1, NONE, false, &[1], &[DEST | y]);
        block(&mut graph, NONE, NONE, true, &[1], &[x, DEST | z]);
        let expected = [4, a, x, y, z, 4, a, x, y, z];
        for cap in 0..=expected.len() {
            let mut actual = [NONE; 11];
            assert_eq!(run(&graph, 4, &mut actual[..cap]), expected.len() as i32);
            assert_eq!(actual[..cap], expected[..cap]);
            assert!(actual[cap..].iter().all(|&v| v == NONE));
        }
    }

    #[test]
    fn full_register_file_in_abi_order() {
        let mut regs = Vec::new();
        for class in [GPR, PRED, FLAG, UNIFORM, UNIFORM_PRED] {
            let count = if class == GPR { 256 } else { 64 };
            regs.extend((0..count).map(|index| (class << 24) | index));
        }
        let mut accesses = vec![SHADOW << 24, DEST | (SHADOW << 24)];
        for &reg in regs.iter().rev() {
            accesses.extend([reg, reg | DEST, reg]);
        }
        let mut graph = vec![1, 0];
        block(&mut graph, NONE, NONE, true, &[], &accesses);
        let mut actual = [NONE; 1026];
        assert_eq!(run(&graph, 1, &mut actual), 1026);
        for args in actual.as_chunks::<513>().0 {
            assert_eq!(args[0], 512);
            assert_eq!(args[1..], regs);
        }
    }

    #[test]
    fn long_chain_uniform_writes_and_nonreturning_function() {
        let uniform = (UNIFORM << 24) | 62;
        let gpr = (GPR << 24) | 254;
        for returns in [false, true] {
            let mut graph = vec![1024];
            graph.extend((0..1024).rev());
            block(
                &mut graph,
                1,
                NONE,
                false,
                &[],
                &[DEST | gpr, gpr, DEST | uniform],
            );
            for i in 1..1023 {
                block(&mut graph, i + 1, NONE, false, &[i - 1], &[gpr]);
            }
            block(&mut graph, NONE, NONE, returns, &[1022], &[]);
            let mut actual = [NONE; 5];
            let used = run(&graph, 1024, &mut actual);
            if returns {
                assert_eq!(used, 5);
                assert_eq!(actual, [2, gpr, uniform, 1, uniform]);
            } else {
                assert_eq!(used, 3);
                assert_eq!(actual[..3], [0, 1, uniform]);
            }
        }
    }

    #[test]
    fn malformed_inputs_never_write() {
        let mut actual = [NONE; 4];
        let graph = [1, 0, NONE, NONE, 1, 0, 1, GPR << 24];
        for end in 0..graph.len() {
            assert_eq!(run(&graph[..end], 1, &mut actual), -1);
        }
        for (index, value) in [
            (0, NONE),
            (1, 1),
            (2, 2),
            (4, 2),
            (5, 1),
            (6, 0),
            (7, (GPR << 24) | 256),
        ] {
            let mut broken = graph;
            broken[index] = value;
            assert_eq!(run(&broken, 1, &mut actual), -1);
        }
        assert_eq!(run(&graph, i32::MAX, &mut actual), -1);
        assert_eq!(actual, [NONE; 4]);
    }
}
