// SPDX-License-Identifier: MIT
//! Raw address decomposition and typed storage access helpers.
//! Adapted from nxnative's GlobalToStorage.cs and GlobalToStorage.UnifiedGmem.cs,
//! based on Ryujinx Team and Contributors (MIT).

use std::collections::{HashMap, HashSet};

const CONSTANT: i32 = 1;
const CBUF: i32 = 2;
const LOCAL: i32 = 4;
const ADD: i32 = 2;
const AND: i32 = 20;
const OR: i32 = 23;
const LT: i32 = 40;
const NE: i32 = 41;
const SELECT: i32 = 42;
const COPY: i32 = 53;
const MUL: i32 = 95;
const SHL: i32 = 104;
const SHR: i32 = 106;
const WINDOW: i32 = 4096;
pub(crate) const PURE: i32 = 1;
pub(crate) const RAW: i32 = 2;
pub(crate) const VECTOR: i32 = 4;
pub(crate) const LOAD_ACCESS: i32 = 8;
const HEADER: usize = 17;

// IDs are one-based so zero can represent a missing source. A negative ID
// names a fresh zero constant, distinct by identity on every occurrence.
type Node = [i32; 7]; // kind, value, instruction, three sources, definition block
const ZERO: Node = [CONSTANT, 0, 0, 0, 0, 0, -1];
type Access = [i32; 7]; // block, flags, address pair, access bytes, vector group, lane
type Pair = [i32; 2];
type Key = [i64; 5];

#[derive(Clone, Copy, Debug, PartialEq)]
struct Address {
    base: Pair,
    dynamic: i32,
    mask: i32,
    offset: i32,
}
impl Address {
    fn fixed(base: Pair, offset: i32) -> Self {
        Self {
            base,
            dynamic: 0,
            mask: -1,
            offset,
        }
    }
}

pub(crate) struct Graph<'a> {
    pub(crate) nodes: &'a [Node],
    pub(crate) ampere: bool,
}

impl Graph<'_> {
    fn node(&self, id: i32) -> Node {
        if id < 0 {
            ZERO
        } else {
            self.nodes[id as usize]
        }
    }
    fn def(&self, id: i32) -> i32 {
        self.node(id)[6]
    }
    fn local(&self, id: i32) -> bool {
        self.node(id)[0] == LOCAL
    }
    fn constant(&self, id: i32) -> Option<i32> {
        let n = self.node(id);
        (n[0] == CONSTANT).then_some(n[1])
    }
    // Coalescing compares constants by value. An invariant base, on
    // the other hand, is keyed by the actual operand objects.
    fn identity(&self, id: i32) -> i64 {
        self.constant(id)
            .map_or(i64::from(id), |v| !i64::from(v as u32))
    }
    fn peel(&self, mut id: i32) -> i32 {
        for _ in 0..8 {
            let [LOCAL, _, COPY, src, ..] = self.node(id) else {
                break;
            };
            id = src;
        }
        id
    }
    fn other(&self, a: i32, b: i32, k: i32) -> Option<i32> {
        if self.constant(b) == Some(k) {
            Some(a)
        } else if self.constant(a) == Some(k) {
            Some(b)
        } else {
            None
        }
    }
    pub(crate) fn strip_adds(&self, mut id: i32) -> i32 {
        for _ in 0..8 {
            id = self.peel(id);
            let [LOCAL, _, ADD, a, b, ..] = self.node(id) else {
                break;
            };
            if self.constant(a) == Some(0) {
                id = b;
            } else if self.constant(b) == Some(0) {
                id = a;
            } else {
                break;
            }
        }
        id
    }
    fn zero_carry(&self, id: i32) -> bool {
        let id = self.peel(id);
        if self.constant(id) == Some(0) {
            return true;
        }
        let id = match self.node(id) {
            [LOCAL, _, SELECT, cond, t, f, _]
                if self.constant(t) == Some(1) && self.constant(f) == Some(0) =>
            {
                self.peel(cond)
            }
            _ => id,
        };
        let [LOCAL, _, LT, a, b, ..] = self.node(id) else {
            return false;
        };
        let b = self.peel(b);
        self.peel(a) == b || self.constant(b) == Some(0)
    }
    fn strip_carry(&self, id: i32) -> i32 {
        let id = self.strip_adds(id);
        if let [LOCAL, _, ADD, a, b, ..] = self.node(id) {
            if self.zero_carry(b) {
                return self.strip_adds(a);
            }
            if self.zero_carry(a) {
                return self.strip_adds(b);
            }
        }
        id
    }
    // Ampere IADD3 can express carry as ((sum < term) + (sum < sum)) != 0.
    // Follow nested forms iteratively, even for cyclic synthetic input.
    fn carry(&self, id: i32, sum: i32, terms: Pair) -> bool {
        let mut current = id;
        let mut seen = HashSet::new();
        let mut pending = Vec::new();
        loop {
            let id = self.peel(current);
            let pred = match self.node(id) {
                [LOCAL, _, SELECT, cond, t, f, _]
                    if self.constant(t) == Some(1) && self.constant(f) == Some(0) =>
                {
                    cond
                }
                [LOCAL, _, AND, a, b, ..] => self.other(a, b, 1).unwrap_or(id),
                _ => id,
            };
            match self.node(self.peel(pred)) {
                [LOCAL, _, LT, a, b, ..] if self.peel(a) == sum => {
                    let rhs = self.identity(self.peel(b));
                    if terms.into_iter().any(|t| self.identity(t) == rhs) {
                        return true;
                    }
                }
                [LOCAL, _, NE, a, b, ..] if seen.insert(id) => {
                    if let Some(v) = self.other(a, b, 0)
                        && let [LOCAL, _, ADD | OR, x, y, ..] = self.node(self.peel(v))
                    {
                        if self.zero_carry(x) {
                            pending.push(y);
                        }
                        if self.zero_carry(y) {
                            pending.push(x);
                        }
                    }
                }
                _ => {}
            }
            let Some(next) = pending.pop() else {
                return false;
            };
            current = next;
        }
    }
    fn high(&self, hi: i32, sum: i32, terms: Pair) -> Option<i32> {
        let hi = self.strip_adds(hi);
        if self.carry(hi, sum, terms) {
            return Some(-1);
        }
        if let [LOCAL, _, ADD, a, b, ..] = self.node(hi) {
            if self.carry(b, sum, terms) {
                return Some(self.strip_adds(a));
            }
            if self.carry(a, sum, terms) {
                return Some(self.strip_adds(b));
            }
        }
        None
    }
    fn add_constant(&self, id: i32) -> Option<Pair> {
        let [LOCAL, _, ADD, a, b, ..] = self.node(self.peel(id)) else {
            return None;
        };
        for (base, offset) in [(a, b), (b, a)] {
            if self.local(base)
                && self
                    .constant(offset)
                    .is_some_and(|v| (0..=WINDOW).contains(&v))
            {
                return Some([self.peel(base), offset]);
            }
        }
        None
    }
    fn alignment(&self, id: i32) -> u32 {
        match self.node(self.strip_adds(id)) {
            [LOCAL, _, SHL, _, s, ..] => match self.constant(s) {
                Some(k @ 1..=30) => 1 << k,
                _ => 0,
            },
            [LOCAL, _, MUL | AND, a, b, ..] => {
                let n = self.constant(b).or_else(|| self.constant(a)).unwrap_or(0) as u32;
                1u32.checked_shl(n.trailing_zeros()).unwrap_or(0)
            }
            _ => 0,
        }
    }
    // Extract ((dyn + k1) & mask) + k2 only when k1 is aligned. The
    // candidate window and signedness of the original adds are significant.
    fn dynamic(&self, base: Pair, id: i32) -> Address {
        let mut cur = self.peel(id);
        let mut offset = 0;
        let mut mask = -1;
        if let Some([inner, k]) = self.add_constant(cur) {
            cur = inner;
            offset = self.node(k)[1];
        }
        if let [LOCAL, _, AND, a, b, ..] = self.node(cur) {
            let (v, m) = if self.constant(b).is_some() {
                (a, b)
            } else {
                (b, a)
            };
            if let Some(bits) = self.constant(m)
                && self.local(v)
                && bits < -1
                && bits.unsigned_abs().is_power_of_two()
            {
                mask = bits;
                cur = self.peel(v);
                if let Some([inner, k]) = self.add_constant(cur) {
                    let k = self.node(k)[1];
                    if k & !bits == 0 && offset + k <= WINDOW {
                        cur = inner;
                        offset += k;
                    }
                }
                if self.alignment(cur) >= bits.unsigned_abs() {
                    mask = -1;
                }
            }
        }
        Address {
            base,
            dynamic: cur,
            mask,
            offset,
        }
    }
    fn shifted_handle(&self, id: i32, expected: i32) -> bool {
        let [LOCAL, _, SHR, src, n, ..] = self.node(self.peel(id)) else {
            return false;
        };
        let src = self.peel(src);
        self.constant(n) == Some(28)
            && (self.identity(src) == self.identity(expected)
                || self.node(src)[0] == CBUF
                    && self.node(expected)[0] == CBUF
                    && self.node(src)[1] == self.node(expected)[1])
    }
    // Bindless handles must be shifted by four and masked to 49 bits.
    pub(crate) fn handle(&self, [lo, hi]: Pair) -> Option<Pair> {
        let [LOCAL, _, SHL, x, k, ..] = self.node(self.peel(lo)) else {
            return None;
        };
        if self.constant(k) != Some(4) {
            return None;
        }
        let x = self.peel(x);
        let [LOCAL, _, AND, a, b, ..] = self.node(self.peel(hi)) else {
            return None;
        };
        let inner = self.peel(self.other(a, b, 0x1ffff)?);
        if self.shifted_handle(inner, x) {
            return Some([x, -1]);
        }
        let [LOCAL, _, OR, a, b, ..] = self.node(inner) else {
            return None;
        };
        let (a, b) = (self.peel(a), self.peel(b));
        let high = if self.shifted_handle(a, x) {
            b
        } else if self.shifted_handle(b, x) {
            a
        } else {
            return None;
        };
        let [LOCAL, _, SHL, y, n, ..] = self.node(high) else {
            return None;
        };
        (self.constant(n) == Some(4)).then(|| [x, self.peel(y)])
    }
    fn key(&self, addr: Address) -> (Key, Pair) {
        let handle = if self.ampere {
            self.handle(addr.base)
        } else {
            None
        };
        let pair = handle.unwrap_or(addr.base);
        (
            [
                self.identity(pair[0]),
                self.identity(pair[1]),
                self.identity(addr.dynamic),
                i64::from(addr.mask),
                i64::from(handle.is_some()),
            ],
            pair,
        )
    }
    fn fixed(&self, [lo, hi]: Pair) -> Option<Address> {
        let [base, k] = self.add_constant(lo)?;
        let high = self.high(hi, lo, [base, k])?;
        Some(Address::fixed([base, high], self.node(k)[1]))
    }
    fn sum(&self, [lo, hi]: Pair) -> Option<[i32; 3]> {
        let [LOCAL, _, ADD, a, b, ..] = self.node(lo) else {
            return None;
        };
        let terms = [self.peel(a), self.peel(b)];
        let high = self.high(hi, lo, terms)?;
        Some([terms[0], terms[1], high])
    }
    fn address(&self, access: &Access) -> Pair {
        [self.peel(access[2]), self.strip_carry(access[3])]
    }
}

struct Load {
    index: usize,
    address: Address,
    choices: Option<[Address; 2]>,
}

struct Bucket {
    base: Pair,
    handle: bool,
    members: Vec<Load>,
}

fn buckets(graph: &Graph<'_>, accesses: &[Access]) -> Vec<Bucket> {
    let mut loads = Vec::new();
    let mut explicit = HashSet::new();
    let mut heads = HashSet::new();
    for (index, access) in accesses.iter().enumerate() {
        let [block, flags, _, _, _, group, word] = *access;
        if flags & (LOAD_ACCESS | VECTOR) == LOAD_ACCESS | VECTOR {
            if word == 0 {
                heads.insert((block, group));
            } else if heads.contains(&(block, group)) {
                continue;
            }
        }
        if flags & PURE == 0 {
            continue;
        }
        let pair = graph.address(access);
        let mut choices = None;
        let address = if let Some(fixed) = graph.fixed(pair) {
            fixed
        } else if let Some([a, b, high]) = graph.sum(pair) {
            let ab = graph.dynamic([a, high], b);
            let ba = graph.dynamic([b, high], a);
            if let Some(dynamic) = [ab, ba].into_iter().find(|v| v.offset != 0) {
                explicit.insert(graph.key(dynamic).0);
                dynamic
            } else {
                choices = Some([ab, ba]);
                Address::fixed(pair, 0)
            }
        } else {
            Address::fixed(pair, 0)
        };
        loads.push(Load {
            index,
            address,
            choices,
        });
    }
    // Only explicit dynamic-offset accesses authorize treating a + b as
    // a zero-offset member. Preserve the first key's handle objects.
    let mut result = Vec::new();
    let mut indices = HashMap::new();
    for mut load in loads {
        let mut keyed = graph.key(load.address);
        if let Some([ab, ba]) = load.choices {
            for choice in [ab, ba] {
                let candidate = graph.key(choice);
                if explicit.contains(&candidate.0) {
                    keyed = candidate;
                    load.address =
                        if graph.identity(ab.dynamic) == keyed.0[2] && ab.mask == choice.mask {
                            ab
                        } else {
                            ba
                        };
                    break;
                }
            }
        }
        let (key, base) = keyed;
        let idx = *indices.entry(key).or_insert_with(|| {
            result.push(Bucket {
                base,
                handle: key[4] != 0,
                members: Vec::new(),
            });
            result.len() - 1
        });
        result[idx].members.push(load);
    }
    result
}

fn plan(mode: i32, input: &[i32], capacity: usize) -> Option<Vec<i32>> {
    let result = match mode {
        0 => crate::gmem_plan::groups(input)?,
        1 => crate::gmem_plan::hoist(input)?,
        _ => return None,
    };
    (result.len() <= capacity).then_some(result)
}

pub(crate) fn analyze(
    graph: Graph<'_>,
    tree: &[i32],
    predecessors: Vec<&[i32]>,
    accesses: &[Access],
    enabled: bool,
) -> Option<Vec<i32>> {
    Function {
        graph,
        tree,
        predecessors,
        accesses,
        enabled,
    }
    .run()
}

#[derive(Clone, Copy)]
struct Group {
    anchor: usize,
    address: Address,
    min: i32,
    max: i32,
    end: i32,
    count: i32,
    hoist: i32,
    handle: i32,
}
struct Grouping {
    groups: Vec<Group>,
    // Operation index, group index and original offset in insertion order.
    members: Vec<(usize, usize, i32)>,
    grouped: Vec<bool>,
}
fn coalesce(
    tree: &[i32],
    graph: &Graph<'_>,
    accesses: &[Access],
    enable: bool,
) -> Option<Grouping> {
    let mut result = Grouping {
        groups: Vec::new(),
        members: Vec::new(),
        grouped: vec![false; accesses.len()],
    };
    if !enable || accesses.len() < 2 {
        return Some(result);
    }
    let mut rows = tree.to_vec();
    let mut loads = Vec::new();
    for (index, bucket) in buckets(graph, accesses).into_iter().enumerate() {
        if bucket.members.len() < if bucket.handle { 3 } else { 2 } {
            continue;
        }
        let key = (index as i32 + 1) * if bucket.handle { -1 } else { 1 };
        for load in bucket.members {
            let op = accesses[load.index];
            let addr = load.address;
            rows.extend([
                key,
                op[0],
                addr.offset,
                op[4],
                graph.def(addr.base[0]),
                graph.def(addr.base[1]),
                graph.def(addr.dynamic),
                graph.def(bucket.base[0]),
                graph.def(bucket.base[1]),
            ]);
            loads.push((load.index, addr, bucket.base));
        }
    }
    if loads.is_empty() {
        return Some(result);
    }
    let assignments = plan(0, &rows, loads.len() * 8)?;
    let (chunks, tail) = assignments.as_chunks::<8>();
    if !tail.is_empty() {
        return None;
    }
    for &[member, anchor, hoist, handle, min, max, end, count] in chunks {
        let &(index, mut address, base) = loads.get(member as usize)?;
        if member == anchor {
            if handle != 0 {
                address.base = base;
            }
            result.groups.push(Group {
                anchor: index,
                address,
                min,
                max,
                end,
                count,
                hoist,
                handle,
            });
        }
        result
            .members
            .push((index, result.groups.len().checked_sub(1)?, address.offset));
        result.grouped[index] = true;
    }
    Some(result)
}

fn take<'a>(data: &mut &'a [i32], n: usize) -> Option<&'a [i32]> {
    let (head, tail) = data.split_at_checked(n)?;
    *data = tail;
    Some(head)
}
fn pop(data: &mut &[i32]) -> Option<usize> {
    usize::try_from(take(data, 1)?[0]).ok()
}

struct Function<'a> {
    tree: &'a [i32],
    predecessors: Vec<&'a [i32]>,
    graph: Graph<'a>,
    accesses: &'a [Access],
    enabled: bool,
}
impl<'a> Function<'a> {
    fn read(mut data: &'a [i32]) -> Option<Self> {
        let n = usize::try_from(*data.first()?).ok()?;
        let tree = take(&mut data, n + 1)?;
        if n == 0 || tree[1..].iter().any(|&p| p < -1 || p >= n as i32) {
            return None;
        }
        let mut predecessors = Vec::with_capacity(n);
        for _ in 0..n {
            let count = pop(&mut data)?;
            let edges = take(&mut data, count)?;
            if edges.iter().any(|&i| i as usize >= n) {
                return None;
            }
            predecessors.push(edges);
        }
        let ampere = pop(&mut data)? != 0;
        let enabled = pop(&mut data)? != 0;
        let count = pop(&mut data)?;
        let nodes = take(&mut data, count * 7)?.as_chunks::<7>().0;
        if nodes.first()? != &[0, 0, 0, 0, 0, 0, -1]
            || nodes.iter().any(|r| {
                r[3..6].iter().any(|&id| id as usize >= count) || r[6] < -2 || r[6] >= n as i32
            })
        {
            return None;
        }
        let (accesses, tail) = data.as_chunks::<7>();
        if !tail.is_empty()
            || accesses.iter().any(|a| {
                a[0] as usize >= n
                    || !(0..16).contains(&a[1])
                    || a[2] <= 0
                    || a[3] <= 0
                    || a[2] as usize >= count
                    || a[3] as usize >= count
                    || !(1..=16).contains(&a[4])
            })
        {
            return None;
        }
        Some(Self {
            tree,
            predecessors,
            graph: Graph { nodes, ampere },
            accesses,
            enabled,
        })
    }

    fn hoist(&self, grouping: &Grouping) -> Option<(Vec<i32>, Vec<usize>)> {
        let graph = &self.graph;
        let blocks = self.predecessors.len();
        let mut site = vec![false; blocks];
        let mut counts = vec![0; blocks];
        let mut rows = Vec::new();
        let mut ops = Vec::new();
        let mut defs: Vec<i32> = graph.nodes.iter().map(|r| r[6]).collect();
        let mut id = |operand: i32| {
            if operand >= 0 {
                operand
            } else {
                // The high carry by itself generates a fresh Const(0). Give
                // each such operand its own ID when grouping invariant bases.
                defs.push(-1);
                defs.len() as i32 - 1
            }
        };
        for (target, group) in grouping.groups.iter().enumerate() {
            let block = if group.hoist >= 0 {
                group.hoist
            } else {
                self.accesses[group.anchor][0]
            };
            let addr = group.address;
            rows.extend([
                target as i32,
                block,
                group.count,
                id(addr.base[0]),
                id(addr.base[1]),
                graph.def(addr.dynamic),
                i32::from(addr.dynamic != 0) | group.handle << 1,
            ]);
        }
        let may_loop = self.enabled
            && blocks > 1
            && self
                .predecessors
                .iter()
                .enumerate()
                .any(|(b, pred)| pred.iter().any(|&p| p as usize >= b));
        let mut heads = HashSet::new();
        for (index, access) in self.accesses.iter().enumerate() {
            let [block, flags, _, _, _, group, word] = *access;
            counts[block as usize] += 1;
            let grouped = grouping.grouped[index];
            site[block as usize] |= grouped || flags & RAW != 0;
            if !may_loop || grouped {
                continue;
            }
            if flags & VECTOR != 0 {
                if word == 0 {
                    heads.insert((block, group));
                } else if heads.contains(&(block, group)) {
                    continue;
                }
            }
            if flags & RAW == 0 {
                continue;
            }
            let pair = graph.address(access);
            let pair = graph.fixed(pair).map_or(pair, |a| a.base);
            if !graph.local(pair[0]) {
                continue;
            }
            let target = (grouping.groups.len() + ops.len()) as i32;
            ops.push(index);
            rows.extend([target, block, 0, id(pair[0]), id(pair[1]), -1, 1]);
            if let Some([a, b, hi]) = graph.sum(pair) {
                let hi = id(hi);
                for operand in [a, b] {
                    rows.extend([target, block, 0, id(operand), hi, -1, 1]);
                }
            }
        }
        let mut input = self.tree.to_vec();
        for (block, pred) in self.predecessors.iter().enumerate() {
            input.extend([counts[block], i32::from(site[block]), pred.len() as i32]);
            input.extend_from_slice(pred);
        }
        let targets = grouping.groups.len() + ops.len();
        input.push(defs.len() as i32);
        input.extend(defs);
        input.push(targets as i32);
        input.extend(rows);
        let cap = 1 + 5 * targets;
        let result = plan(1, &input, cap)?;
        (result.len() == cap).then_some((result, ops))
    }
    fn run(&self) -> Option<Vec<i32>> {
        let grouping = coalesce(self.tree, &self.graph, self.accesses, self.enabled)?;
        let (placement, ops) = if self.tree[1] >= 0 {
            self.hoist(&grouping)?
        } else {
            (vec![-1; 1 + 5 * grouping.groups.len()], Vec::new())
        };
        let mut output = Vec::with_capacity(1 + HEADER * (grouping.members.len() + ops.len()));
        output.push(placement[0]);
        let placements = placement[1..].as_chunks::<5>().0;
        let operand = |id: i32| {
            if id as usize >= self.graph.nodes.len() {
                -1
            } else {
                id
            }
        };
        for (index, target, k) in grouping.members {
            let group = grouping.groups[target];
            let [lift, inv, pre, lo, hi] = placements[target];
            let address = group.address;
            output.extend([
                index as i32,
                group.anchor as i32,
                address.base[0],
                address.base[1],
                address.dynamic,
                address.mask,
                group.min,
                group.max,
                group.end,
                group.count,
                if lift >= 0 { lift } else { group.hoist },
                group.handle,
                k,
                inv,
                pre,
                operand(lo),
                operand(hi),
            ]);
        }
        for (target, index) in ops.into_iter().enumerate() {
            let [_, inv, pre, lo, hi] = placements[grouping.groups.len() + target];
            if inv >= 0 {
                output.extend([
                    index as i32,
                    -1,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    -1,
                    0,
                    0,
                    inv,
                    pre,
                    operand(lo),
                    operand(hi),
                ]);
            }
        }
        Some(output)
    }
}

/// Analyze all raw global access expressions of a shader at once. Results
/// start with the unified header block followed by 17-word member records.
/// Invalid spans, references or insufficient capacity return -1 without writes.
///
/// # Safety
/// Pin aligned disjoint i32 spans of the given lengths for this call.
/// Input is initialized and output is exclusively writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_gmem_access(
    input: *const i32,
    len: i32,
    output: *mut i32,
    capacity: i32,
) -> i32 {
    if input.is_null() || output.is_null() || len <= 0 || capacity < 1 {
        return -1;
    }
    // SAFETY: the managed caller supplies a pinned input span.
    let data = unsafe { std::slice::from_raw_parts(input, len as usize) };
    let Some(result) = Function::read(data).and_then(|f| f.run()) else {
        return -1;
    };
    if result.len() > capacity as usize {
        return -1;
    }
    // SAFETY: the private result allocation is disjoint and fits the output.
    unsafe { std::ptr::copy_nonoverlapping(result.as_ptr(), output, result.len()) };
    result.len() as i32
}

// Typed storage helpers share the raw helper record format from gmem.rs.
// An argument (-1) or cbuffer (-2) declaration creates a new operand once,
// preserving the source identity of repeated references within a target.
const CAS: i32 = 5;
const MIN_S: i32 = 6;
const MAX_S: i32 = 8;
const EXTRACT_S: i32 = 16;
const INSERT: i32 = 18;
const IF_FALSE: i32 = 25;
const IF_TRUE: i32 = 26;
const CALL: i32 = 27;
const EQ: i32 = 32;
const LOAD: i32 = 79;
const LABEL: i32 = 88;
const MAXIMUM: i32 = 89;
const MINIMUM: i32 = 92;
const RETURN: i32 = 102;
const SHR_S: i32 = 105;
const STORE: i32 = 113;
const SUB: i32 = 114;
const BUFFER: i32 = 6;
const GLOBAL: i32 = 11;
const S8: i32 = 12;
const S16: i32 = 13;
const U8: i32 = 14;
const U16: i32 = 15;
pub(crate) const MULTI: i32 = 1;
pub(crate) const SPIRV: i32 = 2;
pub(crate) const RETURNS: i32 = 4;

#[derive(Clone, Copy)]
enum Value {
    Reg(i32),
    Imm(i32),
}
use Value::{Imm, Reg};

struct Builder {
    words: Vec<i32>,
    slots: i32,
}

impl Builder {
    fn slot(&mut self) -> i32 {
        self.slots += 1;
        self.slots
    }
    fn argument(&mut self, index: i32) -> Value {
        let dst = self.slot();
        self.words.extend([-1, dst, index]);
        Reg(dst)
    }
    fn cbuf(&mut self, slot: i32, index: i32) -> Value {
        let dst = self.slot();
        self.words.extend([-2, dst, slot, index]);
        Reg(dst)
    }
    fn emit(&mut self, op: i32, kind: i32, dest: i32, src: &[Value]) {
        self.words
            .extend([op | kind << 8 | (src.len() as i32) << 16, dest]);
        for &value in src {
            match value {
                Reg(id) => self.words.push(id),
                Imm(v) => self.words.extend([0, v]),
            }
        }
    }
    fn result(&mut self, op: i32, kind: i32, src: &[Value]) -> Value {
        let id = self.slot();
        self.emit(op, kind, id, src);
        Reg(id)
    }
    fn bin(&mut self, op: i32, a: Value, b: Value) -> Value {
        self.result(op, 0, &[a, b])
    }
    fn ret(&mut self, value: Option<Value>) {
        self.emit(RETURN, 0, 0, value.as_slice());
    }
    fn bit_offset(&mut self, offset: Value) -> Value {
        let pos = self.bin(AND, offset, Imm(3));
        self.bin(SHL, pos, Imm(3))
    }
    fn target(&mut self, slot: i32, index: i32, handle: bool, alignment: i32) -> (Value, i32) {
        let mut low = self.cbuf(slot, index);
        let mut high = self.cbuf(slot, index + 1);
        let size = if handle {
            // The address uses the low 45 handle bits in 16-byte units.
            let handle_low = low;
            low = self.bin(SHL, handle_low, Imm(4));
            let a = self.bin(SHL, high, Imm(4));
            let b = self.bin(SHR, handle_low, Imm(28));
            let combined = self.bin(OR, a, b);
            high = self.bin(AND, combined, Imm(0x1ffff));
            let size = self.cbuf(slot, index + 1);
            let size = self.bin(SHR, size, Imm(13));
            self.bin(SHL, size, Imm(4))
        } else {
            self.cbuf(slot, index + 2)
        };
        let offset = self.bin(SUB, Reg(1), low);
        let borrow = self.bin(LT, Reg(1), low);
        let below_end = self.bin(LT, offset, size);
        let adjusted = self.bin(ADD, Reg(2), borrow);
        let high_matches = self.bin(EQ, adjusted, high);
        let in_range = self.bin(AND, below_end, high_matches);
        let skip = -self.slot();
        self.emit(IF_FALSE, 0, skip, &[in_range]);
        let aligned = self.bin(AND, low, Imm(alignment.wrapping_neg()));
        (self.bin(SUB, Reg(1), aligned), skip)
    }

    fn access(&mut self, req: &Storage, binding: i32, offset: Value) -> Option<Value> {
        let word = self.bin(SHR, offset, Imm(2));
        let ptr = [Imm(binding), Imm(0), word];
        let width = match req.kind {
            S8 | U8 => 8,
            S16 | U16 => 16,
            _ => 32,
        };
        if req.op == LOAD {
            let value = self.result(LOAD, BUFFER, &ptr);
            if width == 32 {
                return Some(value);
            }
            let pos = self.bit_offset(offset);
            return Some(if matches!(req.kind, S8 | S16) {
                let shifted = self.bin(SHR_S, value, pos);
                self.result(EXTRACT_S, 0, &[shifted, Imm(0), Imm(width)])
            } else {
                let shifted = self.bin(SHR, value, pos);
                self.bin(AND, shifted, Imm((1 << width) - 1))
            });
        }
        let multi = req.flags & MULTI != 0;
        let arg = |emit: &mut Self, i: i32| {
            if multi {
                emit.argument(i + 2)
            } else {
                Reg(i + 2)
            }
        };
        let value = arg(self, 0);
        let [binding, zero, word] = ptr;
        if req.op == CAS {
            let replacement = arg(self, 1);
            return Some(self.result(CAS, BUFFER, &[binding, zero, word, value, replacement]));
        }
        if req.op == STORE && width == 32 {
            self.emit(STORE, BUFFER, 0, &[binding, zero, word, value]);
            return None;
        }
        if req.op != STORE && (req.flags & SPIRV != 0 || !matches!(req.op, MIN_S | MAX_S)) {
            return Some(self.result(req.op, BUFFER, &[binding, zero, word, value]));
        }
        // Subword writes and signed min/max without native signed storage
        // support use a compare-and-swap loop over the containing word.
        let pos = (req.op == STORE).then(|| self.bit_offset(offset));
        let retry = -self.slot();
        self.emit(LABEL, 0, retry, &[]);
        let old = self.result(LOAD, BUFFER, &ptr);
        let new = if let Some(pos) = pos {
            self.result(INSERT, 0, &[old, value, pos, Imm(width)])
        } else {
            self.bin(if req.op == MIN_S { MINIMUM } else { MAXIMUM }, old, value)
        };
        let previous = self.result(CAS, BUFFER, &[binding, zero, word, old, new]);
        let failed = self.bin(NE, previous, old);
        self.emit(IF_TRUE, 0, retry, &[failed]);
        (req.op != STORE).then_some(old)
    }
}
struct Storage {
    op: i32,
    kind: i32,
    flags: i32,
}

fn storage_plan(input: &[i32]) -> Option<Vec<i32>> {
    let &[op, kind, flags, fallback, ref rest @ ..] = input else {
        return None;
    };
    let (bindings, tail) = rest.as_chunks::<5>();
    if !tail.is_empty() {
        return None;
    }
    typed_storage(
        op,
        kind,
        flags,
        (fallback >= 0).then_some(fallback),
        bindings,
    )
}

// Rust helper IDs can be negative. Keep absence separate from the ID.
pub(crate) fn typed_storage(
    op: i32,
    kind: i32,
    flags: i32,
    fallback: Option<i32>,
    bindings: &[[i32; 5]],
) -> Option<Vec<i32>> {
    let multi = flags & MULTI != 0;
    if bindings.is_empty()
        || flags & !7 != 0
        || (!multi && (bindings.len() != 1 || fallback.is_some()))
        || !(GLOBAL..=U16).contains(&kind)
        || !(matches!(op, LOAD | STORE) || (3..=12).contains(&op) && kind == GLOBAL)
    {
        return None;
    }
    let argc = i32::from(multi)
        + match op {
            LOAD => 1,
            CAS => 3,
            _ => 2,
        };
    let req = Storage { op, kind, flags };
    let mut emitter = Builder {
        words: Vec::with_capacity(32 + bindings.len() * if multi { 160 } else { 64 }),
        slots: argc,
    };
    emitter.words.extend([argc, 0]);
    for &[slot, index, handle, binding, alignment] in bindings {
        let (offset, skip) = if multi {
            if !(0..32).contains(&slot)
                || !(0..=65535).contains(&index)
                || !(0..=1).contains(&handle)
            {
                return None;
            }
            emitter.target(slot, index, handle != 0, alignment)
        } else {
            (Reg(1), 0)
        };
        let value = emitter.access(&req, binding, offset);
        emitter.ret(value);
        if multi {
            emitter.emit(LABEL, 0, skip, &[]);
        }
    }
    if multi {
        let returns = flags & RETURNS != 0;
        let miss = if let Some(fallback) = fallback {
            let mut args = [Imm(fallback); 5];
            for i in 0..argc {
                args[i as usize + 1] = emitter.argument(i);
            }
            let args = &args[..=argc as usize];
            if returns {
                Some(emitter.result(CALL, 0, args))
            } else {
                emitter.emit(CALL, 0, 0, args);
                None
            }
        } else {
            returns.then_some(Imm(0))
        };
        emitter.ret(miss);
    }
    emitter.words[1] = emitter.slots;
    Some(emitter.words)
}

/// Emit a complete cached typed helper, including every descriptor range,
/// typed memory operation and optional raw fallback. Returns the word count
/// on success or -1 with output unchanged.
///
/// # Safety
/// Pin disjoint, aligned i32 spans of the given sizes for this call,
/// with initialized input and exclusively writable output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_gmem_storage(
    input: *const i32,
    len: i32,
    output: *mut i32,
    capacity: i32,
) -> i32 {
    if input.is_null() || output.is_null() || len < 9 || capacity < 2 {
        return -1;
    }
    // SAFETY: the buffer is pinned by the managed bridge.
    let input = unsafe { std::slice::from_raw_parts(input, len as usize) };
    let Some(plan) = storage_plan(input) else {
        return -1;
    };
    if plan.len() > capacity as usize {
        return -1;
    }
    // SAFETY: the private plan is disjoint and fits this output span.
    unsafe { std::ptr::copy_nonoverlapping(plan.as_ptr(), output, plan.len()) };
    plan.len() as i32
}

// Raw pointer discovery runs during lowering, when some earlier global loads
// have already been replaced by storage-buffer loads. Each request snapshots
// the two current address roots and their shared definitions.
#[derive(Clone, Copy)]
enum SiteNode<'a> {
    Null,
    Constant(i32),
    Read {
        binding: i32,
        slot: i32,
        index: i32,
        word: i32,
    },
    Op(i32, &'a [i32]),
}
#[derive(Clone, Copy, PartialEq)]
struct Source {
    binding: i32,
    word: i32,
    slot: i32,
    index: i32,
}

const PHI: i32 = -1;
const LITERAL: i32 = -2;

fn constant_word(nodes: &[SiteNode<'_>], id: i32, depth: usize) -> Option<i64> {
    let (op, args) = match nodes[id as usize] {
        SiteNode::Null => return Some(0),
        SiteNode::Constant(n) => return Some(i64::from(n)),
        SiteNode::Op(op, args) if depth <= 16 => (op, args),
        _ => return None,
    };
    let a = constant_word(nodes, *args.first()?, depth + 1)?;
    if op == COPY {
        return Some(a);
    }
    let b = constant_word(nodes, *args.get(1)?, depth + 1)?;
    Some(match op {
        ADD => a.wrapping_add(b),
        SUB => a.wrapping_sub(b),
        MUL => a.wrapping_mul(b),
        SHL => a.wrapping_shl(b as u32),
        SHR => i64::from((a as u32).wrapping_shr(b as u32)),
        AND => a & b,
        OR => a | b,
        _ => return None,
    })
}

fn collect_words(
    nodes: &[SiteNode<'_>],
    id: i32,
    depth: usize,
    seen: &mut [bool],
    result: &mut Vec<Source>,
) {
    if depth > 16 || std::mem::replace(&mut seen[id as usize], true) {
        return;
    }
    let mut follow = |child| collect_words(nodes, child, depth + 1, seen, result);
    match nodes[id as usize] {
        SiteNode::Read {
            binding,
            slot,
            index,
            word,
        } => {
            if let Some(word) = constant_word(nodes, word, 0).and_then(|n| i32::try_from(n).ok())
                && word >= 0
            {
                let source = Source {
                    binding,
                    word,
                    slot,
                    index,
                };
                if !result.contains(&source) {
                    result.push(source);
                }
            }
        }
        SiteNode::Op(PHI | COPY | ADD | OR, args) => {
            for &arg in args {
                follow(arg);
            }
        }
        SiteNode::Op(SUB, [a, ..]) => follow(*a),
        SiteNode::Op(AND, [a, b, ..]) => {
            if matches!(nodes[*b as usize], SiteNode::Constant(_)) {
                follow(*a);
            } else if matches!(nodes[*a as usize], SiteNode::Constant(_)) {
                follow(*b);
            }
        }
        _ => {}
    }
}

// Prefer a low/high pair of adjacent words in one binding. A lone low
// candidate is usable only when the high side selects no pair.
pub(crate) fn visit_pointer_sites(
    mut input: &[i32],
    mut record: impl FnMut(usize, [i32; 3]),
) -> Option<()> {
    let mut graph = 0;
    let mut nodes = Vec::new();
    let mut seen = Vec::new();
    let (mut low, mut high) = (Vec::new(), Vec::new());
    while !input.is_empty() {
        // Ambiguous graphs have no site, but still occupy an input position.
        let index = graph;
        graph += 1;
        let count = pop(&mut input)?;
        let [lo, hi] = *take(&mut input, 2)?.first_chunk()?;
        let valid = |v: i32| (v as usize) <= count;
        if !valid(lo) || !valid(hi) || count > input.len() / 2 {
            return None;
        }
        nodes.clear();
        nodes.push(SiteNode::Null);
        for _ in 0..count {
            let code = *input.first()?;
            input = &input[1..];
            nodes.push(match code {
                LITERAL => SiteNode::Constant(take(&mut input, 1)?[0]),
                LOAD => {
                    let [binding, slot, index, word] = *take(&mut input, 4)?.first_chunk()?;
                    if !valid(word) {
                        return None;
                    }
                    SiteNode::Read {
                        binding,
                        slot,
                        index,
                        word,
                    }
                }
                _ => {
                    let len = pop(&mut input)?;
                    let args = take(&mut input, len)?;
                    if !args.iter().copied().all(valid) {
                        return None;
                    }
                    SiteNode::Op(code, args)
                }
            });
        }
        seen.resize(nodes.len(), false);
        for (root, words) in [(lo, &mut low), (hi, &mut high)] {
            seen.fill(false);
            words.clear();
            collect_words(&nodes, root, 0, &mut seen, words);
        }
        let mut pairs = low.iter().filter(|a| {
            high.iter()
                .any(|b| a.binding == b.binding && a.word.wrapping_add(1) == b.word)
        });
        let pick = match pairs.next() {
            Some(a) if pairs.next().is_none() => a,
            None if low.len() == 1 => &low[0],
            _ => continue,
        };
        if pick.slot >= 0 && pick.word <= 0xfff8 / 4 {
            record(index, [pick.slot, pick.index, pick.word * 4]);
        }
    }
    Some(())
}

fn pointer_sites(input: &[i32]) -> Option<Vec<i32>> {
    let mut out = Vec::new();
    visit_pointer_sites(input, |_, site| out.extend(site))?;
    Some(out)
}

/// Discover pointer-source descriptors for a batch of lowered address graphs.
/// Invalid spans, missing references and insufficient capacity fail without writes.
///
/// # Safety
/// Pin disjoint aligned i32 spans with initialized input and exclusively
/// writable output at the given lengths for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_gmem_sites(
    input: *const i32,
    len: i32,
    output: *mut i32,
    capacity: i32,
) -> i32 {
    if input.is_null() || output.is_null() || len < 3 || capacity < 0 {
        return -1;
    }
    // SAFETY: the batch comes from a pinned managed span.
    let input = unsafe { std::slice::from_raw_parts(input, len as usize) };
    let Some(result) = pointer_sites(input) else {
        return -1;
    };
    if result.len() > capacity as usize {
        return -1;
    }
    // SAFETY: the private result fits the disjoint destination span.
    unsafe { std::ptr::copy_nonoverlapping(result.as_ptr(), output, result.len()) };
    result.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    type Plan = unsafe extern "C" fn(*const i32, i32, *mut i32, i32) -> i32;

    fn run(plan: Plan, request: &[i32], output: &mut [i32]) -> i32 {
        // SAFETY: The disjoint slices supply the exact pinned extents.
        unsafe {
            plan(
                request.as_ptr(),
                request.len() as i32,
                output.as_mut_ptr(),
                output.len() as i32,
            )
        }
    }

    fn push(hash: &mut u64, values: &[i32]) {
        for &n in values {
            *hash = (*hash ^ u64::from(n as u32)).wrapping_mul(1_099_511_628_211);
        }
    }

    fn window(test: i32) -> Vec<i32> {
        let n = 5 + test % 23;
        let sibling = test % 2 == 0;
        let mut input = vec![n, 0, 0];
        for i in 2..n {
            input.push(if sibling { 1 } else { i - 1 });
        }
        input.push(0);
        for i in 1..n {
            if sibling && i > 2 {
                input.extend([2, i - 1, 1]);
            } else {
                input.extend([1, i - 1]);
            }
        }
        let mut nodes = vec![
            [0, 0, 0, 0, 0, 0, -1],
            [LOCAL, 0, MUL, 0, 0, 0, 0],
            [LOCAL, 0, MUL, 0, 0, 0, 1],
            [CONSTANT, 28, 0, 0, 0, 0, -1],
            [CONSTANT, 0x1ffff, 0, 0, 0, 0, -1],
            [CONSTANT, 4, 0, 0, 0, 0, -1],
        ];
        let mut accesses = Vec::new();
        let mut insert = |node: Node| {
            nodes.push(node);
            (nodes.len() - 1) as i32
        };
        for i in 2..n {
            let mut k = (test * 37 + i * 119) % 4097;
            if i % 5 == 0 {
                k = 0;
            }
            if i % 7 == 0 {
                k = 4096;
            }
            let (lo, hi) = if test % 3 == 0 {
                let shifted = insert([LOCAL, 0, SHR, 1, 3, 0, i]);
                let hi = insert([LOCAL, 0, AND, shifted, 4, 0, i]);
                (insert([LOCAL, 0, SHL, 1, 5, 0, i]), hi)
            } else {
                (1, 2)
            };
            let offset = insert([CONSTANT, k, 0, 0, 0, 0, -1]);
            let low = insert([LOCAL, 0, ADD, lo, offset, 0, i]);
            let carry = insert([LOCAL, 0, LT, low, lo, 0, i]);
            let high = insert([LOCAL, 0, ADD, hi, carry, 0, i]);
            let bytes = 4 << ((test + i) % 3);
            let flags = PURE | RAW | LOAD_ACCESS | if bytes > 4 { VECTOR } else { 0 };
            accesses.extend([i, flags, low, high, bytes, i, 0]);
        }
        input.extend([1, 1, nodes.len() as i32]);
        input.extend(nodes.into_iter().flatten());
        input.extend(accesses);
        input
    }

    // Pinned BuildRawCoalesceGroups on the full expression DAGs, including
    // carry reconstruction, bindless high words and distinct vector widths.
    #[test]
    fn compare_512_raw_access_graphs() {
        let mut hash = 0;
        for test in 0..512 {
            let input = window(test);
            let mut out = [-99; 2 + 25 * HEADER + 1];
            let used = run(feo_ryu_gmem_access, &input, &mut out[1..2 + 25 * HEADER]);
            assert!(used > 0);
            assert_eq!(out[0], -99);
            assert_eq!(out[1 + used as usize], -99);
            let (rows, tail) = out[2..1 + used as usize].as_chunks::<HEADER>();
            assert!(tail.is_empty());
            push(&mut hash, &[rows.len() as i32]);
            for row in rows {
                push(
                    &mut hash,
                    &[
                        row[0], row[1], row[10], row[11], row[6], row[7], row[8], row[9],
                    ],
                );
            }
        }
        assert_eq!(hash, 18_013_904_116_253_930_250);
    }

    // Fingerprint the same operation stream as EmitterContext.GetOperations,
    // assigning label and local identities in first-reference order.
    fn record(words: &[i32], hash: &mut u64) {
        let mut ids = vec![[0; 3]; words[1] as usize + 1];
        for i in 1..=words[0] {
            ids[i as usize][0] = -i;
        }
        let mut next = 1;
        let mut data = words[2..].iter().copied();
        while let Some(code) = data.next() {
            let dest = data.next().unwrap();
            let id = &mut ids[dest.unsigned_abs() as usize];
            match code {
                -1 => {
                    id[0] = !data.next().unwrap();
                    continue;
                }
                -2 => {
                    *id = [-10_000, data.next().unwrap(), data.next().unwrap()];
                    continue;
                }
                _ => {}
            }
            let sources = (code >> 16) & 255;
            push(
                hash,
                &[code & 255, (code >> 8) & 255, i32::from(dest != 0), sources],
            );
            if dest != 0 {
                if id[0] == 0 {
                    id[0] = next + if dest < 0 { 10_000 } else { 0 };
                    next += 1;
                }
                push(hash, &id[..1]);
            }
            for _ in 0..sources {
                let src = data.next().unwrap();
                if src == 0 {
                    push(hash, &[0, data.next().unwrap()]);
                } else {
                    let src = &ids[src as usize];
                    assert_ne!(src[0], 0);
                    push(hash, if src[0] == -10_000 { src } else { &src[..1] });
                }
            }
        }
    }

    #[test]
    fn compare_900_typed_helpers() {
        let mut hashes = [0; 4];
        for test in 0..1200 {
            let mode = (test / 60) % 4;
            if mode == 2 {
                continue;
            } // mixed-path helpers are checked separately
            let t = test % 20;
            let op = if t >= 10 {
                t - 7
            } else if t % 2 == 0 {
                LOAD
            } else {
                STORE
            };
            let kind = if t < 10 { GLOBAL + t / 2 } else { GLOBAL };
            let mut flags = if mode == 0 { 0 } else { MULTI };
            if (test / 20) % 3 == 1 {
                flags |= SPIRV;
            }
            if op != STORE {
                flags |= RETURNS;
            }
            let mut input = vec![op, kind, flags, -1];
            let n = if mode == 1 { 1 + test % 9 } else { 1 };
            for i in 0..n {
                let (slot, index, handle) = match mode {
                    0 => (0, test % 128, 0),
                    1 => (24 * (i % 2), 4 * i + 4, 0),
                    _ => (24, 8, 1),
                };
                input.extend([slot, index, handle, test + i + 3, 1 << (test % 9)]);
            }
            let mut output = [-99; 32 + 192 * 9];
            let used = run(
                feo_ryu_gmem_storage,
                &input,
                &mut output[..32 + 192 * n as usize],
            );
            assert!(used > 0);
            record(&output[..used as usize], &mut hashes[mode as usize]);
        }
        assert_eq!(
            hashes,
            [
                3_008_854_027_577_289_206,
                9_987_829_835_191_490_235,
                0,
                5_677_294_737_419_004_899
            ]
        );
    }

    #[test]
    fn typed_helpers_preserve_raw_fallback_arity_at_full_capacity() {
        for (op, kind, argc) in [
            (CAS, GLOBAL, 4),
            (MIN_S, GLOBAL, 3),
            (STORE, U16, 3),
            (LOAD, S8, 2),
        ] {
            let returns = op != STORE;
            let mut input = vec![op, kind, MULTI | if returns { RETURNS } else { 0 }, 91];
            for index in 0..32 {
                input.extend([24, 4 * index, 1, index + 6, 256]);
            }
            let mut words = [0; 32 + 192 * 32];
            let n = run(feo_ryu_gmem_storage, &input, &mut words);
            assert!(n > 0);
            let words = &words[..n as usize];
            assert_eq!(words[0], argc);
            let call = CALL | ((argc + 1) << 16);
            let start = words.iter().rposition(|&v| v == call).unwrap();
            let slot = if returns { words[1] } else { 0 };
            assert_eq!(&words[start + 1..start + 4], &[slot, 0, 91]);
            let tail = &words[start + 4 + argc as usize..];
            if returns {
                assert_eq!(tail, &[RETURN | 1 << 16, 0, slot]);
            } else {
                assert_eq!(tail, &[RETURN, 0]);
            }
        }
    }

    #[test]
    fn pointer_batches_select_only_unambiguous_storage_words() {
        let mut input = Vec::new();
        let mut expected = Vec::new();
        for test in 0..512 {
            let word = test * 33;
            let (lo, hi) = match test % 4 {
                0 => (1, 0), // one low candidate
                1 => (5, 2), // pair at the first binding
                2 => (5, 4), // pair at the second binding
                _ => (5, 6), // both pairs
            };
            input.extend([11, lo, hi]);
            input.extend([LOAD, 11, 0, 3, 7, LOAD, 11, 0, 3, 8]);
            input.extend([LOAD, 12, 24, 5, 9, LOAD, 12, 24, 5, 10]);
            input.extend([PHI, 3, 1, 3, 5, OR, 2, 2, 4]);
            input.extend([
                SHR,
                2,
                11,
                10,
                LITERAL,
                word + 1,
                LITERAL,
                0,
                LITERAL,
                1,
                LITERAL,
                word * 2,
            ]);
            if test % 4 == 2 {
                expected.extend([24, 5, 0]);
            } else if test % 4 < 2 && word <= 0xfff8 / 4 {
                expected.extend([0, 3, word * 4]);
            }
        }
        let mut output = vec![-1; expected.len()];
        let n = run(feo_ryu_gmem_sites, &input, &mut output);
        assert_eq!(n as usize, expected.len());
        assert_eq!(output, expected);
        // A bad trailing record must not commit even the first valid site.
        output.fill(-1);
        input.extend([1, 1, 0, COPY, 1, 2]);
        assert_eq!(run(feo_ryu_gmem_sites, &input, &mut output), -1);
        assert!(output.iter().all(|&v| v == -1));
    }

    #[test]
    fn malformed_requests_and_short_buffers_leave_output_unchanged() {
        let mut out = [31; 128];
        let mut invalid = window(57);
        *invalid.iter_mut().rev().nth(3).unwrap() = i32::MAX;
        assert_eq!(run(feo_ryu_gmem_access, &invalid, &mut out), -1);
        assert_eq!(run(feo_ryu_gmem_access, &window(57), &mut out[..1]), -1);
        let mut request = [LOAD, GLOBAL, MULTI | RETURNS, 3, 24, 4, 0, 1, 16];
        assert_eq!(run(feo_ryu_gmem_storage, &request, &mut out[..3]), -1);
        request[4] = 32;
        assert_eq!(run(feo_ryu_gmem_storage, &request, &mut out), -1);
        assert_eq!(out, [31; 128]);
    }
}
