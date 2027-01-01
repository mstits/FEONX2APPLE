// SPDX-License-Identifier: MIT
//! Resolve guarded SSA values before shader resource lowering. Adapted from
//! Ryujinx.Graphics.Shader/Translation/Optimizations/Utils.cs (Ryujinx Team
//! and Contributors, nxnative).
//!
//! IDs denote object identity, independent of mutable BasicBlock.Index.
//! Value 1 is the requested operand. ID 0 denotes an absent block or value.

use std::{cell::RefCell, slice};

type Id = u32;
const PHI: i32 = -1;
const BIT_NOT: i32 = 22;
const BRANCH_FALSE: i32 = 25;
const BRANCH_TRUE: i32 = 26;
const EQUAL: i32 = 32;
const NOT_EQUAL: i32 = 41;
const COPY: i32 = 53;
const LOGICAL_NOT: i32 = 84;
const CONSTANT: i32 = 1;
const CONSTANT_BUFFER: i32 = 2;
const UNDEFINED: i32 = 6;
const MISSING: Id = Id::MAX;
const INVALID: i32 = -1;
const NEED_SUCCESSORS: i32 = -2;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Link {
    pub(crate) dom: Id,
    pub(crate) prev: Id,
    pub(crate) next: Id,
    pub(crate) branch: Id,
    // Last instruction and its condition in the sole predecessor.
    pub(crate) inst: i32,
    pub(crate) condition: Id,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Definition {
    pub(crate) kind: i32,
    pub(crate) value: i32,
    pub(crate) producer: Id,
    pub(crate) inst: i32,
    pub(crate) storage: i32,
    pub(crate) merge: Id,
    pub(crate) first: u32,
    pub(crate) count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Input {
    pub(crate) block: Id,
    pub(crate) value: Id,
}

const _: () = {
    assert!(size_of::<Link>() == 24);
    assert!(size_of::<Definition>() == 32);
    assert!(size_of::<Input>() == 8);
};

#[derive(Clone, Copy)]
struct Guard {
    branch: Id,
    value: Id,
    expected: bool,
}

// Each frame owns one active phi. A speculative descent resumes its
// parent only if it returns exactly the operand being probed.
struct Frame {
    id: Id,
    remaining: u32,
    undefined: u32,
    recurse: bool,
    probe: Id,
}

// Each guard has its own visited set. Tag by generation to avoid clearing
// the entire operand table per guard or scanning a growing chain of copies.
#[derive(Default)]
struct UnaryPath {
    seen: Vec<u32>,
    generation: u32,
}

impl UnaryPath {
    fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.seen.fill(0);
            self.generation = 1;
        }
    }

    fn enter(&mut self, producer: Id) -> bool {
        let i = producer as usize;
        if self.seen.len() <= i {
            self.seen.resize(i + 1, 0);
        }
        std::mem::replace(&mut self.seen[i], self.generation) != self.generation
    }
}

#[derive(Default)]
struct Scratch {
    frames: Vec<Frame>,
    active: Vec<bool>,
    unary: UnaryPath,
    guards: Vec<Guard>,
    roles: Vec<u8>,
    pending: Vec<Id>,
}

thread_local! {
    // The resolver has no managed callbacks and retains no IR references.
    static WORK: RefCell<Scratch> = RefCell::default();
}

struct Graph<'a> {
    blocks: &'a [Link],
    defs: &'a [Definition],
    inputs: &'a [Input],
    current: Id,
}

impl Graph<'_> {
    fn valid(&self) -> bool {
        let blocks = self.blocks.len() as u32;
        let values = self.defs.len() as u32;
        self.current < blocks
            && values > 1
            && self.defs[1].inst == PHI
            && self.blocks.iter().all(|b| {
                b.dom < blocks
                    && b.prev < blocks
                    && (b.next == MISSING || b.next < blocks)
                    && b.branch < blocks
                    && b.condition < values
            })
            && self.defs.iter().all(|d| {
                d.producer < values
                    && (d.inst != PHI || d.producer != 0)
                    && d.merge < blocks
                    && d.first as usize + d.count as usize <= self.inputs.len()
            })
            && self
                .inputs
                .iter()
                .all(|input| input.value < values && input.block < blocks)
    }

    fn sources(&self, d: Definition) -> &[Input] {
        &self.inputs[d.first as usize..][..d.count as usize]
    }

    fn same_operand(&self, a: Id, b: Id) -> bool {
        if a == b {
            return true;
        }
        let x = self.defs[a as usize];
        let y = self.defs[b as usize];
        x.kind == y.kind && x.value == y.value && matches!(x.kind, CONSTANT | CONSTANT_BUFFER)
    }

    fn guard(&self, block: Id, unary: &mut UnaryPath) -> Option<Guard> {
        let edge = self.blocks[block as usize];
        if edge.prev == 0 || !matches!(edge.inst, BRANCH_FALSE | BRANCH_TRUE) {
            return None;
        }
        let prev = self.blocks[edge.prev as usize];
        let taken = prev.branch == block;
        if prev.next == prev.branch || (!taken && prev.next != block) {
            return None;
        }
        let mut expected = (edge.inst == BRANCH_TRUE) == taken;
        let mut value = edge.condition;
        unary.reset();
        while value != 0 {
            let def = self.defs[value as usize];
            let invert = match def.inst {
                COPY if def.storage == 0 => false,
                LOGICAL_NOT | BIT_NOT => true,
                _ => break,
            };
            if !unary.enter(def.producer) {
                break;
            }
            value = self.sources(def).first()?.value;
            expected ^= invert;
        }
        Some(Guard {
            branch: edge.prev,
            value,
            expected,
        })
    }

    fn agrees(&self, a: Guard, b: Guard) -> bool {
        let equal = a.expected == b.expected;
        if equal && a.value == b.value {
            return true;
        }
        let x = self.defs[a.value as usize];
        let y = self.defs[b.value as usize];
        if x.producer == 0
            || y.producer == 0
            || x.inst == PHI
            || y.inst == PHI
            || x.count != y.count
        {
            return false;
        }
        if equal {
            if x.inst != y.inst {
                return false;
            }
        } else if !matches!((x.inst, y.inst), (EQUAL, NOT_EQUAL) | (NOT_EQUAL, EQUAL)) {
            // Matching full opcodes deliberately excludes FP comparisons.
            return false;
        }
        self.sources(x)
            .iter()
            .zip(self.sources(y))
            .all(|(a, b)| self.same_operand(a.value, b.value))
    }

    fn ancestors(&self, block: Id) -> impl Iterator<Item = Id> + '_ {
        std::iter::successors((block != 0).then_some(block), |&id| {
            let next = self.blocks[id as usize].dom;
            (next != id && next != 0).then_some(next)
        })
        .take(self.blocks.len())
    }

    fn dominates(&self, candidate: Id, block: Id) -> bool {
        self.ancestors(block).any(|b| b == candidate)
    }

    // A later loop iteration or a nested override can invalidate the
    // candidate even when the correct branch was taken.
    fn competing(
        &self,
        phi: Definition,
        query: Input,
        branch: Id,
        work: &mut Scratch,
    ) -> Result<bool, i32> {
        const OTHER: u8 = 1;
        const SEEN: u8 = 2;
        let mut any = false;
        let roles = &mut work.roles;
        roles.clear();
        roles.resize(self.blocks.len(), 0);
        for &other in self.sources(phi) {
            if other.block == query.block || self.same_operand(other.value, query.value) {
                continue;
            }
            if self.dominates(phi.merge, other.block) {
                return Ok(true);
            }
            roles[other.block as usize] = OTHER;
            any = true;
        }
        if !any {
            return Ok(false);
        }
        let stack = &mut work.pending;
        stack.clear();
        stack.push(query.block);
        for stop in [0, query.block, phi.merge, branch] {
            roles[stop as usize] = SEEN;
        }
        while let Some(id) = stack.pop() {
            let row = self.blocks[id as usize];
            if row.next == MISSING {
                return Err(NEED_SUCCESSORS);
            }
            for next in [row.next, row.branch] {
                match roles[next as usize] {
                    OTHER => return Ok(true),
                    SEEN => (),
                    _ => {
                        roles[next as usize] = SEEN;
                        stack.push(next);
                    }
                }
            }
        }
        Ok(false)
    }

    fn matches(&self, phi: Definition, query: Input, work: &mut Scratch) -> Result<bool, i32> {
        let Some(guard) = self.guard(query.block, &mut work.unary) else {
            return Ok(false);
        };
        // The input block denotes the definition, which may precede the
        // merge. Its guard must strictly dominate both the merge and use.
        for block in [phi.merge, self.current] {
            if guard.branch == block
                || !self.dominates(guard.branch, block)
                || self.dominates(query.block, block)
            {
                return Ok(false);
            }
        }
        if work
            .guards
            .iter()
            .any(|&current| self.agrees(current, guard))
        {
            return Ok(!self.competing(phi, query, guard.branch, work)?);
        }
        Ok(false)
    }

    // Scan from the latest source, chasing matched guards through arbitrary
    // phi chains. Speculative searches stop after one level. Only the outer
    // search may discard undefined alternatives. An explicit stack avoids
    // recursing on the host stack for long chains or cyclic SSA.
    fn resolve(&self, recurse: bool, work: &mut Scratch) -> Result<Id, i32> {
        if !self.valid() {
            return Err(INVALID);
        }
        work.frames.clear();
        work.active.clear();
        work.active.resize(self.defs.len(), false);
        work.guards.clear();
        for block in self.ancestors(self.current) {
            if let Some(guard) = self.guard(block, &mut work.unary) {
                work.guards.push(guard);
            }
        }
        let mut result = 0;
        let mut descend = Some((1, recurse));
        loop {
            if let Some((id, recurse)) = descend.take() {
                if id == 0 {
                    return Err(INVALID);
                }
                let def = self.defs[id as usize];
                if def.inst != PHI || work.active[def.producer as usize] {
                    result = id;
                } else {
                    work.active[def.producer as usize] = true;
                    work.frames.push(Frame {
                        id,
                        remaining: def.count,
                        undefined: 0,
                        recurse,
                        probe: 0,
                    });
                }
            }
            let Some(frame) = work.frames.last_mut() else {
                return Ok(result);
            };
            let phi = self.defs[frame.id as usize];
            if result != 0 {
                if result != frame.probe {
                    work.active[phi.producer as usize] = false;
                    work.frames.pop();
                    continue;
                }
                frame.probe = 0;
                result = 0;
            }
            let sources = self.sources(phi);
            if frame.remaining == 0 {
                if frame.recurse
                    && frame.undefined + 1 == phi.count
                    && let Some(last) = sources
                        .iter()
                        .rev()
                        .find(|s| self.defs[s.value as usize].kind != UNDEFINED)
                {
                    descend = Some((last.value, true));
                } else {
                    result = frame.id;
                }
                continue;
            }
            frame.remaining -= 1;
            let edge = sources[frame.remaining as usize];
            let recurse = frame.recurse;
            if self.matches(phi, edge, work)? {
                descend = Some((edge.value, recurse));
                continue;
            }
            let def = self.defs[edge.value as usize];
            let frame = work.frames.last_mut().ok_or(INVALID)?;
            if recurse && def.inst == PHI {
                frame.probe = edge.value;
                descend = Some((edge.value, false));
            } else if def.kind == UNDEFINED {
                frame.undefined += 1;
            }
        }
    }
}

/// Return the selected operand ID. A missing forward path requests a second
/// query with the additional successors. Invalid graphs never select a value.
///
/// # Safety
/// The managed caller pins each read-only table and passes its exact length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_last_operation(
    graph: *const Link,
    blocks: i32,
    defs: *const Definition,
    values: i32,
    edges: *const Input,
    inputs: i32,
    current: i32,
    recurse: i32,
) -> i32 {
    if graph.is_null()
        || defs.is_null()
        || edges.is_null()
        || blocks <= 0
        || values < 2
        || inputs <= 0
    {
        return INVALID;
    }
    let graph = unsafe {
        Graph {
            blocks: slice::from_raw_parts(graph, blocks as usize),
            defs: slice::from_raw_parts(defs, values as usize),
            inputs: slice::from_raw_parts(edges, inputs as usize),
            current: current as Id,
        }
    };
    WORK.with_borrow_mut(|work| match graph.resolve(recurse != 0, work) {
        Ok(id) => id as i32,
        Err(status) => status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Diamond {
        links: [Link; 10],
        defs: [Definition; 12],
        inputs: [Input; 9],
    }

    impl Diamond {
        fn graph(&self) -> Graph<'_> {
            Graph {
                blocks: &self.links,
                defs: &self.defs,
                inputs: &self.inputs,
                current: 5,
            }
        }

        fn new(seed: u32) -> Self {
            let mut links = [Link::default(); 10];
            let mut defs = [Definition::default(); 12];
            let mut inputs = [Input::default(); 9];
            // 1 splits to 2/3 and rejoins at 4. Test the guard again on 5.
            links[1] = Link {
                dom: 1,
                branch: 2,
                next: 3,
                ..Link::default()
            };
            links[2] = Link {
                dom: 1,
                prev: 1,
                next: 4,
                inst: if seed & 1 == 0 {
                    BRANCH_TRUE
                } else {
                    BRANCH_FALSE
                },
                condition: 8,
                ..Link::default()
            };
            links[3] = links[2];
            links[4] = Link {
                dom: 1,
                branch: 5,
                next: 6,
                ..Link::default()
            };
            links[5] = Link {
                dom: 4,
                prev: 4,
                inst: if seed & 2 == 0 {
                    BRANCH_TRUE
                } else {
                    BRANCH_FALSE
                },
                condition: 9,
                ..Link::default()
            };
            links[6] = links[5];
            defs[1] = Definition {
                producer: 1,
                inst: PHI,
                merge: 4,
                first: 1,
                count: 2,
                ..Definition::default()
            };
            for id in [2, 3] {
                inputs[id - 1] = Input {
                    block: id as Id,
                    value: id as Id,
                };
                defs[id] = Definition {
                    kind: CONSTANT,
                    value: id as i32,
                    ..Definition::default()
                };
            }
            let fp = if seed & 32 == 0 { 0 } else { 1 << 16 };
            defs[4] = Definition {
                producer: 4,
                inst: EQUAL | fp,
                first: 3,
                count: 2,
                ..Definition::default()
            };
            defs[5] = Definition {
                producer: 5,
                inst: if seed & 16 == 0 {
                    EQUAL | fp
                } else {
                    NOT_EQUAL | fp
                },
                first: 5,
                count: 2,
                ..Definition::default()
            };
            defs[8] = Definition {
                producer: 8,
                inst: if seed & 4 == 0 { COPY } else { LOGICAL_NOT },
                first: 7,
                count: 1,
                ..Definition::default()
            };
            defs[9] = Definition {
                producer: 9,
                inst: if seed & 8 == 0 { COPY } else { BIT_NOT },
                first: 8,
                count: 1,
                ..Definition::default()
            };
            defs[10] = Definition {
                kind: if seed & 256 == 0 {
                    CONSTANT
                } else {
                    CONSTANT_BUFFER
                },
                value: seed as i32,
                ..Definition::default()
            };
            defs[11] = defs[10];
            if seed & 128 != 0 {
                defs[11].value += 1;
            }
            inputs[3].value = 6;
            inputs[4].value = 10;
            inputs[5].value = if seed & 64 == 0 { 6 } else { 7 };
            inputs[6].value = 11;
            inputs[7].value = 4;
            inputs[8].value = 5;
            Self {
                links,
                defs,
                inputs,
            }
        }
    }

    #[test]
    fn taken_fallthrough_inversion_and_exact_integer_complements() {
        let mut work = Scratch::default();
        for seed in 0u32..512 {
            let ir = Diamond::new(seed);
            let expected = if seed & (64 | 128) != 0 || seed & 48 == 48 {
                1
            } else {
                2 + ((seed & 31).count_ones() & 1)
            };
            for recurse in [false, true] {
                assert_eq!(
                    ir.graph().resolve(recurse, &mut work),
                    Ok(expected),
                    "seed {seed}"
                );
            }
        }
    }

    #[test]
    fn nested_overrides_loop_edges_and_incomplete_paths() {
        let mut ir = Diamond::new(0);
        let mut work = Scratch::default();
        ir.links[2].next = 7;
        ir.links[7].next = MISSING;
        assert_eq!(ir.graph().resolve(true, &mut work), Err(NEED_SUCCESSORS));
        ir.links[7].next = 3;
        assert_eq!(ir.graph().resolve(true, &mut work), Ok(1));
        for stop in [1, 2, 4, 7] {
            ir.links[7].next = stop;
            assert_eq!(ir.graph().resolve(true, &mut work), Ok(2));
        }
        ir.links[3].dom = 4;
        assert_eq!(ir.graph().resolve(true, &mut work), Ok(1));
        ir.defs[3].value = ir.defs[2].value;
        assert_eq!(ir.graph().resolve(true, &mut work), Ok(2));
        ir.links[4].dom = 2;
        assert_eq!(ir.graph().resolve(true, &mut work), Ok(1));
    }

    #[test]
    fn iterative_fallback_and_active_path_cycles() {
        const DEPTH: usize = 8192;
        let mut defs = vec![Definition::default(); DEPTH + 3];
        let mut inputs = vec![Input::default(); 2 * DEPTH];
        for (id, def) in defs.iter_mut().enumerate().take(DEPTH + 1).skip(1) {
            *def = Definition {
                producer: id as Id,
                inst: PHI,
                first: (id * 2 - 2) as u32,
                count: 2,
                ..Definition::default()
            };
            inputs[id * 2 - 2].value = DEPTH as Id + 2;
            inputs[id * 2 - 1].value = id as Id + 1;
        }
        defs[DEPTH + 2].kind = UNDEFINED;
        let blocks = [Link::default()];
        let mut work = Scratch::default();
        for target in [DEPTH + 1, 1, DEPTH / 2] {
            inputs[DEPTH * 2 - 1].value = target as Id;
            let graph = Graph {
                blocks: &blocks,
                defs: &defs,
                inputs: &inputs,
                current: 0,
            };
            assert_eq!(graph.resolve(false, &mut work), Ok(1));
            assert_eq!(graph.resolve(true, &mut work), Ok(target as Id));
        }
    }

    #[test]
    fn shared_unary_producers_and_mark_rollover() {
        let mut ir = Diamond::new(0);
        ir.inputs[7].value = 9;
        ir.inputs[8].value = 8;
        ir.defs[9].inst = LOGICAL_NOT;
        let mut path = UnaryPath {
            generation: u32::MAX,
            seen: vec![1; 12],
        };
        let guard = ir.graph().guard(2, &mut path).unwrap();
        assert_eq!(guard.value, 8);
        assert!(!guard.expected);
        // Multiple output operands may denote one producer.
        ir.defs[9].producer = 8;
        let guard = ir.graph().guard(2, &mut path).unwrap();
        assert_eq!(guard.value, 9);
        assert!(guard.expected);
    }

    #[test]
    fn reject_invalid_ids_and_spans() {
        let mut ir = Diamond::new(0);
        let mut work = Scratch::default();
        ir.defs[5].first = u32::MAX;
        assert_eq!(ir.graph().resolve(true, &mut work), Err(INVALID));
        ir.defs[5].first = 5;
        ir.links[1].dom = u32::MAX;
        assert_eq!(ir.graph().resolve(true, &mut work), Err(INVALID));
        ir.links[1].dom = 1;
        ir.inputs[2].value = 22;
        assert_eq!(ir.graph().resolve(true, &mut work), Err(INVALID));
    }
}
