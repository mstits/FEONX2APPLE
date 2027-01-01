// SPDX-License-Identifier: MIT
//! Lower hull-stage circular-buffer stores. Port of Ryujinx.Graphics.Shader
//! Translation/Optimizations/DirectCbeWrites.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 nxnative contributors.
//! The managed IR is snapshotted once before and once after address folding.
//! Virtual stride 0x2000 leaves 15 low address bits for rows and lane selection.

use std::{collections::HashMap, slice};

const PHI: i32 = -1;
const ADD: i32 = 2;
const AND: i32 = 20;
const SELECT: i32 = 42;
const COPY: i32 = 53;
const LOAD: i32 = 79;
const MUL: i32 = 95;
const SHL: i32 = 104;
const STORE: i32 = 113;
const LANE: i32 = 29;
const LOW: i32 = 46;
const HIGH: i32 = 47;
const OUTPUT: i32 = 48;
const DEPTH: u8 = 64;

const KEEP: Action = Action(0, 0);
const CLEAR: Action = Action(1, 0);
const FORWARD: Action = Action(2, 0);
const DROP_COPY: Action = Action(3, 0);
const BAD_ADDRESS: Action = Action(4, 0);
const OUT_OF_RANGE: i32 = 5;
const LIFT: i32 = 6;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Row {
    pub(crate) op: i32,
    pub(crate) storage: i32,
    pub(crate) start: i32,
    pub(crate) count: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Edge {
    // -1 is a literal, -2 any other operand without an SSA definition.
    pub(crate) node: i32,
    pub(crate) value: i32,
}

impl Edge {
    fn literal(self) -> Option<i32> {
        (self.node == -1).then_some(self.value)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Action(pub(crate) i32, pub(crate) i32);

#[derive(Clone, Copy, Default)]
struct Address {
    offset: u32,
    base: bool,
    lane: bool,
}

impl Address {
    fn word(self) -> i32 {
        (self.offset >> 15) as i32
    }

    fn add(self, rhs: Self) -> Option<Self> {
        if (self.base && rhs.base) || (self.lane && rhs.lane) {
            return None;
        }
        Some(Self {
            offset: self.offset.wrapping_add(rhs.offset),
            base: self.base || rhs.base,
            lane: self.lane || rhs.lane,
        })
    }
}

struct Graph<'a> {
    rows: &'a [Row],
    edges: &'a [Edge],
}

// Memoize by remaining depth as well as definition. This preserves the
// upstream 64-edge boundary for shared subexpressions reached at different
// depths, and avoids exponential searches on diamonds and cyclic phis.
#[derive(Default)]
struct Cache {
    path: HashMap<(i32, i32, u8), bool>,
    address: HashMap<(i32, u8), Option<Address>>,
}

impl Graph<'_> {
    fn inputs(&self, r: Row) -> &[Edge] {
        &self.edges[r.start as usize..r.start as usize + r.count as usize]
    }

    fn marker(&self, row: Row) -> Option<i32> {
        if row.op == LOAD && row.storage == 1 {
            self.inputs(row).first()?.literal()
        } else {
            None
        }
    }

    fn reaches(&self, source: Edge, target: i32, left: u8, cache: &mut Cache) -> bool {
        let Some(&r) = self.rows.get(source.node as usize) else {
            return false;
        };
        if self.marker(r) == Some(target) {
            return true;
        }
        if left == 0
            || !(matches!(r.op, COPY | PHI) || target == HIGH && matches!(r.op, ADD | SELECT))
        {
            return false;
        }
        let key = (source.node, target, left);
        if let Some(&result) = cache.path.get(&key) {
            return result;
        }
        let result = self
            .inputs(r)
            .iter()
            .any(|&v| self.reaches(v, target, left - 1, cache));
        cache.path.insert(key, result);
        result
    }

    fn lane_times_four(&self, r: Row) -> bool {
        let &[src, amount] = self.inputs(r) else {
            return false;
        };
        if !matches!((r.op, amount.literal()), (SHL, Some(2)) | (MUL, Some(4))) {
            return false;
        }
        let Some(&lane) = self.rows.get(src.node as usize) else {
            return false;
        };
        if lane.op == AND
            && let &[x, mask] = self.inputs(lane)
            && mask.literal() == Some(31)
            && let Some(&masked) = self.rows.get(x.node as usize)
        {
            return self.marker(masked) == Some(LANE);
        }
        self.marker(lane) == Some(LANE)
    }

    fn resolve(&self, source: Edge, left: u8, cache: &mut Cache) -> Option<Address> {
        if let Some(v) = source.literal() {
            return Some(Address {
                offset: v as u32,
                ..Address::default()
            });
        }
        let &r = self.rows.get(source.node as usize)?;
        let key = (source.node, left);
        if let Some(&known) = cache.address.get(&key) {
            return known;
        }
        let result = self.resolve_node(r, left, cache);
        cache.address.insert(key, result);
        result
    }

    fn resolve_node(&self, r: Row, left: u8, cache: &mut Cache) -> Option<Address> {
        if self.marker(r) == Some(LOW) {
            return Some(Address {
                base: true,
                ..Address::default()
            });
        }
        if self.lane_times_four(r) {
            return Some(Address {
                lane: true,
                ..Address::default()
            });
        }
        let next = left.checked_sub(1)?;
        let (first, tail) = self.inputs(r).split_first()?;
        match r.op {
            COPY => self.resolve(*first, next, cache),
            ADD => {
                self.resolve(*first, next, cache)?
                    .add(self.resolve(*tail.first()?, next, cache)?)
            }
            PHI => {
                // A predicated row adjustment can change low bits. Retain
                // the first offset only when all paths select the same word.
                let a = self.resolve(*first, next, cache)?;
                for &src in tail {
                    let b = self.resolve(src, next, cache)?;
                    if (a.word(), a.base, a.lane) != (b.word(), b.base, b.lane) {
                        return None;
                    }
                }
                Some(a)
            }
            _ => None,
        }
    }

    fn plan(&self, row: Row, header: bool, limit: i32, cache: &mut Cache) -> Action {
        let args = self.inputs(row);
        let marker = self.marker(row);
        if header {
            return match (marker, args) {
                (Some(OUTPUT), [_, word]) => match word.literal() {
                    Some(0x7e) => Action(1, limit.max(1)),
                    Some(0x7f) => Action(1, 0x2000),
                    _ => KEEP,
                },
                _ => KEEP,
            };
        }
        match marker {
            Some(OUTPUT) if args.len() == 2 => return FORWARD,
            Some(LOW | HIGH | OUTPUT) => return CLEAR,
            _ => {}
        }
        // Scalar global stores, including signed and unsigned 8/16-bit variants.
        let &[lo, hi, value] = args else { return KEEP };
        if row.op != STORE
            || !(11..=15).contains(&row.storage)
            || !self.reaches(hi, HIGH, DEPTH, cache)
        {
            return KEEP;
        }
        if self.reaches(value, OUTPUT, DEPTH, cache) {
            return DROP_COPY;
        }
        let Some(address) = self.resolve(lo, DEPTH, cache).filter(|a| a.base && a.lane) else {
            return BAD_ADDRESS;
        };
        let k = address.word();
        Action(if k >= limit { OUT_OF_RANGE } else { LIFT }, k)
    }
}

pub(crate) fn actions(header: bool, limit: i32, rows: &[Row], edges: &[Edge]) -> Vec<Action> {
    let graph = Graph { rows, edges };
    let mut cache = Cache::default();
    rows.iter()
        .map(|&row| graph.plan(row, header, limit, &mut cache))
        .collect()
}

/// # Safety
/// The managed caller pins separate, aligned arrays for this call. All rows
/// and edges must be initialized and outputs writable for the stated counts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_direct_cbe(
    header: i32,
    limit: i32,
    rows: *const Row,
    nr: i32,
    edges: *const Edge,
    ne: i32,
    actions: *mut Action,
    roots: i32,
) -> i32 {
    if !(0..=1).contains(&header)
        || nr < 0
        || ne < 0
        || !(0..=nr).contains(&roots)
        || (header == 0 && limit < 0)
        || (nr > 0 && (rows.is_null() || !rows.is_aligned()))
        || (ne > 0 && (edges.is_null() || !edges.is_aligned()))
        || (roots > 0 && (actions.is_null() || !actions.is_aligned()))
    {
        return -1;
    }
    if roots == 0 {
        return 0;
    }
    // SAFETY: the live managed spans have the sizes specified by the caller.
    let rows = unsafe { slice::from_raw_parts(rows, nr as usize) };
    let edges = if ne == 0 {
        &[][..]
    } else {
        unsafe { slice::from_raw_parts(edges, ne as usize) }
    };
    if rows
        .iter()
        .any(|r| r.start < 0 || r.count < 0 || r.start > ne - r.count)
        || edges.iter().any(|e| e.node < -2 || e.node >= nr)
    {
        return -1;
    }
    let graph = Graph { rows, edges };
    let mut cache = Cache::default();
    for (i, &row) in rows[..roots as usize].iter().enumerate() {
        let act = graph.plan(row, header != 0, limit, &mut cache);
        // SAFETY: i is less than roots and output does not alias graph data.
        unsafe { actions.add(i).write(act) };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fixture {
        rows: Vec<Row>,
        edges: Vec<Edge>,
    }

    fn literal(value: i32) -> Edge {
        Edge { node: -1, value }
    }
    impl Fixture {
        fn row(&mut self, op: i32, storage: i32, args: &[Edge]) -> Edge {
            let node = self.rows.len() as i32;
            self.rows.push(Row {
                op,
                storage,
                start: self.edges.len() as i32,
                count: args.len() as i32,
            });
            self.edges.extend_from_slice(args);
            Edge { node, value: 0 }
        }
        fn run(&self, header: bool, limit: i32) -> Vec<Action> {
            let nr = self.rows.len() as i32;
            let mut out = vec![Action(-1, -1); nr as usize];
            let status = unsafe {
                feo_ryu_direct_cbe(
                    i32::from(header),
                    limit,
                    self.rows.as_ptr(),
                    nr,
                    self.edges.as_ptr(),
                    self.edges.len() as i32,
                    out.as_mut_ptr(),
                    nr,
                )
            };
            assert_eq!(status, 0);
            out
        }
    }

    #[test]
    fn hull_stores_and_marker_lifetime() {
        assert_eq!(size_of::<Row>(), 16);
        assert_eq!(size_of::<Edge>(), 8);
        assert_eq!(size_of::<Action>(), 8);
        for case in 0..1024 {
            let mut f = Fixture::default();
            let lo = f.row(LOAD, 1, &[literal(LOW)]);
            let hi = f.row(LOAD, 1, &[literal(HIGH)]);
            let count = f.row(LOAD, 1, &[literal(OUTPUT), literal(0x7e)]);
            f.row(LOAD, 1, &[literal(OUTPUT), literal(0x7f)]);
            let header = f.run(true, case - 8);
            assert_eq!(
                header,
                [KEEP, KEEP, Action(1, (case - 8).max(1)), Action(1, 8192)]
            );
            let mut lane = f.row(LOAD, 1, &[literal(LANE)]);
            if case & 1 != 0 {
                lane = f.row(AND, 0, &[lane, literal(31)]);
            }
            let (op, shift) = if case & 2 != 0 { (SHL, 2) } else { (MUL, 4) };
            lane = f.row(op, 0, &[lane, literal(shift)]);
            let high = f.row(SELECT, 0, &[literal(1), hi, literal(0)]);
            let word = (case * 71) % 137;
            let bias = word * 32768 + (case % 65) * 128;
            let base = f.row(ADD, 0, &[lo, lane]);
            let address = f.row(ADD, 0, &[literal(bias), base]);
            let adjusted = f.row(ADD, 0, &[address, literal(128)]);
            let matching = f.row(PHI, 0, &[address, adjusted]);
            let other = f.row(ADD, 0, &[address, literal(32768)]);
            let different = f.row(PHI, 0, &[address, other]);
            let copy = f.row(COPY, 0, &[count]);
            let duplicate = f.row(ADD, 0, &[address, lane]);
            let store = 11 + case % 5;
            f.row(STORE, store, &[matching, high, literal(case)]);
            f.row(STORE, store, &[matching, high, copy]);
            f.row(STORE, store, &[different, high, literal(2)]);
            f.row(STORE, store, &[duplicate, high, literal(2)]);
            f.row(STORE, 16, &[matching, high, literal(2)]);
            let planned = f.run(false, 96);
            assert_eq!(&planned[..4], &[CLEAR, CLEAR, FORWARD, FORWARD]);
            assert_eq!(
                &planned[planned.len() - 5..],
                &[
                    Action(if word >= 96 { OUT_OF_RANGE } else { LIFT }, word),
                    DROP_COPY,
                    BAD_ADDRESS,
                    BAD_ADDRESS,
                    KEEP
                ]
            );
        }
    }

    #[test]
    fn shared_paths_cycles_and_depth_limit() {
        let mut f = Fixture::default();
        let hi = f.row(LOAD, 1, &[literal(HIGH)]);
        let mut shared = hi;
        for _ in 0..64 {
            shared = f.row(COPY, 0, &[shared]);
        }
        let too_deep = f.row(COPY, 0, &[shared]);
        let cycle = Edge {
            node: f.rows.len() as i32,
            value: 0,
        };
        f.row(PHI, 0, &[cycle, cycle]);
        for high in [too_deep, shared, cycle] {
            f.row(STORE, 11, &[literal(-1), high, literal(1)]);
        }
        let out = f.run(false, 1);
        assert_eq!(&out[out.len() - 3..], &[KEEP, BAD_ADDRESS, KEEP]);
    }

    #[test]
    fn invalid_graph_rejected_before_writes() {
        let mut f = Fixture::default();
        f.row(LOAD, 1, &[literal(LOW)]);
        f.row(COPY, 0, &[Edge { node: 2, value: 0 }]);
        let mut out = KEEP;
        let status = unsafe {
            feo_ryu_direct_cbe(0, 1, f.rows.as_ptr(), 2, f.edges.as_ptr(), 2, &mut out, 1)
        };
        assert_eq!((status, out), (-1, KEEP));
    }
}
