// SPDX-License-Identifier: MIT
//! Quad-lane proof and SAM/RAM elimination from Ryujinx.Graphics.Shader
//! Translation/Optimizations/SampleMask.cs.
//! Copyright (c) Ryujinx Team and Contributors and 2026 nxnative contributors.
use std::{collections::HashMap, slice};

const COMMENT: i32 = 31;
const SHUFFLE: i32 = 107;
const SWIZZLE: i32 = 115;
const TEXTURE: i32 = 116;
const SAM: i32 = 131;
const RAM: i32 = 132;
const UNIFORM: i32 = -1;
const CUBE_SHADOW: i32 = 5 | (1 << 10);
const REMOVE: i32 = 1;
const WARN: i32 = 2;
const LOD_ZERO: i32 = 3;
const COPY: i32 = 4;
const SHORT: i32 = 5;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Row {
    pub(crate) block: i32,
    pub(crate) op: i32,
    pub(crate) sampler: i32,
    pub(crate) flags: i32,
    pub(crate) dest: i32,
    pub(crate) destinations: i32,
    pub(crate) predicate_uses: i32,
    pub(crate) start: i32,
    pub(crate) end: i32,
    pub(crate) edit: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Edge {
    pub(crate) id: i32,
    pub(crate) kind: i32,
    pub(crate) value: i32,
    pub(crate) producer: i32,
}

impl Edge {
    fn literal(self) -> Option<i32> {
        (self.kind == 1).then_some(self.value)
    }
}

impl Row {
    fn args(self, edges: &[Edge]) -> &[Edge] {
        &edges[self.start as usize..self.end as usize]
    }

    fn quad(self, edges: &[Edge]) -> Option<i32> {
        if self.op != SHUFFLE || self.edit == COPY {
            return None;
        }
        let &[_, lane, mask] = self.args(edges) else {
            return None;
        };
        (mask.literal() == Some(0x1c03)).then_some(())?;
        lane.literal().filter(|v| (0..4).contains(v))
    }

    fn pointwise(self) -> bool {
        // Integer bitwise, selection and swizzled add, or a whitelisted
        // FP32 operation. The precision bits must agree exactly.
        matches!(self.op, 20 | 23 | 32 | 42 | 104 | SWIZZLE)
            || matches!(self.op ^ (1 << 16), 1 | 2 | 58 | 68 | 89 | 92 | 95 | 98)
    }
}

fn common(a: i32, b: i32) -> Option<i32> {
    if a == UNIFORM {
        Some(b)
    } else if b == UNIFORM || a == b {
        Some(a)
    } else {
        None
    }
}

#[derive(Debug)]
struct Short;

// Each region starts with a fresh lane cache. Preserve the original traversal
// order and depth cutoff even if a common value was computed on another path.
struct Proof<'a> {
    rows: &'a [Row],
    edges: &'a [Edge],
    known: HashMap<i32, Option<i32>>,
}

impl Proof<'_> {
    fn merge(&mut self, args: &[Edge], depth: u8) -> Result<Option<i32>, Short> {
        let mut lane = UNIFORM;
        for &v in args {
            let Some(next) = self.source(v, depth)?.and_then(|b| common(lane, b)) else {
                return Ok(None);
            };
            lane = next;
        }
        Ok(Some(lane))
    }

    fn source(&mut self, v: Edge, depth: u8) -> Result<Option<i32>, Short> {
        if matches!(v.kind, 1 | 2) {
            return Ok(Some(UNIFORM));
        }
        let Some(&r) = self.rows.get(v.producer as usize) else {
            return Ok(None);
        };
        if depth == 0 || r.dest != v.id {
            return Ok(None);
        }
        if r.op == SHUFFLE {
            return Ok(r.quad(self.edges));
        }
        if !r.pointwise() {
            return Ok(None);
        }
        if let Some(&lane) = self.known.get(&v.id) {
            return Ok(lane);
        }
        let args = r.args(self.edges);
        if r.op == SWIZZLE {
            if args.first().ok_or(Short)?.literal() != Some(0)
                || !matches!(args.get(2).ok_or(Short)?.literal(), Some(0xcc | 0xf0))
            {
                return Ok(None);
            }
            return self.source(args[1], depth - 1);
        }
        let lane = self.merge(args, depth - 1)?;
        self.known.insert(v.id, lane);
        Ok(lane)
    }

    fn region(
        &mut self,
        start: usize,
        end: usize,
    ) -> Result<Option<(usize, Option<usize>)>, Short> {
        let mut sample = None::<usize>;
        let mut broadcast = None;
        for i in start + 1..end {
            let r = self.rows[i];
            if r.sampler != -1 {
                if sample.is_some()
                    || r.op != TEXTURE
                    || r.sampler != CUBE_SHADOW
                    || !matches!(r.flags, 0 | 1)
                    || r.destinations != 1
                {
                    return Ok(None);
                }
                sample = Some(i);
            } else if r.op != COMMENT {
                if let Some(s) = sample {
                    if broadcast.is_some()
                        || r.quad(self.edges) != Some(0)
                        || r.args(self.edges)[0].id != self.rows[s].dest
                        || r.predicate_uses > 0
                    {
                        return Ok(None);
                    }
                    broadcast = Some(i);
                } else if r.op != SHUFFLE && !r.pointwise() {
                    return Ok(None);
                }
            }
        }
        let Some(s) = sample else { return Ok(None) };
        let r = self.rows[s];
        let args = r.args(self.edges);
        // A local comparison only needs three coordinates to agree. A
        // broadcast also requires a common reference and bindless handle.
        let first = usize::from(broadcast.is_none() && r.flags == 1);
        let last = if broadcast.is_none() {
            first + 3
        } else {
            args.len()
        };
        let mut lane = UNIFORM;
        self.known.clear();
        for i in first..last {
            let v = *args.get(i).ok_or(Short)?;
            let Some(next) = self.source(v, 20)?.and_then(|b| common(lane, b)) else {
                return Ok(None);
            };
            lane = next;
        }
        Ok(Some((s, broadcast)))
    }
}

pub(crate) fn plan(rows: &mut [Row], edges: &[Edge], roots: usize) {
    let mut start = None::<usize>;
    let mut known = HashMap::new();
    for i in 0..roots {
        if let Some(s) = start
            && rows[s].block != rows[i].block
        {
            rows[s].edit = WARN;
            start = None;
        }
        match rows[i].op {
            SAM => {
                if let Some(s) = start.replace(i) {
                    rows[s].edit = WARN;
                }
            }
            RAM => {
                let Some(s) = start.take() else {
                    rows[i].edit = WARN;
                    continue;
                };
                let mut proof = Proof { rows, edges, known };
                let result = proof.region(s, i);
                known = proof.known;
                match result {
                    Err(Short) => {
                        rows[s].edit = SHORT;
                        break;
                    }
                    Ok(None) => {
                        rows[s].edit = REMOVE;
                        rows[i].edit = WARN;
                    }
                    Ok(Some((sample, shuffle))) => {
                        rows[s].edit = REMOVE;
                        rows[i].edit = REMOVE;
                        rows[sample].edit = LOD_ZERO;
                        if let Some(shuffle) = shuffle {
                            rows[shuffle].edit = COPY;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        rows[s].edit = WARN;
    }
}

/// # Safety
/// The caller pins initialized disjoint spans for the given element counts.
/// Rows are writable and all live block operations precede detached producers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_sample_mask(
    rows: *mut Row,
    n: i32,
    roots: i32,
    edges: *const Edge,
    m: i32,
) -> i32 {
    if n < 0
        || m < 0
        || !(0..=n).contains(&roots)
        || (n > 0 && (rows.is_null() || !rows.is_aligned()))
        || (m > 0 && (edges.is_null() || !edges.is_aligned()))
    {
        return -1;
    }
    if roots == 0 {
        return 0;
    }
    // SAFETY: spans are pinned for this call, with i32 lengths on arm64.
    let rows = unsafe { slice::from_raw_parts_mut(rows, n as usize) };
    let edges = if m == 0 {
        &[][..]
    } else {
        unsafe { slice::from_raw_parts(edges, m as usize) }
    };
    if rows
        .iter()
        .any(|r| r.start < 0 || r.start > r.end || r.end > m || r.edit != 0)
        || edges.iter().any(|e| e.producer < -1 || e.producer >= n)
    {
        return -1;
    }
    plan(rows, edges, roots as usize);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn val(value: i32) -> Edge {
        Edge {
            id: 0,
            kind: 1,
            value,
            producer: -1,
        }
    }

    fn local(index: i32) -> Edge {
        Edge {
            id: index + 1,
            kind: 4,
            value: 0,
            producer: index,
        }
    }

    fn op(inst: i32) -> Row {
        Row {
            op: inst,
            sampler: -1,
            ..Row::default()
        }
    }

    fn run(rows: &mut [Row], edges: &[Edge]) -> Vec<i32> {
        let n = rows.len() as i32;
        let status = unsafe {
            feo_ryu_sample_mask(rows.as_mut_ptr(), n, n, edges.as_ptr(), edges.len() as i32)
        };
        assert_eq!(status, 0);
        rows.iter().map(|r| r.edit).collect()
    }

    #[test]
    fn local_and_broadcast_lane_proofs() {
        assert_eq!(size_of::<Row>(), 40);
        assert_eq!(size_of::<Edge>(), 16);
        for mode in 0..2048 {
            let a = mode & 3;
            let b = (mode >> 2) & 3;
            let bindless = (mode >> 4) & 1;
            let broadcast = mode & 32 != 0;
            let mask = if mode & 64 == 0 { 0x1c03 } else { 0x1f03 };
            let bad_ref = mode & 128 != 0;
            let used = (mode >> 8) & 1;
            let result_lane = (mode >> 9) & 1;
            let handle = if mode & 1024 == 0 { val(18) } else { local(-1) };
            let mut edges = vec![val(0), val(a), val(mask), val(0), val(b), val(0x1c03)];
            if bindless == 1 {
                edges.push(handle);
            }
            edges.extend([
                local(1),
                local(2),
                val(9),
                if bad_ref { local(-1) } else { val(17) },
            ]);
            let end = edges.len() as i32;
            edges.extend([local(3), val(result_lane), val(0x1c03)]);
            let mut rows = [
                op(SAM),
                Row {
                    dest: 2,
                    end: 3,
                    ..op(SHUFFLE)
                },
                Row {
                    dest: 3,
                    start: 3,
                    end: 6,
                    ..op(SHUFFLE)
                },
                Row {
                    dest: 4,
                    sampler: CUBE_SHADOW,
                    flags: bindless,
                    destinations: 1,
                    start: 6,
                    end,
                    ..op(TEXTURE)
                },
                Row {
                    start: end,
                    end: end + 3,
                    destinations: 2,
                    predicate_uses: used,
                    ..op(if broadcast { SHUFFLE } else { COMMENT })
                },
                op(RAM),
            ];
            let ok = a == b
                && mask == 0x1c03
                && (!broadcast
                    || (!bad_ref
                        && used == 0
                        && result_lane == 0
                        && (bindless == 0 || handle.kind == 1)));
            assert_eq!(
                run(&mut rows, &edges),
                [
                    REMOVE,
                    0,
                    0,
                    if ok { LOD_ZERO } else { 0 },
                    if ok && broadcast { COPY } else { 0 },
                    if ok { REMOVE } else { WARN }
                ],
                "mode {mode}"
            );
        }
    }

    #[test]
    fn ordered_edits_change_later_proofs() {
        let edges = [
            val(1),
            val(2),
            val(3),
            local(1),
            val(0),
            val(0x1c03),
            local(2),
            val(0),
            val(0),
        ];
        let sample = Row {
            sampler: CUBE_SHADOW,
            destinations: 1,
            dest: 2,
            end: 3,
            ..op(TEXTURE)
        };
        let mut rows = [
            op(SAM),
            sample,
            Row {
                dest: 3,
                start: 3,
                end: 6,
                ..op(SHUFFLE)
            },
            op(RAM),
            op(SAM),
            Row {
                dest: 6,
                start: 6,
                end: 9,
                ..sample
            },
            op(RAM),
        ];
        assert_eq!(
            run(&mut rows, &edges),
            [REMOVE, LOD_ZERO, COPY, REMOVE, REMOVE, 0, WARN]
        );
    }

    #[test]
    fn boundaries_and_rejected_spans() {
        let mut rows = [
            op(RAM),
            op(SAM),
            op(SAM),
            Row {
                block: 1,
                ..op(RAM)
            },
            op(SAM),
            Row {
                sampler: CUBE_SHADOW,
                destinations: 1,
                ..op(TEXTURE)
            },
            op(RAM),
        ];
        assert_eq!(run(&mut rows, &[]), [WARN, WARN, WARN, WARN, SHORT, 0, 0]);
        let mut invalid = [
            op(SAM),
            Row {
                end: 1,
                ..op(COMMENT)
            },
        ];
        assert_eq!(
            unsafe { feo_ryu_sample_mask(invalid.as_mut_ptr(), 2, 2, std::ptr::null(), 0) },
            -1
        );
        assert_eq!(invalid[0].edit, 0);
    }
}
