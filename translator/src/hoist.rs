// SPDX-License-Identifier: MIT
//! Compute preamble extraction adapted from nxnative's
//! Ryujinx.Graphics.Shader/StructuredIr/FirstStoreHoist.cs.
//! Copyright (c) 2026 seedds and Ryujinx Team and Contributors.
//!
//! Only the first invocation writes these words. Apple GPUs need the host
//! to perform the stores in order before dispatch. Plan every removal before
//! committing any of them, including the check for later first guards.

mod linear;
pub(crate) use linear::extract;

const DEPTH: u32 = 32;
const MAX_STORES: usize = 4;
type Stores = [[i32; 4]; MAX_STORES];

// Node kinds in the managed bridge.
const COMMENT: i32 = 1;
const ASSIGN: i32 = 2;
const BLOCK: i32 = 3;
const OP: i32 = 4;
const OPERAND: i32 = 5;
const CONSTANT: i32 = 6;
const LOCAL: i32 = 7;
const SINGLE: i32 = 8;

// Pinned AstBlockType, StorageKind, IoVariable and Instruction values.
const IF: i32 = 1;
const ELSE: i32 = 2;
const ELSE_IF: i32 = 3;
const INPUT: i32 = 1;
const CBUF: i32 = 5;
const SSBO: i32 = 6;
const CTA: i32 = 6;
const GLOBAL: i32 = 15;
const THREAD: i32 = 36;
const ADD: i32 = 2;
const AND: i32 = 20;
const XOR: i32 = 21;
const NOT: i32 = 22;
const OR: i32 = 23;
const EQ: i32 = 32;
const NE: i32 = 41;
const SELECT: i32 = 42;
const COPY: i32 = 53;
const LOAD: i32 = 79;
const LOGICAL_AND: i32 = 82;
const LOGICAL_NOT: i32 = 84;
const LOGICAL_OR: i32 = 85;
const MUL: i32 = 95;
const NEG: i32 = 98;
const SHL: i32 = 104;
const SHR: i32 = 105;
const USHR: i32 = 106;
const STORE: i32 = 113;
const SUB: i32 = 114;
const MASK: i32 = 0xffff;

#[derive(Clone, Copy, Default)]
struct Node<'a> {
    kind: i32,
    // Block type + condition, opcode + storage, destination + source, or literal.
    a: i32,
    b: i32,
    // Ordered children, source operands, or the uses of a single-def local.
    args: &'a [i32],
}

impl Node<'_> {
    fn literal(self) -> Option<i32> {
        (self.kind == CONSTANT).then_some(self.a)
    }

    fn block(self, ty: i32) -> bool {
        self.kind == BLOCK && self.a == ty
    }

    fn pure_opcode(self) -> bool {
        // The pinned preamble whitelist, grouped by contiguous enum ranges.
        match self.a & MASK {
            LOAD => matches!(self.b, INPUT | CBUF),
            1..=2
            | 15..=23
            | 28..=30
            | 32..=54
            | 58
            | 61
            | 64..=73
            | 78
            | 81..=85
            | 89..=90
            | 92..=101
            | 103..=106
            | 111..=112
            | 114
            | 119..=122
            | 133 => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Local {
    def: Option<i32>,
    first: Option<i32>,
}

struct Pass<'a> {
    sizes: [i32; 3],
    required: u32,
    binding: i32,
    literals: &'a [i32],
    buffers: &'a [[i32; 3]],
    nodes: Vec<Node<'a>>,
    locals: Vec<Local>,
}

fn global(axis: usize) -> u32 {
    0b1001 << axis
}

fn required([x, y, z]: [i32; 3]) -> u32 {
    if x < 1 || y < 1 || z < 1 || [x, y, z] == [1, 1, 1] {
        return 0;
    }
    if y == 1 && z == 1 {
        return global(0);
    }
    // All three workgroup IDs, plus thread IDs along nontrivial axes.
    7 | (u32::from(x > 1) << 3) | (u32::from(y > 1) << 4) | (u32::from(z > 1) << 5)
}

impl<'a> Pass<'a> {
    fn parse(words: &'a [i32]) -> Option<Self> {
        let &[
            x,
            y,
            z,
            binding,
            word_count,
            buffer_count,
            count,
            ref rest @ ..,
        ] = words
        else {
            return None;
        };
        let (literals, rest) = rest.split_at_checked(usize::try_from(word_count).ok()?)?;
        let (descriptors, mut rest) =
            rest.split_at_checked(usize::try_from(buffer_count).ok()?.checked_mul(3)?)?;
        if count <= 0 || count as usize > rest.len() / 4 {
            return None;
        }
        let valid = |id: i32| (0..=count).contains(&id);
        let mut nodes = Vec::with_capacity(count as usize + 1);
        nodes.push(Node::default()); // Null reference.
        for _ in 0..count {
            let &[kind, a, b, len, ref tail @ ..] = rest else {
                return None;
            };
            let (args, tail) = tail.split_at_checked(len as usize)?;
            if !(0..=SINGLE).contains(&kind)
                || (kind == ASSIGN && !valid(a))
                || (matches!(kind, ASSIGN | BLOCK) && !valid(b))
                || !args.iter().copied().all(valid)
            {
                return None;
            }
            nodes.push(Node { kind, a, b, args });
            rest = tail;
        }
        if !rest.is_empty() || nodes[1].kind != BLOCK {
            return None;
        }
        let sizes = [x, y, z];
        Some(Self {
            sizes,
            required: required(sizes),
            binding,
            literals,
            buffers: descriptors.as_chunks::<3>().0,
            locals: vec![Local::default(); nodes.len()],
            nodes,
        })
    }

    fn node(&self, id: i32) -> Node<'a> {
        self.nodes[id as usize]
    }

    fn unwrap(&self, id: i32, depth: u32) -> Node<'a> {
        self.node(self.unwrap_id(id, depth))
    }

    fn unwrap_id(&self, mut id: i32, depth: u32) -> i32 {
        for _ in depth..DEPTH {
            let node = self.node(id);
            if let Some(def) = self.locals[id as usize].def {
                id = def;
            } else if node.kind == OP
                && node.a & MASK == COPY
                && let &[arg] = node.args
            {
                id = arg;
            } else {
                break;
            }
        }
        id
    }

    fn input(&self, node: Node<'_>, variable: i32) -> Option<usize> {
        let &[var, axis] = node.args else { return None };
        if node.kind != OP
            || node.a != LOAD
            || node.b != INPUT
            || self.node(var).literal()? != variable
        {
            return None;
        }
        let axis = self.node(axis).literal()? as usize;
        (axis < 3).then_some(axis)
    }

    // c[1] contains immutable shader literals. Its indices must be constant
    // independently of the first-invocation branch.
    fn load_literal(&self, node: Node<'_>, depth: u32) -> Option<i32> {
        let &[binding, slot, vector, element] = node.args else {
            return None;
        };
        if self.binding < 0
            || node.b != CBUF
            || self.node(binding).literal()? != self.binding
            || self.node(slot).literal()? != 0
        {
            return None;
        }
        let vector = usize::try_from(self.eval(vector, false, depth + 1)?).ok()?;
        let elem = self.eval(element, false, depth + 1)?;
        if !(0..=3).contains(&elem) {
            return None;
        }
        self.literals
            .get(vector.checked_mul(4)? + elem as usize)
            .copied()
    }

    fn eval(&self, id: i32, first: bool, depth: u32) -> Option<i32> {
        if depth >= DEPTH {
            return None;
        }
        let node = if first {
            self.node(id)
        } else {
            self.unwrap(id, depth)
        };
        if node.kind == CONSTANT {
            return Some(node.a);
        }
        if first && matches!(node.kind, LOCAL | SINGLE) {
            let local = self.locals[id as usize];
            return local
                .first
                .or_else(|| self.eval(local.def?, true, depth + 1));
        }
        if node.kind != OP {
            return None;
        }
        let eval = |arg| self.eval(arg, first, depth + 1);
        if first {
            match (node.a & MASK, node.args) {
                (COPY, &[arg]) => return eval(arg),
                (SELECT, &[cond, yes, no]) => {
                    return eval(if self.first(cond, false) {
                        yes
                    } else if self.first(cond, true) {
                        no
                    } else {
                        return None;
                    });
                }
                _ => {}
            }
        }
        match (node.a, node.args) {
            (LOAD, _) => self.load_literal(node, depth),
            (NOT, &[a]) => Some(!eval(a)?),
            (NEG, &[a]) => Some(eval(a)?.wrapping_neg()),
            (op, &[a, b]) => {
                let (a, b) = (eval(a)?, eval(b)?);
                Some(match op {
                    ADD => a.wrapping_add(b),
                    SUB => a.wrapping_sub(b),
                    MUL => a.wrapping_mul(b),
                    AND => a & b,
                    OR => a | b,
                    XOR => a ^ b,
                    SHL => a.wrapping_shl(b as u32),
                    SHR => a.wrapping_shr(b as u32),
                    USHR => (a as u32).wrapping_shr(b as u32) as i32,
                    _ => return None,
                })
            }
            _ => None,
        }
    }

    fn scaled_cta(&self, id: i32, axis: usize, depth: u32) -> bool {
        if depth >= DEPTH {
            return false;
        }
        let node = self.unwrap(id, depth);
        let size = self.sizes[axis];
        if size == 1 && self.input(node, CTA) == Some(axis) {
            return true;
        }
        if node.kind != OP {
            return false;
        }
        let &[a, b] = node.args else { return false };
        let cta = |id| self.input(self.unwrap(id, depth + 1), CTA) == Some(axis);
        let constant = |id| self.eval(id, false, depth + 1);
        match node.a {
            SHL => cta(a) && constant(b).is_some_and(|n| (0..31).contains(&n) && 1 << n == size),
            MUL => (cta(a) && constant(b) == Some(size)) || (cta(b) && constant(a) == Some(size)),
            _ => false,
        }
    }

    fn neg_thread(&self, id: i32, depth: u32) -> Option<usize> {
        if depth >= DEPTH {
            return None;
        }
        let node = self.unwrap(id, depth);
        if node.kind != OP {
            return None;
        }
        let thread = |id| self.input(self.unwrap(id, depth + 1), THREAD);
        let constant = |id| self.eval(id, false, depth + 1);
        match (node.a, node.args) {
            (NEG, &[a]) => thread(a),
            (SUB, &[a, b]) if constant(a) == Some(0) => thread(b),
            (ADD, &[a, b]) => {
                for (arg, one) in [(a, b), (b, a)] {
                    let inv = self.unwrap(arg, depth + 1);
                    if inv.kind == OP
                        && inv.a == NOT
                        && let &[src] = inv.args
                        && constant(one) == Some(1)
                    {
                        return thread(src);
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn zero_expr(&self, id: i32, depth: u32) -> Option<u32> {
        if depth >= DEPTH {
            return None;
        }
        let id = self.unwrap_id(id, depth);
        let node = self.node(id);
        if let Some(axis) = self.input(node, CTA) {
            return Some(1 << axis);
        }
        if let Some(axis) = self.input(node, THREAD) {
            return Some(8 << axis);
        }
        if let Some(axis) = self.input(node, GLOBAL) {
            return Some(global(axis));
        }
        if node.kind != OP {
            return None;
        }
        let &[a, b] = node.args else { return None };
        if node.a == OR {
            return Some(self.zero_expr(a, depth + 1)? | self.zero_expr(b, depth + 1)?);
        }
        if node.a == ADD {
            for (tid, cta) in [(a, b), (b, a)] {
                if let Some(axis) = self.input(self.unwrap(tid, depth + 1), THREAD)
                    && self.scaled_cta(self.unwrap_id(cta, depth + 1), axis, depth + 1)
                {
                    return Some(global(axis));
                }
            }
        }
        (0..3)
            .find(|&axis| self.scaled_cta(id, axis, depth + 1))
            .map(|axis| 1 << axis)
    }

    fn zero_mask(&self, id: i32, negated: bool, depth: u32) -> Option<u32> {
        if depth >= DEPTH {
            return None;
        }
        let node = self.unwrap(id, depth);
        if node.kind != OP {
            return None;
        }
        let d = depth + 1;
        match (node.a, node.args, negated) {
            (LOGICAL_NOT, &[arg], _) => self.zero_mask(arg, !negated, d),
            (LOGICAL_AND, &[a, b], false) | (LOGICAL_OR, &[a, b], true) => {
                Some(self.zero_mask(a, negated, d)? | self.zero_mask(b, negated, d)?)
            }
            (EQ, &[a, b], false) | (NE, &[a, b], true) => {
                for (zero, expr) in [(a, b), (b, a)] {
                    if self.eval(zero, false, d) == Some(0) {
                        return self.zero_expr(expr, d);
                    }
                }
                for (tid, cta) in [(a, b), (b, a)] {
                    if let Some(axis) = self.neg_thread(tid, d)
                        && self.scaled_cta(cta, axis, d)
                    {
                        return Some(global(axis));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn first(&self, id: i32, negated: bool) -> bool {
        self.zero_mask(id, negated, 0)
            .is_some_and(|mask| mask & self.required == self.required)
    }

    fn pure(&self, id: i32, depth: u32) -> bool {
        if depth >= DEPTH {
            return false;
        }
        let node = self.node(id);
        match node.kind {
            OPERAND..=SINGLE => true,
            OP => node.pure_opcode() && node.args.iter().all(|&arg| self.pure(arg, depth + 1)),
            _ => false,
        }
    }

    fn pure_assign(&self, node: Node<'_>) -> bool {
        node.kind == ASSIGN
            && matches!(self.node(node.a).kind, LOCAL | SINGLE)
            && self.pure(node.b, 0)
    }

    fn pure_block(&self, block: Node<'_>) -> bool {
        block.args.iter().all(|&id| {
            let node = self.node(id);
            node.kind == COMMENT || self.pure_assign(node)
        })
    }

    fn assign(&mut self, node: Node<'_>, record_def: bool) {
        let dst = node.a as usize;
        if record_def && self.node(node.a).kind == SINGLE {
            self.locals[dst].def = Some(node.b);
        }
        self.locals[dst].first = self.eval(node.b, true, 0);
    }

    fn apply_assigns(&mut self, block: Node<'_>) {
        for &id in block.args {
            let node = self.node(id);
            if node.kind == ASSIGN {
                self.assign(node, false);
            }
        }
    }

    fn block_members(&self, block: Node<'_>) -> Vec<bool> {
        let mut members = vec![false; self.nodes.len()];
        let mut stack = block.args.to_vec();
        while let Some(id) = stack.pop() {
            if id == 0 || std::mem::replace(&mut members[id as usize], true) {
                continue;
            }
            let node = self.node(id);
            match node.kind {
                ASSIGN => stack.push(node.b),
                OP => stack.extend_from_slice(node.args),
                _ => {}
            }
        }
        members
    }

    fn register(&self, binding: i32) -> Option<i32> {
        // Constants.NxComputeStorage{Base,Stride,Slots}. Later valid entries
        // replace earlier ones for the same binding.
        self.buffers.iter().rev().find_map(|&[slot, cb, offset]| {
            let rel = i64::from(offset) * 4 - 784;
            (slot == binding && cb == 0 && (0..16 * 16).contains(&rel) && rel % 16 == 0)
                .then_some((rel / 16) as i32)
        })
    }

    fn extract(&mut self, block: i32, out: &mut [[i32; 4]]) -> Option<usize> {
        let body = self.node(block);
        let mut members = None;
        let mut saved = Vec::new();
        let mut count = 0;
        for &id in body.args {
            let node = self.node(id);
            match node.kind {
                COMMENT => continue,
                ASSIGN if self.pure_assign(node) && self.node(node.a).kind == SINGLE => {
                    let members = members.get_or_insert_with(|| self.block_members(body));
                    if self
                        .node(node.a)
                        .args
                        .iter()
                        .any(|&use_id| !members[use_id as usize])
                    {
                        return None;
                    }
                    let dst = node.a as usize;
                    saved.push((dst, self.locals[dst]));
                    self.assign(node, true);
                }
                OP if node.a == STORE && node.b == SSBO => {
                    let &[binding, slot, offset, src] = node.args else {
                        return None;
                    };
                    let reg = self.register(self.node(binding).literal()?)?;
                    if self.node(slot).literal()? != 0 {
                        return None;
                    }
                    let word = u16::try_from(self.eval(offset, true, 0)?).ok()?;
                    let value = self.eval(src, true, 0)?;
                    *out.get_mut(count)? = [block, reg, i32::from(word), value];
                    count += 1;
                }
                _ => return None,
            }
        }
        // These definitions do not survive block removal. On any failure
        // the entire pass and its unpublished output are discarded.
        for (dst, old) in saved.into_iter().rev() {
            self.locals[dst] = old;
        }
        (count > 0).then_some(count)
    }

    // Collect *all* remaining definitions before checking any guard. Keep
    // sibling pairing intact across nested blocks and avoid recursive walks.
    fn later_guard(&mut self, tail: &'a [i32]) -> bool {
        let mut stack = vec![tail];
        let mut guards = Vec::new();
        let mut seen = vec![false; self.nodes.len()];
        while let Some((&id, rest)) = stack.pop().and_then(|seq| seq.split_first()) {
            if !rest.is_empty() {
                stack.push(rest);
            }
            let node = self.node(id);
            if node.kind == ASSIGN && self.node(node.a).kind == SINGLE {
                self.locals[node.a as usize].def = Some(node.b);
            } else if node.kind == BLOCK {
                if std::mem::replace(&mut seen[id as usize], true) {
                    return true;
                }
                if matches!(node.a, IF | ELSE_IF) {
                    let has_else = rest
                        .first()
                        .is_some_and(|&next| self.node(next).block(ELSE));
                    guards.push((node.b, has_else));
                }
                if !node.args.is_empty() {
                    stack.push(node.args);
                }
            }
        }
        guards
            .into_iter()
            .any(|(cond, has_else)| self.first(cond, false) || (has_else && self.first(cond, true)))
    }

    fn plan(mut self, output: &mut Stores) -> Option<usize> {
        if self.required == 0 || self.buffers.is_empty() {
            return None;
        }
        let mut count = 0;
        let mut tail = self.node(1).args;
        while let Some((&id, rest)) = tail.split_first() {
            let node = self.node(id);
            if self.pure_assign(node) {
                self.assign(node, true);
            } else if node.block(IF) {
                let first = self.first(node.b, false);
                let next = self.node(rest.first().copied().unwrap_or(0));
                if next.block(ELSE_IF) || (!first && !self.first(node.b, true)) {
                    if first {
                        return None;
                    }
                    break;
                }
                if next.block(ELSE) {
                    if !self.pure_block(node) || !self.pure_block(next) {
                        if first {
                            return None;
                        }
                        break;
                    }
                    self.apply_assigns(if first { node } else { next });
                    tail = &rest[1..];
                    continue;
                }
                if first {
                    if !node.args.is_empty() && self.pure_block(node) {
                        self.apply_assigns(node);
                    } else {
                        count += self.extract(id, &mut output[count..])?;
                    }
                } else if !self.pure_block(node) {
                    break;
                }
            } else if node.kind != COMMENT {
                break;
            }
            tail = rest;
        }
        if count == 0 || (!tail.is_empty() && self.later_guard(tail)) {
            return None;
        }
        Some(count)
    }
}

/// The graph header holds local sizes, c[1] binding and word count, buffer
/// count and node count. Then follow literals, descriptor triples, and
/// one-based node rows (kind, a, b, edge count, edges...). Return -1 on
/// invalid framing, 0 on rejection, or 1..=4 ordered block/reg/word/value
/// rows. Unpublished output stays untouched.
///
/// # Safety
/// The caller pins an aligned input of `words` initialized i32s and a
/// disjoint, writable output of 16 aligned i32s for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_hoist(graph: *const i32, words: i32, output: *mut i32) -> i32 {
    if words < 7 || graph.is_null() || output.is_null() {
        return -1;
    }
    // SAFETY: The managed span is pinned and readable for the supplied length.
    let words = unsafe { std::slice::from_raw_parts(graph, words as usize) };
    let Some(pass) = Pass::parse(words) else {
        return -1;
    };
    let mut stores = [[0; 4]; MAX_STORES];
    let Some(count) = pass.plan(&mut stores) else {
        return 0;
    };
    // SAFETY: At most four rows of four words fit the caller's output.
    unsafe {
        std::ptr::copy_nonoverlapping(stores.as_ptr().cast::<i32>(), output, 4 * count);
    }
    count as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: i32 = 0x12345678;

    fn run(graph: &[i32]) -> (i32, [i32; 16]) {
        let mut output = [CANARY; 18];
        // SAFETY: The input and the 16-word interior of output are disjoint.
        let n =
            unsafe { feo_ryu_hoist(graph.as_ptr(), graph.len() as i32, output[1..].as_mut_ptr()) };
        assert!((-1..=4).contains(&n));
        assert_eq!(output[0], CANARY);
        assert!(
            output[1 + 4 * n.max(0) as usize..]
                .iter()
                .all(|&x| x == CANARY)
        );
        (n, output[1..17].try_into().unwrap())
    }

    // if (global.x == 0) { tmp = c[1][0]; storage[binding][word] = tmp << shift; }
    fn graph(
        reg: i32,
        word: i32,
        value: i32,
        shift: i32,
        stores: usize,
        escape: bool,
        later: bool,
    ) -> Vec<i32> {
        let mut data = vec![8, 1, 1, 23, 1, 1, 17, value, 7, 0, 196 + 4 * reg];
        let mut row = |kind, a, b, args: &[i32]| {
            data.extend([kind, a, b, args.len() as i32]);
            data.extend_from_slice(args);
        };
        row(BLOCK, 4, 0, if later { &[2, 16, 17] } else { &[2] });
        let mut body = vec![10];
        body.extend(std::iter::repeat_n(3, stores));
        row(BLOCK, IF, 4, &body);
        row(OP, STORE, SSBO, &[7, 6, 8, 9]);
        row(OP, EQ, 0, &[5, 6]);
        row(OP, LOAD, INPUT, &[11, 6]);
        row(CONSTANT, 0, 0, &[]);
        row(CONSTANT, 7, 0, &[]);
        row(CONSTANT, word, 0, &[]);
        row(OP, SHL, 0, &[12, 13]);
        row(ASSIGN, 12, 14, &[]);
        row(CONSTANT, GLOBAL, 0, &[]);
        row(SINGLE, 0, 0, if escape { &[9, 16] } else { &[9] });
        row(CONSTANT, shift, 0, &[]);
        row(OP, LOAD, CBUF, &[15, 6, 6, 6]);
        row(CONSTANT, 23, 0, &[]);
        row(OP, 14, 0, &[]); // barrier ends preamble
        row(BLOCK, ELSE_IF, 4, &[]);
        data
    }

    #[test]
    fn ordered_rows_and_transactional_rejections() {
        for i in 0..512i32 {
            let reg = i % 16;
            let shift = i - 256;
            let word = (i * 65535) / 511;
            let value = i.wrapping_mul(0x33557799);
            let stores = 1 + (i / 16 % 4) as usize;
            let (count, words) = run(&graph(reg, word, value, shift, stores, false, false));
            assert_eq!(count, stores as i32);
            for row in &words.as_chunks::<4>().0[..stores] {
                assert_eq!(*row, [2, reg, word, value << (shift & 31)]);
            }
            for rejected in [
                graph(reg, word, value, shift, stores, true, false),
                graph(reg, word, value, shift, stores, false, true),
                graph(reg, word, value, shift, 5, false, false),
                graph(reg, word + 65536, value, shift, stores, false, false),
                graph(reg + 16, word, value, shift, stores, false, false),
            ] {
                assert_eq!(run(&rejected).0, 0);
            }
        }
    }

    #[test]
    fn malformed_graphs_never_publish() {
        let mut data = graph(0, 0, -1, 1, 1, false, false);
        for i in 0..data.len() {
            assert_eq!(run(&data[..i]).0, -1);
        }
        for index in [4, 5, 6, 11, 13, 14, 15] {
            let old = std::mem::replace(&mut data[index], -1);
            assert_eq!(run(&data).0, -1);
            data[index] = old;
        }
        data.push(0);
        assert_eq!(run(&data).0, -1);
    }

    #[test]
    fn nontrivial_axes_require_local_ids_and_all_workgroups() {
        assert_eq!(required([1, 1, 1]), 0);
        assert_eq!(required([8, 1, 1]), 0b001001);
        assert_eq!(required([1, 7, 1]), 0b010111);
        assert_eq!(required([7, 8, 1]), 0b011111);
        assert_eq!(required([8, 1, 2]), 0b101111);
        assert_eq!(required([8, 9, 5]), 0b111111);
        assert_eq!(required([0, 2, 3]), 0);
    }
}
