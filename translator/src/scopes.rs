// SPDX-License-Identifier: MIT
//! Plan structured control flow for Ryujinx's StructuredProgramContext.
//! Copyright (c) Ryujinx Team and Contributors.
//!
//! One pass over the incoming edges replaces a sort for every block. The
//! managed side retains the AST and creates nodes in the original order.
pub(crate) const NONE: i32 = 0;
pub(crate) const IF: i32 = 1;
pub(crate) const FORWARD: i32 = 2;
pub(crate) const BACKWARD: i32 = 3;

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
#[repr(C)]
pub(crate) struct Row {
    // Inputs. Incoming edges occupy the span since the previous end.
    pub(crate) target: i32,
    pub(crate) end: i32,
    // Outputs. Reset is applied inside a new loop, if present. An existing
    // forward label is always reset before entering the loop.
    pub(crate) pops: i32,
    pub(crate) tail: i32,
    pub(crate) reset: i32,
    pub(crate) edge: i32,
}

#[derive(Clone, Copy)]
struct Scope {
    end: i32,
    loop_end: i32,
}

pub(crate) fn plan(blocks: &mut [Row], predecessors: &[i32]) -> Option<()> {
    let count = i32::try_from(blocks.len()).ok()?;
    let mut parent = Vec::new();
    let mut scope = Scope {
        end: count,
        loop_end: count,
    };
    let mut start = 0;
    // Until a row is reached, tail == 0 means its branch has not already
    // been used as a loop condition. Once reached, tail is an output index.
    for row in blocks.iter_mut() {
        if !(-1..count).contains(&row.target) {
            return None;
        }
        row.tail = 0;
    }
    for i in 0..blocks.len() {
        let index = i as i32;
        let mut row = blocks[i];
        let is_tail = row.tail != 0;
        row.tail = -1;
        row.pops = 0;
        row.edge = NONE;
        row.reset = 0;
        while scope.end == index {
            scope = parent.pop()?;
            row.pops += 1;
        }
        // Only the highest back edge can form a do-while. When it crosses
        // the enclosing scope, do not substitute a shorter loop.
        let mut last = -1;
        let end = usize::try_from(row.end).ok()?;
        for &source in predecessors.get(start..end)? {
            if !(0..count).contains(&source) {
                return None;
            }
            if source >= index {
                if last >= 0 {
                    row.reset = 1;
                }
                last = last.max(source);
            }
        }
        start = end;
        if last >= scope.end {
            row.reset = 1;
        } else if last >= index {
            parent.push(scope);
            scope = Scope {
                end: last + 1,
                loop_end: last + 1,
            };
            row.tail = last;
            blocks[last as usize].tail = 1;
        }

        let target = row.target;
        // A branch may skip to an if's end, but never to its enclosing
        // loop's end. That would evaluate the loop condition once too often.
        if target > index
            && (target < scope.end || (target == scope.end && target < scope.loop_end))
        {
            parent.push(scope);
            scope.end = target;
            row.edge = IF;
        } else if target >= 0 && !is_tail && last != index {
            row.edge = if target <= index { BACKWARD } else { FORWARD };
        }
        blocks[i] = row;
    }
    (start == predecessors.len()).then_some(())
}

/// # Safety
/// The caller pins disjoint, aligned arrays of initialized rows and incoming
/// block indices for the duration of this call. No pointers escape.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_scopes(
    rows: *mut Row,
    count: i32,
    edges: *const i32,
    length: i32,
) -> i32 {
    if count <= 0 || length < 0 || rows.is_null() || edges.is_null() {
        return -1;
    }
    // SAFETY: Both buffers are pinned and sized as specified by the ABI.
    let rows = unsafe { std::slice::from_raw_parts_mut(rows, count as usize) };
    let edges = unsafe { std::slice::from_raw_parts(edges, length as usize) };
    if plan(rows, edges).is_some() { 0 } else { -1 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    // Literal descending-predecessor algorithm of the pinned context.
    fn reference(rows: &mut [Row], mut edges: &[i32]) {
        let mut end = rows.len() as i32;
        let mut loop_end = end;
        let mut tails = HashSet::new();
        let mut stack = Vec::new();
        let mut start = 0;
        for (idx, row) in rows.iter_mut().enumerate() {
            let index = idx as i32;
            while end == index {
                (end, loop_end) = stack.pop().unwrap();
                row.pops += 1;
            }
            let (incoming, rest) = edges.split_at((row.end - start) as usize);
            start = row.end;
            edges = rest;
            let mut incoming = incoming.to_vec();
            incoming.sort_unstable_by(|a, b| b.cmp(a));
            row.tail = -1;
            for p in incoming {
                if p < index {
                    break;
                }
                if p < end && row.tail == -1 {
                    row.tail = p;
                    stack.push((end, loop_end));
                    end = p + 1;
                    loop_end = end;
                    tails.insert(p);
                } else {
                    row.reset = 1;
                    break;
                }
            }
            if row.target != -1 {
                let inside = row.target < end || row.target == end && row.target < loop_end;
                let backwards = row.target <= index;
                if inside && !backwards {
                    stack.push((end, loop_end));
                    end = row.target;
                    row.edge = IF;
                } else if !tails.contains(&index) {
                    row.edge = if backwards { BACKWARD } else { FORWARD };
                }
            }
        }
    }

    #[test]
    fn nested_scopes_and_crossing_edges() {
        let mut seed = 0x87bd_76df_u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 7
        };
        for trial in 0..4096 {
            let n = (trial % 127 + 1) as usize;
            let mut rows = vec![Row::default(); n];
            let mut incoming = vec![vec![]; n];
            for (i, row) in rows.iter_mut().enumerate() {
                if i + 1 < n && next() & 3 != 0 {
                    incoming[i + 1].push(i as i32);
                }
                row.target = -1;
                if next() & 3 != 0 {
                    let target = next() as usize % n;
                    incoming[target].push(i as i32);
                    row.target = target as i32;
                }
            }
            let mut edges = Vec::new();
            for (row, mut inputs) in rows.iter_mut().zip(incoming) {
                if next() & 1 != 0 {
                    inputs.reverse();
                }
                edges.extend(inputs);
                row.end = edges.len() as i32;
            }
            let mut expected = rows.clone();
            reference(&mut expected, &edges);
            plan(&mut rows, &edges).unwrap();
            assert_eq!(rows, expected, "trial {trial}");
        }
    }

    #[test]
    fn rejects_bad_dimensions_and_dangling_blocks() {
        assert_eq!(std::mem::size_of::<Row>(), 24);
        for (target, end, incoming) in [
            (1, 1, 0),
            (-2, 1, 0),
            (0, -1, 0),
            (0, 0, 0),
            (0, 2, 0),
            (0, 1, 1),
            (0, 1, -1),
        ] {
            let mut row = [Row {
                target,
                end,
                ..Row::default()
            }];
            assert!(plan(&mut row, &[incoming]).is_none());
        }
    }
}
