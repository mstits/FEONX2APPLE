// SPDX-License-Identifier: MIT
//! AstOptimizer.cs from Ryujinx.Graphics.Shader/StructuredIr (nxnative).
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.
//!
//! Preserve node identity, including detached users still present in a
//! local's Uses set. No managed pointer or recursive walk is needed.
use std::{borrow::Cow, collections::VecDeque};

const IF: u32 = 1;
const ELSE: u32 = 2;
const ELSE_IF: u32 = 3;
const MAIN: u32 = 4;
const WHILE: u32 = 5;
const ASSIGN: u32 = 6;
const OP: u32 = 7;
const OPERAND: u32 = 9;
const CONSTANT: u32 = OPERAND + 1;
const LOCAL: u32 = OPERAND + 4;
const UNDEFINED: u32 = OPERAND + 6;
const COPY: i32 = 53;

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Row {
    kind: u32,
    value: i32, // instruction, or definition count (-1 for address taken)
    offset: u32,
    count: u32,
}

impl Row {
    fn edges(self) -> std::ops::Range<usize> {
        self.offset as usize..self.offset as usize + self.count as usize
    }
    fn slots(self) -> std::ops::Range<usize> {
        let start = self.offset as usize;
        match self.kind {
            0..=WHILE => start..start + 1, // block condition
            ASSIGN => start + 1..start + 2,
            OP => self.edges(),
            _ => 0..0,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Edit {
    target: u32,
    slot: i32,
    value: u32,
}

#[derive(Default, Clone, Copy)]
struct Properties {
    movable: bool,
    effect: bool,
}

/// The native SPIR-V producer must preserve the evaluation point of
/// non-movable operations when the Metal backend inlines expressions.
pub(crate) fn movable(inst: i32) -> bool {
    operation(inst).movable
}

fn operation(inst: i32) -> Properties {
    let op = inst & 0xffff;
    // Pinned Instruction enum. Loads, derivatives, calls, atomics and unknown
    // operations must keep their original evaluation point.
    let movable = matches!(
        op,
        1..=2                // Absolute, Add
        | 15..=23           // BitCount through BitwiseOr
        | 28..=30           // Ceiling and clamps
        | 32..=54           // Comparisons, select, conversions, Copy, Cosine
        | 58 | 61           // Divide, ExponentB2
        | 64..=68           // Bit search, Floor, FusedMultiplyAdd
        | 70..=73           // Half2
        | 78 | 81..=85      // IsNan, LogarithmB2 and boolean operations
        | 89..=90           // Maxima
        | 92..=101          // Minima through ReciprocalSquareRoot
        | 103..=106         // Round and shifts
        | 111..=112 | 114   // Sine, SquareRoot, Subtract
        | 119..=122 | 133   // Truncate, unpack, extract, HyperbolicTangent
    );
    // Atomic*, Call, ImageStore, ImageAtomic and Store.
    Properties {
        movable,
        effect: matches!(op, 3..=12 | 27 | 76 | 77 | 113),
    }
}

// The only substitutions allowed are single-definition, non-addressed
// locals -> movable, effect-free expressions. These preserve both properties,
// so one bottom-up evaluation suffices even for a long chain of substitutions.
fn properties(rows: &[Row], edges: &[u32]) -> Result<Vec<Properties>, i32> {
    let mut props = vec![Properties::default(); rows.len()];
    let mut state = vec![0u8; rows.len()];
    let mut stack = Vec::new();
    for root in 0..rows.len() {
        if state[root] == 2 {
            continue;
        }
        stack.push((root, false));
        while let Some((id, exit)) = stack.pop() {
            let row = rows[id];
            if exit {
                let mut p = operation(row.value);
                for &arg in &edges[row.edges()] {
                    let child = props[arg as usize];
                    p.movable &= child.movable;
                    p.effect |= child.effect;
                }
                props[id] = p;
            } else {
                match state[id] {
                    2 => continue,
                    1 => return Err(-1),
                    _ => {}
                }
                if row.kind == OP {
                    state[id] = 1;
                    stack.push((id, true));
                    stack.extend(edges[row.edges()].iter().map(|&i| (i as usize, false)));
                    continue;
                }
                props[id].movable =
                    matches!(row.kind, CONSTANT | UNDEFINED) || row.kind == LOCAL && row.value == 1;
            }
            state[id] = 2;
        }
    }
    Ok(props)
}

fn worth(rows: &[Row], edges: &[u32], source: Row) -> Result<bool, i32> {
    if source.kind != OP {
        return Ok(false);
    }
    match crate::structured::unary(source.value as u32) {
        None => Err(-3),
        Some(-1) => Err(-2),
        Some(1) => {
            let first = *edges[source.edges()].first().ok_or(-3)?;
            Ok(rows[first as usize].kind >= OPERAND || source.value == COPY)
        }
        _ => Ok(false),
    }
}

fn propagate(
    rows: &[Row],
    input: &[u32],
    order: &[usize],
    removed: &mut [bool],
    edits: &mut Vec<Edit>,
) -> Result<(), i32> {
    let props = properties(rows, input)?;
    let mut edges = input.to_vec();
    // Borrow the original use lists until a substitution adds a consumer.
    let mut uses: Vec<Cow<'_, [u32]>> = rows
        .iter()
        .map(|r| {
            if r.kind >= OPERAND {
                Cow::Borrowed(&input[r.edges()])
            } else {
                Cow::default()
            }
        })
        .collect();
    for &assignment in order {
        let start = rows[assignment].offset as usize;
        let dst = edges[start] as usize;
        let source = edges[start + 1];
        let var = rows[dst];
        if var.kind < OPERAND || var.value < 0 {
            continue;
        }
        let expr = rows[source as usize];
        let cheap = uses[dst].len() == 1 || worth(rows, &edges, expr)?;
        if cheap && var.value == 1 && props[source as usize].movable && dst != source as usize {
            // Uses are unique by consumer, even if it references a variable twice.
            for &user in std::mem::take(&mut uses[dst]).iter() {
                let mut changed = false;
                for slot in rows[user as usize].slots() {
                    if edges[slot] as usize == dst {
                        edges[slot] = source;
                        changed = true;
                    }
                }
                if !changed {
                    uses[dst].to_mut().push(user);
                } else if expr.kind == LOCAL {
                    let refs = &mut uses[source as usize];
                    if !refs.contains(&user) {
                        refs.to_mut().push(user);
                    }
                }
            }
        }
        // Removing an assignment only unlinks it. Its operands' Defs and Uses
        // still reference the object, including for subsequent optimizations.
        if var.kind == LOCAL && uses[dst].is_empty() && !props[source as usize].effect {
            removed[assignment] = true;
            edits.push(Edit {
                target: assignment as u32,
                slot: -1,
                value: dst as u32,
            });
        }
    }
    // Coalesce repeated replacements of a given source into one edit.
    for (id, row) in rows.iter().enumerate().skip(1) {
        for (slot, i) in row.slots().enumerate() {
            if edges[i] != input[i] {
                edits.push(Edit {
                    target: id as u32,
                    slot: slot as i32,
                    value: edges[i],
                });
            }
        }
    }
    Ok(())
}

#[derive(Default, Clone, Copy)]
struct Block {
    parent: usize,
    next: usize,
    count: usize,
}

fn clean(rows: &[Row], edges: &[u32], removed: &[bool], flatten: bool, edits: &mut Vec<Edit>) {
    let mut blocks = vec![Block::default(); rows.len()];
    let mut kinds: Vec<u32> = rows.iter().map(|r| r.kind).collect();
    let mut pending = VecDeque::from([1usize]);
    while let Some(id) = pending.pop_front() {
        let children = &edges[rows[id].edges()][1..];
        let mut prev = 0;
        for &child in children {
            let child = child as usize;
            if removed[child] {
                continue;
            }
            blocks[id].count += 1;
            if prev != 0 {
                blocks[prev].next = child;
            }
            if kinds[child] <= WHILE {
                blocks[child].parent = id;
                pending.push_back(child);
            }
            prev = child;
        }
        let Block {
            parent,
            next,
            count,
        } = blocks[id];
        if parent == 0 {
            continue;
        }
        let has_else = next != 0 && kinds[next] == ELSE;
        if count == 0 {
            if kinds[id] == IF && has_else {
                kinds[next] = IF;
                edits.push(Edit {
                    target: next as u32,
                    slot: -3,
                    value: id as u32,
                });
            }
            if matches!(kinds[id], IF | ELSE) {
                blocks[parent].count -= 1;
                edits.push(Edit {
                    target: id as u32,
                    slot: -2,
                    value: 0,
                });
            }
        } else if flatten
            && kinds[id] == IF
            && kinds[parent] == ELSE
            && blocks[parent].count == 1 + usize::from(has_else)
        {
            let grand = blocks[parent].parent;
            blocks[id].parent = grand;
            blocks[grand].count += usize::from(has_else);
            if has_else {
                blocks[next].parent = grand;
                blocks[next].next = blocks[parent].next;
            }
            kinds[id] = ELSE_IF;
            edits.push(Edit {
                target: id as u32,
                slot: -4,
                value: if has_else { next as u32 } else { 0 },
            });
        }
    }
}

fn optimize(rows: &[Row], edges: &[u32], debug: bool, flatten: bool) -> Result<Vec<Edit>, i32> {
    if rows.len() < 2
        || rows[1].kind != MAIN
        || rows[0].kind != 0
        || rows[0].value != 0
        || rows[0].offset != 0
        || rows[0].count != 0
        || edges.iter().any(|&id| id as usize >= rows.len())
    {
        return Err(-1);
    }
    let mut cursor = 0;
    for row in &rows[1..] {
        if row.offset as usize != cursor
            || row.kind > UNDEFINED
            || row.kind <= WHILE && row.count == 0
            || row.kind == ASSIGN && row.count != 2
        {
            return Err(-1);
        }
        cursor += row.count as usize;
        // Null conditions and expression inputs are allowed, but an operand's
        // use set must contain actual AST nodes, never the null sentinel.
        if cursor > edges.len()
            || row.kind >= OPERAND && (row.value < -1 || edges[row.edges()].contains(&0))
        {
            return Err(-1);
        }
    }
    if cursor != edges.len() {
        return Err(-1);
    }
    // Validate the statement tree while collecting depth-first visitation order.
    let mut seen = vec![false; rows.len()];
    let mut stack = vec![1usize];
    let mut order = Vec::new();
    while let Some(id) = stack.pop() {
        if id == 0 || seen[id] {
            return Err(-1);
        }
        seen[id] = true;
        let row = rows[id];
        if row.kind <= WHILE {
            stack.extend(edges[row.edges()][1..].iter().rev().map(|&i| i as usize));
        } else if row.kind == ASSIGN {
            order.push(id)
        }
    }
    let mut edits = Vec::new();
    seen.fill(false);
    if !debug {
        propagate(rows, edges, &order, &mut seen, &mut edits)?;
    }
    clean(rows, edges, &seen, flatten, &mut edits);
    Ok(edits)
}

/// Plan all substitutions, dead assignments and block edits in one call.
///
/// # Safety
/// The caller supplies disjoint, pinned, aligned buffers for `count` rows,
/// `length` edge IDs and `capacity` writable edits. No pointer is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_ast_optimizer(
    rows: *const Row,
    count: i32,
    edges: *const u32,
    length: i32,
    debug: i32,
    flatten: i32,
    output: *mut Edit,
    capacity: i32,
) -> i32 {
    if rows.is_null()
        || edges.is_null()
        || output.is_null()
        || !rows.is_aligned()
        || !edges.is_aligned()
        || !output.is_aligned()
        || count < 2
        || length < 1
        || capacity < 0
    {
        return -1;
    }
    // SAFETY: The caller pins both input slices and guarantees their lengths.
    let (rows, edges) = unsafe {
        (
            std::slice::from_raw_parts(rows, count as usize),
            std::slice::from_raw_parts(edges, length as usize),
        )
    };
    match optimize(rows, edges, debug != 0, flatten != 0) {
        Err(status) => status,
        Ok(edits) if edits.len() <= capacity as usize => {
            // SAFETY: The entire plan fits in the separate caller-owned buffer.
            unsafe { output.copy_from_nonoverlapping(edits.as_ptr(), edits.len()) }
            edits.len() as i32
        }
        _ => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: u32, value: i32, offset: u32, count: u32) -> Row {
        Row {
            kind,
            value,
            offset,
            count,
        }
    }
    fn edit(target: u32, slot: i32, value: u32) -> Edit {
        Edit {
            target,
            slot,
            value,
        }
    }

    #[test]
    fn abi_and_shared_expression_propagation() {
        assert_eq!(size_of::<Row>(), 16);
        assert_eq!(size_of::<Edit>(), 12);
        // local = Op(const); Add(local, local). One consumer, two slots.
        let mut rows = [
            Row::default(),
            row(MAIN, 0, 0, 3),
            row(ASSIGN, 0, 3, 2),
            row(OP, 2, 5, 2),
            row(LOCAL, 1, 7, 1),
            row(OP, 0, 8, 1),
            row(CONSTANT, 0, 9, 0),
        ];
        let edges = [0, 2, 3, 4, 5, 4, 4, 3, 6];
        for flags in 0..4 {
            for op in 1..142 {
                rows[5].value = op | (flags << 16);
                let mut buf = [edit(99, 99, 99); 4];
                let run = |buffer: &mut [Edit]| {
                    // SAFETY: The slices describe initialized disjoint stack buffers.
                    unsafe {
                        feo_ryu_ast_optimizer(
                            rows.as_ptr(),
                            rows.len() as i32,
                            edges.as_ptr(),
                            edges.len() as i32,
                            0,
                            1,
                            buffer.as_mut_ptr(),
                            buffer.len() as i32,
                        )
                    }
                };
                if operation(op).movable {
                    assert_eq!(run(&mut buf[..2]), -1);
                    assert_eq!(buf, [edit(99, 99, 99); 4]);
                    assert_eq!(run(&mut buf), 3);
                    assert_eq!(
                        buf,
                        [
                            edit(2, -1, 4),
                            edit(3, 0, 5),
                            edit(3, 1, 5),
                            edit(99, 99, 99)
                        ]
                    );
                } else {
                    assert_eq!(run(&mut buf), 0);
                }
                assert!(optimize(&rows, &edges, true, true).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn nested_effects_address_and_liveness() {
        // local = Negate(op(const)); local unused
        let mut rows = [
            Row::default(),
            row(MAIN, 0, 0, 2),
            row(ASSIGN, 0, 2, 2),
            row(LOCAL, 1, 4, 0),
            row(OP, 98, 4, 1),
            row(OP, 0, 5, 1),
            row(CONSTANT, 0, 6, 0),
        ];
        let edges = [0, 2, 3, 4, 5, 6];
        for inst in [3, 12, 27, 76, 77, 113] {
            rows[5].value = inst | 0x10000;
            assert_eq!(optimize(&rows, &edges, false, false), Ok(vec![]));
        }
        for inst in [1, 55, 79, 116, 133] {
            rows[5].value = inst;
            assert_eq!(
                optimize(&rows, &edges, false, false),
                Ok(vec![edit(2, -1, 3)])
            );
        }
        rows[3].value = -1;
        assert_eq!(optimize(&rows, &edges, false, false), Ok(vec![]));
    }

    #[test]
    fn cleanup_is_breadth_first_even_in_debug_mode() {
        // if {} else { if { statement } else {} } -- inversion changes
        // the parent kind before the inner candidate is visited.
        let mut rows = [
            Row::default(),
            row(MAIN, 0, 0, 3),
            row(IF, 0, 3, 1),
            row(ELSE, 0, 4, 3),
            row(IF, 0, 7, 2),
            row(ELSE, 0, 9, 1),
            row(OP, 27, 10, 0),
        ];
        let edges = [0, 2, 3, 0, 0, 4, 5, 0, 6, 0];
        assert_eq!(
            optimize(&rows, &edges, true, true),
            Ok(vec![edit(3, -3, 2), edit(2, -2, 0), edit(5, -2, 0)])
        );
        rows[2].kind = WHILE;
        assert_eq!(
            optimize(&rows, &edges, true, true),
            Ok(vec![edit(4, -4, 5), edit(5, -2, 0)])
        );
        assert_eq!(
            optimize(&rows, &edges, true, false),
            Ok(vec![edit(5, -2, 0)])
        );
    }

    #[test]
    fn invalid_abi_input_is_rejected_before_writing() {
        let mut rows = [Row::default(), row(MAIN, 0, 0, 2), row(LOCAL, 1, 2, 1)];
        let edges = [0, 2, 0];
        assert_eq!(optimize(&rows, &edges, false, true), Err(-1));
        rows[0].offset = u32::MAX;
        assert_eq!(optimize(&rows, &edges, false, true), Err(-1));
        let mut buf = [edit(42, 42, 42)];
        let r = rows.as_ptr();
        let e = edges.as_ptr();
        let out = buf.as_mut_ptr();
        // SAFETY: Invalid pointers must be rejected without a dereference.
        unsafe {
            for (a, b, c) in [
                (r.wrapping_byte_add(1), e, out),
                (r, e.wrapping_byte_add(1), out),
                (r, e, out.wrapping_byte_add(1)),
                (std::ptr::null(), e, out),
                (r, std::ptr::null(), out),
                (r, e, std::ptr::null_mut()),
            ] {
                assert_eq!(feo_ryu_ast_optimizer(a, 3, b, 3, 0, 1, c, 1), -1);
            }
        }
        assert_eq!(buf, [edit(42, 42, 42)]);
    }

    #[test]
    fn malformed_links_and_cycles_rejected() {
        let rows = [Row::default(), row(MAIN, 0, 0, 2), row(OP, 1, 2, 1)];
        for edges in [
            &[0, 1, 0][..],
            &[0, 3, 0],
            &[0, 2, 2],
            &[0, 2],
            &[0, 2, 0, 0],
        ] {
            assert_eq!(optimize(&rows, edges, false, true), Err(-1));
        }
    }
}
