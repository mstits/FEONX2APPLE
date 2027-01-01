// SPDX-License-Identifier: MIT
//! Shared-memory fence placement, adapted from nxnative's Ryujinx.Graphics.Shader
//! Translation/Transforms/SharedMemoryFence.cs. Copyright (c) Ryujinx Team
//! and Contributors, Copyright (c) 2026 nxnative contributors.
//!
//! Warp-synchronous code can read another lane's previous write. A fence
//! orders this lane's memory without introducing a divergent execution barrier.
//! Only reads reachable from an unordered store need one.

use std::{ops::Range, slice};

pub(crate) const ORDER: i32 = -1;
pub(crate) const WRITE: i32 = -2;
pub(crate) const READ: i32 = -3;
pub(crate) const ATOMIC: i32 = -4;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Body {
    pub(crate) first: i32,
    pub(crate) end: i32,
    pub(crate) kind: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Block {
    pub(crate) first: i32,
    pub(crate) end: i32,
    pub(crate) next: i32,
    pub(crate) branch: i32,
}

impl Body {
    fn blocks(self, blocks: &[Block]) -> &[Block] {
        &blocks[self.first as usize..self.end as usize]
    }
}

impl Block {
    fn events(self) -> Range<usize> {
        self.first as usize..self.end as usize
    }

    fn returns(self) -> bool {
        self.next == -1 && self.branch == -1
    }

    fn enqueue(self, work: &mut Vec<usize>) {
        for edge in [self.next, self.branch] {
            // -1 is absent, -2 points outside the function.
            if edge >= 0 {
                work.push(edge as usize);
            }
        }
    }
}

// Entry reads consume any pending store. Consequently the transfer
// either preserves its input or produces the same result for both inputs.
#[derive(Clone, Copy, Default)]
struct Effect {
    read: bool,
    pending: Option<bool>,
}

impl Effect {
    fn direct(code: i32) -> Self {
        Self {
            read: matches!(code, READ | ATOMIC),
            pending: Some(matches!(code, WRITE | ATOMIC)),
        }
    }

    fn then(self, op: Self) -> Self {
        Self {
            read: self.read || (self.pending.is_none() && op.read),
            pending: op.pending.or(self.pending),
        }
    }
}

#[derive(Default)]
pub(crate) struct Analysis {
    // An active call uses the conservative read+write answer. Unseen
    // functions stay absent until the first call in original IR order.
    calls: Vec<Option<Effect>>,
    effects: Vec<Effect>,
    dirty: Vec<bool>,
    work: Vec<usize>,
}

impl Analysis {
    fn effect(&self, event: i32) -> Effect {
        if event < 0 {
            Effect::direct(event)
        } else {
            self.calls
                .get(event as usize)
                .copied()
                .flatten()
                .unwrap_or(Effect::direct(ATOMIC))
        }
    }

    // Propagate each new pending input at most once. Only transparent
    // blocks can pass it to another block or to a return.
    fn propagate(&mut self, blocks: &[Block]) -> (bool, bool) {
        let mut read = false;
        let mut returned = false;
        while let Some(i) = self.work.pop() {
            if self.dirty[i] {
                continue;
            }
            self.dirty[i] = true;
            read |= self.effects[i].read;
            if self.effects[i].pending.is_none() {
                returned |= blocks[i].returns();
                blocks[i].enqueue(&mut self.work);
            }
        }
        (read, returned)
    }

    fn clean(&mut self, blocks: &[Block], events: &[i32]) -> bool {
        self.dirty.clear();
        self.dirty.resize(blocks.len(), false);
        self.effects.clear();
        let mut returned = false;
        for &block in blocks {
            let mut effect = Effect::default();
            for &event in &events[block.events()] {
                effect = effect.then(self.effect(event));
            }
            self.effects.push(effect);
            // The pinned pass visits all blocks, even disconnected stores.
            if effect.pending == Some(true) {
                returned |= block.returns();
                block.enqueue(&mut self.work);
            }
        }
        let (_, passthrough) = self.propagate(blocks);
        returned || passthrough
    }

    fn summary(&mut self, blocks: &[Block], events: &[i32]) -> Effect {
        let clean = self.clean(blocks, events);
        // Adding the entry store can only add fences, and only at the
        // first read of a newly dirty block. This is the difference of
        // the original dirty and clean read sets without two hash sets.
        self.work.push(0);
        let (read, passthrough) = self.propagate(blocks);
        Effect {
            read,
            // A caller that fences before the call enters clean.
            pending: if read || clean || !passthrough {
                Some(clean)
            } else {
                None
            },
        }
    }

    pub(crate) fn resolve(
        &mut self,
        bodies: &[Body],
        own: usize,
        blocks: &[Block],
        events: &[i32],
    ) {
        self.calls.extend(bodies.iter().map(|body| match body.kind {
            0 if body.first == body.end => Some(Effect::default()),
            0 => None,
            code => Some(Effect::direct(code)),
        }));

        // First visit the calls made by the shader's own functions. These
        // roots are analysed directly, including when one calls itself.
        // Explicit frames keep long call chains off the native stack.
        let end = bodies[..own].last().map_or(0, |b| b.end as usize);
        let count = blocks[..end].last().map_or(0, |b| b.end as usize);
        let mut stack = vec![(None, 0..count)];
        while let Some((id, cursor)) = stack.last_mut() {
            if let Some(target) = cursor.find_map(|i| {
                let t = events[i] as usize;
                matches!(self.calls.get(t), Some(None)).then_some(t)
            }) {
                self.calls[target] = Some(Effect::direct(ATOMIC));
                let body = bodies[target];
                let start = blocks[body.first as usize].first as usize;
                let end = blocks[body.end as usize - 1].end as usize;
                stack.push((Some(target), start..end));
            } else {
                if let Some(id) = *id {
                    let summary = self.summary(bodies[id].blocks(blocks), events);
                    self.calls[id] = Some(summary);
                }
                stack.pop();
            }
        }
    }

    pub(crate) fn plan(&mut self, bodies: &[Body], blocks: &[Block], events: &mut [i32]) -> i32 {
        // All summaries are final. Output indices fit in the already
        // consumed portion of the input, in original insertion order.
        let mut used = 0;
        for &body in bodies {
            let cfg = body.blocks(blocks);
            self.clean(cfg, events);
            for (&block, &incoming) in cfg.iter().zip(&self.dirty) {
                let mut pending = incoming;
                for i in block.events() {
                    let op = self.effect(events[i]);
                    if pending && op.read {
                        events[used] = i as i32;
                        used += 1;
                    }
                    pending = op.pending.unwrap_or(pending);
                }
            }
        }
        used as i32
    }
}

pub(crate) fn valid(bodies: &[Body], blocks: &[Block], events: &[i32]) -> bool {
    let mut block = 0;
    let mut event = 0;
    for &body in bodies {
        if body.first != block
            || !(block..=blocks.len() as i32).contains(&body.end)
            || !matches!(body.kind, 0 | ORDER | WRITE | READ | ATOMIC)
        {
            return false;
        }
        block = body.end;
        for b in body.blocks(blocks) {
            let edges = -2..body.end - body.first;
            if b.first != event
                || !(event..=events.len() as i32).contains(&b.end)
                || !edges.contains(&b.next)
                || !edges.contains(&b.branch)
            {
                return false;
            }
            event = b.end;
        }
    }
    block as usize == blocks.len()
        && event as usize == events.len()
        && events.iter().all(|&op| op >= ATOMIC)
}

/// Plan fences for the first `own` functions. Return the number of event
/// indices written to the front of `events`, or -1 on malformed input.
/// Nonnegative events are function IDs. Unknown calls read and write.
///
/// # Safety
/// Nonempty buffers must be pinned, aligned, initialized and valid for
/// their respective counts for this call. Events must be exclusively
/// writable. Zero-length buffers may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_fence(
    bodies: *const Body,
    n: i32,
    own: i32,
    blocks: *const Block,
    b: i32,
    events: *mut i32,
    e: i32,
) -> i32 {
    if !(0..=n).contains(&own)
        || b < 0
        || e < 0
        || (n != 0 && bodies.is_null())
        || (b != 0 && blocks.is_null())
        || (e != 0 && events.is_null())
    {
        return -1;
    }
    // SAFETY: The bridge keeps all three spans pinned until return.
    let bodies = if n == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(bodies, n as usize) }
    };
    let blocks = if b == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(blocks, b as usize) }
    };
    let events = if e == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(events, e as usize) }
    };
    if !valid(bodies, blocks, events) {
        return -1;
    }
    let mut pass = Analysis::default();
    pass.resolve(bodies, own as usize, blocks, events);
    pass.plan(&bodies[..own as usize], blocks, events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn run(bodies: &[Body], own: i32, blocks: &[Block], events: &mut [i32]) -> i32 {
        unsafe {
            feo_ryu_fence(
                bodies.as_ptr(),
                bodies.len() as i32,
                own,
                blocks.as_ptr(),
                blocks.len() as i32,
                events.as_mut_ptr(),
                events.len() as i32,
            )
        }
    }

    #[test]
    fn abi_and_rejected_spans() {
        assert_eq!(size_of::<Body>(), 12);
        assert_eq!(size_of::<Block>(), 16);
        let body = Body {
            first: 0,
            end: 1,
            kind: 0,
        };
        let block = Block {
            first: 0,
            end: 2,
            next: -1,
            branch: -1,
        };
        let mut events = [WRITE, READ];
        unsafe {
            let empty =
                |n, b, e| feo_ryu_fence(ptr::null(), n, 0, ptr::null(), b, ptr::null_mut(), e);
            assert_eq!(empty(0, 0, 0), 0);
            for n in [-1, 1] {
                assert_eq!(empty(n, 0, 0), -1);
                assert_eq!(empty(0, n, 0), -1);
                assert_eq!(empty(0, 0, n), -1);
            }
        }
        for n in [-1, 2] {
            assert_eq!(run(&[body], n, &[block], &mut events), -1);
        }
        for b in [
            Block { next: 1, ..block },
            Block {
                branch: -3,
                ..block
            },
            Block { end: 3, ..block },
            Block { first: 1, ..block },
        ] {
            assert_eq!(run(&[body], 1, &[b], &mut events), -1);
        }
        assert_eq!(run(&[body], 1, &[block], &mut [WRITE, -5]), -1);
        assert_eq!(run(&[body], 1, &[], &mut events), -1);
        assert_eq!(events, [WRITE, READ]);
        assert_eq!(run(&[body], 1, &[block], &mut events), 1);
        assert_eq!(events[0], 1);
    }

    // Straightforward repeated sweeps and two separate entry analyses,
    // retaining the original three booleans for each call summary.
    type Summary = (bool, bool, bool);
    const UNKNOWN: Summary = (true, true, true);

    struct Reference<'a> {
        bodies: &'a [Body],
        blocks: &'a [Block],
        events: &'a [i32],
        cache: Vec<Option<Summary>>,
    }

    impl Reference<'_> {
        fn summary(&mut self, code: i32) -> Summary {
            let i = code as usize;
            let Some(body) = self.bodies.get(i) else {
                return UNKNOWN;
            };
            if body.kind != 0 {
                return match body.kind {
                    ORDER => (false, false, false),
                    WRITE => (false, true, true),
                    READ => (true, false, false),
                    _ => UNKNOWN,
                };
            }
            if body.first == body.end {
                return (false, false, true);
            }
            if let Some(known) = self.cache[i] {
                return known;
            }
            self.cache[i] = Some(UNKNOWN);
            let (clean, a) = self.analyse(i, false);
            let (dirty, b) = self.analyse(i, true);
            let result = (b.len() > a.len(), clean, dirty);
            self.cache[i] = Some(result);
            result
        }

        fn analyse(&mut self, id: usize, entry: bool) -> (bool, Vec<i32>) {
            let body = self.bodies[id];
            let cfg = &self.blocks[body.first as usize..body.end as usize];
            if cfg.is_empty() {
                return (false, vec![]);
            }
            let mut incoming = vec![false; cfg.len()];
            incoming[0] = entry;
            loop {
                let mut changed = false;
                let mut exit = false;
                let mut fences = Vec::new();
                for (i, block) in cfg.iter().enumerate() {
                    let mut pending = incoming[i];
                    for j in block.first..block.end {
                        let op = self.events[j as usize];
                        match op {
                            ORDER => pending = false,
                            WRITE => pending = true,
                            READ | ATOMIC => {
                                if pending {
                                    fences.push(j);
                                }
                                pending = op == ATOMIC;
                            }
                            _ => {
                                let (read, clean, dirty) = self.summary(op);
                                if pending && read {
                                    fences.push(j);
                                    pending = false;
                                }
                                pending = if pending { dirty } else { clean };
                            }
                        }
                    }
                    if pending {
                        exit |= block.next == -1 && block.branch == -1;
                        for k in [block.next, block.branch] {
                            if k >= 0 && !incoming[k as usize] {
                                incoming[k as usize] = true;
                                changed = true;
                            }
                        }
                    }
                }
                if !changed {
                    return (exit, fences);
                }
            }
        }
    }

    #[test]
    fn compare_fixed_points_on_1024_shaders() {
        let mut state = 47u32;
        let mut pick = |n: i32| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            ((state >> 8) as i32) % n
        };
        for round in 0..1024 {
            let n = 1 + pick(10);
            let own = 1 + pick(n);
            let mut bodies = vec![];
            let mut blocks = vec![];
            let mut events = vec![];
            for i in 0..n {
                let first = blocks.len() as i32;
                let kind = if i < own { 0 } else { -pick(5) };
                let count = if kind == ATOMIC { 0 } else { pick(8) };
                for _ in 0..count {
                    let start = events.len() as i32;
                    for _ in 0..pick(8) {
                        events.push(match pick(10) {
                            0 => ORDER,
                            1..=2 => READ,
                            3..=4 => WRITE,
                            5 => ATOMIC,
                            _ => pick(n + 1),
                        });
                    }
                    blocks.push(Block {
                        first: start,
                        end: events.len() as i32,
                        next: pick(count + 2) - 2,
                        branch: if pick(2) == 0 {
                            -1
                        } else {
                            pick(count + 2) - 2
                        },
                    });
                }
                bodies.push(Body {
                    first,
                    end: blocks.len() as i32,
                    kind,
                });
            }
            let mut reference = Reference {
                bodies: &bodies,
                blocks: &blocks,
                events: &events,
                cache: vec![None; n as usize],
            };
            let expected: Vec<_> = (0..own)
                .flat_map(|i| reference.analyse(i as usize, false).1)
                .collect();
            let used = run(&bodies, own, &blocks, &mut events);
            assert_eq!(used, expected.len() as i32, "round {round}");
            assert_eq!(events[..used as usize], expected, "round {round}");
        }
    }

    #[test]
    fn deep_call_chain_reaches_the_first_load() {
        const N: i32 = 16384;
        let mut blocks = Vec::new();
        let mut bodies = Vec::new();
        let mut events = Vec::new();
        for i in 0..N {
            bodies.push(Body {
                first: i,
                end: i + 1,
                kind: 0,
            });
            let first = events.len() as i32;
            if i == 0 {
                events.push(WRITE);
            }
            events.push(if i + 1 == N { READ } else { i + 1 });
            blocks.push(Block {
                first,
                end: events.len() as i32,
                next: -1,
                branch: -1,
            });
        }
        assert_eq!(run(&bodies, 1, &blocks, &mut events), 1);
        assert_eq!(events[0], 1);
    }
}
