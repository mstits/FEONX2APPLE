// SPDX-License-Identifier: MIT
//! Current-hit SSA provenance and live-state analysis adapted from
//! Ryujinx.Graphics.Shader/Translation/RayTracingHitContext.cs in nxnative.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.
//!
//! Only structural proofs over renamed SSA are used. No acceleration
//! structure contents or device addresses cross this interface.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

type Id = usize;
const NONE: Id = usize::MAX;

// Pinned intermediate representation opcodes and storage kinds.
const PHI: i32 = -1;
const ADD: i32 = 2;
const BARRIER: i32 = 14;
const AND: i32 = 20;
const NOT: i32 = 22;
const OR: i32 = 23;
const BR_FALSE: i32 = 25;
const BR_TRUE: i32 = 26;
const CALL: i32 = 27;
const EQ: i32 = 32;
const LT_U32: i32 = 40;
const NE: i32 = 41;
const SELECT: i32 = 42;
const COPY: i32 = 53;
const LOAD: i32 = 79;
const LOGICAL_NOT: i32 = 84;
const MUL: i32 = 95;
const HIGH_S32: i32 = 96;
const HIGH_U32: i32 = 97;
const RETURN: i32 = 102;
const SHR_U32: i32 = 106;
const STORE: i32 = 113;
const LOCAL: i32 = 7;
const SHARED: i32 = 8;
const GLOBAL: i32 = 11;
const GLOBAL_VECTOR: i32 = 16;

const DELETE: i32 = -1;
const DEAD: i32 = -2;
const BOUNDARY: i32 = -3;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Invalid,
    Ambiguous,
    NonConvergent,
    NativeCall,
    Observable,
    LiveSlot(usize),
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Default)]
pub(crate) struct Node {
    pub(crate) block: Id,
    pub(crate) op: i32,
    pub(crate) storage: i32,
    pub(crate) dest_count: usize,
    pub(crate) src: Vec<Id>,
    pub(crate) dst: Vec<Id>,
    pub(crate) incoming: Vec<Id>,
}

impl Node {
    fn observable(&self) -> bool {
        self.dest_count == 0 || matches!(self.op & 0xffff, 3..=12 | 24..=27 | 57 | 77 | RETURN)
    }

    fn computes(&self) -> bool {
        matches!(
            self.op,
            PHI | COPY | ADD | MUL | HIGH_S32 | HIGH_U32 | NOT | AND | OR | LT_U32 | NE | SELECT
        )
    }
}

pub(crate) struct Block {
    pub(crate) next: Id,
    pub(crate) branch: Id,
    pub(crate) pred: Vec<Id>,
    pub(crate) range: Range<Id>,
}

pub(crate) struct Graph {
    pub(crate) state: i32,
    pub(crate) fault: i32,
    pub(crate) seeds: [Id; 3],
    pub(crate) imports: Vec<Id>,
    pub(crate) blocks: Vec<Block>,
    pub(crate) nodes: Vec<Node>,
    pub(crate) constants: Vec<Option<u32>>,
    pub(crate) definitions: Vec<Id>,
}

struct Reader<'a>(&'a [i32]);

impl Reader<'_> {
    fn int(&mut self) -> Result<i32> {
        let (word, rest) = self.0.split_first().ok_or(Error::Invalid)?;
        self.0 = rest;
        Ok(*word)
    }

    fn take(&mut self, count: usize) -> Result<&[i32]> {
        let (words, rest) = self.0.split_at_checked(count).ok_or(Error::Invalid)?;
        self.0 = rest;
        Ok(words)
    }

    fn ids(&mut self, count: usize, bound: usize) -> Result<Vec<Id>> {
        self.take(count)?
            .iter()
            .map(|&v| {
                let id = v as usize;
                if id < bound {
                    Ok(id)
                } else {
                    Err(Error::Invalid)
                }
            })
            .collect()
    }
}

impl Graph {
    // Header, ordered bank import IDs, blocks with edges and node rows,
    // then one (operand type, literal) pair per managed operand identity.
    fn read(input: &[i32], slots: usize) -> Result<Self> {
        let mut r = Reader(input);
        let state = r.int()?;
        let fault = r.int()?;
        let block_count = r.int()? as usize;
        let node_count = r.int()? as usize;
        let values = r.int()? as usize;
        let seeds = [r.int()? as usize, r.int()? as usize, r.int()? as usize];
        if block_count == 0
            || block_count > input.len() / 4
            || node_count > input.len() / 5
            || values > input.len() / 2
            || slots == 0
            || slots > node_count
        {
            return Err(Error::Invalid);
        }
        let imports = r.ids(slots, values)?;
        let mut blocks = Vec::with_capacity(block_count);
        let mut nodes = Vec::with_capacity(node_count);
        for block in 0..block_count {
            let next = r.int()? as usize;
            let branch = r.int()? as usize;
            let n_pred = r.int()? as usize;
            let n_ops = r.int()? as usize;
            if n_ops > node_count - nodes.len() {
                return Err(Error::Invalid);
            }
            let pred = r.take(n_pred)?.iter().map(|&i| i as usize).collect();
            let start = nodes.len();
            for _ in 0..n_ops {
                let op = r.int()?;
                let storage = r.int()?;
                let n_src = r.int()? as usize;
                let dest_count = r.int()? as usize;
                let n_dst = r.int()? as usize;
                let src = r.ids(n_src, values)?;
                let dst = r.ids(n_dst, values)?;
                let incoming = if op == PHI {
                    r.take(n_src)?.iter().map(|&i| i as usize).collect()
                } else {
                    Vec::new()
                };
                if n_dst > dest_count {
                    return Err(Error::Invalid);
                }
                nodes.push(Node {
                    op,
                    block,
                    storage,
                    dest_count,
                    src,
                    dst,
                    incoming,
                });
            }
            blocks.push(Block {
                next,
                branch,
                pred,
                range: start..nodes.len(),
            });
        }
        let (operands, rest) = r.0.as_chunks::<2>();
        if !rest.is_empty() || operands.len() != values || nodes.len() != node_count {
            return Err(Error::Invalid);
        }
        let constants = operands
            .iter()
            .map(|&[kind, value]| (kind == 1).then_some(value as u32))
            .collect();
        let mut definitions = vec![NONE; values];
        for (index, node) in nodes.iter().enumerate() {
            for &dest in &node.dst {
                if operands[dest][0] == 4 {
                    if definitions[dest] != NONE {
                        return Err(Error::Invalid);
                    }
                    definitions[dest] = index;
                }
            }
        }
        Ok(Self {
            state,
            fault,
            seeds,
            imports,
            blocks,
            nodes,
            constants,
            definitions,
        })
    }

    fn def(&self, value: Id) -> Option<&Node> {
        self.nodes.get(self.definitions[value])
    }

    fn state_store(&self, node: &Node) -> Option<usize> {
        let [memory, slot, _] = *node.src.as_slice() else {
            return None;
        };
        if node.op != STORE
            || node.storage != LOCAL
            || self.constants[memory] != Some(self.state as u32)
        {
            return None;
        }
        let slot = self.constants[slot]? as usize;
        (slot < self.imports.len()).then_some(slot)
    }

    fn eval(&self, value: Id, depth: u8) -> Option<u32> {
        if depth > 8 {
            return None;
        }
        if let Some(c) = self.constants[value] {
            return Some(c);
        }
        let n = self.def(value)?;
        match (n.op, n.src.as_slice()) {
            (COPY, [a, ..]) => self.eval(*a, depth + 1),
            (ADD | MUL | OR, [a, b, ..]) => {
                let a = self.eval(*a, depth + 1)?;
                let b = self.eval(*b, depth + 1)?;
                Some(match n.op {
                    ADD => a.wrapping_add(b),
                    MUL => a.wrapping_mul(b),
                    _ => a | b,
                })
            }
            _ => None,
        }
    }

    // Follow definitions backwards from effects, stopping at deleted stores
    // and replaced loads. Include cycles without recursing on the call stack.
    fn needed(&self, edits: &[i32]) -> Vec<bool> {
        let mut needed = vec![false; self.definitions.len()];
        let mut pending = Vec::new();
        for (n, &edit) in self.nodes.iter().zip(edits) {
            if edit >= 0 && n.observable() {
                pending.extend_from_slice(&n.src);
            }
        }
        while let Some(value) = pending.pop() {
            if std::mem::replace(&mut needed[value], true) {
                continue;
            }
            let def = self.definitions[value];
            if def != NONE && edits[def] == 0 {
                pending.extend_from_slice(&self.nodes[def].src);
            }
        }
        needed
    }

    pub(crate) fn live_inputs(&self, live: &mut [i32]) {
        let mut ignored = vec![0; self.nodes.len()];
        if self.fault >= 0 {
            for b in &self.blocks {
                let Some(last) = b.range.clone().next_back() else {
                    continue;
                };
                let exit = &self.nodes[last];
                if exit.op != RETURN || !exit.src.is_empty() || exit.dest_count != 0 {
                    continue;
                }
                let mut start = last;
                let mut completed = false;
                while start > b.range.start {
                    let store = &self.nodes[start - 1];
                    let Some(slot) = self.state_store(store) else {
                        break;
                    };
                    completed |= slot == 21 && self.eval(store.src[2], 0) == Some((-7i32) as u32);
                    start -= 1;
                }
                let fault = start > b.range.start && {
                    let n = &self.nodes[start - 1];
                    n.op == STORE
                        && n.storage == LOCAL
                        && matches!(n.src.as_slice(),[a,b,c]
                        if self.constants[*a]==Some(self.fault as u32)
                            && self.constants[*b]==Some(0)
                            && self.constants[*c].is_some_and(|v|v!=0))
                };
                // Terminal completion still publishes the action in slot 21.
                for (node, action) in self.nodes[start..last]
                    .iter()
                    .zip(&mut ignored[start..last])
                {
                    if fault || (completed && self.state_store(node) != Some(21)) {
                        *action = DELETE;
                    }
                }
            }
        }
        let mut needed = self.needed(&ignored);
        for (index, n) in self.nodes.iter().enumerate() {
            if n.op != CALL {
                continue;
            }
            let mut flushed = vec![false; live.len()];
            for store in self.nodes[self.blocks[n.block].range.start..index]
                .iter()
                .rev()
            {
                if store.op != STORE || store.storage != LOCAL {
                    break;
                }
                if let Some(slot) = self.state_store(store) {
                    flushed[slot] = true;
                }
            }
            // A callee can preserve any slot its caller did not flush.
            for (&import, done) in self.imports.iter().zip(flushed) {
                if !done {
                    needed[import] = true;
                }
            }
        }
        for (out, &id) in live.iter_mut().zip(&self.imports) {
            *out |= i32::from(needed[id]);
        }
    }
}

// Expression IDs name structurally interned, modulo-32-bit terms. Keep
// predicate true (all bits set) distinct from a one-bit integer carry.
#[derive(Clone, Debug, Hash, Eq, PartialEq)]
enum Expr {
    Const(u32),
    Value(Id),
    Sum(Vec<Id>),
    Product(Id, Id),
    Carry(Id, Id),
    PredicateCarry(Id),
    Truth(Id),
    Compare(i32, Id, Id),
    High(i32, Vec<Id>),
    Phi(Id),
    Cycle(Id),
    And(Id, Id),
    Or(Id, Id),
}

struct Expressions {
    ids: HashMap<Expr, Id>,
    arena: Vec<Expr>,
    memo: Vec<Id>,
    busy: Vec<bool>,
    alias: Vec<Id>,
}

impl Expressions {
    fn new(values: usize) -> Self {
        Self {
            ids: HashMap::new(),
            arena: Vec::new(),
            memo: vec![NONE; values],
            busy: vec![false; values],
            alias: vec![NONE; values],
        }
    }

    fn intern(&mut self, x: Expr) -> Id {
        if let Some(&id) = self.ids.get(&x) {
            return id;
        }
        let id = self.arena.len();
        self.ids.insert(x.clone(), id);
        self.arena.push(x);
        id
    }

    fn literal(&self, id: Id) -> Option<u32> {
        if let Expr::Const(v) = self.arena[id] {
            Some(v)
        } else {
            None
        }
    }

    fn terms(&self, id: Id) -> Vec<Id> {
        match &self.arena[id] {
            Expr::Sum(v) => v.clone(),
            _ => vec![id],
        }
    }

    fn sum(&mut self, values: &[Id]) -> Id {
        let mut constant = 0u32;
        let mut terms = Vec::new();
        for &id in values {
            let args = match &self.arena[id] {
                Expr::Sum(xs) => xs.as_slice(),
                _ => std::slice::from_ref(&id),
            };
            for &term in args {
                if let Some(c) = self.literal(term) {
                    constant = constant.wrapping_add(c);
                } else {
                    terms.push(term);
                }
            }
        }
        if constant != 0 {
            terms.push(self.intern(Expr::Const(constant)));
        }
        match terms.as_slice() {
            [] => self.intern(Expr::Const(0)),
            [id] => *id,
            _ => {
                terms.sort_unstable();
                self.intern(Expr::Sum(terms))
            }
        }
    }

    fn split_offset(&mut self, id: Id) -> (Id, u32) {
        if !matches!(self.arena[id], Expr::Sum(_)) {
            return (id, 0);
        }
        let mut offset = 0u32;
        let mut terms = self.terms(id);
        terms.retain(|&t| match self.literal(t) {
            Some(c) => {
                offset = offset.wrapping_add(c);
                false
            }
            None => true,
        });
        (self.sum(&terms), offset)
    }

    fn remainder(&mut self, total: Id, part: Id) -> Option<Id> {
        let (mut terms, mut constant) = (self.terms(total), 0u32);
        terms.retain(|&t| match self.literal(t) {
            Some(c) => {
                constant = constant.wrapping_add(c);
                false
            }
            None => true,
        });
        for t in self.terms(part) {
            if let Some(c) = self.literal(t) {
                constant = constant.wrapping_sub(c);
            } else {
                let pos = terms.iter().position(|&i| i == t)?;
                terms.swap_remove(pos);
            }
        }
        terms.push(self.intern(Expr::Const(constant)));
        Some(self.sum(&terms))
    }

    fn carry(&mut self, a: Id, b: Id) -> Id {
        let expr = match (self.literal(a), self.literal(b)) {
            (Some(0), _) | (_, Some(0)) => Expr::Const(0),
            (Some(x), Some(y)) => Expr::Const(u32::from(x.overflowing_add(y).1)),
            _ => Expr::Carry(a.min(b), a.max(b)),
        };
        self.intern(expr)
    }

    fn predicate(&mut self, mut id: Id) -> Id {
        loop {
            match self.arena[id] {
                Expr::Const(v) => {
                    return self.intern(Expr::Const(if v == 0 { 0 } else { u32::MAX }));
                }
                Expr::PredicateCarry(_) | Expr::Compare(..) => return id,
                Expr::Truth(inner) => id = inner,
                Expr::Carry(..) => return self.intern(Expr::PredicateCarry(id)),
                _ => {
                    let zero = self.intern(Expr::Const(0));
                    return self.intern(Expr::Compare(NE, id, zero));
                }
            }
        }
    }

    fn truth(&mut self, id: Id) -> Id {
        match self.arena[id] {
            Expr::Const(v) => self.intern(Expr::Const(u32::from(v != 0))),
            Expr::PredicateCarry(c) => c,
            Expr::Carry(..) | Expr::Truth(_) => id,
            _ => {
                let pred = self.predicate(id);
                self.intern(Expr::Truth(pred))
            }
        }
    }

    fn reduce(&mut self, value: Id, op: i32, s: &[Id]) -> Id {
        use Expr::*;
        let expr = match (op, s) {
            (PHI, [first, ..]) if s.iter().all(|v| v == first) => return *first,
            (PHI, _) => Phi(value),
            (COPY, [a, ..]) => return *a,
            (ADD, _) => return self.sum(s),
            (HIGH_S32 | HIGH_U32, _) => High(op, s.to_vec()),
            (NOT, [a, ..]) => self.literal(*a).map_or(Value(value), |c| Const(!c)),
            (SELECT, [cond, a, b, ..])
                if self.literal(*a) == Some(1) && self.literal(*b) == Some(0) =>
            {
                return self.truth(*cond);
            }
            (SELECT, [cond, a, b, ..]) => match self.literal(*cond) {
                Some(0) => return *b,
                Some(_) => return *a,
                None => Value(value),
            },
            (_, &[a, b, ..]) => {
                let (x, y) = (a.min(b), a.max(b));
                match (op, self.literal(a), self.literal(b)) {
                    (MUL, Some(0), _) | (MUL, _, Some(0)) => Const(0),
                    (MUL, Some(1), _) | (OR, Some(0), _) | (AND, Some(u32::MAX), _) => return b,
                    (MUL, _, Some(1)) | (OR, _, Some(0)) | (AND, _, Some(u32::MAX)) => return a,
                    (MUL, Some(m), Some(n)) => Const(m.wrapping_mul(n)),
                    (MUL, ..) => Product(x, y),
                    (AND, Some(m), Some(n)) => Const(m & n),
                    (OR, Some(m), Some(n)) => Const(m | n),
                    (AND, ..) => And(x, y),
                    (OR, ..) => Or(x, y),
                    (LT_U32, ..) if a == b => Const(0),
                    (LT_U32, Some(m), Some(n)) => Const(if m < n { u32::MAX } else { 0 }),
                    (LT_U32, ..) => {
                        if let Some(rest) = self.remainder(a, b) {
                            let carry = self.carry(b, rest);
                            return self.predicate(carry);
                        }
                        Compare(op, a, b)
                    }
                    (NE, _, Some(0))
                        if matches!(
                            self.arena[a],
                            Carry(..) | Truth(_) | PredicateCarry(_) | Compare(..)
                        ) =>
                    {
                        return self.predicate(a);
                    }
                    _ => Value(value),
                }
            }
            _ => Value(value),
        };
        self.intern(expr)
    }

    // Explicit postorder avoids unbounded native recursion for long SSA
    // chains. A phi backedge receives its own cycle token, as in the pin.
    fn get(&mut self, g: &Graph, value: Id) -> Id {
        if self.memo[value] != NONE {
            return self.memo[value];
        }
        let mut work = vec![(value, false)];
        let mut results = Vec::new();
        while let Some((id, exit)) = work.pop() {
            if self.memo[id] != NONE {
                results.push(self.memo[id]);
                continue;
            }
            if !exit && self.busy[id] {
                results.push(self.intern(Expr::Cycle(id)));
                continue;
            }
            let alias = self.alias[id];
            let node = g.def(id).filter(|n| n.computes());
            let sources = if alias != NONE {
                std::slice::from_ref(&alias)
            } else {
                node.map_or(&[][..], |n| n.src.as_slice())
            };
            if !exit && !sources.is_empty() {
                self.busy[id] = true;
                work.push((id, true));
                work.extend(sources.iter().rev().map(|&s| (s, false)));
                continue;
            }
            let start = results.len() - sources.len();
            let expr = if alias != NONE {
                results[start]
            } else if let Some(c) = g.constants[id] {
                self.intern(Expr::Const(c))
            } else if let Some(n) = node {
                self.reduce(id, n.op, &results[start..])
            } else {
                self.intern(Expr::Value(id))
            };
            self.busy[id] = false;
            self.memo[id] = expr;
            results.truncate(start);
            results.push(expr);
        }
        self.memo[value]
    }
}

// A proved address is root + instance*stride + loaded_delta*scale + offset.
// The low half alone never proves a pointer, even when its expression matches.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Wide {
    root: bool,
    stride: i32,
    delta: Option<Id>,
    scale: i32,
    offset: u64,
}

impl Wide {
    fn plus(self, other: Self) -> Option<Self> {
        if (self.root && other.root)
            || (self.delta.is_some() && other.delta.is_some() && self.delta != other.delta)
        {
            return None;
        }
        Some(Self {
            root: self.root || other.root,
            stride: self.stride.checked_add(other.stride)?,
            delta: self.delta.or(other.delta),
            scale: self.scale.checked_add(other.scale)?,
            offset: self.offset.wrapping_add(other.offset),
        })
    }

    fn hit_word(self) -> Option<i32> {
        if !self.root || self.stride != 64 {
            return None;
        }
        if self.delta.is_none() && self.offset == 0x188 {
            return Some(5);
        }
        if !(0x190..0x1c0).contains(&self.offset) || self.offset & 3 != 0 {
            return None;
        }
        let first = if self.delta.is_none() {
            22
        } else if self.scale == 64 {
            9
        } else {
            return None;
        };
        Some(first + ((self.offset - 0x190) / 4) as i32)
    }
}

struct Proof {
    expressions: Expressions,
    pairs: HashMap<Id, Vec<(Id, Wide)>>,
    carries: HashSet<Id>,
    deltas: HashMap<Id, Id>,
    instance: Id,
    stores: Vec<Id>,
    loads: Vec<Id>,
}

impl Proof {
    fn new(g: &Graph) -> Result<Self> {
        let mut proof = Self {
            expressions: Expressions::new(g.definitions.len()),
            pairs: HashMap::new(),
            carries: HashSet::new(),
            deltas: HashMap::new(),
            instance: NONE,
            stores: Vec::new(),
            loads: vec![NONE; g.nodes.len()],
        };
        proof.index_spills(g);
        let [low, high, instance] = g.seeds;
        let e = &mut proof.expressions;
        proof.instance = e.get(g, instance);
        let pair = (e.get(g, low), e.get(g, high));
        proof.put(
            pair.0,
            pair.1,
            Wide {
                root: true,
                ..Wide::default()
            },
        )?;
        Ok(proof)
    }

    fn shared_address(&mut self, g: &Graph, mut addr: Id) -> (Id, u32) {
        // Unwrap a word-indexed shared load/store and recover its byte offset.
        for _ in 0..g.nodes.len() {
            let Some(node) = g.def(addr) else { break };
            match (node.op, node.src.as_slice()) {
                (COPY, [src, ..]) => addr = *src,
                (SHR_U32, [base, shift, ..]) if g.constants[*shift] == Some(2) => {
                    addr = *base;
                    if let Some(add) = g.def(addr)
                        && add.op == ADD
                        && let &[a, b, ..] = add.src.as_slice()
                    {
                        let offset = if let Some(c) = g.constants[b] {
                            addr = a;
                            c
                        } else if let Some(c) = g.constants[a] {
                            addr = b;
                            c
                        } else {
                            0
                        };
                        if offset != 0 {
                            return (self.expressions.get(g, addr), offset);
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
        let value = self.expressions.get(g, addr);
        self.expressions.split_offset(value)
    }

    fn index_spills(&mut self, g: &Graph) {
        if g.nodes.iter().any(|n| n.op == BARRIER) {
            return;
        }
        let mut bases = HashMap::new();
        let mut stores = HashMap::new();
        for (index, n) in g.nodes.iter().enumerate() {
            if n.storage != SHARED || n.op == LOAD {
                continue;
            }
            let &[mem, addr, _] = n.src.as_slice() else {
                return;
            };
            if n.op != STORE {
                return;
            }
            let Some(memory) = g.constants[mem] else {
                return;
            };
            let (base, off) = self.shared_address(g, addr);
            if bases.insert(memory, base).is_some_and(|old| old != base)
                || stores.insert((memory, base, off), index).is_some()
            {
                return;
            }
        }
        // Only install aliases once every memory has a unique base and every
        // shared slot a unique writer. A later duplicate invalidates them all.
        if stores.is_empty() {
            return;
        }
        self.stores.extend(stores.values().copied());
        for (index, n) in g.nodes.iter().enumerate() {
            if n.storage != SHARED || n.op != LOAD {
                continue;
            }
            let &[mem, addr] = n.src.as_slice() else {
                continue;
            };
            let Some(&dest) = n.dst.first() else { continue };
            let Some(memory) = g.constants[mem] else {
                continue;
            };
            let (base, off) = self.shared_address(g, addr);
            if let Some(&store) = stores.get(&(memory, base, off)) {
                self.expressions.alias[dest] = g.nodes[store].src[2];
                self.loads[index] = store;
            }
        }
    }

    fn put(&mut self, low: Id, high: Id, value: Wide) -> Result<bool> {
        let options = self.pairs.entry(low).or_default();
        if let Some((_, old)) = options.iter().find(|(h, _)| *h == high) {
            return if *old == value {
                Ok(false)
            } else {
                Err(Error::Ambiguous)
            };
        }
        options.push((high, value));
        Ok(true)
    }

    fn options(&mut self, low: Id) -> Vec<(Id, Wide)> {
        let mut list = self.pairs.get(&low).cloned().unwrap_or_default();
        if let Some(c) = self.expressions.literal(low) {
            let zero = self.expressions.intern(Expr::Const(0));
            list.push((
                zero,
                Wide {
                    offset: u64::from(c),
                    ..Wide::default()
                },
            ));
        }
        list
    }

    fn discover(&mut self, g: &Graph) -> Result<()> {
        for n in &g.nodes {
            if !matches!(n.op, HIGH_S32 | HIGH_U32) {
                continue;
            }
            let &[x, y, ..] = n.src.as_slice() else {
                return Err(Error::Invalid);
            };
            let e = &mut self.expressions;
            let (a, b) = (e.get(g, x), e.get(g, y));
            for (scalar, scale) in [(a, b), (b, a)] {
                if self.expressions.literal(scale) != Some(64) {
                    continue;
                }
                let value = match n.op {
                    HIGH_S32 if scalar == self.instance => Wide {
                        stride: 64,
                        ..Wide::default()
                    },
                    HIGH_U32 if self.deltas.contains_key(&scalar) => Wide {
                        delta: Some(self.deltas[&scalar]),
                        scale: 64,
                        ..Wide::default()
                    },
                    _ => continue,
                };
                let low = self.expressions.intern(Expr::Product(a.min(b), a.max(b)));
                let high = self
                    .expressions
                    .get(g, *n.dst.first().ok_or(Error::Invalid)?);
                self.put(low, high, value)?;
            }
        }
        for _ in 0..=g.nodes.len() {
            let mut changed = false;
            for n in &g.nodes {
                if n.op != ADD {
                    continue;
                }
                let &[x, y, ..] = n.src.as_slice() else {
                    return Err(Error::Invalid);
                };
                let e = &mut self.expressions;
                let (a, b) = (e.get(g, x), e.get(g, y));
                for (ha, va) in self.options(a) {
                    for (hb, vb) in self.options(b) {
                        let Some(sum) = va.plus(vb) else { continue };
                        let e = &mut self.expressions;
                        let carry = e.carry(a, b);
                        let low = e.get(g, *n.dst.first().ok_or(Error::Invalid)?);
                        let high = e.sum(&[ha, hb, carry]);
                        changed |= self.put(low, high, sum)?;
                        if sum.root
                            && sum.delta.is_none()
                            && matches!(self.expressions.arena[carry], Expr::Carry(..))
                        {
                            self.carries.insert(carry);
                        }
                    }
                }
            }
            if !changed {
                return Ok(());
            }
        }
        Err(Error::NonConvergent)
    }

    fn address(&mut self, g: &Graph, n: &Node) -> Option<Wide> {
        if n.op != LOAD || n.storage != GLOBAL {
            return None;
        }
        let &[lo, hi, ..] = n.src.as_slice() else {
            return None;
        };
        let e = &mut self.expressions;
        let (lo, hi) = (e.get(g, lo), e.get(g, hi));
        self.pairs
            .get(&lo)?
            .iter()
            .find_map(|&(h, v)| (h == hi).then_some(v))
    }

    fn replacements(&mut self, g: &Graph) -> Result<Vec<i32>> {
        if g.nodes.iter().any(|n| n.op == CALL) {
            return Err(Error::NativeCall);
        }
        self.discover(g)?;
        // Identify inverse-record deltas before following their scaled uses.
        for (i, n) in g.nodes.iter().enumerate() {
            if let Some(Wide {
                root: true,
                stride: 64,
                delta: None,
                offset: 0x18c,
                ..
            }) = self.address(g, n)
            {
                let id = self
                    .expressions
                    .get(g, *n.dst.first().ok_or(Error::Invalid)?);
                if self.deltas.insert(id, i).is_some() {
                    return Err(Error::Ambiguous);
                }
            }
        }
        self.discover(g)?;
        Ok(g.nodes
            .iter()
            .map(|n| self.address(g, n).and_then(Wide::hit_word).unwrap_or(0))
            .collect())
    }

    fn is_seed_carry(&mut self, g: &Graph, value: Id) -> bool {
        let mut id = self.expressions.get(g, value);
        if let Expr::PredicateCarry(carry) = self.expressions.arena[id] {
            id = carry;
        }
        self.carries.contains(&id)
    }
}

// Immediate dominators over reverse postorder. Unknown predecessors do not
// establish a fact. Walk parent links even on backward lexical edges.
struct Dominators(Vec<Id>);

impl Dominators {
    fn compute(blocks: &[Block]) -> Result<Self> {
        let mut parent = vec![NONE; blocks.len()];
        parent[0] = 0;
        loop {
            let mut changed = false;
            for (i, b) in blocks.iter().enumerate().skip(1) {
                let mut common = NONE;
                for &pred in &b.pred {
                    if pred >= blocks.len() || parent[pred] == NONE {
                        continue;
                    }
                    if common == NONE {
                        common = pred;
                        continue;
                    }
                    let mut other = pred;
                    while other != common {
                        let cur = if other > common {
                            &mut other
                        } else {
                            &mut common
                        };
                        if parent[*cur] == NONE || parent[*cur] == *cur {
                            return Err(Error::Invalid);
                        }
                        *cur = parent[*cur];
                    }
                }
                if common != NONE && parent[i] != common {
                    parent[i] = common;
                    changed = true;
                }
            }
            if !changed {
                return Ok(Self(parent));
            }
        }
    }

    fn dominates(&self, ancestor: Id, mut child: Id) -> bool {
        if ancestor == child {
            return true;
        }
        if ancestor >= self.0.len() || child >= self.0.len() {
            return false;
        }
        while child != ancestor {
            let parent = self.0[child];
            if parent == NONE || parent == child {
                return false;
            }
            child = parent;
        }
        true
    }

    fn child(&self, header: Id, mut pred: Id) -> Option<Id> {
        if pred == header {
            return Some(pred);
        }
        loop {
            let parent = *self.0.get(pred)?;
            if parent == header {
                return Some(pred);
            }
            if parent == NONE || parent == pred {
                return None;
            }
            pred = parent;
        }
    }
}

#[derive(Clone, Copy)]
struct Choice {
    guard: Id,
    yes: Id,
    no: Id,
}

struct Facts {
    choices: Vec<Option<Choice>>,
    dom: Dominators,
    guards: Vec<Option<(Id, bool)>>,
}

impl Facts {
    fn canonical(&self, g: &Graph, e: &mut Expressions, mut value: Id) -> (Id, bool) {
        let mut inverted = false;
        let opposite = |a: Id, b: Id| match (g.constants[a], g.constants[b]) {
            (Some(x), Some(y)) if (x == 0) != (y == 0) => Some(x == 0),
            _ => None,
        };
        for _ in 0..12 {
            let Some(n) = g.def(value) else { break };
            match (n.op, n.src.as_slice()) {
                (COPY, [a, ..]) => value = *a,
                (NOT | LOGICAL_NOT, [a, ..]) => {
                    value = *a;
                    inverted = !inverted;
                }
                (NE | EQ, [a, b, ..]) if g.constants[*b] == Some(0) => {
                    value = *a;
                    inverted ^= n.op == EQ;
                }
                (SELECT, [c, a, b, ..]) if let Some(flip) = opposite(*a, *b) => {
                    value = *c;
                    inverted ^= flip;
                }
                _ => {
                    if let Some(choice) = self.choices[value]
                        && let Some(flip) = opposite(choice.yes, choice.no)
                    {
                        return (choice.guard, inverted ^ flip);
                    }
                    break;
                }
            }
        }
        (e.get(g, value), inverted)
    }

    fn branch(g: &Graph, index: Id) -> Option<(Id, bool)> {
        let end = g.blocks.get(index)?.range.clone().next_back()?;
        let n = &g.nodes[end];
        match (n.op, n.src.as_slice()) {
            (BR_TRUE | BR_FALSE, [cond]) => Some((*cond, n.op == BR_TRUE)),
            _ => None,
        }
    }

    fn diamond(&mut self, g: &Graph, e: &mut Expressions, join: Id) {
        let block = &g.blocks[join];
        let &[p0, p1] = block.pred.as_slice() else {
            return;
        };
        let hi = self.dom.0[join];
        if hi == join || hi == NONE {
            return;
        }
        let h = &g.blocks[hi];
        let Some((condition, on_true)) = Self::branch(g, hi) else {
            return;
        };
        if h.branch == NONE || h.next == NONE || h.next == h.branch {
            return;
        }
        let (Some(c0), Some(c1)) = (self.dom.child(hi, p0), self.dom.child(hi, p1)) else {
            return;
        };
        let exclusive = |c: Id| c == hi || g.blocks[c].pred == [hi];
        if c0 == c1 || !exclusive(c0) || !exclusive(c1) {
            return;
        }
        let taken = |c, other| {
            if c == h.branch || (c == hi && other == h.next) {
                Some(true)
            } else if c == h.next || (c == hi && other == h.branch) {
                Some(false)
            } else {
                None
            }
        };
        let (Some(t0), Some(t1)) = (taken(c0, c1), taken(c1, c0)) else {
            return;
        };
        if t0 == t1 {
            return;
        }
        let (guard, inverted) = self.canonical(g, e, condition);
        let p0_true = (on_true == t0) ^ inverted;
        let from = |b, p, q| b == p || (self.dom.dominates(b, p) && !self.dom.dominates(b, q));
        for i in block.range.clone() {
            let n = &g.nodes[i];
            if n.op != PHI {
                break;
            }
            let (&[a, b], Some(&dest)) = (n.incoming.as_slice(), n.dst.first()) else {
                continue;
            };
            let first = if from(a, p0, p1) {
                true
            } else if from(b, p0, p1) || from(a, p1, p0) {
                false
            } else if from(b, p1, p0) {
                true
            } else {
                continue;
            };
            let yes = usize::from(p0_true != first);
            self.choices[dest] = Some(Choice {
                guard,
                yes: n.src[yes],
                no: n.src[1 - yes],
            });
        }
    }

    fn new(g: &Graph, e: &mut Expressions) -> Result<Self> {
        let mut facts = Self {
            dom: Dominators::compute(&g.blocks)?,
            choices: vec![None; g.definitions.len()],
            guards: vec![None; g.blocks.len()],
        };
        for i in 0..g.blocks.len() {
            facts.diamond(g, e, i);
        }
        // A fact attached to a single-predecessor block is inherited down
        // the dominator tree. Look up the nearest one rather than copying maps.
        for (i, block) in g.blocks.iter().enumerate() {
            let &[pred] = block.pred.as_slice() else {
                continue;
            };
            let Some((cond, on_true)) = Self::branch(g, pred) else {
                continue;
            };
            let p = &g.blocks[pred];
            if (p.branch == i) == (p.next == i) {
                continue;
            }
            let (guard, inverted) = facts.canonical(g, e, cond);
            facts.guards[i] = Some((guard, (on_true == (p.branch == i)) ^ inverted));
        }
        Ok(facts)
    }

    fn truth(&self, mut block: Id, expr: Id) -> Option<bool> {
        while block < self.guards.len() {
            if let Some((id, value)) = self.guards[block]
                && id == expr
            {
                return Some(value);
            }
            let parent = self.dom.0[block];
            if parent == block {
                break;
            }
            block = parent;
        }
        None
    }

    fn resolve(&self, block: Id, mut value: Id, extra: Option<(Id, bool)>) -> Id {
        for _ in 0..8 {
            let Some(choice) = self.choices[value] else {
                break;
            };
            let fact = extra
                .filter(|(id, _)| *id == choice.guard)
                .map(|(_, v)| v)
                .or_else(|| self.truth(block, choice.guard));
            let Some(truth) = fact else { break };
            value = if truth { choice.yes } else { choice.no };
        }
        value
    }
}

impl Proof {
    fn taint(&self, g: &Graph, facts: &Facts, edits: &[i32]) -> Vec<bool> {
        // Resolve each edge once. The work list computes the least fixed
        // point over phi cycles without scanning the graph on every round.
        let mut users = vec![Vec::new(); g.definitions.len()];
        for (i, n) in g.nodes.iter().enumerate() {
            if edits[i] > 0 || n.dst.is_empty() {
                continue;
            }
            if let Some(store) = g.nodes.get(self.loads[i]) {
                let source = facts.resolve(store.block, store.src[2], None);
                users[source].push(i);
            } else if n.op == PHI {
                if let Some(choice) = facts.choices[n.dst[0]] {
                    for (src, truth) in [(choice.yes, true), (choice.no, false)] {
                        let value = facts.resolve(n.block, src, Some((choice.guard, truth)));
                        users[value].push(i);
                    }
                } else {
                    for (&block, &src) in n.incoming.iter().zip(&n.src) {
                        users[facts.resolve(block, src, None)].push(i);
                    }
                }
            } else {
                for &src in &n.src {
                    users[facts.resolve(n.block, src, None)].push(i);
                }
            }
        }
        let mut marked = vec![false; users.len()];
        let mut work = g.seeds[..2].to_vec();
        while let Some(value) = work.pop() {
            if !std::mem::replace(&mut marked[value], true) {
                for &user in &users[value] {
                    work.extend_from_slice(&g.nodes[user].dst);
                }
            }
        }
        marked
    }

    fn plan(mut self, g: &Graph, live: &[i32]) -> Result<Vec<i32>> {
        let mut edits = self.replacements(g)?;
        let facts = Facts::new(g, &mut self.expressions)?;
        let taint = self.taint(g, &facts, &edits);
        let mut keep = vec![false; edits.len()];
        for (i, n) in g.nodes.iter().enumerate() {
            if let Some(slot) = g.state_store(n)
                && taint[n.src[2]]
            {
                if live[slot] == 0 {
                    edits[i] = BOUNDARY - slot as i32;
                } else if self.is_seed_carry(g, n.src[2]) {
                    keep[i] = true;
                } else {
                    return Err(Error::LiveSlot(slot));
                }
            }
        }

        for &store in &self.stores {
            if taint[g.nodes[store].src[2]] {
                edits[store] = DELETE;
            }
        }
        // A unique shared store can only be dropped when no needed load
        // still refers to it. Restore it before the final liveness pass.
        let needed = g.needed(&edits);
        for (i, &store) in self.loads.iter().enumerate() {
            if store != NONE && edits[store] == DELETE && g.nodes[i].dst.iter().any(|&d| needed[d])
            {
                edits[store] = 0;
            }
        }
        let needed = g.needed(&edits);
        for (i, n) in g.nodes.iter().enumerate() {
            if edits[i] != 0 || keep[i] {
                continue;
            }
            let tainted = if let Some(store) = g.nodes.get(self.loads[i]) {
                taint[store.src[2]]
            } else {
                n.src
                    .iter()
                    .any(|&v| taint[facts.resolve(n.block, v, None)])
            };
            if !tainted {
                continue;
            }
            let used = n.dst.iter().any(|&d| needed[d]);
            if n.observable()
                || (n.op == LOAD && (GLOBAL..=GLOBAL_VECTOR).contains(&n.storage) && used)
            {
                return Err(Error::Observable);
            }
            if !used {
                edits[i] = DEAD;
            }
        }
        Ok(edits)
    }
}

fn run(input: &[i32], live: &mut [i32], count: usize) -> Result<Vec<i32>> {
    let g = Graph::read(input, live.len())?;
    if count == 0 {
        g.live_inputs(live);
        return Ok(Vec::new());
    }
    if count != g.nodes.len() || g.seeds.iter().any(|&v| v >= g.definitions.len()) {
        return Err(Error::Invalid);
    }
    g.plan(live)
}

impl Graph {
    pub(crate) fn plan(&self, live: &[i32]) -> Result<Vec<i32>> {
        Proof::new(self)?.plan(self, live)
    }
}

/// Process one SSA graph. Successors contribute to a union of live slots
/// (count zero). A closest entry emits one action per node only after all
/// proofs succeed. Positive actions load a hit word. Negative actions remove
/// a store, dead expression, or boundary write with its slot encoded.
///
/// # Safety
/// The caller pins disjoint aligned arrays of words input integers, slots
/// initialized writable liveness flags and count writable actions. A zero
/// action count permits a null output. No pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_ray_hit(
    input: *const i32,
    words: i32,
    live: *mut i32,
    slots: i32,
    output: *mut i32,
    count: i32,
) -> i32 {
    if input.is_null()
        || live.is_null()
        || words < 8
        || slots <= 0
        || slots > words
        || count < 0
        || (count != 0 && output.is_null())
    {
        return -1;
    }
    // SAFETY: Both spans are pinned and disjoint for the full call.
    let (input, live) = unsafe {
        (
            std::slice::from_raw_parts(input, words as usize),
            std::slice::from_raw_parts_mut(live, slots as usize),
        )
    };
    match run(input, live, count as usize) {
        Ok(edits) => {
            if !edits.is_empty() {
                // SAFETY: A nonempty plan has exactly count checked actions.
                unsafe { output.copy_from_nonoverlapping(edits.as_ptr(), edits.len()) };
            }
            0
        }
        Err(Error::Invalid) => -1,
        Err(Error::Ambiguous) => 1,
        Err(Error::NonConvergent) => 2,
        Err(Error::NativeCall) => 3,
        Err(Error::Observable) => 4,
        Err(Error::LiveSlot(slot)) => 5 + slot as i32,
    }
}

// RayTracingDriver.Emit builds one scheduler for all native entries. Retain
// the dispatch plan from ray_control and emit ordinary Ryujinx IR, including
// every bounds, fault and tag check, in a single program-sized batch.
pub(super) mod driver {
    use super::{
        ADD, AND, BR_FALSE, BR_TRUE, CALL, EQ, GLOBAL, LOAD, LOCAL, LT_U32, MUL, NE, OR, RETURN,
        SELECT, SHR_U32, STORE,
    };
    use std::cell::{Cell, RefCell};

    const INPUT: i32 = 1;
    const UNIFORM: i32 = 5;
    const BUFFER: i32 = 6;
    const CAS: i32 = 5;
    const XOR: i32 = 21;
    const BRANCH: i32 = 24;
    const GE: i32 = 35;
    const LE: i32 = 39;
    const MARK: i32 = 88;
    const SHL: i32 = 104;
    const TRACE: i32 = 130;
    const INIT: i32 = 137;
    const PROCEED: i32 = 138;
    const READ_HIT: i32 = 139;
    const CONFIRM: i32 = 140;
    const TERMINATE: i32 = 141;
    const RAYGEN: i32 = 0;
    const ANY: i32 = 5;
    const CLOSEST: i32 = 7;
    const MISS: i32 = 8;
    const PARAMS: i32 = 2;
    const ERRORS: i32 = 3;
    const INSTANCE_SBT: i32 = 4;

    // IDs index a separate operand table, preserving reference equality
    // for labels, SSA temporaries and reused literals.
    type Value = i32;
    type Row = [i32; 3];

    struct Builder<'a> {
        registers: i32,
        hit: i32,
        fault: i32,
        core: i32,
        entries: &'a [Row],
        main: &'a [Row],
        any: &'a [Row],
        launch: Cell<Value>,
        values: RefCell<Vec<i32>>,
        code: RefCell<Vec<i32>>,
        operations: Cell<i32>,
    }

    impl Builder<'_> {
        fn value(&self, kind: i32, data: i32) -> Value {
            let mut values = self.values.borrow_mut();
            let id = (values.len() / 2) as i32;
            values.extend([kind, data]);
            id
        }
        fn k(&self, x: i32) -> Value {
            self.value(1, x)
        }
        fn core(&self, offset: i32) -> Value {
            self.value(2, (self.core + offset) / 4)
        }
        fn label(&self) -> Value {
            self.value(3, 0)
        }
        fn emit(&self, op: i32, storage: i32, dst: Value, args: &[Value]) {
            let mut code = self.code.borrow_mut();
            code.extend([op, storage, dst, args.len() as i32]);
            code.extend_from_slice(args);
            self.operations.set(self.operations.get() + 1);
        }
        fn result(&self, op: i32, storage: i32, args: &[Value]) -> Value {
            let v = self.value(4, 0);
            self.emit(op, storage, v, args);
            v
        }
        fn binary(&self, op: i32, x: Value, y: Value) -> Value {
            self.result(op, 0, &[x, y])
        }
        fn eq(&self, x: Value, y: Value) -> Value {
            self.binary(EQ, x, y)
        }
        fn and(&self, x: Value, y: Value) -> Value {
            self.binary(AND, x, y)
        }
        fn or(&self, x: Value, y: Value) -> Value {
            self.binary(OR, x, y)
        }
        fn add(&self, x: Value, y: Value) -> Value {
            self.binary(ADD, x, y)
        }
        fn shr(&self, x: Value, n: i32) -> Value {
            self.binary(SHR_U32, x, self.k(n))
        }
        fn select(&self, c: Value, t: Value, f: Value) -> Value {
            self.result(SELECT, 0, &[c, t, f])
        }
        fn load(&self, kind: i32, args: &[Value]) -> Value {
            self.result(LOAD, kind, args)
        }
        fn p(&self, word: i32) -> Value {
            self.load(
                UNIFORM,
                &[
                    self.k(PARAMS),
                    self.k(0),
                    self.k(word / 4),
                    self.k(word & 3),
                ],
            )
        }
        fn r(&self, slot: i32) -> Value {
            self.load(LOCAL, &[self.k(self.registers), self.k(slot)])
        }
        fn hit(&self, word: i32) -> Value {
            self.load(LOCAL, &[self.k(self.hit), self.k(word)])
        }
        fn set(&self, slot: i32, value: Value) {
            self.emit(
                STORE,
                LOCAL,
                -1,
                &[self.k(self.registers), self.k(slot), value],
            );
        }
        fn set_fault(&self, value: Value) {
            self.emit(STORE, LOCAL, -1, &[self.k(self.fault), self.k(0), value]);
        }
        fn mark(&self, label: Value) {
            self.emit(MARK, 0, label, &[]);
        }
        fn jump(&self, label: Value) {
            self.emit(BRANCH, 0, label, &[]);
        }
        fn yes(&self, label: Value, c: Value) {
            self.emit(BR_TRUE, 0, label, &[c]);
        }
        fn no(&self, label: Value, c: Value) {
            self.emit(BR_FALSE, 0, label, &[c]);
        }
        fn ret(&self) {
            self.emit(RETURN, 0, -1, &[]);
        }

        fn abort(&self, code: i32, detail: Value, aux: Option<Value>) {
            let written = self.result(
                CAS,
                BUFFER,
                &[
                    self.k(ERRORS),
                    self.k(0),
                    self.k(0),
                    self.k(0),
                    self.k(code),
                ],
            );
            let done = self.label();
            self.yes(done, self.binary(NE, written, self.k(0)));
            for (i, value) in [self.launch.get(), detail]
                .into_iter()
                .chain(aux)
                .enumerate()
            {
                self.emit(
                    STORE,
                    BUFFER,
                    -1,
                    &[self.k(ERRORS), self.k(0), self.k(1 + i as i32), value],
                );
            }
            self.mark(done);
            self.ret();
        }

        fn require(&self, condition: Value, code: i32, detail: Value, aux: Option<Value>) {
            let valid = self.label();
            self.yes(valid, condition);
            self.abort(code, detail, aux);
            self.mark(valid);
        }

        fn address(&self, low: Value, high: Value, offset: Value) -> (Value, Value) {
            let sum = self.add(low, offset);
            let carry = self.select(self.binary(LT_U32, sum, low), self.k(1), self.k(0));
            let upper = self.add(high, carry);
            self.require(self.binary(GE, upper, high), 3, offset, None);
            (sum, upper)
        }

        // Validate a shader binding record before consuming any of its IDs.
        fn record(
            &self,
            base: i32,
            offset: Value,
            extent: Option<i32>,
            null: Option<Value>,
        ) -> [Value; 4] {
            if let (Some(label), Some(w)) = (null, extent) {
                self.yes(label, self.eq(self.or(self.p(w), self.p(w + 1)), self.k(0)));
            }
            self.require(
                self.eq(self.and(offset, self.k(31)), self.k(0)),
                3,
                offset,
                None,
            );
            if let Some(w) = extent {
                let enough = self.or(
                    self.binary(NE, self.p(w + 1), self.k(0)),
                    self.and(
                        self.binary(GE, self.p(w), self.k(16)),
                        self.binary(LE, offset, self.add(self.p(w), self.k(-16))),
                    ),
                );
                self.require(enough, 3, offset, None);
            }
            let (lo, hi) = self.address(self.core(base), self.core(base + 4), offset);
            self.require(self.eq(self.and(lo, self.k(3)), self.k(0)), 3, lo, None);
            let words = std::array::from_fn(|i| {
                let (x, y) = self.address(lo, hi, self.k(i as i32 * 4));
                self.load(GLOBAL, &[x, y])
            });
            if let Some(label) = null {
                let [a, b, c, d] = words;
                self.yes(
                    label,
                    self.eq(self.or(self.or(a, b), self.or(c, d)), self.k(0)),
                );
            }
            words
        }

        fn membership(&self, id: Value, stage: i32) {
            let mut primary = self.k(0);
            for &[logical, owner, kind] in self.entries {
                if kind == stage && logical == owner {
                    primary = self.or(primary, self.eq(id, self.k(logical)));
                }
            }
            self.require(primary, 4, id, None);
            let word = self.add(self.k(24), self.shr(id, 5));
            let mask = self.load(
                UNIFORM,
                &[
                    self.k(PARAMS),
                    self.k(0),
                    self.shr(word, 2),
                    self.and(word, self.k(3)),
                ],
            );
            self.require(self.member(mask, id), 4, id, None);
        }

        fn member(&self, mask: Value, id: Value) -> Value {
            let bit = self.binary(SHR_U32, mask, self.and(id, self.k(31)));
            self.binary(NE, self.and(bit, self.k(1)), self.k(0))
        }

        fn handle(
            &self,
            base: i32,
            offset: Value,
            stage: i32,
            extent: Option<i32>,
            null: Option<Value>,
        ) -> Value {
            let [header, reserved, lo, hi] = self.record(base, offset, extent, null);
            let id = self.and(header, self.k(0xffff));
            let valid = self.and(
                self.eq(self.shr(header, 16), self.k(stage)),
                self.and(
                    self.eq(reserved, self.k(0)),
                    self.and(self.eq(lo, self.p(0)), self.eq(hi, self.p(1))),
                ),
            );
            self.require(valid, 4, header, None);
            self.membership(id, stage);
            id
        }

        fn hit_handle(&self, offset: Value, null: Value) -> (Value, Value) {
            let [header, any, lo, hi] = self.record(0x48, offset, Some(10), Some(null));
            let ch = self.and(header, self.k(0xffff));
            let ah = self.and(any, self.k(0xffff));
            let valid = self.and(
                self.eq(self.shr(header, 16), self.k(CLOSEST)),
                self.and(
                    self.eq(self.shr(any, 16), self.k(0)),
                    self.and(self.eq(lo, self.p(0)), self.eq(hi, self.p(1))),
                ),
            );
            self.require(valid, 4, header, None);
            for (id, stage) in [(ch, CLOSEST), (ah, ANY)] {
                let skip = self.label();
                self.yes(skip, self.eq(id, self.k(0)));
                self.membership(id, stage);
                self.mark(skip);
            }
            (ch, ah)
        }

        fn dispatch(&self, target: Value, hit: bool) -> Option<()> {
            let (steps, bad) = if hit { (self.any, -4) } else { (self.main, -1) };
            if steps.first()?[0] == 4 {
                let in_range = self.binary(LE, target, self.k(steps[0][1]));
                let index = self.shr(target, 5);
                let mut mask = self.k(0);
                for (i, &[_, _, value]) in steps.iter().enumerate() {
                    mask = self.select(self.eq(index, self.k(i as i32)), self.k(value), mask);
                }
                self.require(
                    self.and(in_range, self.member(mask, target)),
                    5,
                    target,
                    Some(self.k(bad)),
                );
                // The VFT rewrite consumes and clears the logical ID in Fault.
                self.set_fault(target);
                self.emit(CALL, 0, -1, &[self.k(1)]);
            } else {
                let mut labels = Vec::new();
                for &[kind, id, function] in steps {
                    match kind {
                        0 => {
                            self.require(self.eq(target, self.k(id)), 5, target, Some(self.k(bad)));
                            self.emit(CALL, 0, -1, &[self.k(function)]);
                        }
                        1 => {
                            let right = self.label();
                            labels.push((right, self.label()));
                            self.no(right, self.binary(LE, target, self.k(id)));
                        }
                        2 => {
                            let &(right, merge) = labels.last()?;
                            self.jump(merge);
                            self.mark(right);
                        }
                        3 => self.mark(labels.pop()?.1),
                        _ => return None,
                    }
                }
                if !labels.is_empty() {
                    return None;
                }
            }
            let fault = self.load(LOCAL, &[self.k(self.fault), self.k(0)]);
            let ok = self.label();
            self.no(ok, fault);
            self.abort(1, fault, Some(target));
            self.mark(ok);
            Some(())
        }

        fn facing(&self) -> Value {
            self.select(
                self.binary(NE, self.hit(6), self.k(0)),
                self.k(0xfe000000u32 as i32),
                self.k(0xff000000u32 as i32),
            )
        }

        fn hit_offset(&self, stride: Value, offset: Value) -> Value {
            let instance = self.hit(4);
            let geometry = self.hit(3);
            self.require(self.binary(LT_U32, instance, self.p(6)), 7, instance, None);
            let base = self.load(BUFFER, &[self.k(INSTANCE_SBT), self.k(0), instance]);
            let index = self.add(base, self.add(self.binary(MUL, geometry, stride), offset));
            self.binary(MUL, index, self.core(0x64))
        }

        fn trace_simple(&self, miss: Value, skip: Value) -> (Value, Value) {
            self.require(
                self.eq(
                    self.and(self.r(37), self.k(0xffff00ffu32 as i32)),
                    self.k(0),
                ),
                6,
                self.r(37),
                None,
            );
            let mask = self.and(self.shr(self.r(37), 8), self.k(255));
            let mut args = vec![self.k(self.hit), self.k(1), mask];
            args.extend((10..=17).map(|i| self.r(i)));
            self.emit(TRACE, 0, -1, &args);
            self.require(self.eq(self.hit(21), self.k(0)), 8, self.hit(0), None);
            self.no(miss, self.eq(self.hit(0), self.k(1)));
            self.require(self.eq(self.hit(3), self.k(0)), 6, self.hit(3), None);
            self.require(
                self.binary(LT_U32, self.hit(4), self.p(6)),
                7,
                self.hit(4),
                None,
            );
            let contribution = self.load(BUFFER, &[self.k(INSTANCE_SBT), self.k(0), self.hit(4)]);
            self.require(self.eq(contribution, self.k(0)), 6, contribution, None);
            self.require(
                self.binary(LE, self.hit(2), self.k(0x3fffffff)),
                6,
                self.hit(2),
                None,
            );
            let closest = self.handle(0x48, self.k(0), CLOSEST, Some(10), Some(skip));
            (closest, self.k(0))
        }

        fn trace_candidates(
            &self,
            miss: Value,
            skip: Value,
            resume: Value,
        ) -> Option<(Value, Value)> {
            let args = self.r(37);
            let offset = self.and(args, self.k(15));
            let stride = self.and(self.shr(args, 4), self.k(15));
            let mask = self.and(self.shr(args, 8), self.k(255));
            let flags = self.and(self.shr(args, 16), self.k(0xffff));
            let effective = if self.any.is_empty() {
                self.or(flags, self.k(1))
            } else {
                flags
            };
            let mut sources = vec![effective, mask];
            sources.extend((10..=17).map(|i| self.r(i)));
            self.emit(INIT, 0, -1, &sources);
            let next = self.label();
            let done = self.label();
            let reject = self.label();
            self.mark(next);
            self.emit(PROCEED, 0, -1, &[self.k(self.hit)]);
            self.no(done, self.hit(21));
            self.emit(READ_HIT, 0, -1, &[self.k(self.hit), self.k(0)]);
            self.no(reject, self.eq(self.hit(0), self.k(1)));
            if !self.any.is_empty() {
                let confirm = self.label();
                let run = self.label();
                let candidate = self.hit_offset(stride, offset);
                let (_, any) = self.hit_handle(candidate, confirm);
                self.yes(run, self.binary(NE, any, self.k(0)));
                self.jump(confirm);
                self.mark(run);
                let saved = [self.r(17), self.r(20), self.r(37)];
                let (lo, hi) = self.address(self.core(0x48), self.core(0x4c), candidate);
                self.set(21, self.hit(1));
                self.set(30, lo);
                self.set(31, hi);
                self.set(32, self.hit(7));
                self.set(33, self.hit(8));
                self.set(34, self.hit(2));
                self.set(35, self.facing());
                self.set(36, self.hit(4));
                self.dispatch(any, true)?;
                let action = self.r(21);
                for (i, value) in [17, 20, 37].into_iter().zip(saved) {
                    self.set(i, value);
                }
                self.yes(confirm, self.eq(action, self.k(-4)));
                self.yes(reject, self.eq(action, self.k(-1)));
                self.abort(5, action, Some(any));
                self.mark(confirm);
            }
            self.emit(CONFIRM, 0, -1, &[]);
            let more = self.label();
            self.no(more, self.and(flags, self.k(4)));
            self.emit(TERMINATE, 0, -1, &[]);
            self.jump(done);
            self.mark(more);
            self.mark(reject);
            self.jump(next);
            self.mark(done);
            self.emit(READ_HIT, 0, -1, &[self.k(self.hit), self.k(1)]);
            self.no(miss, self.eq(self.hit(0), self.k(1)));
            let run = self.label();
            self.no(run, self.and(flags, self.k(8)));
            self.set(17, self.hit(1));
            self.jump(resume);
            self.mark(run);
            let committed = self.hit_offset(stride, offset);
            let (closest, _) = self.hit_handle(committed, skip);
            self.yes(skip, self.eq(closest, self.k(0)));
            self.require(
                self.binary(LE, self.hit(2), self.k(0x3fffffff)),
                6,
                self.hit(2),
                None,
            );
            Some((closest, committed))
        }

        fn schedule(&self, words: i32, stack: i32, continuation: i32, complex: bool) -> Option<()> {
            let [x, y, z] = [0, 1, 2].map(|i| self.load(INPUT, &[self.k(15), self.k(i)]));
            let inside = self.and(
                self.binary(LT_U32, x, self.core(0x20)),
                self.and(
                    self.binary(LT_U32, y, self.core(0x24)),
                    self.binary(LT_U32, z, self.core(0x28)),
                ),
            );
            let active = self.label();
            self.yes(active, inside);
            self.ret();
            self.mark(active);
            let packed = self.or(
                x,
                self.or(
                    self.binary(SHL, z, self.core(0x78)),
                    self.binary(SHL, y, self.core(0x74)),
                ),
            );
            self.launch.set(packed);
            for slot in 0..words {
                self.set(slot, self.k(0));
            }
            self.set_fault(self.k(0));
            self.set(1, self.k(stack));
            self.set(8, self.k(continuation));
            self.set(22, packed);
            let launch = self.handle(0x38, self.k(0), RAYGEN, None, None);
            self.set(21, launch);

            let top = self.label();
            let trace = self.label();
            let child = self.label();
            let resume = self.label();
            let done = self.label();
            self.mark(top);
            let selected = self.r(21);
            let mut raygen = self.k(0);
            for &[id, _, stage] in self.entries {
                if stage == RAYGEN {
                    raygen = self.or(raygen, self.eq(selected, self.k(id)));
                }
            }
            self.dispatch(selected, false)?;
            let action = self.r(21);
            self.yes(done, self.eq(action, self.k(-7)));
            self.yes(trace, self.eq(action, self.k(-1)));
            self.yes(child, self.eq(action, self.k(-3)));
            self.abort(5, action, Some(selected));
            self.mark(trace);
            self.require(raygen, 6, selected, None);
            let mismatch = self.or(
                self.binary(XOR, self.r(18), self.p(2)),
                self.binary(XOR, self.r(19), self.p(3)),
            );
            self.require(self.eq(mismatch, self.k(0)), 7, self.r(18), None);

            let miss = self.label();
            let skip = self.label();
            let (closest, offset) = if complex {
                self.trace_candidates(miss, skip, resume)?
            } else {
                self.trace_simple(miss, skip)
            };
            self.set(17, self.hit(1));
            self.set(20, offset);
            self.set(38, self.hit(2));
            self.set(39, self.facing());
            self.set(40, self.hit(4));
            self.set(41, self.hit(7));
            self.set(42, self.hit(8));
            self.set(21, closest);
            self.jump(top);
            self.mark(skip);
            self.set(17, self.hit(1));
            self.jump(resume);
            self.mark(miss);
            let miss_id = self.handle(0x40, self.r(20), MISS, Some(8), Some(resume));
            self.set(21, miss_id);
            self.jump(top);

            self.mark(child);
            self.require(self.eq(raygen, self.k(0)), 5, selected, Some(action));
            self.mark(resume);
            let next = self.and(self.r(23), self.k(0xffff));
            let mut allowed = self.k(0);
            for &[id, owner, stage] in self.entries {
                if stage == RAYGEN && id != owner {
                    allowed = self.or(
                        allowed,
                        self.and(self.eq(launch, self.k(owner)), self.eq(next, self.k(id))),
                    );
                }
            }
            self.require(allowed, 5, next, Some(launch));
            self.set(21, next);
            self.jump(top);
            self.mark(done);
            self.require(raygen, 5, selected, Some(action));
            self.ret();
            Some(())
        }
    }

    pub(crate) fn build(params: &[i32; 7], entries: &[Row], plan: &[Row]) -> Option<Vec<i32>> {
        let [registers, hit, fault, core, words, stack, continuation] = *params;
        if !(0..=0x10000).contains(&core) || !(1..=0x10000).contains(&words) {
            return None;
        }
        let (&[flags, normal, any], steps) = plan.split_first()?;
        let (main, rest) = steps.split_at_checked(normal as usize)?;
        let any = rest.get(..any as usize)?;
        let b = Builder {
            registers,
            hit,
            fault,
            core,
            entries,
            main,
            any,
            launch: Cell::new(-1),
            values: RefCell::new(Vec::with_capacity(8192)),
            code: RefCell::new(Vec::with_capacity(16384)),
            operations: Cell::new(0),
        };
        b.schedule(words, stack, continuation, flags & 2 != 0)?;
        let mut result = b.values.into_inner();
        let count = result.len() as i32 / 2;
        result.extend(b.code.into_inner());
        result.extend([count, b.operations.get()]);
        Some(result)
    }

    /// Emit a single scheduler from the validated program and ray dispatch
    /// plan. The returned buffer ends in operand and instruction counts.
    ///
    /// # Safety
    /// params points to seven i32 values. entries and plan point to count and
    /// length initialized triples. output must accept one disjoint pointer.
    /// Release the returned words once with feo_ryu_ray_release.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn feo_ryu_ray_schedule(
        params: *const [i32; 7],
        entries: *const Row,
        count: i32,
        plan: *const Row,
        length: i32,
        output: *mut *mut i32,
    ) -> i32 {
        if params.is_null()
            || entries.is_null()
            || plan.is_null()
            || output.is_null()
            || !(1..0x8000).contains(&count)
            || !(2..=0x20000).contains(&length)
        {
            return -1;
        }
        // SAFETY: Each pinned input span is covered by the caller contract.
        let (params, entries, plan) = unsafe {
            (
                &*params,
                std::slice::from_raw_parts(entries, count as usize),
                std::slice::from_raw_parts(plan, length as usize),
            )
        };
        let Some(result) = build(params, entries, plan) else {
            return -1;
        };
        let Ok(len) = i32::try_from(result.len()) else {
            return -1;
        };
        let buffer = Box::into_raw(result.into_boxed_slice());
        // SAFETY: The disjoint output pointer belongs to the caller.
        unsafe { output.write(buffer.cast()) };
        len
    }

    /// # Safety
    /// Pass the allocation returned by feo_ryu_ray_schedule with its exact
    /// positive length once, after all readers have finished.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn feo_ryu_ray_release(ptr: *mut i32, length: i32) {
        if !ptr.is_null() && length > 0 {
            let data = std::ptr::slice_from_raw_parts_mut(ptr, length as usize);
            // SAFETY: Reconstitute the original boxed slice exactly once.
            drop(unsafe { Box::from_raw(data) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // One block with three local imports (address, high half and index).
    struct Fixture {
        code: Vec<i32>,
        operands: Vec<[i32; 2]>,
        count: i32,
    }

    impl Fixture {
        fn new() -> Self {
            let mut f = Self {
                code: Vec::new(),
                operands: vec![[1, 55], [1, 0], [1, 1], [1, 2], [1, 64]],
                count: 0,
            };
            for slot in 1..=3 {
                f.op(LOAD, LOCAL, &[0, slot]);
            }
            f
        }

        fn op(&mut self, op: i32, storage: i32, src: &[i32]) -> i32 {
            let has_dest = i32::from(op != STORE);
            self.code
                .extend([op, storage, src.len() as i32, has_dest, has_dest]);
            self.code.extend_from_slice(src);
            self.count += 1;
            let id = self.operands.len() as i32;
            if has_dest != 0 {
                self.code.push(id);
                self.operands.push([4, 0]);
            }
            id
        }

        fn sum(&mut self, a: [i32; 2], b: [i32; 2]) -> [i32; 2] {
            let lo = self.op(ADD, 0, &[a[0], b[0]]);
            let pred = self.op(LT_U32, 0, &[lo, a[0]]);
            let carry = self.op(SELECT, 0, &[pred, 2, 1]);
            let high = self.op(ADD, 0, &[a[1], b[1]]);
            [lo, self.op(ADD, 0, &[high, carry])]
        }

        fn address(&mut self, offset: i32, reverse: bool) {
            let args = if reverse { [4, 7] } else { [7, 4] };
            let lo = self.op(MUL, 0, &args);
            let hi = self.op(HIGH_S32, 0, &args);
            let base = self.sum([5, 6], [lo, hi]);
            let literal = self.operands.len() as i32;
            self.operands.push([1, offset]);
            let address = self.sum(base, [literal, 1]);
            let load = self.op(LOAD, GLOBAL, &address);
            self.op(STORE, 6, &[1, 1, load]);
        }

        fn words(&self) -> Vec<i32> {
            let mut words = vec![
                55,
                56,
                1,
                self.count,
                self.operands.len() as i32,
                5,
                6,
                7,
                5,
                6,
                7,
                -1,
                -1,
                0,
                self.count,
            ];
            words.extend_from_slice(&self.code);
            words.extend_from_slice(self.operands.as_flattened());
            words
        }

        fn check(&self, live: &mut [i32; 3], status: i32) -> Vec<i32> {
            let input = self.words();
            let mut edits = vec![777; self.count as usize];
            // SAFETY: All spans are distinct, aligned and live for the call.
            let result = unsafe {
                feo_ryu_ray_hit(
                    input.as_ptr(),
                    input.len() as i32,
                    live.as_mut_ptr(),
                    3,
                    edits.as_mut_ptr(),
                    self.count,
                )
            };
            assert_eq!(result, status);
            if status != 0 {
                assert!(edits.iter().all(|&x| x == 777));
            }
            edits
        }
    }

    #[test]
    fn hit_offsets_require_exact_word_and_stride() {
        for offset in 0x160..0x1e0 {
            for reverse in [true, false] {
                let mut f = Fixture::new();
                f.address(offset, reverse);
                let expected = match offset {
                    0x188 => 5,
                    0x190..=0x1bc if offset % 4 == 0 => 22 + (offset - 0x190) / 4,
                    _ => 0,
                };
                let edits = f.check(&mut [0; 3], if expected == 0 { 4 } else { 0 });
                if expected > 0 {
                    assert_eq!(edits[edits.len() - 2], expected);
                    assert_eq!(edits.last(), Some(&0));
                }
            }
        }
    }

    #[test]
    fn inverse_rows_require_unsigned_scaled_delta() {
        for row in 0..12 {
            for high in [HIGH_S32, HIGH_U32] {
                let mut f = Fixture::new();
                let lo = f.op(MUL, 0, &[4, 7]);
                let hi = f.op(HIGH_S32, 0, &[4, 7]);
                let base = f.sum([5, 6], [lo, hi]);
                let literal = f.operands.len() as i32;
                f.operands.extend([[1, 0x18c], [1, 0x190 + 4 * row]]);
                let index = f.sum(base, [literal, 1]);
                let delta = f.op(LOAD, GLOBAL, &index);
                let low_delta = f.op(MUL, 0, &[delta, 4]);
                let high_delta = f.op(high, 0, &[delta, 4]);
                let adjusted = f.sum(base, [low_delta, high_delta]);
                let address = f.sum(adjusted, [literal + 1, 1]);
                let value = f.op(LOAD, GLOBAL, &address);
                f.op(STORE, 6, &[1, 1, value]);
                if high == HIGH_U32 {
                    let edits = f.check(&mut [0; 3], 0);
                    assert_eq!(edits[edits.len() - 2], 9 + row);
                } else {
                    f.check(&mut [0; 3], 4);
                }
            }
        }
    }

    #[test]
    fn carry_and_predicate_are_different_bit_patterns() {
        let mut e = Expressions::new(0);
        let x = e.intern(Expr::Value(11));
        let y = e.intern(Expr::Value(12));
        let sum = e.sum(&[x, y]);
        let carry = e.carry(x, y);
        let predicate = e.reduce(3, LT_U32, &[sum, y]);
        assert_ne!(carry, predicate);
        assert_eq!(e.truth(predicate), carry);
        assert_eq!(e.predicate(carry), predicate);
        for n in 0..256 {
            let a = e.intern(Expr::Const(u32::MAX - n));
            let b = e.intern(Expr::Const(128));
            let carry = e.carry(a, b);
            let pred = e.predicate(carry);
            assert_eq!(e.literal(carry), Some(u32::from(n < 128)));
            assert_eq!(e.literal(pred), Some(if n < 128 { u32::MAX } else { 0 }));
        }
    }

    #[test]
    fn malformed_dispatch_cannot_publish_a_partial_buffer() {
        let params = [3, 15, 12, 0x1800, 336, 65568, 65568];
        let entries = [[1, 1, 0]];
        for plan in [
            [[0, -1, 0], [0, 1, 1]],
            [[0, 2, 0], [0, 1, 1]],
            [[0, 1, 0], [1, 1, 0]],
            [[0, 1, 0], [2, 0, 0]],
            [[0, 1, 0], [3, 0, 0]],
            [[0, 1, 0], [99, 0, 0]],
            [[3, 1, 1], [0, 1, 1]],
        ] {
            let mut ptr = std::ptr::null_mut();
            // SAFETY: Input extents are valid, only their contents are malformed.
            let count = unsafe {
                driver::feo_ryu_ray_schedule(
                    &params,
                    entries.as_ptr(),
                    1,
                    plan.as_ptr(),
                    2,
                    &mut ptr,
                )
            };
            assert_eq!(count, -1);
            assert!(ptr.is_null());
        }
    }

    #[test]
    fn live_boundary_blocks_deletion_transactionally() {
        let mut f = Fixture::new();
        f.op(STORE, LOCAL, &[0, 3, 5]);
        assert_eq!(f.check(&mut [0; 3], 0).last(), Some(&(BOUNDARY - 2)));
        f.check(&mut [0, 0, 1], 7);
        let mut live = [0, 1, 0];
        run(&f.words(), &mut live, 0).unwrap();
        assert_eq!(live, [1, 1, 0]);
    }

    #[test]
    fn malformed_graph_never_publishes_edits() {
        let mut f = Fixture::new();
        f.address(0x188, true);
        let words = f.words();
        for prefix in 0..words.len() {
            assert_eq!(
                run(&words[..prefix], &mut [0; 3], f.count as usize),
                Err(Error::Invalid)
            );
        }
        let mut corrupt = words;
        corrupt[8] = i32::MAX;
        assert_eq!(run(&corrupt, &mut [0; 3], 0), Err(Error::Invalid));
    }

    #[test]
    fn scheduler_keeps_distinct_simple_and_candidate_paths() {
        let params = [3, 15, 12, 0x1800, 336, 65568, 65568];
        let entries = [[1, 1, 0], [2, 2, 5]];
        for complex in [false, true] {
            let plan = [
                if complex { [3, 1, 1] } else { [0, 1, 0] },
                [0, 1, 1],
                [0, 2, 2],
            ];
            let mut ptr = std::ptr::null_mut();
            // SAFETY: Each record and table has the declared length.
            let count = unsafe {
                driver::feo_ryu_ray_schedule(
                    &params,
                    entries.as_ptr(),
                    2,
                    plan.as_ptr(),
                    3,
                    &mut ptr,
                )
            };
            assert!(count > 2);
            // SAFETY: The result lives until release and contains count words.
            let words = unsafe { std::slice::from_raw_parts(ptr, count as usize) };
            let n = words.len() - 2;
            let values = words[n];
            let mut code = &words[2 * values as usize..n];
            let mut ops = Vec::new();
            while !code.is_empty() {
                let [op, _, dest, len] = code[..4].try_into().unwrap();
                ops.push(op);
                assert!((-1..values).contains(&dest));
                let end = 4 + len as usize;
                assert!(code[4..end].iter().all(|id| (0..values).contains(id)));
                code = &code[end..];
            }
            assert_eq!(ops.len(), words[n + 1] as usize);
            assert_eq!(ops.contains(&130), !complex);
            assert_eq!(ops.contains(&137), complex);
            assert_eq!(ops.contains(&140), complex);
            // SAFETY: This is the original allocation and its exact length.
            unsafe { driver::feo_ryu_ray_release(ptr, count) };
        }
    }
}
