// SPDX-License-Identifier: MIT
//! Function-wide tensor analysis from Ryujinx.Graphics.Shader
//! Translation/Transforms/TensorPass.cs. Copyright (c) Ryujinx Team and
//! Contributors and Copyright (c) 2026 nxnative contributors.
//!
//! Establish which LDSM rows an HMMA may read directly. The earlier
//! block planner still owns the shared slot and helper flag contract.

use crate::tensor::{Row, feo_ryu_tensor};
use std::{collections::HashMap, ops::Range, slice};

// Pinned Instruction, StorageKind, OperandType and IoVariable values.
const PHI: i32 = -1;
const LOAD: i32 = 79;
const COPY: i32 = 53;
const MMA: i32 = 126;
const LDSM: i32 = 128;
const MOVM: i32 = 129;
const INPUT: i32 = 1;
const LOCAL: i32 = 4;
const CONSTANT: i32 = 1;
const CTA: i32 = 6;
const LANE: i32 = 29;
const THREAD: i32 = 36;
const NO_LOAD: i32 = -1;
const OTHER_BLOCK: i32 = -2;
const OVERWRITTEN: i32 = -3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Value {
    pub(crate) kind: i32,
    pub(crate) bits: i32,
    pub(crate) def: i32,
    // The managed trace prints each phi's initial explanation, including
    // the condition's divergence state at that point in the first sweep.
    pub(crate) split: i32,
    pub(crate) header: i32,
    pub(crate) why: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Edit {
    pub(crate) flags: i32,
    pub(crate) address: i32,
    pub(crate) offsets: [i32; 4],
    pub(crate) stride: i32,
    pub(crate) moved: [i32; 2],
}

pub(crate) struct Block<'a> {
    pub(crate) next: i32,
    pub(crate) branch: i32,
    pub(crate) dom: i32,
    pub(crate) preds: &'a [i32],
    pub(crate) nodes: Range<usize>,
}

pub(crate) struct Op<'a> {
    pub(crate) inst: i32,
    pub(crate) storage: i32,
    pub(crate) src: &'a [i32],
    pub(crate) dst: &'a [i32],
    pub(crate) block: usize,
    pub(crate) epoch: usize,
    // Local HMMA ordinal, or -1 for every other operation.
    pub(crate) ordinal: i32,
}

impl Op<'_> {
    pub(crate) fn writes_shared(&self) -> bool {
        match self.inst & 0xffff {
            3..=12 | 113 => (8..=10).contains(&self.storage),
            14 | 27 | 74 | 91 => true, // BAR, call and memory barriers
            _ => false,
        }
    }
}

pub(crate) struct Graph<'a> {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) blocks: Vec<Block<'a>>,
    pub(crate) active: usize,
    pub(crate) ops: Vec<Op<'a>>,
    pub(crate) users: Vec<[&'a [i32]; 2]>,
}

struct Input<'a>(&'a [i32]);

impl<'a> Input<'a> {
    fn word(&mut self) -> Option<i32> {
        let (&value, tail) = self.0.split_first()?;
        self.0 = tail;
        Some(value)
    }
    fn count(&mut self) -> Option<usize> {
        let size = self.word()? as usize;
        (size <= self.0.len()).then_some(size)
    }
    fn ids(&mut self, valid: Range<i32>) -> Option<&'a [i32]> {
        let size = self.count()?;
        let (list, tail) = self.0.split_at(size);
        self.0 = tail;
        list.iter().all(|i| valid.contains(i)).then_some(list)
    }
    fn op(&mut self, n: i32, block: usize, epoch: usize) -> Option<Op<'a>> {
        Some(Op {
            inst: self.word()?,
            storage: self.word()?,
            src: self.ids(0..n)?,
            dst: self.ids(0..n)?,
            block,
            epoch,
            ordinal: -1,
        })
    }
}

impl<'a> Graph<'a> {
    // Blocks are in lowering order, followed by detached definitions.
    // Preserve predecessor order and duplicates for loop latch selection.
    fn read(words: &'a [i32], values: &mut [Value], count: usize) -> Option<Self> {
        let mut input = Input(words);
        let x = input.word()?;
        let y = input.word()?;
        let active = input.count()?;
        let total = input.count()?;
        if active > total || total > input.0.len() / 5 {
            return None;
        }
        let mut blocks = Vec::with_capacity(total);
        let mut ops = Vec::new();
        let n = values.len() as i32;
        let mut mmas = 0;
        for block in 0..total {
            let next = input.word()?;
            let branch = input.word()?;
            let dom = input.word()?;
            if [next, branch, dom]
                .iter()
                .any(|i| !(-1..total as i32).contains(i))
            {
                return None;
            }
            let preds = input.ids(0..total as i32)?;
            let start = ops.len();
            let mut epoch = 0;
            let mut ordinal = 0;
            for _ in 0..input.count()? {
                let mut op = input.op(n, block, epoch)?;
                if op.inst == MMA && block < active {
                    if op.src.len() < 11 || op.dst.len() < 2 {
                        return None;
                    }
                    op.ordinal = ordinal;
                    ordinal += 1;
                    mmas += 1;
                } else if op.writes_shared() {
                    epoch += 1;
                }
                ops.push(op);
            }
            blocks.push(Block {
                next,
                branch,
                dom,
                preds,
                nodes: start..ops.len(),
            });
        }
        if mmas != count {
            return None;
        }
        for _ in 0..input.count()? {
            ops.push(input.op(n, total, 0)?);
        }
        let ids = -1..ops.len() as i32;
        let mut users = Vec::with_capacity(count);
        for _ in 0..count {
            users.push([input.ids(ids.clone())?, input.ids(ids.clone())?]);
        }
        if !input.0.is_empty() {
            return None;
        }
        for v in values {
            if !ids.contains(&v.def) {
                return None;
            }
            v.split = 0;
            v.header = -1;
            v.why = 0;
        }
        Some(Self {
            x,
            y,
            blocks,
            active,
            ops,
            users,
        })
    }

    fn dominates(&self, a: usize, mut b: usize) -> bool {
        for _ in 0..self.blocks.len() {
            if b == a {
                return true;
            }
            let dom = self.blocks[b].dom as usize;
            if dom == b || dom == usize::MAX {
                break;
            }
            b = dom;
        }
        false
    }

    // Natural loop from all back edges, in the same insertion order as
    // the original set. Only phi-bearing blocks need loop information.
    fn loop_of(&self, header: usize, seen: &mut [usize]) -> Option<Loop> {
        let mut body = vec![header];
        let mut work = Vec::new();
        let mut latches = 0;
        seen[header] = header;
        let mut add = |i: usize, work: &mut Vec<usize>| {
            if seen[i] != header {
                seen[i] = header;
                body.push(i);
                work.push(i);
            }
        };
        for &p in self.blocks[header].preds {
            if self.dominates(header, p as usize) {
                latches += 1;
                add(p as usize, &mut work);
            }
        }
        if latches == 0 {
            return None;
        }
        while let Some(i) = work.pop() {
            for &p in self.blocks[i].preds {
                add(p as usize, &mut work);
            }
        }
        let mut result = Loop::default();
        for i in body {
            let b = &self.blocks[i];
            let Some(last) = b.nodes.clone().next_back() else {
                continue;
            };
            let branch = &self.ops[last];
            if !matches!(branch.inst, 25 | 26) || branch.src.is_empty() {
                continue;
            }
            let edge = (i as i32, branch.src[0] as usize);
            if [b.next, b.branch]
                .into_iter()
                .any(|j| j >= 0 && seen[j as usize] != header)
            {
                result.exits.push(edge);
            } else if latches > 1 {
                result.inner.push(edge);
            }
        }
        Some(result)
    }

    fn uniform_input(&self, src: &[i32], v: &[Value]) -> bool {
        match src {
            [var, ..] if v[*var as usize].bits == CTA => true,
            [var, c] if v[*var as usize].bits == THREAD && v[*c as usize].kind == CONSTANT => {
                match v[*c as usize].bits {
                    1 => self.x % 32 == 0,
                    2 => self.x.wrapping_mul(self.y) % 32 == 0,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn classify(&self, values: &mut [Value]) {
        let mut seen = vec![usize::MAX; self.blocks.len()];
        let loops: Vec<_> = self.blocks[..self.active]
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if self.ops[b.nodes.clone()].iter().any(|op| op.inst == PHI) {
                    self.loop_of(i, &mut seen)
                } else {
                    None
                }
            })
            .collect();
        let mut first = true;
        loop {
            let mut changed = false;
            for (header, block) in self.blocks[..self.active].iter().enumerate() {
                for id in block.nodes.clone() {
                    let op = &self.ops[id];
                    if !op.dst.iter().any(|&d| {
                        let v = values[d as usize];
                        v.kind == LOCAL && v.split == 0
                    }) {
                        continue;
                    }
                    let any = || op.src.iter().any(|&s| values[s as usize].split != 0);
                    let mut why = 0;
                    let divergent = match op.inst {
                        PHI => {
                            why = loops[header].as_ref().map_or(0, |info| info.reason(values));
                            why != 1 || any()
                        }
                        LOAD => match op.storage {
                            INPUT => !self.uniform_input(op.src, values),
                            5 | 6 | 8 => any(), // constant buffer, storage buffer, shared memory
                            _ => true,
                        },
                        inst => !pure(inst) || any(),
                    };
                    for &dest in op.dst {
                        let v = &mut values[dest as usize];
                        if v.kind != LOCAL || v.split != 0 {
                            continue;
                        }
                        if first && op.inst == PHI {
                            v.header = header as i32;
                            v.why = why;
                        }
                        if divergent {
                            v.split = if first {
                                id as i32 + 1
                            } else {
                                self.ops.len() as i32 + 1
                            };
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
            first = false;
        }
    }
}

#[derive(Default)]
struct Loop {
    exits: Vec<(i32, usize)>,
    inner: Vec<(i32, usize)>,
}

impl Loop {
    // 0 denotes a non-loop phi, 1 a loop source. Otherwise encode the
    // first divergent exit (+) or divergent multi-latch branch (-).
    fn reason(&self, values: &[Value]) -> i32 {
        let divergent = |edge: &&(i32, usize)| values[edge.1].split != 0;
        if let Some(&(b, _)) = self.exits.iter().find(divergent) {
            b + 2
        } else if let Some(&(b, _)) = self.inner.iter().find(divergent) {
            -b - 2
        } else {
            1
        }
    }
}

// Pinned Pure whitelist, including comparisons, conversions, bitfield
// operations and scalar arithmetic. Floating-point modifiers are masked
// for divergence only, never for the integer address evaluator.
fn pure(inst: i32) -> bool {
    matches!(inst & 0xffff,
        1|2|15..=18|20..=23|28..=30|32..=54|58|61|64..=68|78|81..=85|89|90|
        92..=101|103..=106|111|112|114|119..=121|133)
}

// Address = U + lanes[lane], where U is uniform. Pure expressions have
// U = 0 and can pass through nonlinear operations without losing precision.
#[derive(Clone, Copy)]
struct Form {
    lanes: [i32; 32],
    pure: bool,
}

impl Form {
    fn constant(value: i32) -> Self {
        Self {
            lanes: [value; 32],
            pure: true,
        }
    }

    fn combine(self, b: Self, inst: i32, const_a: bool, const_b: bool) -> Option<Self> {
        let pure = self.pure && b.pure;
        let map = |f: fn(i32, i32) -> i32| Self {
            lanes: std::array::from_fn(|i| f(self.lanes[i], b.lanes[i])),
            pure,
        };
        Some(match inst {
            2 => map(i32::wrapping_add),
            114 => map(i32::wrapping_sub),
            95 if const_a || const_b || pure => map(i32::wrapping_mul),
            104 if const_b || pure => map(|a, b| a.wrapping_shl(b as u32)),
            _ if !pure => return None,
            105 => map(|a, b| a.wrapping_shr(b as u32)),
            106 => map(|a, b| (a as u32).wrapping_shr(b as u32) as i32),
            20 => map(|a, b| a & b),
            21 => map(|a, b| a ^ b),
            22 => map(|a, _| !a),
            23 => map(|a, b| a | b),
            89 => map(i32::max),
            90 => map(|a, b| (a as u32).max(b as u32) as i32),
            92 => map(i32::min),
            93 => map(|a, b| (a as u32).min(b as u32) as i32),
            _ => return None,
        })
    }
}

type Cache = HashMap<i32, Option<Form>>;

impl Graph<'_> {
    fn input(&self, src: &[i32], v: &[Value]) -> Option<Form> {
        let ramp = |pure| Form {
            lanes: std::array::from_fn(|i| i as i32),
            pure,
        };
        if let [var] = src
            && v[*var as usize].bits == LANE
        {
            return Some(ramp(true));
        }
        let [var, axis] = src else {
            return None;
        };
        let c = v[*axis as usize];
        if v[*var as usize].bits != THREAD || c.kind != CONSTANT {
            return None;
        }
        if c.bits == 0 && self.x % 32 == 0 {
            return Some(ramp(false));
        }
        if self.x != 0
            && self.x < 32
            && 32 % self.x == 0
            && self.x.wrapping_mul(self.y) % 32 == 0
            && c.bits < 2
        {
            let lanes = std::array::from_fn(|i| {
                if c.bits == 0 {
                    i as i32 % self.x
                } else {
                    i as i32 / self.x
                }
            });
            return Some(Form {
                lanes,
                pure: c.bits == 0,
            });
        }
        None
    }

    fn form(&self, id: i32, depth: u32, v: &[Value], cache: &mut Cache) -> Option<Form> {
        let value = v[id as usize];
        if value.kind == CONSTANT {
            return Some(Form::constant(value.bits));
        }
        if value.kind != LOCAL || depth > 32 {
            return None;
        }
        if value.split == 0 {
            return Some(Form {
                lanes: [0; 32],
                pure: false,
            });
        }
        if let Some(known) = cache.get(&id) {
            return *known;
        }
        let result = self.compute(value, depth + 1, v, cache);
        cache.insert(id, result);
        result
    }

    fn compute(&self, value: Value, depth: u32, v: &[Value], cache: &mut Cache) -> Option<Form> {
        let op = self.ops.get(value.def as usize)?;
        if op.inst & !0xffff != 0 {
            return None;
        }
        if op.inst == LOAD {
            return if op.storage == INPUT {
                self.input(op.src, v)
            } else {
                None
            };
        }
        let &left = op.src.first()?;
        if op.inst == COPY {
            return self.form(left, depth, v, cache);
        }
        if op.src.len() > 2 {
            return None;
        }
        // Both descendants populate the shared cache even if one fails.
        let a = self.form(left, depth, v, cache);
        let b = if let Some(&right) = op.src.get(1) {
            self.form(right, depth, v, cache)
        } else {
            Some(Form::constant(0))
        };
        let literal = |id: &i32| v[*id as usize].kind == CONSTANT;
        a?.combine(
            b?,
            op.inst,
            literal(&left),
            op.src.get(1).is_some_and(literal),
        )
    }

    fn definition(&self, v: Value, inst: i32) -> Option<&Op<'_>> {
        let op = self.ops.get(v.def as usize)?;
        (v.kind == LOCAL && op.inst == inst).then_some(op)
    }

    fn loads(&self, op: &Op<'_>, v: &[Value]) -> Result<(i32, i32, [i32; 4]), i32> {
        let mut address = 0;
        let mut mode = 0;
        let mut matrices = [0; 4];
        let mut other = false;
        let mut written = false;
        for (k, matrix) in matrices.iter_mut().enumerate() {
            let load = self
                .definition(v[op.src[3 + k] as usize], LDSM)
                .ok_or(NO_LOAD)?;
            let [_, trans, rows, m, ..] = load.src else {
                return Err(NO_LOAD);
            };
            if k != 0 && (address != *rows || mode != v[*trans as usize].bits) {
                return Err(NO_LOAD);
            }
            address = *rows;
            mode = v[*trans as usize].bits;
            *matrix = v[*m as usize].bits;
            other |= load.block != op.block;
            written |= load.epoch != op.epoch;
        }
        if other {
            Err(OTHER_BLOCK)
        } else if written {
            Err(OVERWRITTEN)
        } else {
            Ok((address, mode, matrices))
        }
    }

    fn moved(&self, op: &Op<'_>, v: &[Value]) -> [i32; 2] {
        let mut result = [0; 2];
        for (k, id) in result.iter_mut().enumerate() {
            let Some(&source) = self
                .definition(v[op.src[7 + k] as usize], MOVM)
                .and_then(|def| def.src.first())
            else {
                return [0; 2];
            };
            if source == 0 {
                return [0; 2];
            }
            *id = source;
        }
        result
    }

    pub(crate) fn plan(&self, values: &mut [Value], output: &mut [Edit]) -> Option<()> {
        let mut cache = Cache::new();
        let mut classified = false;
        let mut cursor = 0;
        let mut rows = Vec::new();
        let mut words = Vec::new();
        let mut literals = HashMap::new();
        let mut added = HashMap::<i32, Vec<i32>>::new();
        for (block, cfg) in self.blocks[..self.active].iter().enumerate() {
            let ops = &self.ops[cfg.nodes.clone()];
            let count = ops.iter().filter(|op| op.ordinal >= 0).count();
            if count == 0 {
                continue;
            }
            let edits = &mut output[cursor..cursor + count];
            rows.clear();
            words.clear();
            for op in ops.iter().filter(|op| op.ordinal >= 0) {
                let ordinal = op.ordinal as usize;
                let edit = &mut edits[ordinal];
                let mut id = |i: i32| {
                    let value = values[i as usize];
                    if value.kind == CONSTANT {
                        if value.bits == 0 {
                            return 0;
                        }
                        let next = -1 - literals.len() as i32;
                        return *literals.entry(value.bits).or_insert(next);
                    }
                    if let Some(producer) = self.definition(value, MMA)
                        && producer.block == block
                        && producer.dst[0] == i
                    {
                        return producer.ordinal + 1;
                    }
                    count as i32 + i
                };
                let mut row = Row {
                    first: i32::try_from(words.len()).ok()?,
                    dest: [id(op.dst[0]), id(op.dst[1])],
                    lanes: -2,
                    ..Row::default()
                };
                words.extend(op.src.iter().copied().map(id));
                row.end = i32::try_from(words.len()).ok()?;
                for (k, uses) in self.users[cursor + ordinal].iter().enumerate() {
                    let start = words.len();
                    for &user in *uses {
                        let local = self.ops.get(user as usize).filter(|u| u.block == block);
                        words.push(local.map_or(-1, |u| u.ordinal));
                    }
                    // Appending to an earlier block may introduce an extra
                    // use of a destination defined later in array order.
                    if let Some(extra) = added.get(&op.dst[k]) {
                        words.extend(extra.iter().filter(|u| !uses.contains(u)).map(|_| -1));
                    }
                    row.uses[k] = i32::try_from(words.len() - start).ok()?;
                }

                edit.moved = self.moved(op, values);
                if edit.moved[0] != 0 {
                    row.flags |= 1 << 28;
                }
                match self.loads(op, values) {
                    Err(reason) => edit.address = reason,
                    Ok((address, mode, matrices)) => {
                        if !classified {
                            self.classify(values);
                            classified = true;
                        }
                        edit.address = address;
                        row.offsets = matrices;
                        if mode == 1 {
                            row.flags |= 32;
                        }
                        if let Some(form) = self.form(address, 0, values, &mut cache) {
                            row.lanes = i32::try_from(words.len()).ok()?;
                            words.extend(form.lanes);
                        } else {
                            row.lanes = -1;
                        }
                    }
                }
                rows.push(row);
            }

            // SAFETY: These are disjoint, initialized Vec buffers. The
            // existing Rust slot planner validates all row and use spans.
            let status = unsafe {
                feo_ryu_tensor(
                    rows.as_mut_ptr(),
                    count as i32,
                    words.as_ptr(),
                    i32::try_from(words.len()).ok()?,
                )
            };
            if status != 0 {
                return None;
            }
            let mut indices = cfg.nodes.clone().filter(|&i| self.ops[i].ordinal >= 0);
            for (edit, row) in edits.iter_mut().zip(&rows) {
                edit.flags = row.flags;
                edit.offsets = row.offsets;
                edit.stride = row.stride;
                let node = indices.next()? as i32;
                let addr = if edit.flags & (16 | 64) != 0 {
                    edit.address
                } else {
                    0
                };
                for d in [addr, edit.moved[0], edit.moved[1]] {
                    if let Some(producer) = self.definition(values[d as usize], MMA)
                        && producer.block > block
                    {
                        let users = added.entry(d).or_default();
                        if users.last() != Some(&node) {
                            users.push(node);
                        }
                    }
                }
            }
            cursor += count;
        }
        Some(())
    }
}

/// Prepare all HMMA arguments for one shader function. Return -1 for
/// invalid graph records, or zero when the edits have been populated.
///
/// # Safety
/// Each buffer must be aligned, initialized and pinned for its element
/// count, disjoint from the others. Values and edits must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_tensor_lower(
    words: *const i32,
    len: i32,
    values: *mut Value,
    n: i32,
    edits: *mut Edit,
    count: i32,
) -> i32 {
    if len <= 0
        || n <= 0
        || count <= 0
        || count > i32::MAX - n
        || words.is_null()
        || values.is_null()
        || edits.is_null()
    {
        return -1;
    }
    // SAFETY: The adapter pins three non-empty disjoint managed buffers.
    let words = unsafe { slice::from_raw_parts(words, len as usize) };
    let values = unsafe { slice::from_raw_parts_mut(values, n as usize) };
    let edits = unsafe { slice::from_raw_parts_mut(edits, count as usize) };
    match Graph::read(words, values, edits.len()).and_then(|g| g.plan(values, edits)) {
        Some(()) => 0,
        None => -1,
    }
}

// Ampere's per-lane fallback for HMMA, IMMA, MATCH and REDUX. A plan has
// one header followed by two words per operation (four 16-bit fields).
// Each input names a register, a literal, or an earlier temporary, so
// neither a lane nor an individual shader operation needs an FFI call.
mod ampere {
    use std::cell::RefCell;

    const ADD: i32 = 2;
    const BALLOT: i32 = 13;
    const EXTRACT_S: i32 = 16;
    const EXTRACT_U: i32 = 17;
    const AND: i32 = 20;
    const XOR: i32 = 21;
    const NOT: i32 = 22;
    const OR: i32 = 23;
    const EQ: i32 = 32;
    const LT: i32 = 37;
    const NE: i32 = 41;
    const SELECT: i32 = 42;
    const FMA: i32 = 68;
    const MUL: i32 = 95;
    const PACK: i32 = 100;
    const SHL: i32 = 104;
    const SHR: i32 = 106;
    const SHUFFLE: i32 = 107;
    const UNPACK: i32 = 121;
    const GPR_OUT: i32 = 0x200;
    const UNIFORM_OUT: i32 = 0x300;
    const PRED_OUT: i32 = 0x400;
    // Bind reused operands once for MATCH, REDUX and saturated IMMA.
    const BIND: i32 = 0x500;
    const ZERO: i32 = 256;
    const TRUE: i32 = 544;
    const MAX: i32 = 545;
    const MIN: i32 = 543;
    const HALF_MASK: i32 = 546;
    const ABSENT: i32 = 0xffff;

    struct Ir<'a> {
        words: RefCell<&'a mut Vec<i32>>,
        first: usize,
        rd: i32,
        ra: i32,
        rb: i32,
        rc: i32,
    }

    fn gpr(index: i32) -> i32 {
        index.min(255)
    }

    impl Ir<'_> {
        // The receiver is shared so nested calls append in expression order.
        fn emit(&self, code: i32, a: i32, b: i32, c: i32) -> i32 {
            let mut words = self.words.borrow_mut();
            let result = 1024 + ((words.len() - self.first) / 2) as i32;
            words.extend([code | a << 16, b | c << 16]);
            result
        }
        fn one(&self, op: i32, a: i32) -> i32 {
            self.emit(op, a, ABSENT, ABSENT)
        }
        fn two(&self, op: i32, a: i32, b: i32) -> i32 {
            self.emit(op, a, b, ABSENT)
        }
        fn write(&self, rd: i32, result: i32) {
            if rd < 255 {
                self.one(GPR_OUT + rd, result);
            }
        }
        fn reduction(&self, op: usize, signed: bool) {
            let src = self.one(BIND, self.ra);
            let active = self.one(BALLOT, TRUE);
            let combine = [
                AND,
                OR,
                XOR,
                ADD,
                if signed { 92 } else { 93 },
                if signed { 89 } else { 90 },
            ][op];
            let identity = match op {
                0 => TRUE,
                4 if signed => MAX,
                4 => TRUE,
                5 if signed => MIN,
                _ => ZERO,
            };
            let mut acc = identity;
            for lane in 0..32 {
                let v = self.two(SHUFFLE, src, ZERO + lane);
                let next = if lane == 0 {
                    v
                } else {
                    self.two(combine, acc, v)
                };
                let bit = self.two(AND, self.two(SHR, active, ZERO + lane), ZERO + 1);
                let on = self.two(NE, bit, ZERO);
                acc = self.emit(SELECT, on, next, acc);
            }
            if self.rd != 63 {
                self.one(UNIFORM_OUT + self.rd, acc);
            }
        }
        fn matching(&self, wide: bool, any: bool, predicate: i32) {
            let lo = self.one(BIND, self.ra);
            let hi = wide.then(|| self.one(BIND, gpr(self.ra + 1)));
            let active = self.one(BALLOT, TRUE);
            let mut same = ZERO;
            for lane in 0..32 {
                let equal = |r| self.two(EQ, self.two(SHUFFLE, r, ZERO + lane), r);
                let mut eq = equal(lo);
                if let Some(hi) = hi {
                    eq = self.two(AND, eq, equal(hi));
                }
                same = self.two(OR, same, self.emit(SELECT, eq, 512 + lane, ZERO));
            }
            same = self.two(AND, same, active);
            let all = self.two(EQ, same, active);
            let result = if any {
                same
            } else {
                self.emit(SELECT, all, active, ZERO)
            };
            self.write(self.rd, result);
            if !any && predicate != 7 {
                self.one(PRED_OUT + predicate, all);
            }
        }
        fn half(&self, k: usize, f32: bool) {
            let lane = self.one(0, ABSENT);
            let g = self.two(SHR, lane, ZERO + 2);
            let t = self.two(AND, lane, ZERO + 3);
            let mut a = [[0; 16]; 2];
            let mut b = [[0; 16]; 2];
            // Packed pairs for rows g and g+8, then columns 2t and 2t+1.
            for j in 0..4 {
                let src = self.two(ADD, self.two(SHL, g, ZERO + 2), ZERO + j);
                for r in 0..k / 4 {
                    let pair = self.two(SHUFFLE, gpr(self.ra + r as i32), src);
                    let at = (r / 2) * 8 + 2 * j as usize;
                    a[r % 2][at] = self.one(UNPACK, pair);
                    a[r % 2][at + 1] = self.one(UNPACK | 256, pair);
                }
            }
            for (col, values) in b.iter_mut().enumerate() {
                let base = self.two(ADD, self.two(SHL, t, ZERO + 1), ZERO + col as i32);
                for j in 0..4 {
                    let src = self.two(ADD, self.two(SHL, base, ZERO + 2), ZERO + j);
                    for r in 0..k / 8 {
                        let pair = self.two(SHUFFLE, gpr(self.rb + r as i32), src);
                        let at = 8 * r + 2 * j as usize;
                        values[at] = self.one(UNPACK, pair);
                        values[at + 1] = self.one(UNPACK | 256, pair);
                    }
                }
            }
            let mut result = [0; 4];
            for (i, d) in result.iter_mut().enumerate() {
                let r = i / 2;
                let col = i % 2;
                let mut acc = if f32 {
                    gpr(self.rc + i as i32)
                } else {
                    self.one(UNPACK | ((col as i32) << 8), gpr(self.rc + r as i32))
                };
                for p in 0..k {
                    acc = self.emit(FMA, a[r][p], b[col][p], acc);
                    if !f32 && p == 7 && k == 16 {
                        // Keep the half rounding boundary across pack folding.
                        acc = self.one(UNPACK, self.two(AND, self.two(PACK, acc, ZERO), HALF_MASK));
                    }
                }
                *d = acc;
            }
            if f32 {
                for (i, value) in result.into_iter().enumerate() {
                    self.write(self.rd + i as i32, value);
                }
            } else {
                for (i, &[lo, hi]) in result.as_chunks::<2>().0.iter().enumerate() {
                    let rd = self.rd + i as i32;
                    if rd < 255 {
                        self.write(rd, self.two(PACK, lo, hi));
                    }
                }
            }
        }

        fn integer(&self, size: u64, hi: u64) {
            if self.rd == 255 {
                return;
            }
            let rows = if size == 0 { 1 } else { 2 };
            let chunks = if size == 5 { 2 } else { 1 };
            let lane = self.one(0, ABSENT);
            // ~3 is a literal distinct from the all-ones ballot operand.
            let base = self.two(AND, lane, 547);
            let col = self.two(SHL, self.two(AND, lane, ZERO + 3), ZERO + 3);
            let mut a = [[0; 32]; 2];
            let mut b = [[0; 32]; 2];
            let unpack = |dst: &mut [i32; 32], at: usize, reg: i32, src: i32, signed: bool| {
                let v = self.two(SHUFFLE, gpr(reg), src);
                for i in 0..4 {
                    dst[at + i] = self.emit(
                        if signed { EXTRACT_S } else { EXTRACT_U },
                        v,
                        ZERO + 8 * i as i32,
                        ZERO + 8,
                    );
                }
            };
            for j in 0..4 {
                let src = self.two(OR, base, ZERO + j as i32);
                for chunk in 0..chunks {
                    for (r, row) in a[..rows].iter_mut().enumerate() {
                        unpack(
                            row,
                            16 * chunk + 4 * j,
                            self.ra + (chunk * rows + r) as i32,
                            src,
                            hi & (1 << 12) != 0,
                        );
                    }
                }
            }
            for (c, column) in b.iter_mut().enumerate() {
                for j in 0..4 {
                    let src = self.two(OR, col, ZERO + (4 * c + j) as i32);
                    for chunk in 0..chunks {
                        unpack(
                            column,
                            16 * chunk + 4 * j,
                            self.rb + chunk as i32,
                            src,
                            hi & (1 << 14) != 0,
                        );
                    }
                }
            }
            let mut values = [0; 4];
            for (i, out) in values[..2 * rows].iter_mut().enumerate() {
                let product = |k: usize| self.two(MUL, a[i / 2][k], b[i % 2][k]);
                let mut sum = product(0);
                for p in 1..16 * chunks {
                    sum = self.two(ADD, sum, product(p));
                }
                let acc = self.rc + i as i32;
                if acc >= 255 {
                    *out = sum;
                    continue;
                }
                let sat = hi & (1 << 18) != 0;
                let acc = if sat { self.one(BIND, acc) } else { acc };
                let mut d = self.two(ADD, acc, sum);
                if sat {
                    let sign = self.one(NOT, self.two(XOR, acc, sum));
                    let over = self.two(LT, self.two(AND, sign, self.two(XOR, acc, d)), ZERO);
                    let clamp = self.emit(SELECT, self.two(LT, acc, ZERO), MIN, MAX);
                    d = self.emit(SELECT, over, clamp, d);
                }
                *out = d;
            }
            for (i, &v) in values[..2 * rows].iter().enumerate() {
                self.write(self.rd + i as i32, v);
            }
        }
    }

    pub(super) fn plan(lo: u64, hi: u64, words: &mut Vec<i32>) {
        let opcode = lo & 0xfff;
        let size = ((hi >> 11) & 1) | ((hi >> 13) & 2);
        let integer_size = ((hi >> 11) & 1) | ((hi >> 20) & 6);
        let f32 = hi & (1 << 12) != 0;
        let reduction = ((hi >> 14) & 7) as usize;
        // Negative headers defer the pinned error to the emitter. Only
        // packed 16x8x16 HMMA has a stage-specific compute fast path.
        let mode = match opcode {
            0x3c4 if reduction > 5 => -1,
            0x23c if size > 1 || (hi >> 18) & 3 != 0 => -2,
            0x23c if size == 1 && !f32 => 1,
            0x237 if !matches!(integer_size, 0 | 4 | 5) || (hi >> 19) & 3 != 0 => -3,
            0x237
                if lo >> 40 != 0
                    || (hi >> 8) & 7 != 4
                    || hi & (1 << 13) != 0
                    || (hi >> 15) & 7 != 0
                    || (hi >> 23) & 31 != 0 =>
            {
                -4
            }
            0x3c4 | 0x3a1 | 0x23c | 0x237 => 0,
            _ => return,
        };
        words.push(mode);
        if mode < 0 {
            return;
        }
        let ir = Ir {
            first: words.len(),
            rd: (lo >> 16) as u8 as i32,
            ra: (lo >> 24) as u8 as i32,
            rb: (lo >> 32) as u8 as i32,
            rc: hi as u8 as i32,
            words: RefCell::new(words),
        };
        match opcode {
            0x3c4 => ir.reduction(reduction, hi & (1 << 9) != 0),
            0x3a1 => ir.matching(
                hi & (1 << 9) != 0,
                hi & (1 << 15) != 0,
                ((hi >> 17) & 7) as i32,
            ),
            0x23c => ir.half(if size == 1 { 16 } else { 8 }, f32),
            _ => ir.integer(integer_size, hi),
        }
    }
}

pub(crate) fn plan_ampere(lo: u64, hi: u64, words: &mut Vec<i32>) {
    ampere::plan(lo, hi, words);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constant(bits: i32) -> Value {
        Value {
            kind: CONSTANT,
            bits,
            def: -1,
            ..Value::default()
        }
    }

    fn local(def: i32) -> Value {
        Value {
            kind: LOCAL,
            def,
            ..Value::default()
        }
    }

    fn shader(stride: i32, mode: i32, fence: i32, storage: i32) -> (Vec<i32>, Vec<Value>) {
        let mut values = vec![
            constant(0),
            constant(LANE),
            local(0),
            constant(stride),
            local(1),
            constant(mode),
        ];
        values.extend((0..4).map(constant));
        values.extend((2..6).map(local));
        values.extend([local(7), local(7)]);
        let mut words = vec![32, 1, 1, 1, -1, -1, 0, 0, 8];
        words.extend([LOAD, INPUT, 1, 1, 1, 2, 95, 0, 2, 2, 3, 1, 4]);
        for m in 0..4 {
            words.extend([LDSM, 0, 4, 0, 5, 4, m + 6, 1, m + 10]);
        }
        words.extend([fence, storage, 0, 0]);
        words.extend([MMA, 0, 11, 0, 0, 0, 13, 11, 12, 10, 0, 0, 0, 0, 2, 14, 15]);
        words.extend([0, 0, 0]);
        (words, values)
    }

    fn run(words: &[i32], values: &mut [Value], edit: &mut Edit) -> i32 {
        unsafe {
            feo_ryu_tensor_lower(
                words.as_ptr(),
                words.len() as i32,
                values.as_mut_ptr(),
                values.len() as i32,
                edit,
                1,
            )
        }
    }

    #[test]
    fn compare_direct_gather_and_overwritten_rows() {
        for seed in 0..512 {
            let stride = [0, 8, 16, 32, -16, 48, 128, 0x10000000][seed % 8];
            let transpose = (seed / 8 % 2) as i32;
            let (op, kind, written) = [
                (127, 0, false),
                (74, 0, true),
                (14, 0, true),
                (91, 0, true),
                (113, 6, false),
                (113, 8, true),
                (113, 9, true),
                (113, 10, true),
                (3, 8, true),
                (12, 6, false),
                (27, 0, true),
                (77, 8, false),
            ][seed / 16 % 12];
            let (words, mut values) = shader(stride, transpose, op, kind);
            let mut result = Edit::default();
            assert_eq!(run(&words, &mut values, &mut result), 0);
            if written {
                assert_eq!(
                    (result.flags, result.address, result.stride),
                    (8, OVERWRITTEN, 0)
                );
            } else {
                let direct = stride > 0 && stride % 16 == 0;
                let offsets = [3i32, 1, 2, 0].map(|m| {
                    if direct {
                        stride.wrapping_mul(m * 8)
                    } else {
                        m
                    }
                });
                assert_eq!(result.offsets, offsets);
                assert_eq!(
                    result.flags,
                    8 | (transpose * 32) | if direct { 16 } else { 64 }
                );
                assert_eq!((result.stride, result.address), (stride, 4));
            }
        }
    }

    #[test]
    fn reject_short_and_invalid_graphs() {
        assert_eq!(size_of::<Value>(), 24);
        assert_eq!(size_of::<Edit>(), 36);
        let (mut words, mut values) = shader(16, 0, 127, 0);
        let mut output = Edit::default();
        for n in 0..words.len() {
            assert_eq!(run(&words[..n], &mut values, &mut output), -1);
        }
        for i in 0..words.len() {
            let saved = words[i];
            for bad in [i32::MIN, -1, 0, 1, 32, i32::MAX] {
                words[i] = bad;
                let status = run(&words, &mut values, &mut output);
                assert!(matches!(status, -1 | 0));
            }
            words[i] = saved;
        }
        values[3].def = 99;
        assert_eq!(run(&words, &mut values, &mut output), -1);
    }

    #[test]
    fn loop_exit_and_multiple_back_edge_conditions() {
        for multi in [false, true] {
            for bitmask in 0..8 {
                // A conditional exit at the header and an inner branch
                // selecting between two possible latches.
                let mut words = vec![32, 1, 6, 6, 1, -1, 0, 0, 2];
                words.extend([LOAD, INPUT, 1, 1, 1, 2, LOAD, INPUT, 1, 3, 1, 4]);
                words.extend([2, 5, 0]);
                if multi {
                    words.extend([3, 0, 3, 4]);
                } else {
                    words.extend([2, 0, 3]);
                }
                let cond = |bit| if bitmask & bit != 0 { 2 } else { 4 };
                words.extend([2, PHI, 0, 1, cond(4), 1, 5, 26, 0, 1, cond(1), 0]);
                words.extend([
                    3,
                    if multi { 4 } else { -1 },
                    1,
                    1,
                    1,
                    1,
                    25,
                    0,
                    1,
                    cond(2),
                    0,
                ]);
                words.extend([1, -1, 2, 1, 2, 0, 1, -1, 2, 1, 2, 0, -1, -1, 1, 1, 1, 0, 0]);
                let mut values = [
                    constant(0),
                    constant(LANE),
                    local(0),
                    constant(CTA),
                    local(1),
                    local(2),
                ];
                let graph = Graph::read(&words, &mut values, 0).unwrap();
                graph.classify(&mut values);
                let divergent = bitmask & 5 != 0 || (multi && bitmask & 2 != 0);
                assert_eq!(values[5].split != 0, divergent);
                let reason = if bitmask & 1 != 0 {
                    3
                } else if multi && bitmask & 2 != 0 {
                    -4
                } else {
                    1
                };
                assert_eq!(values[5].why, reason);
            }
        }
    }

    #[test]
    fn ampere_plans_have_ordered_sources_and_exact_operation_counts() {
        for seed in 0..512u64 {
            let rd = seed % 255;
            let regs = rd << 16 | (seed % 256) << 24 | (255 - seed % 256) << 32;
            let packed = seed & 1;
            let wide = seed >> 1 & 1;
            let size = [0, 4, 5][seed as usize % 3];
            for (op, hi, inst, count) in [
                (0x23c, wide << 11 | packed << 12, 68, 32 + 32 * wide),
                (
                    0x237,
                    1 << 10 | (size & 1) << 11 | (size >> 1) << 21 | packed << 18,
                    95,
                    match size {
                        0 => 32,
                        4 => 64,
                        _ => 128,
                    },
                ),
                (0x3c4, (seed % 6) << 14 | packed << 9, 107, 32),
                (0x3a1, wide << 9 | packed << 15, 107, 32 + 32 * wide),
            ] {
                let mut words = vec![1234];
                plan_ampere(op | regs, hi, &mut words);
                assert_eq!(words[0], 1234);
                assert!(words[1] >= 0);
                let (records, tail) = words[2..].as_chunks::<2>();
                assert!(tail.is_empty());
                let mut found = 0;
                for (i, &[a, b]) in records.iter().enumerate() {
                    if a & 65535 == inst {
                        if matches!(op, 0x3a1 | 0x3c4) {
                            let slot = (a as u32 >> 16) as usize - 1024;
                            assert_eq!(records[slot][0] & 65535, 0x500);
                            assert_eq!(slot, (found % (count / 32)) as usize);
                        }
                        found += 1;
                    }
                    for arg in [(a as u32) >> 16, (b as u32) & 65535, (b as u32) >> 16] {
                        assert!(
                            arg == 65535 || arg <= 547 || (1024..1024 + i as u32).contains(&arg)
                        );
                    }
                }
                assert_eq!(found, count);
            }
        }
        for (lo, hi, expect) in [
            (0x23c, 1 << 18, -2),
            (0x237, 1 << 20, -3),
            (0x237, 0, -4),
            (0x3c4, 7 << 14, -1),
        ] {
            let mut words = Vec::new();
            plan_ampere(lo, hi, &mut words);
            assert_eq!(words, [expect]);
        }
        let mut words = vec![1];
        plan_ampere(0x123, 0, &mut words);
        assert_eq!(words, [1]);
    }
}
