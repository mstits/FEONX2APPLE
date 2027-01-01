// SPDX-License-Identifier: MIT
//! StructuredIr/GotoElimination.cs from Ryujinx.Graphics.Shader (nxnative).
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! Work backwards through the jumps, as in "Taming Control Flow: A Structured
//! Approach to Eliminating Goto Statements". All links are arena indices. The
//! managed AST receives one ordered edit stream, including temporary creation
//! and condition updates, so operand use and definition sets stay consistent.

use std::collections::HashSet;

pub(crate) const DO: i32 = 0;
pub(crate) const IF: i32 = 1;
pub(crate) const ELSE: i32 = 2;
const WHILE: i32 = 5;
pub(crate) const OP: i32 = 6;
pub(crate) const BINARY: i32 = 7;
pub(crate) const CONSTANT: i32 = 8;
pub(crate) const ASSIGN: i32 = 9;
pub(crate) const OTHER: i32 = 10;

// IntermediateRepresentation/Instruction.cs, checked by the installer.
const BRANCH: i32 = 24;
const AND: i32 = 82;
const NOT: i32 = 84;
const OR: i32 = 85;
const BREAK: i32 = 86;
const CONTINUE: i32 = 87;

// Edit kinds 0..5 create a block of the corresponding AstBlockType.
const NEW_OP: i32 = 6;
const INVERT: i32 = 7;
const COMBINE: i32 = 8;
const TEMP: i32 = 9;
const SET: i32 = 10;
const CONDITION: i32 = 11;
const INSERT: i32 = 12;
const TRANSFER: i32 = 13;
const REMOVE: i32 = 14;
const LOOP_FLAG: i32 = 15;

const INVALID: i32 = -1;
const UNPAIRED_ELSE: i32 = -2;
type Result<T> = std::result::Result<T, i32>;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Row {
    kind: i32,
    inst: i32,
    first: u32,
    next: u32,
    left: u32,
    right: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Jump {
    pub(crate) branch: u32,
    pub(crate) label: u32,
    pub(crate) condition: u32,
    pub(crate) is_loop: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Edit {
    kind: i32,
    a: u32,
    b: u32,
    c: u32,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Node {
    pub(crate) kind: i32,
    pub(crate) inst: i32,
    // A block's condition, or the first two sources of a condition operation.
    pub(crate) left: usize,
    pub(crate) right: usize,
    pub(crate) parent: usize,
    pub(crate) first: usize,
    pub(crate) last: usize,
    pub(crate) prev: usize,
    pub(crate) next: usize,
}

pub(crate) struct Tree {
    pub(crate) nodes: Vec<Node>,
    // The native emitter consumes the final graph directly. Only the
    // edit-stream ABI needs a second allocation for the replay log.
    edits: Option<Vec<Edit>>,
}

impl Tree {
    pub(crate) fn new(capacity: usize) -> Self {
        let mut nodes = Vec::with_capacity(capacity);
        nodes.push(Node::default()); // index zero is the null link
        Self { nodes, edits: None }
    }

    fn load(rows: &[Row], jumps: &[Jump]) -> Result<Self> {
        if rows.len() < 2 || rows[0] != Row::default() || rows[1].kind > WHILE || rows[1].next != 0
        {
            return Err(INVALID);
        }
        let mut nodes = Vec::with_capacity(rows.len() + 4 * jumps.len());
        for r in rows {
            if !(DO..=OTHER).contains(&r.kind)
                || r.kind > WHILE && r.first != 0
                || [r.left, r.right, r.first, r.next]
                    .iter()
                    .any(|&i| i as usize >= rows.len())
            {
                return Err(INVALID);
            }
            nodes.push(Node {
                kind: r.kind,
                inst: r.inst,
                left: r.left as usize,
                right: r.right as usize,
                ..Node::default()
            });
        }
        // Root 1 is the only reachable node with no parent. Other unlinked
        // nodes denote expression inputs. Repeated children imply a cycle
        // or two parents and cannot occur in an AstBlock linked list.
        let mut stack = vec![1usize];
        while let Some(parent) = stack.pop() {
            let mut child = rows[parent].first as usize;
            while child != 0 {
                if child == 1 || nodes[child].parent != 0 {
                    return Err(INVALID);
                }
                let prev = nodes[parent].last;
                nodes[child].prev = prev;
                nodes[child].parent = parent;
                if prev != 0 {
                    nodes[prev].next = child;
                } else {
                    nodes[parent].first = child;
                }
                nodes[parent].last = child;
                if nodes[child].kind <= WHILE {
                    stack.push(child);
                }
                child = rows[child].next as usize;
            }
        }
        for jump in jumps {
            let branch = nodes.get(jump.branch as usize).ok_or(INVALID)?;
            let label = nodes.get(jump.label as usize).ok_or(INVALID)?;
            if !matches!(branch.kind, OP | BINARY)
                || branch.parent == 0
                || label.kind != ASSIGN
                || label.parent == 0
                || jump.condition == 0
                || jump.condition as usize >= nodes.len()
                || !(0..=1).contains(&jump.is_loop)
            {
                return Err(INVALID);
            }
        }
        Ok(Self {
            nodes,
            edits: Some(Vec::with_capacity(8 * jumps.len())),
        })
    }

    fn emit(&mut self, kind: i32, a: usize, b: usize, c: usize) {
        if let Some(edits) = &mut self.edits {
            edits.push(Edit {
                kind,
                a: a as u32,
                b: b as u32,
                c: c as u32,
            });
        }
    }

    pub(crate) fn new_node(&mut self, kind: i32, inst: i32, left: usize, right: usize) -> usize {
        let id = self.nodes.len();
        self.nodes.push(Node {
            kind,
            inst,
            left,
            right,
            ..Node::default()
        });
        id
    }

    pub(crate) fn block(&mut self, kind: i32, condition: usize) -> usize {
        self.emit(kind, condition, 0, 0);
        self.new_node(kind, 0, condition, 0)
    }

    pub(crate) fn inverse(&mut self, condition: usize) -> usize {
        self.emit(INVERT, condition, 0, 0);
        self.new_node(OP, NOT, condition, 0)
    }

    pub(crate) fn assign(&mut self, dest: usize, source: usize) -> usize {
        self.emit(SET, dest, source, 0);
        self.new_node(ASSIGN, 0, dest, source)
    }

    fn condition(&mut self, block: usize, cond: usize) {
        self.nodes[block].left = cond;
        self.emit(CONDITION, block, cond, 0)
    }

    fn combine(&mut self, block: usize, inst: i32, right: usize) {
        let left = self.nodes[block].left;
        self.emit(COMBINE, inst as usize, left, right);
        let expr = self.new_node(BINARY, inst, left, right);
        self.condition(block, expr)
    }

    pub(crate) fn detach(&mut self, id: usize) {
        let Node {
            parent, prev, next, ..
        } = self.nodes[id];
        if prev == 0 {
            self.nodes[parent].first = next;
        } else {
            self.nodes[prev].next = next;
        }
        if next == 0 {
            self.nodes[parent].last = prev;
        } else {
            self.nodes[next].prev = prev;
        }
        self.nodes[id].parent = 0;
        self.nodes[id].prev = 0;
        self.nodes[id].next = 0;
    }

    // A zero anchor means the end of the list.
    pub(crate) fn insert(&mut self, id: usize, parent: usize, before: usize) {
        if self.nodes[id].parent != 0 {
            self.detach(id);
        }
        let prev = if before == 0 {
            self.nodes[parent].last
        } else {
            self.nodes[before].prev
        };
        if prev == 0 {
            self.nodes[parent].first = id;
        } else {
            self.nodes[prev].next = id;
        }
        if before == 0 {
            self.nodes[parent].last = id;
        } else {
            self.nodes[before].prev = id;
        }
        self.nodes[id].prev = prev;
        self.nodes[id].next = before;
        self.nodes[id].parent = parent;
        self.emit(INSERT, id, parent, before);
    }

    fn same(&self, a: usize, b: usize) -> bool {
        let left = self.nodes[a];
        let right = self.nodes[b];
        if matches!(left.kind, OP | BINARY) && left.inst == NOT {
            matches!(right.kind, OP | BINARY) && right.inst == NOT && left.left == right.left
        } else {
            a == b
        }
    }

    fn contains(&self, mut id: usize, inst: i32, guard: usize) -> Result<bool> {
        // Only the left spine of a binary expression is searched. Bound
        // the walk in case a malformed input includes a condition cycle.
        for _ in 0..self.nodes.len() {
            let n = self.nodes[id];
            if n.kind != BINARY {
                return Ok(false);
            }
            if n.inst == inst && self.same(n.right, guard) {
                return Ok(true);
            }
            id = n.left;
        }
        Err(INVALID)
    }

    /// Enclose [first, end) in a new block or reuse a single matching block.
    fn enclose(
        &mut self,
        parent: usize,
        kind: i32,
        cond: usize,
        first: usize,
        end: usize,
    ) -> Result<usize> {
        if first == end {
            return Ok(0);
        }
        if first == 0 || self.nodes[first].parent != parent {
            return Err(INVALID);
        }
        let cond = if kind == IF { self.inverse(cond) } else { cond };
        let start = self.nodes[first];
        if start.next == end && start.kind == kind && self.same(start.left, cond) {
            return Ok(first);
        }
        let block = self.block(kind, cond);
        self.insert(block, parent, first);
        // Splice the whole range in one edit. Each child needs its parent
        // updated, but intermediate previous/next links remain unchanged.
        let mut cursor = first;
        let mut tail = 0;
        while cursor != end {
            if cursor == 0 {
                return Err(INVALID);
            }
            self.nodes[cursor].parent = block;
            tail = cursor;
            cursor = self.nodes[cursor].next;
        }
        self.nodes[block].first = first;
        self.nodes[block].last = tail;
        self.nodes[block].next = end;
        self.nodes[first].prev = 0;
        self.nodes[tail].next = 0;
        if end == 0 {
            self.nodes[parent].last = block;
        } else {
            self.nodes[end].prev = block;
        }
        self.emit(TRANSFER, block, first, end);
        Ok(block)
    }

    fn single(&mut self, jump: Jump, inst: i32) {
        let branch = self.nodes[jump.branch as usize];
        let guard = self.block(IF, jump.condition as usize);
        self.insert(guard, branch.parent, branch.next);
        self.emit(NEW_OP, inst as usize, 0, 0);
        let op = self.new_node(OP, inst, 0, 0);
        self.insert(op, guard, 0);
    }

    fn do_while(&mut self, jump: Jump, first: usize) -> Result<usize> {
        let branch = jump.branch as usize;
        let condition = jump.condition as usize;
        let parent = self.nodes[branch].parent;
        let block = self.nodes[parent];
        if block.kind == DO && block.first == first {
            if self.nodes[branch].next != 0 || block.left != condition {
                self.single(jump, CONTINUE);
            }
            if !self.contains(block.left, OR, condition)? {
                self.combine(parent, OR, condition);
            }
            return Ok(parent);
        }
        self.enclose(parent, DO, condition, first, branch)
    }

    fn inside(&self, mut id: usize, ancestor: usize) -> bool {
        while id != 0 && id != ancestor {
            id = self.nodes[id].parent;
        }
        id != 0
    }

    // Walk each chain in turn from both starting points. This aligns the
    // depths without rescanning the target chain for every source ancestor.
    fn common_ancestor(&self, from: usize, to: usize) -> usize {
        let (mut a, mut b) = (from, to);
        while a != b {
            a = if a == 0 { to } else { self.nodes[a].parent };
            b = if b == 0 { from } else { self.nodes[b].parent };
        }
        a
    }

    fn path(&self, top: usize, mut bottom: usize) -> Result<Vec<usize>> {
        let mut path = Vec::new();
        while bottom != top {
            if bottom == 0 {
                return Err(INVALID);
            }
            path.push(bottom);
            bottom = self.nodes[bottom].parent;
        }
        Ok(path)
    }

    fn matching_if(&self, other: usize) -> Result<usize> {
        let prev = self.nodes[other].prev;
        if self.nodes[prev].kind == IF {
            Ok(prev)
        } else {
            Err(UNPAIRED_ELSE)
        }
    }

    fn lift(&mut self, jump: Jump) -> Result<()> {
        let branch = jump.branch as usize;
        let path = self.path(
            self.nodes[branch].parent,
            self.nodes[jump.label as usize].parent,
        )?;
        let mut first = *path.last().ok_or(INVALID)?;
        if self.nodes[first].kind == ELSE {
            first = self.matching_if(first)?;
        }
        let block = self.do_while(jump, first)?;
        if block == 0 {
            return Err(INVALID);
        }
        self.insert(branch, block, self.nodes[block].first);
        Ok(())
    }

    fn has_goto_into(
        &self,
        pending: &[Jump],
        source: usize,
        parent: usize,
        mut first: usize,
        end: usize,
    ) -> bool {
        if first == end {
            return false;
        }
        let mut range = HashSet::new();
        while first != 0 && first != end {
            range.insert(first);
            first = self.nodes[first].next;
        }
        // Unprocessed branches are still in program order. Only the suffix
        // in the source block and the current jump may enter this range.
        for (offset, jump) in pending.iter().rev().enumerate() {
            if offset != 0 && !self.inside(jump.branch as usize, source) {
                break;
            }
            let mut label = jump.label as usize;
            while label != 0 && self.nodes[label].parent != parent {
                label = self.nodes[label].parent;
            }
            if range.contains(&label) {
                return true;
            }
        }
        false
    }

    fn outward(&mut self, pending: &[Jump], jump: Jump, stop: usize) -> Result<()> {
        let branch = jump.branch as usize;
        let origin = self.nodes[branch].parent;
        let mut child = origin;
        while child != stop {
            if child == 0 {
                return Err(INVALID);
            }
            let node = self.nodes[child];
            if node.kind == DO {
                self.single(jump, BREAK);
                self.insert(branch, node.parent, node.next);
            }
            child = node.parent;
        }
        // A jump in the middle of an arm can be bypassed by an earlier
        // transfer to a later label in that same arm. That path must still
        // fall through into the proposed else body.
        let try_else = self.nodes[branch].inst == BRANCH
            && self.nodes[branch].next == 0
            && self.nodes[origin].kind == IF;
        while self.nodes[branch].parent != stop {
            let block = self.nodes[branch].parent;
            if block == 0 {
                return Err(INVALID);
            }
            self.enclose(
                block,
                IF,
                jump.condition as usize,
                self.nodes[branch].next,
                0,
            )?;
            let parent = self.nodes[block].parent;
            let next = self.nodes[block].next;
            let child = if self.nodes[next].kind == ELSE {
                next
            } else {
                block
            };
            self.insert(branch, parent, self.nodes[child].next);
            // An unconditional jump may use an else instead of a skip guard,
            // unless this would force another pending jump to introduce a loop.
            if try_else && child == origin {
                let label = jump.label as usize;
                let end = if self.nodes[label].parent == parent && jump.is_loop == 0 {
                    label
                } else {
                    0
                };
                let first = self.nodes[branch].next;
                if !self.has_goto_into(pending, child, parent, first, end) {
                    let other = self.enclose(parent, ELSE, 0, first, end)?;
                    if other != 0 {
                        self.insert(branch, parent, self.nodes[other].next);
                    }
                }
            }
        }
        Ok(())
    }

    fn guard_entry(&mut self, block: usize, guard: usize, either: bool) {
        let old = self.nodes[block].left;
        if self.nodes[old].kind == CONSTANT {
            self.combine(block, if either { OR } else { AND }, guard);
            return;
        }
        // A jump may bypass the definition of the original condition. Set a
        // temporary on both paths and evaluate the old condition only on the
        // ordinary path, after the preceding skip guard has been inserted.
        self.emit(TEMP, 0, 0, 0);
        let result = self.new_node(OTHER, 0, 0, 0);
        let test = if either { self.inverse(result) } else { result };
        let evaluate = self.block(IF, test);
        let load = self.assign(result, old);
        self.insert(load, evaluate, 0);
        let init = self.assign(result, guard);
        let parent = self.nodes[block].parent;
        self.insert(init, parent, block);
        self.insert(evaluate, parent, block);
        self.condition(block, result);
    }

    fn inward(&mut self, jump: Jump) -> Result<()> {
        let branch = jump.branch as usize;
        let cond = jump.condition as usize;
        let mut block = self.nodes[branch].parent;
        let path = self.path(block, self.nodes[jump.label as usize].parent)?;
        for child in path.into_iter().rev() {
            let mut end = child;
            let mut entry = None;
            match self.nodes[child].kind {
                IF if !self.contains(self.nodes[child].left, OR, cond)? => {
                    entry = Some((child, cond, true));
                }
                ELSE => {
                    end = self.matching_if(child)?;
                    let guard = self.inverse(cond);
                    if !self.contains(self.nodes[end].left, AND, guard)? {
                        entry = Some((end, guard, false));
                    }
                }
                _ => {}
            }
            self.enclose(block, IF, cond, self.nodes[branch].next, end)?;
            if let Some((target, guard, either)) = entry {
                self.guard_entry(target, guard, either);
            }
            self.insert(branch, child, self.nodes[child].first);
            block = child;
        }
        Ok(())
    }

    pub(crate) fn eliminate(&mut self, jumps: &[Jump]) -> Result<()> {
        for index in (0..jumps.len()).rev() {
            let mut jump = jumps[index];
            let branch = jump.branch as usize;
            let label = jump.label as usize;
            let mut from = self.nodes[branch].parent;
            let mut to = self.nodes[label].parent;
            if from == 0 {
                return Err(INVALID);
            }
            let pending = &jumps[..=index];
            let common = self.common_ancestor(from, to);
            if common != from && common != to {
                from = common;
                self.outward(pending, jump, from)?;
                let prev = self.nodes[branch].prev;
                if self.nodes[prev].kind == ELSE {
                    to = self.nodes[label].parent;
                    if self.inside(prev, to) || self.inside(to, prev) {
                        jump.is_loop = 1;
                        self.emit(LOOP_FLAG, index, 1, 0);
                    }
                }
            }
            if from != to {
                if self.inside(from, to) {
                    self.outward(pending, jump, to)?;
                } else if self.inside(to, from) {
                    if jump.is_loop != 0 {
                        self.lift(jump)?;
                        jump.is_loop = 0;
                        self.emit(LOOP_FLAG, index, 0, 0);
                    }
                    self.inward(jump)?;
                }
            }
            let node = self.nodes[branch];
            if jump.is_loop != 0 {
                self.do_while(jump, label)?;
            } else {
                self.enclose(node.parent, IF, jump.condition as usize, node.next, label)?;
            }
            self.detach(branch);
            self.emit(REMOVE, branch, 0, 0);
        }
        Ok(())
    }
}

fn plan(rows: &[Row], jumps: &[Jump]) -> Result<Vec<Edit>> {
    let mut tree = Tree::load(rows, jumps)?;
    tree.eliminate(jumps)?;
    tree.edits.ok_or(INVALID)
}

/// Return an edit count, even if the caller needs to retry with more room.
/// No partial plan is written. Negative values denote invalid graphs.
///
/// # Safety
/// The caller pins disjoint buffers of `count` rows, `length` jumps and
/// `capacity` writable edits for this call. No pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_goto(
    rows: *const Row,
    count: i32,
    jumps: *const Jump,
    length: i32,
    edits: *mut Edit,
    capacity: i32,
) -> i32 {
    if rows.is_null()
        || jumps.is_null()
        || edits.is_null()
        || !rows.is_aligned()
        || !jumps.is_aligned()
        || !edits.is_aligned()
        || count < 2
        || length < 1
        || capacity < 0
    {
        return INVALID;
    }
    // SAFETY: The caller pins the readable arrays for the specified lengths.
    let (rows, jumps) = unsafe {
        (
            std::slice::from_raw_parts(rows, count as usize),
            std::slice::from_raw_parts(jumps, length as usize),
        )
    };
    match plan(rows, jumps) {
        Err(status) => status,
        Ok(plan) => {
            let Ok(size) = i32::try_from(plan.len()) else {
                return INVALID;
            };
            if size <= capacity {
                // SAFETY: The disjoint, writable output has capacity for all edits.
                unsafe {
                    edits.copy_from_nonoverlapping(plan.as_ptr(), plan.len());
                }
            }
            size
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JUMP: Jump = Jump {
        branch: 2,
        label: 3,
        condition: 4,
        is_loop: 0,
    };

    fn row(kind: i32, first: u32, next: u32) -> Row {
        Row {
            kind,
            first,
            next,
            ..Row::default()
        }
    }

    fn function() -> Vec<Row> {
        vec![
            Row::default(),
            row(4, 2, 0),
            Row {
                inst: BRANCH,
                ..row(OP, 0, 5)
            },
            row(ASSIGN, 0, 0),
            row(OTHER, 0, 0),
        ]
    }

    #[test]
    fn inward_guard_paths_and_capacity() {
        assert_eq!(size_of::<Row>(), 24);
        assert_eq!(size_of::<Jump>(), 16);
        assert_eq!(size_of::<Edit>(), 16);
        for depth in 1..=256 {
            let mut rows = function();
            let mut locals = 0;
            for i in 0..depth {
                let first = if i + 1 == depth { 3 } else { 6 + i };
                let left = if (depth + i) % 3 == 0 {
                    5 + depth
                } else {
                    locals += 1;
                    4
                };
                rows.push(Row {
                    left,
                    ..row(IF, first, 0)
                });
            }
            rows.push(row(CONSTANT, 0, 0));
            // Each variable condition gets a temporary with two assignments.
            // Constants instead add an OR, condition update and branch move.
            let expected = 10 * locals + 3 * (depth - locals) + 1;
            let canary = Edit {
                kind: -1,
                a: 0,
                b: 0,
                c: 0,
            };
            let mut output = vec![canary; expected as usize + 1];
            let run = |edits: &mut [Edit]| {
                // SAFETY: Disjoint slices and one readable jump, lengths given exactly.
                unsafe {
                    feo_ryu_goto(
                        rows.as_ptr(),
                        rows.len() as i32,
                        &JUMP,
                        1,
                        edits.as_mut_ptr(),
                        edits.len() as i32,
                    )
                }
            };
            assert_eq!(run(&mut output[..expected as usize - 1]), expected as i32);
            assert!(output.iter().all(|&e| e == canary));
            assert_eq!(run(&mut output), expected as i32);
            assert_eq!(output[expected as usize], canary);
            let count = |kind| output.iter().filter(|e| e.kind == kind).count() as u32;
            assert_eq!(count(TEMP), locals);
            assert_eq!(count(SET), 2 * locals);
            assert_eq!(count(COMBINE), depth - locals);
            assert_eq!(count(REMOVE), 1);
        }
    }

    #[test]
    fn disjoint_deep_subtrees_are_walked_iteratively() {
        let mut rows = function();
        rows[1].first = 5;
        rows[2].next = 0;
        let depth = 4096;
        // Each side of the common ancestor consists of a chain of While
        // blocks. There is no intervening statement to guard.
        for leaf in [2, 3] {
            for level in 0..depth {
                let first = if level + 1 == depth {
                    leaf
                } else {
                    rows.len() as u32 + 1
                };
                let next = if level == 0 && leaf == 2 {
                    5 + depth
                } else {
                    0
                };
                rows.push(row(WHILE, first, next));
            }
        }
        let edits = plan(&rows, &[JUMP]).unwrap();
        assert_eq!(edits.len(), 2 * depth as usize + 1);
        assert!(edits[..edits.len() - 1].iter().all(|e| e.kind == INSERT));
        assert_eq!(edits.last().unwrap().kind, REMOVE);
    }

    #[test]
    fn crossing_loops_and_reusing_an_existing_loop() {
        let mut rows = function();
        rows[1].first = 5;
        rows[2].next = 0;
        rows.extend([row(DO, 6, 3), row(DO, 2, 0)]);
        let edits = plan(&rows, &[JUMP]).unwrap();
        assert_eq!(
            edits
                .iter()
                .filter(|e| e.kind == NEW_OP && e.a == BREAK as u32)
                .count(),
            2
        );
        // The label starts the loop and the branch ends it. No continue is
        // needed when the loop already uses exactly the branch flag.
        rows[5] = Row {
            left: 4,
            ..row(DO, 3, 0)
        };
        rows[3].next = 2;
        let back = Jump { is_loop: 1, ..JUMP };
        let edits = plan(&rows, &[back]).unwrap();
        assert!(!edits.iter().any(|e| e.kind == NEW_OP));
        rows[5].left = 6;
        rows[6] = Row {
            inst: OR,
            left: 4,
            right: 4,
            ..row(BINARY, 0, 0)
        };
        let edits = plan(&rows, &[back]).unwrap();
        assert!(
            edits
                .iter()
                .any(|e| e.kind == NEW_OP && e.a == CONTINUE as u32)
        );
        assert!(!edits.iter().any(|e| e.kind == COMBINE));
    }

    #[test]
    fn preceding_jump_prevents_else_around_its_target() {
        let mut rows = function();
        rows[1].first = 6;
        rows[2].next = 0;
        rows.extend([
            row(OTHER, 0, 0),
            row(IF, 7, 8),
            row(OP, 0, 2),
            row(ASSIGN, 0, 3),
        ]);
        let prior = Jump {
            branch: 7,
            label: 8,
            condition: 5,
            is_loop: 0,
        };
        let has_else = |jumps: &[Jump]| plan(&rows, jumps).unwrap().iter().any(|e| e.kind == ELSE);
        assert!(has_else(&[JUMP]));
        assert!(!has_else(&[prior, JUMP]));
        // A trailing label inside the then arm can still be reached by
        // another jump. The rest of that path must execute both arms.
        rows[2].next = rows.len() as u32;
        rows.push(row(ASSIGN, 0, 0));
        assert!(!plan(&rows, &[JUMP]).unwrap().iter().any(|e| e.kind == ELSE));
    }

    #[test]
    fn matching_inverse_retains_use_without_extra_block() {
        let mut rows = function();
        rows.extend([
            Row {
                left: 6,
                ..row(IF, 0, 3)
            },
            Row {
                inst: NOT,
                left: 4,
                ..row(OP, 0, 0)
            },
        ]);
        assert_eq!(
            plan(&rows, &[JUMP]),
            Ok(vec![
                Edit {
                    kind: INVERT,
                    a: 4,
                    b: 0,
                    c: 0
                },
                Edit {
                    kind: REMOVE,
                    a: 2,
                    b: 0,
                    c: 0
                },
            ])
        );
    }

    #[test]
    fn malformed_links_and_missing_if() {
        let mut rows = function();
        rows.push(row(ELSE, 3, 0));
        assert_eq!(plan(&rows, &[JUMP]), Err(UNPAIRED_ELSE));
        for bad in [
            row(IF, 1, 0),
            row(IF, 5, 0),
            row(IF, 3, 3),
            row(IF, 6, 0),
            row(IF, 0, 0),
        ] {
            rows[5] = bad;
            assert_eq!(plan(&rows, &[JUMP]), Err(INVALID));
        }
        rows[5] = Row {
            left: 6,
            ..row(IF, 3, 0)
        };
        rows.push(Row {
            inst: OR,
            left: 6,
            right: 5,
            ..row(BINARY, 0, 0)
        });
        assert_eq!(plan(&rows, &[JUMP]), Err(INVALID));
        let mut output = Edit {
            kind: 0,
            a: 0,
            b: 0,
            c: 0,
        };
        let target = std::ptr::from_mut(&mut output);
        let r = rows.as_ptr();
        let j = std::ptr::from_ref(&JUMP);
        // SAFETY: Null and misaligned spans are rejected before any dereference.
        unsafe {
            for (a, b, c) in [
                (std::ptr::null(), j, target),
                (r, std::ptr::null(), target),
                (r, j, std::ptr::null_mut()),
                (r.wrapping_byte_add(1), j, target),
                (r, j.wrapping_byte_add(1), target),
                (r, j, target.wrapping_byte_add(1)),
            ] {
                assert_eq!(feo_ryu_goto(a, 7, b, 1, c, 1), INVALID);
            }
        }
    }
}
