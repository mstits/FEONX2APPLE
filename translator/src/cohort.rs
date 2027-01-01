// SPDX-License-Identifier: MIT
//! LoopExitCohort.cs from Ryujinx.Graphics.Shader/StructuredIr (nxnative).
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! A subgroup reduction after a conditional loop exit must run with the lanes
//! of the iteration that took the exit. Move its body before that break only
//! when the goto flag has the exact reset, assignment and branch pattern.

const MASK: i32 = 0xffff;
const CALL: i32 = 27;
const DISCARD: i32 = 57;
const NOT: i32 = 84;
const OR: i32 = 85;
const BREAK: i32 = 86;
const CONTINUE: i32 = 87;
const RETURN: i32 = 102;

pub(crate) fn subgroup(inst: i32) -> bool {
    matches!(
        inst & MASK,
        13 | 107..=110 | 123..=125 | 127 | 134..=135 // Ballot, Shuffle*, Vote*, barrier, quad ops
    )
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Row {
    pub(crate) owner: i32,
    pub(crate) kind: i32,
    pub(crate) value: i32,
}

/// Mark functions using subgroup operations directly or through constant calls.
/// A reverse graph lets each reached callee notify all callers just once.
///
/// # Safety
/// The caller pins disjoint, aligned buffers of count readable rows and
/// functions initialized writable bytes. Neither pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_subgroup_functions(
    rows: *const Row,
    count: i32,
    flags: *mut u8,
    functions: i32,
) -> i32 {
    if rows.is_null() || flags.is_null() || count < 0 || functions <= 0 {
        return -1;
    }
    // SAFETY: The caller pins the row span for the duration of this call.
    let rows = unsafe { std::slice::from_raw_parts(rows, count as usize) };
    if rows.iter().any(|r| !(0..functions).contains(&r.owner)) {
        return -1;
    }
    // SAFETY: The disjoint output span has one initialized byte per function.
    let flags = unsafe { std::slice::from_raw_parts_mut(flags, functions as usize) };
    subgroup_functions(rows, flags);
    0
}

pub(crate) fn subgroup_functions(rows: &[Row], flags: &mut [u8]) {
    flags.fill(0);
    let mut callers = vec![Vec::new(); flags.len()];
    let mut work = Vec::new();
    for row in rows {
        let index = row.owner as usize;
        if subgroup(row.kind) && flags[index] == 0 {
            flags[index] = 1;
            work.push(index);
        } else if row.kind & MASK == CALL
            && let Some(edges) = callers.get_mut(row.value as usize)
        {
            edges.push(index);
        }
    }
    while let Some(index) = work.pop() {
        for &caller in &callers[index] {
            if flags[caller] == 0 {
                flags[caller] = 1;
                work.push(caller);
            }
        }
    }
}

// Kinds 0..=5 mirror AstBlockType. Value is a literal, an identity (first
// occurrence of a boolean local), or an unmasked instruction. DEF rows follow the
// tree, attaching out-argument identities to their defining operations.
const DO: i32 = 0;
const IF: i32 = 1;
const ELSE: i32 = 2;
const ELSE_IF: i32 = 3;
const MAIN: i32 = 4;
const WHILE: i32 = 5;
pub(crate) const ASSIGN: i32 = 6;
pub(crate) const CONST: i32 = 7;
pub(crate) const BOOL: i32 = 8;
pub(crate) const OP: i32 = 9;
pub(crate) const SUBGROUP_CALL: i32 = 10;
pub(crate) const OTHER: i32 = 11;
const DEF: i32 = 12;

#[repr(C)]
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct Edit {
    pub(crate) target: i32,
    pub(crate) label: i32,
    pub(crate) break_if: i32,
    pub(crate) remove_break: i32,
}

// A single arena avoids a separate allocation for every expression's
// sources. Index zero is the root and can never be a child or sibling.
#[derive(Default, Clone, Copy)]
struct Links {
    parent: usize,
    first: usize,
    next: usize,
}

struct Tree<'a> {
    rows: &'a [Row],
    links: Vec<Links>,
}

impl<'a> Tree<'a> {
    fn load(rows: &'a [Row]) -> Option<Self> {
        if rows.first()?.kind != MAIN || rows[0].owner != -1 {
            return None;
        }
        let mut links = vec![Links::default(); rows.len()];
        for i in (1..rows.len()).rev() {
            let row = rows[i];
            let p = row.owner as usize;
            if p >= i || !(DO..=DEF).contains(&row.kind) {
                return None;
            }
            links[i].parent = p;
            links[i].next = links[p].first;
            links[p].first = i;
        }
        let tree = Self { rows, links };
        for (id, row) in rows.iter().enumerate() {
            let owner = tree.links[id].parent;
            // Blocks and assignments can only occur as statements.
            if id != 0
                && row.kind <= ASSIGN
                && (rows[owner].kind > WHILE || tree.links[owner].first == id)
            {
                return None;
            }
            let valid = match row.kind {
                DO..=WHILE => tree.links[id].first != 0,
                ASSIGN => tree.children(id).count() == 2,
                OP => true,
                SUBGROUP_CALL => row.value & MASK == CALL,
                BOOL | DEF => {
                    tree.links[id].first == 0
                        && (row.kind != DEF || tree.inst(owner).is_some())
                        && (row.value as usize) <= id
                        && rows[row.value as usize].kind == BOOL
                        && rows[row.value as usize].value == row.value
                }
                CONST | OTHER => tree.links[id].first == 0,
                _ => false,
            };
            if !valid {
                return None;
            }
        }
        Some(tree)
    }

    fn next(&self, id: usize) -> Option<usize> {
        let next = self.links[id].next;
        (next != 0).then_some(next)
    }

    fn children(&self, id: usize) -> impl Iterator<Item = usize> {
        let first = self.links[id].first;
        std::iter::successors((first != 0).then_some(first), |&child| self.next(child))
    }

    fn inst(&self, id: usize) -> Option<i32> {
        let row = self.rows[id];
        matches!(row.kind, OP | SUBGROUP_CALL).then_some(row.value)
    }

    fn is_false(&self, id: usize) -> bool {
        let row = self.rows[id];
        row.kind == CONST && row.value == 0
    }

    fn flag(&self, id: usize) -> Option<i32> {
        let row = self.rows[id];
        (row.kind == BOOL).then_some(row.value)
    }

    fn write_source(&self, id: usize, flag: i32) -> Option<usize> {
        let dest = self.links[id].first;
        if self.rows[id].kind == ASSIGN && self.flag(dest) == Some(flag) {
            self.next(dest)
        } else {
            None
        }
    }

    fn reset(&self, id: usize, flag: i32) -> bool {
        self.write_source(id, flag)
            .is_some_and(|src| self.is_false(src))
    }

    // Zero or more sibling if (!f) blocks, then if (f) or if (false || f).
    fn target(&self, loop_id: usize) -> Option<(usize, i32)> {
        let mut id = self.next(loop_id)?;
        let mut skipped = None;
        while self.rows[id].kind == IF {
            let condition = self.links[id].first;
            let mut args = self.children(condition);
            if self.inst(condition) == Some(NOT) {
                let flag = self.flag(args.next()?)?;
                if skipped.is_some_and(|f| f != flag) {
                    return None;
                }
                skipped = Some(flag);
                id = self.next(id)?;
                continue;
            }
            let flag = if self.inst(condition) == Some(OR) && self.is_false(args.next()?) {
                self.flag(args.next()?)?
            } else {
                self.flag(condition)?
            };
            if skipped.is_some_and(|f| f != flag)
                || self
                    .next(id)
                    .is_some_and(|n| matches!(self.rows[n].kind, ELSE | ELSE_IF))
            {
                return None;
            }
            return Some((id, flag));
        }
        None
    }

    // Only the reset may mention the flag. A nested do-while owns its exits.
    // Assignment destinations contribute mentions but no subgroup operations.
    fn label(&self, target: usize, flag: i32) -> Option<usize> {
        let label = self
            .children(target)
            .skip(1)
            .find(|&i| self.reset(i, flag))?;
        let mut work = Vec::new();
        for child in self.children(target).skip(1) {
            if child != label {
                work.push((child, true, true));
            }
        }
        let mut found = false;
        while let Some((id, escapes, read)) = work.pop() {
            let row = self.rows[id];
            if matches!(row.kind, BOOL | DEF) && row.value == flag {
                return None;
            }
            if let Some(inst) = self.inst(id) {
                if escapes && matches!(inst, BREAK | CONTINUE) {
                    return None;
                }
                found |= read && (subgroup(inst) || row.kind == SUBGROUP_CALL);
            }
            for (pos, child) in self.children(id).enumerate() {
                let escapes = escapes && row.kind <= WHILE && row.kind != DO && pos != 0;
                let read = read && (row.kind != ASSIGN || pos != 0);
                work.push((child, escapes, read));
            }
        }
        found.then_some(label)
    }

    fn enclosing_loop(&self, mut id: usize) -> Option<usize> {
        while id != 0 {
            id = self.links[id].parent;
            if self.rows[id].kind == DO {
                return Some(id);
            }
        }
        None
    }

    fn branch(&self, loop_id: usize, flag: i32) -> Option<usize> {
        let mut top = loop_id;
        while self.links[top].parent != 0 {
            top = self.links[top].parent;
        }
        if !self
            .children(0)
            .skip(1)
            .take_while(|&i| i != top)
            .any(|i| self.reset(i, flag))
        {
            return None;
        }
        // Only statements count as writes. Require a single non-reset write
        // directly followed by if (f) { break; } leaving this specific loop.
        let mut branch = None;
        for (id, row) in self.rows.iter().enumerate() {
            match row.kind {
                DEF if row.value == flag => {
                    let op = self.links[id].parent;
                    let block = self.links[op].parent;
                    if self.rows[block].kind <= WHILE && self.links[block].first != op {
                        return None;
                    }
                }
                ASSIGN
                    if self
                        .write_source(id, flag)
                        .is_some_and(|src| !self.is_false(src)) =>
                {
                    let next = self.next(id)?;
                    if branch.is_some() || self.rows[next].kind != IF {
                        return None;
                    }
                    let condition = self.links[next].first;
                    let exit = self.next(condition)?;
                    if self.next(exit).is_some()
                        || self.flag(condition) != Some(flag)
                        || self.inst(exit) != Some(BREAK)
                        || self.enclosing_loop(next) != Some(loop_id)
                    {
                        return None;
                    }
                    branch = Some(next);
                }
                _ => {}
            }
        }
        branch
    }

    fn relocate(&mut self, loop_id: usize) -> Option<Edit> {
        let (target, flag) = self.target(loop_id)?;
        let label = self.label(target, flag)?;
        let branch = self.branch(loop_id, flag)?;
        let parent = self.links[target].parent;
        let previous = self
            .children(parent)
            .find(|&i| self.next(i) == Some(target))?;

        // Simulate each splice before matching the next loop in the original
        // preorder. Nested loops can change parent or acquire new siblings.
        let mut last = self.links[branch].first;
        let exit = self.links[last].next;
        let condition = self.links[target].first;
        let mut next = self.next(condition);
        while let Some(child) = next {
            next = self.next(child);
            if child != label {
                self.links[child].parent = branch;
                self.links[last].next = child;
                last = child;
            }
        }
        // SPIR-V permits only one terminator in the resulting block.
        let remove_break = matches!(self.inst(last), Some(RETURN | DISCARD));
        self.links[last].next = if remove_break { 0 } else { exit };
        self.links[condition].next = 0;
        self.links[previous].next = label;
        self.links[label].parent = parent;
        self.links[label].next = self.links[target].next;
        Some(Edit {
            target: target as i32,
            label: label as i32,
            break_if: branch as i32,
            remove_break: i32::from(remove_break),
        })
    }
}

/// Keep the simulated tree and apply each splice to the native graph in
/// the same preorder as the original edit-stream interface.
pub(crate) fn relocate(rows: &[Row], mut apply: impl FnMut(Edit)) -> Option<()> {
    let mut tree = Tree::load(rows)?;
    for (id, row) in rows.iter().enumerate() {
        if row.kind == DO
            && let Some(edit) = tree.relocate(id)
        {
            apply(edit);
        }
    }
    Some(())
}

/// Return the number of ordered splices or -1 for a malformed tree or capacity.
/// The first child of each block is its condition, even when absent.
///
/// # Safety
/// The caller pins disjoint aligned spans of count readable rows and capacity
/// writable Edits for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_loop_exit_cohort(
    rows: *const Row,
    count: i32,
    edits: *mut Edit,
    capacity: i32,
) -> i32 {
    if rows.is_null() || edits.is_null() || count <= 0 || capacity < 0 {
        return -1;
    }
    // SAFETY: The managed caller keeps this input pinned throughout planning.
    let rows = unsafe { std::slice::from_raw_parts(rows, count as usize) };
    if rows.iter().filter(|r| r.kind == DO).count() > capacity as usize {
        return -1;
    }
    let mut written = 0;
    let result = relocate(rows, |edit| {
        // SAFETY: One edit at most per do-while, checked above.
        unsafe { edits.add(written).write(edit) };
        written += 1;
    });
    if result.is_some() { written as i32 } else { -1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(owner: i32, kind: i32, value: i32) -> Row {
        Row { owner, kind, value }
    }

    #[test]
    fn subgroup_call_cycles_and_masked_opcodes() {
        const GROUP: [i32; 11] = [13, 107, 108, 109, 110, 123, 124, 125, 127, 134, 135];
        for round in 0..568 {
            let n = 2 + round % 29;
            let inst = (round % 142) | ((round / 142) << 16);
            let mut rows = vec![row(n - 1, inst, -1)];
            let mut state = round as u32 + 1;
            for i in 0..n {
                for _ in 0..2 {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    rows.push(row(i, CALL, (state % (n as u32 + 4)) as i32 - 2));
                }
            }
            // Independent forward fixed point, including invalid edges.
            let mut expected = vec![0u8; n as usize];
            expected[n as usize - 1] = u8::from(GROUP.contains(&(inst & MASK)));
            for _ in 0..n {
                for edge in &rows[1..] {
                    if expected.get(edge.value as usize) == Some(&1) {
                        expected[edge.owner as usize] = 1;
                    }
                }
            }
            let mut actual = vec![0xa5; n as usize + 2];
            // SAFETY: Only the interior of the guarded byte vector is writable.
            let status = unsafe {
                feo_ryu_subgroup_functions(
                    rows.as_ptr(),
                    rows.len() as i32,
                    actual[1..].as_mut_ptr(),
                    n,
                )
            };
            assert_eq!(status, 0);
            assert_eq!(&actual[1..=n as usize], expected);
            assert_eq!([actual[0], actual[n as usize + 1]], [0xa5; 2]);
        }
    }

    fn fixture() -> Vec<Row> {
        vec![
            row(-1, MAIN, 0),
            row(0, OTHER, 0),
            row(0, ASSIGN, 0),
            row(2, BOOL, 3),
            row(2, CONST, 0),
            row(0, DO, 0),
            row(5, CONST, -1),
            row(5, ASSIGN, 0),
            row(7, BOOL, 3),
            row(7, CONST, -1),
            row(5, IF, 0),
            row(10, BOOL, 3),
            row(10, OP, BREAK),
            row(0, IF, 0),
            row(13, OP, NOT),
            row(14, BOOL, 3),
            row(0, IF, 0),
            row(16, OP, OR),
            row(17, CONST, 0),
            row(17, BOOL, 3),
            row(16, ASSIGN, 0),
            row(20, BOOL, 3),
            row(20, CONST, 0),
            row(16, OP, 13),
            row(16, OP, RETURN),
        ]
    }

    fn plan(rows: &[Row], edits: &mut [Edit]) -> i32 {
        // SAFETY: Input and output extents come from disjoint slices.
        unsafe {
            feo_ryu_loop_exit_cohort(
                rows.as_ptr(),
                rows.len() as i32,
                edits.as_mut_ptr(),
                edits.len() as i32,
            )
        }
    }

    #[test]
    fn exact_branch_exit_and_reset_constraints() {
        let mut edits = [Edit::default(); 3];
        for end in [RETURN, DISCARD, RETURN | 65536, DISCARD | 131072, 1] {
            for variant in 0..12 {
                let mut tree = fixture();
                tree[24].value = end;
                match variant {
                    0 => {}
                    1 => tree[23] = row(16, SUBGROUP_CALL, CALL),
                    2 => tree[23].value = 134 | 65536,
                    3 => tree[23].value = 14,
                    4 => tree[4].value = -1,
                    5 => tree[9].value = 0,
                    6 => tree[12].value = CONTINUE,
                    7 => tree[15].value = 15,
                    8 => tree[18].value = 1,
                    9 => tree.push(row(23, BOOL, 3)),
                    10 => tree.extend([row(0, OP, CALL), row(25, DEF, 3)]),
                    _ => tree.extend([row(0, ELSE_IF, 0), row(25, OTHER, 0)]),
                }
                edits.fill(Edit::default());
                assert_eq!(plan(&tree, &mut edits[1..2]), i32::from(variant < 3));
                let mut expected = [Edit::default(); 3];
                if variant < 3 {
                    expected[1] = Edit {
                        target: 16,
                        label: 20,
                        break_if: 10,
                        remove_break: i32::from(matches!(end, RETURN | DISCARD)),
                    };
                }
                assert_eq!(edits, expected);
            }
        }
    }

    #[test]
    fn replay_splices_before_matching_nested_loops() {
        let mut tree = fixture();
        tree.truncate(20);
        // The outer label separates the nested loop and its target until
        // the outer move removes that label from the body.
        tree.extend([
            row(16, DO, 0),
            row(20, CONST, -1),
            row(20, ASSIGN, 0),
            row(22, BOOL, 6),
            row(22, CONST, -1),
            row(20, IF, 0),
            row(25, BOOL, 6),
            row(25, OP, BREAK),
            row(16, ASSIGN, 0),
            row(28, BOOL, 3),
            row(28, CONST, 0),
            row(16, IF, 0),
            row(31, BOOL, 6),
            row(31, ASSIGN, 0),
            row(33, BOOL, 6),
            row(33, CONST, 0),
            row(31, OP, 127),
            row(31, OP, DISCARD),
        ]);
        // An additional reset before the outer loop.
        tree.splice(5..5, [row(0, ASSIGN, 0), row(5, BOOL, 6), row(5, CONST, 0)]);
        for r in &mut tree[8..] {
            if r.owner >= 5 {
                r.owner += 3;
            }
        }
        let mut edits = [Edit::default(); 2];
        assert_eq!(plan(&tree, &mut edits), 2);
        assert_eq!(
            edits,
            [
                Edit {
                    target: 19,
                    label: 31,
                    break_if: 13,
                    remove_break: 0
                },
                Edit {
                    target: 34,
                    label: 36,
                    break_if: 28,
                    remove_break: 1
                },
            ]
        );
    }

    #[test]
    fn abi_rejects_bad_shapes_before_writing() {
        assert_eq!(size_of::<Row>(), 12);
        assert_eq!(size_of::<Edit>(), 16);
        let mut tree = fixture();
        let mut edits = [Edit::default()];
        assert_eq!(plan(&tree, &mut []), -1);
        assert_eq!(plan(&[], &mut edits), -1);
        for i in 1..tree.len() {
            let original = tree[i].owner;
            for invalid in [-1, i as i32, i32::MAX] {
                tree[i].owner = invalid;
                assert_eq!(plan(&tree, &mut edits), -1);
            }
            tree[i].owner = original;
        }
        for invalid in [-1, 0, 5, i32::MAX] {
            tree[3].value = invalid;
            assert_eq!(plan(&tree, &mut edits), -1);
        }
        tree[3].value = 3;
        tree[20].kind = OTHER;
        assert_eq!(plan(&tree, &mut edits), -1);
        assert_eq!(edits, [Edit::default()]);
        let mut flag = 7;
        // SAFETY: The input row has an invalid owner and valid storage.
        assert_eq!(
            unsafe { feo_ryu_subgroup_functions(tree.as_ptr(), 1, &mut flag, 1) },
            -1
        );
        assert_eq!(flag, 7);
    }
}
