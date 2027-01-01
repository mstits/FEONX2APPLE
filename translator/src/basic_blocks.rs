// SPDX-License-Identifier: MIT
//! Build shader basic blocks from the linear Ryujinx operation stream.
//! Copyright (c) Ryujinx Team and Contributors.
//!
//! Collapse ranges in place, then remove zero-predecessor blocks with a
//! work list. This deliberately retains disconnected cycles just as the
//! original repeated list erasure does.
const BRANCH: i32 = 24;
const IF_FALSE: i32 = 25;
const IF_TRUE: i32 = 26;
const DISCARD: i32 = 57;
const MARK: i32 = 88;
const RETURN: i32 = 102;
const NONE: i32 = -1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Row {
    // On input these first two words contain the opcode and label ID.
    start: i32,
    end: i32,
    next: i32,
    branch: i32,
}

fn build(rows: &mut [Row], label_count: usize) -> Option<usize> {
    if label_count > rows.len() || rows.len() > (i32::MAX - 1) as usize {
        return None;
    }
    let mut labels = vec![NONE; label_count];
    let mut count = 0;
    let mut split = true;
    let mut fallthrough = false;
    for index in 0..rows.len() {
        // Capture before writing. Each input can start at most one block.
        let Row {
            start: op, end: id, ..
        } = rows[index];
        if op == MARK || split {
            if fallthrough {
                rows[count - 1].next = count as i32;
            }
            if op == MARK {
                let dest = labels.get_mut(id as usize)?;
                if *dest != NONE {
                    return None;
                }
                *dest = count as i32;
            }
            let start = index as i32 + i32::from(op == MARK);
            rows[count] = Row {
                start,
                end: start,
                next: NONE,
                branch: NONE,
            };
            count += 1;
        }
        let block = &mut rows[count - 1];
        block.end = index as i32 + 1;
        split = matches!(op, BRANCH | IF_FALSE | IF_TRUE);
        if split {
            labels.get(id as usize)?;
            block.branch = id;
        }
        fallthrough = !matches!(op, BRANCH | DISCARD | RETURN);
    }
    let blocks = &mut rows[..count];
    // Keep the entry even when no back edge targets it.
    let mut incoming = vec![0usize; count];
    if let Some(entry) = incoming.first_mut() {
        *entry = 1;
    }
    for block in &mut *blocks {
        if block.branch != NONE {
            let id = block.branch;
            let target = labels[id as usize];
            // An unresolved label is a distinct placeholder in the source
            // graph. Keep its identity outside the numbered block range.
            block.branch = if target == NONE { -2 - id } else { target };
        }
        for child in [block.next, block.branch] {
            if child >= 0 {
                incoming[child as usize] += 1;
            }
        }
    }
    let mut dead: Vec<_> = incoming
        .iter()
        .enumerate()
        .filter_map(|(i, &n)| (n == 0).then_some(i))
        .collect();
    if dead.is_empty() {
        return Some(count);
    }
    while let Some(i) = dead.pop() {
        for child in [blocks[i].next, blocks[i].branch] {
            if child >= 0 {
                let refs = &mut incoming[child as usize];
                *refs -= 1;
                if *refs == 0 {
                    dead.push(child as usize);
                }
            }
        }
    }
    let mut live = 0;
    for (i, slot) in incoming.iter_mut().enumerate() {
        if *slot != 0 {
            blocks[live] = blocks[i];
            *slot = live;
            live += 1;
        }
    }
    for block in &mut blocks[..live] {
        for child in [&mut block.next, &mut block.branch] {
            if *child >= 0 {
                *child = incoming[*child as usize] as i32;
            }
        }
    }
    Some(live)
}

/// # Safety
/// The caller provides count writable, aligned rows with initialized words.
/// Each output range indexes the immutable managed operation array.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ryu_basic_blocks(rows: *mut Row, count: i32, labels: i32) -> i32 {
    if count < 0 || labels < 0 || labels > count || count == i32::MAX {
        return -1;
    }
    if count == 0 {
        return 0;
    }
    if rows.is_null() {
        return -1;
    }
    // SAFETY: The binding pins this unique span until the call returns.
    let rows = unsafe { std::slice::from_raw_parts_mut(rows, count as usize) };
    build(rows, labels as usize).map_or(-1, |n| n as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(start: i32, end: i32, next: i32, branch: i32) -> Row {
        Row {
            start,
            end,
            next,
            branch,
        }
    }
    fn graph(ops: &[(i32, i32)], labels: usize) -> Option<Vec<Row>> {
        let mut rows = ops
            .iter()
            .map(|&(op, label)| row(op, label, 0, 0))
            .collect::<Vec<_>>();
        let live = build(&mut rows, labels)?;
        rows.truncate(live);
        Some(rows)
    }

    #[test]
    fn retains_cycles_and_both_edges_to_one_child() {
        let ops = [(IF_TRUE, 0), (MARK, 0), (RETURN, 0), (MARK, 1), (BRANCH, 1)];
        assert_eq!(
            graph(&ops, 2).unwrap(),
            [row(0, 1, 1, 1), row(2, 3, NONE, NONE), row(4, 5, NONE, 2)]
        );
    }

    #[test]
    fn prunes_cascading_unreachable_ranges_without_changing_order() {
        for len in 1..=512 {
            let mut ops = vec![(BRANCH, 0)];
            for label in 1..=len {
                ops.push((MARK, label));
                ops.push((IF_FALSE, 0));
            }
            ops.extend([(MARK, 0), (RETURN, 0)]);
            assert_eq!(
                graph(&ops, len as usize + 1).unwrap(),
                [
                    row(0, 1, NONE, 1),
                    row(2 * len + 2, 2 * len + 3, NONE, NONE)
                ]
            );
        }
    }

    #[test]
    fn empty_labels_and_placeholders() {
        let ops = [(MARK, 0), (MARK, 1), (IF_FALSE, 2), (BRANCH, 2)];
        assert_eq!(
            graph(&ops, 3).unwrap(),
            [row(1, 1, 1, NONE), row(2, 3, 2, -4), row(3, 4, NONE, -4)]
        );
        assert!(graph(&[(MARK, 0), (MARK, 0)], 1).is_none());
        assert!(graph(&[(IF_TRUE, -1)], 1).is_none());
        assert!(graph(&[(MARK, 1)], 1).is_none());
        assert_eq!(graph(&[], 0).unwrap(), []);
    }
}
