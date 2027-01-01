// SPDX-License-Identifier: MIT
//! Structured control flow for SPIR-V. Adapted from Ryujinx.Graphics.Shader/
//! StructuredIr/{StructuredProgramContext,GotoElimination,LoopExitCohort}.cs
//! and CodeGen/Spirv/SpirvGenerator.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;
use crate::{cohort, goto, scopes};
use std::ops::Range;

const MAIN: i32 = 4;
const ROOT: usize = 1;
const LABEL: u32 = 248;
const JUMP: u32 = 249;
const BRANCH: u32 = 250;
const SWITCH: u32 = 251;
const KILL: u32 = 252;
const LOOP_MERGE: u32 = 246;
const SELECTION_MERGE: u32 = 247;

#[derive(Clone, Copy, Debug)]
struct Edge {
    target: usize,
    op: i32,
}

#[derive(Debug)]
struct Block {
    // Includes explicit returns and discards. The branch, if any, is at end.
    ops: Range<usize>,
    edge: Option<Edge>,
}

fn label(inst: &Inst) -> Result<i32> {
    match inst.dst.as_slice() {
        [V::Label(id)] => Ok(*id),
        _ => bail!("missing branch label for IR opcode {}", inst.op),
    }
}

/// Split at labels and all terminators, then discard unreachable code (including
/// detached cycles). Dense block numbers are in program order, so a surviving
/// fall-through edge always leads to the next block.
fn blocks(code: &[Inst]) -> Result<Vec<Block>> {
    ensure!(code.len() < i32::MAX as usize, "IR function too large");
    let mut labels = HashMap::new();
    let mut starts = vec![0];
    for (i, inst) in code.iter().enumerate() {
        match inst.op {
            op::MARK_LABEL => {
                if starts.last() != Some(&i) {
                    starts.push(i);
                }
                let id = label(inst)?;
                ensure!(
                    labels.insert(id, starts.len() - 1).is_none(),
                    "duplicate IR label {id}"
                );
            }
            op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE | op::RETURN | op::DISCARD => {
                starts.push(i + 1)
            }
            _ => {}
        }
    }
    let mut graph = Vec::with_capacity(starts.len());
    for (i, &start) in starts.iter().enumerate() {
        let mut end = starts.get(i + 1).copied().unwrap_or(code.len());
        let first = start + usize::from(start < end && code[start].op == op::MARK_LABEL);
        let mut edge = None;
        if first < end {
            let inst = &code[end - 1];
            if matches!(
                inst.op,
                op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE
            ) {
                end -= 1;
                let id = label(inst)?;
                let target = *labels
                    .get(&id)
                    .with_context(|| format!("undefined IR label {id}"))?;
                let taken = if inst.op == op::BRANCH {
                    Some(true)
                } else {
                    let [condition] = inst.src.as_slice() else {
                        bail!("missing predicate for branch to label {id}");
                    };
                    condition
                        .constant()
                        .map(|v| (v != 0) == (inst.op == op::BRANCH_IF_TRUE))
                };
                if target != i + 1 && taken != Some(false) {
                    edge = Some(Edge {
                        target,
                        op: if taken == Some(true) {
                            op::BRANCH
                        } else {
                            inst.op
                        },
                    });
                }
            }
        }
        graph.push(Block {
            ops: first..end,
            edge,
        });
    }
    let mut live = vec![false; graph.len()];
    let mut stack = vec![0];
    while let Some(i) = stack.pop() {
        if std::mem::replace(&mut live[i], true) {
            continue;
        }
        let block = &graph[i];
        if let Some(edge) = block.edge {
            stack.push(edge.target);
            if edge.op == op::BRANCH {
                continue;
            }
        }
        if i + 1 < graph.len()
            && !code[block.ops.clone()]
                .last()
                .is_some_and(|i| matches!(i.op, op::RETURN | op::DISCARD))
        {
            stack.push(i + 1);
        }
    }
    let mut next = 0;
    let mut map = vec![0; graph.len()];
    for (i, &used) in live.iter().enumerate() {
        if used {
            map[i] = next;
            next += 1;
        }
    }
    let mut i = 0;
    graph.retain_mut(|block| {
        let keep = live[i];
        if keep && let Some(edge) = &mut block.edge {
            edge.target = map[edge.target];
            if edge.target == map[i] + 1 {
                block.edge = None;
            }
        }
        i += 1;
        keep
    });
    Ok(graph)
}

// The goto arena reserves OTHER with inst=0 for a generated boolean local.
// Nonzero OTHER nodes index the original IR (one-based). A branch is an
// expression leaf reading src[0]; all other instructions are statements.
fn condition(tree: &mut goto::Tree, block: &Block, skip: bool) -> usize {
    let op = block.edge.unwrap().op;
    if op == op::BRANCH {
        return tree.new_node(goto::CONSTANT, if skip { 0 } else { -1 }, 0, 0);
    }
    let source = tree.new_node(goto::OTHER, block.ops.end as i32 + 1, 0, 0);
    if (op == op::BRANCH_IF_TRUE) == skip {
        tree.inverse(source)
    } else {
        source
    }
}

fn flag(tree: &mut goto::Tree, reset: &mut usize) -> usize {
    if *reset == 0 {
        let temp = tree.new_node(goto::OTHER, 0, 0, 0);
        let zero = tree.new_node(goto::CONSTANT, 0, 0, 0);
        *reset = tree.assign(temp, zero);
    }
    tree.nodes[*reset].left
}

fn insert_reset(tree: &mut goto::Tree, parent: usize, reset: usize, index: usize) {
    tree.insert(reset, parent, 0);
    if index != 0 {
        let row = tree.nodes[reset];
        let init = tree.assign(row.left, row.right);
        tree.insert(init, ROOT, tree.nodes[ROOT].first);
    }
}

// The scope planner represents nested single-entry loops. A branch into a
// loop body from before its header, or two back edges whose intervals cross,
// requires a dispatcher: replacing either by a conditional continue would
// run part of the other loop on the wrong path.
fn crosses_loops(graph: &[Block]) -> bool {
    let mut spans = vec![(usize::MAX, 0); graph.len()];
    for (i, block) in graph.iter().enumerate() {
        if let Some(edge) = block.edge {
            let (entry, end) = &mut spans[edge.target];
            if edge.target <= i {
                *end = i + 1;
            } else {
                *entry = (*entry).min(i);
            }
        }
    }
    let mut loops = Vec::new();
    for (i, (entry, end)) in spans.into_iter().enumerate() {
        while loops.last().is_some_and(|&(_, limit)| limit == i) {
            loops.pop();
        }
        if let Some(&(head, limit)) = loops.last()
            && (entry < head || end > limit)
        {
            return true;
        }
        if end != 0 {
            loops.push((i, end));
        }
    }
    false
}

fn structure(graph: &[Block]) -> Option<goto::Tree> {
    if crosses_loops(graph) {
        return None;
    }
    let mut rows = vec![scopes::Row::default(); graph.len()];
    // The scope pass needs only back edges. Prefix sums let every header
    // borrow its predecessor slice without one allocation per loop.
    let mut reserve = 2;
    for (i, block) in graph.iter().enumerate() {
        reserve += block.ops.len();
        rows[i].target = block.edge.map_or(-1, |edge| edge.target as i32);
        if let Some(edge) = block.edge {
            reserve += 2;
            if edge.target <= i {
                rows[edge.target].end += 1;
            }
        }
    }
    let mut total = 0;
    for row in &mut rows {
        let count = row.end;
        row.end = total;
        total += count;
    }
    let mut edges = vec![0; total as usize];
    for (i, block) in graph.iter().enumerate() {
        if let Some(edge) = block.edge
            && edge.target <= i
        {
            let end = &mut rows[edge.target].end;
            edges[*end as usize] = i as i32;
            *end += 1;
        }
    }
    scopes::plan(&mut rows, &edges)?;

    let mut tree = goto::Tree::new(reserve);
    let mut current = tree.block(MAIN, 0);
    let mut jumps = Vec::new();
    let mut labels = vec![0; graph.len()];
    for (i, (row, block)) in rows.iter().zip(graph).enumerate() {
        for _ in 0..row.pops {
            current = tree.nodes[current].parent;
        }
        // A forward branch lands outside a loop. Additional back edges to
        // this label reset just inside the header instead.
        if labels[i] != 0 {
            insert_reset(&mut tree, current, labels[i], i);
        }
        if row.tail >= 0 {
            let test = condition(&mut tree, &graph[row.tail as usize], false);
            let child = tree.block(goto::DO, test);
            tree.insert(child, current, 0);
            current = child;
        }
        if row.reset != 0 && labels[i] == 0 {
            flag(&mut tree, &mut labels[i]);
            insert_reset(&mut tree, current, labels[i], i);
        }
        for idx in block.ops.clone() {
            let stmt = tree.new_node(goto::OTHER, idx as i32 + 1, 0, 0);
            tree.insert(stmt, current, 0);
        }
        match row.edge {
            scopes::NONE => {}
            scopes::IF => {
                let test = condition(&mut tree, block, true);
                let child = tree.block(goto::IF, test);
                tree.insert(child, current, 0);
                current = child;
            }
            scopes::FORWARD | scopes::BACKWARD => {
                let reset = &mut labels[row.target as usize];
                let dest = flag(&mut tree, reset);
                let test = condition(&mut tree, block, false);
                let assign = tree.assign(dest, test);
                tree.insert(assign, current, 0);
                let branch = tree.new_node(goto::OP, block.edge?.op, 0, 0);
                tree.insert(branch, current, 0);
                jumps.push(goto::Jump {
                    branch: branch as u32,
                    label: *reset as u32,
                    condition: dest as u32,
                    is_loop: i32::from(row.edge == scopes::BACKWARD),
                });
            }
            _ => return None,
        }
    }
    tree.eliminate(&jumps).ok()?;
    Some(tree)
}

fn subgroup_calls(functions: &[Function]) -> std::collections::HashSet<i32> {
    let indices: HashMap<_, _> = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.id, i as i32))
        .collect();
    let mut rows = Vec::new();
    for (index, function) in functions.iter().enumerate() {
        for inst in &function.ops {
            let value = if inst.op == op::CALL {
                let Some(id) = inst
                    .src
                    .first()
                    .and_then(|v| v.constant())
                    .and_then(|n| indices.get(&n))
                else {
                    continue;
                };
                *id
            } else if cohort::subgroup(inst.op) {
                -1
            } else {
                continue;
            };
            rows.push(cohort::Row {
                owner: index as i32,
                kind: inst.op,
                value,
            });
            if value == -1 {
                break;
            }
        }
    }
    let mut flags = vec![0; functions.len()];
    cohort::subgroup_functions(&rows, &mut flags);
    functions
        .iter()
        .zip(flags)
        .filter_map(|(f, flag)| (flag != 0).then_some(f.id))
        .collect()
}

/// A reduction after a jump out of a loop belongs to the lanes taking that
/// jump together. The arena's fresh guard locals never alias a shader register
/// or a call argument, so only generated expressions can read those guards.
fn loop_exit_cohort(tree: &mut goto::Tree, code: &[Inst], functions: &[Function]) -> Result<()> {
    if !tree.nodes[1..].iter().any(|n| n.kind == goto::DO)
        || !tree.nodes.iter().any(|n| n.kind == goto::ASSIGN)
    {
        return Ok(());
    }
    let callees = if code.iter().any(|i| i.op == op::CALL) {
        subgroup_calls(functions)
    } else {
        Default::default()
    };
    if callees.is_empty() && !code.iter().any(|i| cohort::subgroup(i.op)) {
        return Ok(());
    }

    let mut rows = Vec::new();
    let mut ids = Vec::new();
    let mut locals = HashMap::new();
    let mut stack = vec![(-1, ROOT)];
    while let Some((owner, id)) = stack.pop() {
        let node = tree.nodes[id];
        let here = rows.len() as i32;
        let (kind, value) = match node.kind {
            _ if id == 0 => (cohort::OTHER, 0),
            MAIN | goto::DO | goto::IF | goto::ELSE => {
                let mut child = node.last;
                while child != 0 {
                    stack.push((here, child));
                    child = tree.nodes[child].prev;
                }
                stack.push((here, node.left));
                (node.kind, 0)
            }
            goto::OTHER if node.inst == 0 => (cohort::BOOL, *locals.entry(id).or_insert(here)),
            goto::OTHER => {
                let inst = &code[node.inst as usize - 1];
                let subgroup = inst.op == op::CALL
                    && inst
                        .src
                        .first()
                        .and_then(|v| v.constant())
                        .is_some_and(|id| callees.contains(&id));
                (
                    if subgroup {
                        cohort::SUBGROUP_CALL
                    } else {
                        cohort::OP
                    },
                    inst.op,
                )
            }
            goto::CONSTANT => (cohort::CONST, node.inst),
            _ => {
                if node.right != 0 {
                    stack.push((here, node.right));
                }
                if node.left != 0 {
                    stack.push((here, node.left));
                }
                (
                    if node.kind == goto::ASSIGN {
                        cohort::ASSIGN
                    } else {
                        cohort::OP
                    },
                    node.inst,
                )
            }
        };
        ids.push(id);
        rows.push(cohort::Row { owner, kind, value });
    }
    cohort::relocate(&rows, |edit| {
        let target = ids[edit.target as usize];
        let label = ids[edit.label as usize];
        let guard = ids[edit.break_if as usize];
        let exit = tree.nodes[guard].first;
        let mut child = tree.nodes[target].first;
        while child != 0 {
            let next = tree.nodes[child].next;
            if child != label {
                tree.insert(child, guard, exit);
            }
            child = next;
        }
        if edit.remove_break != 0 {
            tree.detach(exit);
        }
        tree.insert(label, tree.nodes[target].parent, target);
        tree.detach(target);
    })
    .context("invalid structured shader loop")?;
    Ok(())
}

#[derive(Default)]
struct Predicates {
    variables: HashMap<usize, u32>,
    work: Vec<(usize, bool)>,
    results: Vec<u32>,
}

impl Predicates {
    fn prepare(&mut self, backend: &mut Backend<'_>, nodes: &[goto::Node], code: &[Inst]) {
        for n in nodes {
            // Else formation can remove the last read of an exit flag.
            // Suppress both its storage and the now-dead assignments.
            let left = if n.kind == goto::ASSIGN { 0 } else { n.left };
            for id in [left, n.right] {
                let source = nodes[id];
                if source.kind == goto::OTHER && source.inst == 0 {
                    self.variables.entry(id).or_insert_with(|| {
                        let ty = backend.m.ty(BOOL);
                        let ptr = backend.ptr_ty(7, ty);
                        let init = backend.m.constant(BOOL, 0);
                        backend.m.variable(ptr, Some(init))
                    });
                }
            }
        }
        // A synthesized continue can bypass the definition of a back-edge
        // predicate. Such values cannot remain block-local SSA names.
        if !self.variables.is_empty() {
            for i in code {
                if matches!(i.op, op::BRANCH_IF_FALSE | op::BRANCH_IF_TRUE) {
                    backend.values.indirect(i.src[0]);
                }
            }
        }
    }

    // Goto elimination can produce deep chains of combined conditions.
    // Evaluate in postorder without consuming the host call stack.
    fn evaluate(
        &mut self,
        backend: &mut Backend<'_>,
        nodes: &[goto::Node],
        code: &[Inst],
        id: usize,
    ) -> Result<u32> {
        self.work.push((id, false));
        while let Some((index, ready)) = self.work.pop() {
            let n = nodes[index];
            let value = match n.kind {
                goto::CONSTANT => backend.m.constant(BOOL, n.inst as u32),
                goto::OTHER if n.inst == 0 => backend.op(61, BOOL, &[self.variables[&index]]),
                goto::OTHER => backend.get(code[n.inst as usize - 1].src[0], BOOL)?,
                goto::OP | goto::BINARY if !ready => {
                    self.work.push((index, true));
                    if n.right != 0 {
                        self.work.push((n.right, false));
                    }
                    self.work.push((n.left, false));
                    continue;
                }
                goto::OP if n.inst == op::LOGICAL_NOT => {
                    backend.op(168, BOOL, &[self.results.pop().unwrap()])
                }
                goto::BINARY => {
                    let rhs = self.results.pop().unwrap();
                    let lhs = self.results.pop().unwrap();
                    let opcode = match n.inst {
                        op::LOGICAL_AND => 167,
                        op::LOGICAL_OR => 166,
                        _ => bail!("invalid compound shader condition"),
                    };
                    backend.op(opcode, BOOL, &[lhs, rhs])
                }
                _ => bail!("invalid shader condition"),
            };
            self.results.push(value);
        }
        Ok(self.results.pop().unwrap())
    }
}

enum Scope {
    Selection {
        other: Option<(u32, usize)>,
    },
    Loop {
        header: u32,
        latch: u32,
        test: usize,
    },
}

struct Frame {
    scope: Scope,
    merge: u32,
    next: usize,
}

impl Backend<'_> {
    // True means that this instruction already terminated the SPIR-V block.
    fn statement(&mut self, inst: &Inst) -> Result<bool> {
        match inst.op {
            op::RETURN => self.return_op(Some(inst))?,
            op::DISCARD => self.m.emit(KILL, &[]),
            op::MARK_LABEL => return Ok(false),
            _ => {
                self.instruction(inst)?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn body(&mut self, code: &[Inst]) -> Result<()> {
        if !code
            .iter()
            .any(|i| matches!(i.op, op::BRANCH..=op::BRANCH_IF_TRUE))
        {
            for inst in code {
                if self.statement(inst)? {
                    return Ok(());
                }
            }
            return self.return_op(None);
        }
        let graph = blocks(code)?;
        let Some(mut tree) = structure(&graph) else {
            return self.dispatch(code, &graph);
        };
        loop_exit_cohort(&mut tree, code, &self.ctx.functions)?;
        self.structured(code, &tree.nodes)
    }

    fn structured(&mut self, code: &[Inst], nodes: &[goto::Node]) -> Result<()> {
        use crate::spv_blocks::{LOOP_START, SELECT_ELSE, SELECT_PARENT, feo_ryu_spv_flow};

        let mut predicates = Predicates::default();
        predicates.prepare(self, nodes, code);
        let mut stack: Vec<Frame> = Vec::new();
        let mut at = nodes[ROOT].first;
        let mut terminated = false;
        loop {
            if at == 0 || terminated {
                let Some(mut frame) = stack.pop() else {
                    return if terminated {
                        Ok(())
                    } else {
                        self.return_op(None)
                    };
                };
                match &mut frame.scope {
                    Scope::Selection { other } => {
                        if !terminated {
                            self.m.emit(JUMP, &[frame.merge]);
                        }
                        if let Some((label, first)) = other.take() {
                            self.m.emit(LABEL, &[label]);
                            terminated = false;
                            at = first;
                            stack.push(frame);
                            continue;
                        }
                    }
                    Scope::Loop {
                        header,
                        latch,
                        test,
                    } => {
                        if !terminated {
                            self.m.emit(JUMP, &[*latch]);
                        }
                        self.m.emit(LABEL, &[*latch]);
                        let value = predicates.evaluate(self, nodes, code, *test)?;
                        self.m.emit(BRANCH, &[value, *header, frame.merge]);
                    }
                }
                self.m.emit(LABEL, &[frame.merge]);
                terminated = false;
                at = frame.next;
                continue;
            }

            let n = nodes[at];
            at = n.next;
            match n.kind {
                goto::OTHER if n.inst != 0 => {
                    terminated = self.statement(&code[n.inst as usize - 1])?
                }
                goto::ASSIGN => {
                    if let Some(&dest) = predicates.variables.get(&n.left) {
                        let value = predicates.evaluate(self, nodes, code, n.right)?;
                        self.m.emit(62, &[dest, value]);
                    }
                }
                goto::OP if matches!(n.inst, op::LOOP_BREAK | op::LOOP_CONTINUE) => {
                    let target = stack
                        .iter()
                        .rev()
                        .find_map(|frame| match frame.scope {
                            Scope::Loop { latch, .. } => Some(if n.inst == op::LOOP_BREAK {
                                frame.merge
                            } else {
                                latch
                            }),
                            _ => None,
                        })
                        .context("loop transfer outside shader loop")?;
                    self.m.emit(JUMP, &[target]);
                    terminated = true;
                }
                goto::IF | goto::DO => {
                    let entry = self.m.id();
                    let merge = self.m.id();
                    let action = feo_ryu_spv_flow(0, n.kind, nodes[at].kind, 0);
                    let scope = match action {
                        SELECT_PARENT | SELECT_ELSE => {
                            let value = predicates.evaluate(self, nodes, code, n.left)?;
                            let other = (action == SELECT_ELSE).then(|| {
                                let alternative = nodes[at];
                                at = alternative.next;
                                (self.m.id(), alternative.first)
                            });
                            self.m.emit(SELECTION_MERGE, &[merge, 0]);
                            self.m.emit(
                                BRANCH,
                                &[value, entry, other.map_or(merge, |(label, _)| label)],
                            );
                            Scope::Selection { other }
                        }
                        LOOP_START => {
                            let header = self.m.id();
                            let latch = self.m.id();
                            self.m.emit(JUMP, &[header]);
                            self.m.emit(LABEL, &[header]);
                            self.m.emit(LOOP_MERGE, &[merge, latch, 0]);
                            self.m.emit(JUMP, &[entry]);
                            Scope::Loop {
                                header,
                                latch,
                                test: n.left,
                            }
                        }
                        _ => bail!("invalid structured block"),
                    };
                    self.m.emit(LABEL, &[entry]);
                    stack.push(Frame {
                        scope,
                        merge,
                        next: at,
                    });
                    at = n.first;
                }
                _ => bail!("unresolved shader jump"),
            }
        }
    }

    // An irreducible graph may have multiple entries into a loop body. Route
    // those blocks through one structured loop. Each case executes the IR
    // once, selects the next block, and rejoins at a single continue target.
    fn dispatch(&mut self, code: &[Inst], graph: &[Block]) -> Result<()> {
        let word = self.m.ty(U32);
        let ptr = self.ptr_ty(7, word);
        let zero = self.m.constant(U32, 0);
        let pc = self.m.variable(ptr, Some(zero));
        let header = self.m.id();
        let select = self.m.id();
        let latch = self.m.id();
        let end = self.m.id();
        self.m.emit(JUMP, &[header]);
        self.m.emit(LABEL, &[header]);
        let current = self.op(61, U32, &[pc]);
        let size = self.m.constant(U32, graph.len() as u32);
        let valid = self.op(176, BOOL, &[current, size]); // OpULessThan
        self.m.emit(LOOP_MERGE, &[end, latch, 0]);
        self.m.emit(BRANCH, &[valid, select, end]);
        self.m.emit(LABEL, &[select]);
        self.cases(code, graph, current, pc, 0)?;
        self.m.emit(JUMP, &[latch]);
        self.m.emit(LABEL, &[latch]);
        self.m.emit(JUMP, &[header]);
        self.m.emit(LABEL, &[end]);
        self.return_op(None)
    }

    fn cases(
        &mut self,
        code: &[Inst],
        graph: &[Block],
        current: u32,
        pc: u32,
        base: u32,
    ) -> Result<()> {
        let next = self.m.id();
        // OpSwitch has a 16-bit word count including the opcode, selector
        // and default. Split large tables without linear chains of tests.
        if graph.len() > (u16::MAX as usize - 3) / 2 {
            let (lower, upper) = graph.split_at(graph.len() / 2);
            let split = base + lower.len() as u32;
            let limit = self.m.constant(U32, split);
            let test = self.op(176, BOOL, &[current, limit]);
            let low = self.m.id();
            let high = self.m.id();
            self.m.emit(SELECTION_MERGE, &[next, 0]);
            self.m.emit(BRANCH, &[test, low, high]);
            for (label, part, start) in [(low, lower, base), (high, upper, split)] {
                self.m.emit(LABEL, &[label]);
                self.cases(code, part, current, pc, start)?;
                self.m.emit(JUMP, &[next]);
            }
            self.m.emit(LABEL, &[next]);
            return Ok(());
        }
        // The header already bounds-checked the selector. The default must
        // be inside this selection, never the surrounding loop merge.
        let mut cases = Vec::with_capacity(2 * graph.len() + 2);
        cases.extend([current, next]);
        for i in 0..graph.len() {
            cases.extend([base + i as u32, self.m.id()]);
        }
        self.m.emit(SELECTION_MERGE, &[next, 0]);
        self.m.emit(SWITCH, &cases);
        for (i, block) in graph.iter().enumerate() {
            self.m.emit(LABEL, &[cases[2 * i + 3]]);
            let mut closed = false;
            for inst in &code[block.ops.clone()] {
                closed = self.statement(inst)?;
            }
            if closed {
                continue;
            }
            let fallthrough = self.m.constant(U32, base + i as u32 + 1);
            let dest = if let Some(edge) = block.edge {
                let target = self.m.constant(U32, edge.target as u32);
                if edge.op == op::BRANCH {
                    target
                } else {
                    let pred = self.get(code[block.ops.end].src[0], BOOL)?;
                    let args = if edge.op == op::BRANCH_IF_TRUE {
                        [pred, target, fallthrough]
                    } else {
                        [pred, fallthrough, target]
                    };
                    self.op(169, U32, &args)
                }
            } else {
                fallthrough
            };
            self.m.emit(62, &[pc, dest]);
            self.m.emit(JUMP, &[next]);
        }
        self.m.emit(LABEL, &[next]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Execute just the scalar operations and transfers emitted by the
    // fixtures below. Recording every accumulator update catches extra work
    // on a taken edge even when a later store would obscure the error.
    fn trace(words: &[u32]) -> Vec<i32> {
        let mut values = vec![0_i32; words[3] as usize];
        let mut ops = Vec::new();
        let mut body = &words[5..];
        let mut labels = vec![0; values.len()];
        while !body.is_empty() {
            let n = (body[0] >> 16) as usize;
            let op = body[0] & 0xffff;
            let args = &body[1..n];
            if op == 248 {
                labels[args[0] as usize] = ops.len()
            }
            ops.push((op, args));
            body = &body[n..];
        }
        let mut result = Vec::new();
        let mut pc = 0;
        for _ in 0..100000 {
            let (op, a) = ops[pc];
            pc += 1;
            let get = |i: usize| values[a[i] as usize];
            match op {
                41 => values[a[1] as usize] = 1,
                42 => values[a[1] as usize] = 0,
                43 => values[a[1] as usize] = a[2] as i32,
                59 if a.len() == 4 => values[a[1] as usize] = get(3),
                61 | 124 => values[a[1] as usize] = get(2),
                62 => values[a[0] as usize] = get(1),
                128 => {
                    let sum = get(2).wrapping_add(get(3));
                    result.push(sum);
                    if result.len() == 32 {
                        return result;
                    }
                    values[a[1] as usize] = sum;
                }
                166 => values[a[1] as usize] = get(2) | get(3),
                167 => values[a[1] as usize] = get(2) & get(3),
                168 => values[a[1] as usize] = i32::from(get(2) == 0),
                169 => values[a[1] as usize] = if get(2) != 0 { get(3) } else { get(4) },
                171 => values[a[1] as usize] = i32::from(get(2) != get(3)),
                173 => values[a[1] as usize] = i32::from(get(2) > get(3)),
                176 => values[a[1] as usize] = i32::from((get(2) as u32) < get(3) as u32),
                249 => pc = labels[a[0] as usize],
                250 => pc = labels[a[if get(0) != 0 { 1 } else { 2 }] as usize],
                251 => {
                    pc = labels[a[2..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .find(|case| case[0] as i32 == get(0))
                        .map_or(a[1], |case| case[1]) as usize]
                }
                252 | 253 => return result,
                17 | 14 | 15 | 16 | 19 | 20 | 21 | 22 | 32 | 33 | 54 | 56 | 59 | 246 | 247
                | 248 => {}
                _ => panic!("unhandled op {op}"),
            }
        }
        panic!("bad loop");
    }

    // The independent reference follows the original labels directly.
    // A 32-update prefix also covers intentional nonterminating guest loops.
    fn fixture(seed: &mut u32) -> (Vec<Inst>, Vec<i32>) {
        let mut next = || {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *seed >> 8
        };
        let n = (next() % 16 + 2) as i32;
        let mut acc = (next() % 100) as i32;
        let mut ops = vec![Inst::new(op::COPY, [gpr(0)], [V::Const(acc)])];
        let mut rules = Vec::new();
        for i in 0..n {
            let threshold = (next() % 1500) as i32;
            ops.push(Inst::new(op::MARK_LABEL, [V::Label(i)], []));
            ops.push(Inst::new(op::ADD, [gpr(0)], [gpr(0), V::Const(100 + i)]));
            ops.push(Inst::new(
                op::COMPARE_GREATER,
                [V::Local(i + 1)],
                [gpr(0), V::Const(threshold)],
            ));
            let kind = next() % 6;
            let target = (next() % (n as u32 + 1)) as i32;
            rules.push((threshold, kind, target));
            let op = match kind {
                0 | 1 => continue,
                2 => op::BRANCH,
                3 => op::BRANCH_IF_FALSE,
                _ => op::BRANCH_IF_TRUE,
            };
            ops.push(Inst::new(
                op,
                [V::Label(target)],
                if op == op::BRANCH {
                    vec![]
                } else {
                    vec![V::Local(i + 1)]
                },
            ));
        }
        ops.push(Inst::new(op::MARK_LABEL, [V::Label(n)], []));
        ops.push(Inst::new(op::RETURN, [], []));
        let mut expected = Vec::new();
        let mut i = 0;
        while i < n && expected.len() < 32 {
            let (threshold, kind, target) = rules[i as usize];
            acc += 100 + i;
            expected.push(acc);
            let take = match kind {
                0 | 1 => false,
                2 => true,
                3 => acc <= threshold,
                _ => acc > threshold,
            };
            i = if take { target } else { i + 1 };
        }
        (ops, expected)
    }

    fn translate(ops: Vec<Inst>) -> Result<Vec<u32>> {
        let ctx = Context {
            functions: vec![Function {
                ops,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut backend = Backend::new(&ctx);
        let f = &ctx.functions[0];
        backend.signature(f)?;
        backend.function(f)?;
        backend.m.finish()
    }

    #[test]
    fn crossing_jumps_preserve_each_visited_block() {
        // Include two cases where a jump to the middle of the then arm
        // must still fall through past a later unconditional jump.
        let mut seed = 0x6a11_007f;
        for i in 0..1024 {
            if i == 1022 {
                seed = 0x9491_7b02;
            } else if i == 1023 {
                seed = 0x1ee7_0fd9;
            }
            let before = seed;
            let (ops, expected) = fixture(&mut seed);
            let words = translate(ops).unwrap();
            assert_eq!(trace(&words), expected, "case {i}, seed {before:#x}");
        }
    }

    #[test]
    fn constants_and_terminal_edges_prune_unreachable_blocks() {
        for i in 0..256 {
            let label = V::Label(-1000 - i);
            let branch = if i & 1 == 0 {
                op::BRANCH_IF_FALSE
            } else {
                op::BRANCH_IF_TRUE
            };
            let value = if i & 2 == 0 { 0 } else { -1 };
            let ops = vec![
                Inst::new(branch, [label], [V::Const(value)]),
                Inst::new(op::ADD, [gpr(0)], [V::Const(0), V::Const(i)]),
                Inst::new(op::RETURN, [], []),
                Inst::new(op::ADD, [gpr(0)], [V::Const(0), V::Const(42)]),
                Inst::new(op::MARK_LABEL, [label], []),
                Inst::new(op::ADD, [gpr(0)], [V::Const(1), V::Const(i)]),
            ];
            let words = translate(ops).unwrap();
            assert_eq!(trace(&words), [i + i32::from(matches!(i & 3, 0 | 3))]);
            assert!(!words.contains(&((4 << 16) | BRANCH)));
        }
    }

    #[test]
    fn invalid_labels_and_missing_predicates_fail_before_emission() {
        for i in -128..128 {
            let label = V::Label(i);
            let mark = Inst::new(op::MARK_LABEL, [label], []);
            let branch = Inst::new(op::BRANCH, [label], []);
            assert!(blocks(&[branch.clone(), mark.clone(), mark.clone()]).is_err());
            assert!(blocks(&[branch]).is_err());
            assert!(blocks(&[mark, Inst::new(op::BRANCH_IF_TRUE, [label], [])]).is_err());
        }
    }

    // S2R reads one thread coordinate. ISETP captures its comparison before
    // STS and MOV replace the value. The backwards BRA must use the old
    // predicate, so nonmatching lanes run the loop exactly twice.
    fn loop_program(i: u64, ampere: bool) -> Vec<u8> {
        let threshold = i % 32;
        let test = if i & 1 == 0 { 5 } else { 2 }; // NE or EQ with inverted BRA
        let axis = 0x21 + i % 3;
        if ampere {
            let instructions = [
                (0x919, axis << 8),
                (0x80c | threshold << 32, 7 << 20 | 7 << 23 | test << 12),
                (0x388 | 255 << 24 | (i * 4) << 40, 0xc800),
                (0x802 | threshold << 32, 0xf00),
                (0x947 | 0xffff_ffc0 << 32, 0x3ffff | (i & 1) << 26),
                (0x94d, 7 << 23),
            ];
            instructions
                .into_iter()
                .flat_map(|(lo, hi)| [lo | 7 << 12, hi | 0x000f_ea00_0000_0000])
                .flat_map(u64::to_le_bytes)
                .collect()
        } else {
            let schedule = 0x001f_8000_fc00_07e0;
            [
                schedule,
                0xf0c8_0000_0007_0000 | axis << 20,
                0x3660_0000_0007_0007 | test << 49 | 7 << 39 | threshold << 20,
                0xef5c_0000_0007_ff00 | (i * 4) << 20,
                schedule,
                0x0100_0000_0007_f000 | threshold << 20,
                0xe240_0000_0000_000f | 0xff_ffd8 << 20 | (i & 1) << 19,
                0xe300_0000_0007_000f,
            ]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect()
        }
    }

    #[test]
    fn both_decoders_keep_the_dynamic_loop_and_its_continue_target() -> Result<()> {
        for arch in ["sm50", "sm86"] {
            for index in 0..256 {
                let code = loop_program(index, arch == "sm86");
                let job = serde_json::json!({
                    "stage":"cs", "arch":arch, "local":[index+1,1,1],
                    "shared":4096, "debug":index.is_multiple_of(3), "tex":{}, "img":{}
                });
                let (ctx, words) = crate::translate(&job, &code, Default::default(), false)?;
                assert!(ctx.notes.is_empty());
                let mut body = &words[5..];
                let (mut current, mut head, mut latch, mut merge) = (0, 0, 0, 0);
                let mut counts = [0; 3];
                while let Some(&header) = body.first() {
                    let (inst, next) = body.split_at((header >> 16) as usize);
                    match header & 0xffff {
                        LABEL => current = inst[1],
                        LOOP_MERGE => {
                            (head, merge, latch) = (current, inst[1], inst[2]);
                            assert_ne!(merge, latch);
                            counts[0] += 1;
                        }
                        BRANCH => {
                            assert_eq!((current, inst[2], inst[3]), (latch, head, merge));
                            counts[1] += 1;
                        }
                        JUMP => counts[2] += 1,
                        SWITCH | SELECTION_MERGE => {
                            panic!("unexpected dispatch for {arch} loop {index}")
                        }
                        _ => {}
                    }
                    body = next;
                }
                assert_eq!(counts, [1, 1, 3]);
            }
        }
        Ok(())
    }

    #[test]
    fn exit_reductions_follow_the_lanes_that_took_the_break() -> Result<()> {
        for i in 0..256 {
            // A call can reach a subgroup instruction through a generated
            // helper with a negative ID. Keep an arithmetic-only control case.
            let subgroup = i & 1 == 0;
            let terminal = i & 2 != 0;
            let functions = [
                Function {
                    id: i + 1,
                    ops: vec![Inst::new(op::CALL, [], [V::Const(-2 - i)])],
                    ..Default::default()
                },
                Function {
                    id: -2 - i,
                    ops: vec![Inst::new(
                        if subgroup { op::VOTE_ANY } else { op::COPY },
                        [gpr(0)],
                        [pred(i % 7)],
                    )],
                    ..Default::default()
                },
            ];
            let code = [
                Inst::new(op::BRANCH_IF_TRUE, [V::Label(i)], [pred(0)]),
                Inst::new(op::CALL, [], [V::Const(i + 1)]),
                Inst::new(if terminal { op::RETURN } else { op::COMMENT }, [], []),
            ];
            let mut tree = goto::Tree::new(16);
            let root = tree.block(MAIN, 0);
            let mut reset = 0;
            let temp = flag(&mut tree, &mut reset);
            let init = tree.assign(temp, tree.nodes[reset].right);
            tree.insert(init, root, 0);
            let yes = tree.new_node(goto::CONSTANT, -1, 0, 0);
            let body = tree.block(goto::DO, yes);
            tree.insert(body, root, 0);
            let pred = tree.new_node(goto::OTHER, 1, 0, 0);
            let set = tree.assign(temp, pred);
            tree.insert(set, body, 0);
            let guard = tree.block(goto::IF, temp);
            tree.insert(guard, body, 0);
            let exit = tree.new_node(goto::OP, op::LOOP_BREAK, 0, 0);
            tree.insert(exit, guard, 0);
            let target = tree.block(goto::IF, temp);
            tree.insert(target, root, 0);
            tree.insert(reset, target, 0);
            let call = tree.new_node(goto::OTHER, 2, 0, 0);
            tree.insert(call, target, 0);
            let last = tree.new_node(goto::OTHER, 3, 0, 0);
            tree.insert(last, target, 0);
            loop_exit_cohort(&mut tree, &code, &functions)?;
            assert_eq!(
                tree.nodes[call].parent,
                if subgroup { guard } else { target }
            );
            assert_eq!(tree.nodes[body].next, if subgroup { reset } else { target });
            assert_eq!(tree.nodes[exit].parent == 0, subgroup && terminal);
        }
        Ok(())
    }
}
