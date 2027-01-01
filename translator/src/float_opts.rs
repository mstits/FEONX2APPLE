// SPDX-License-Identifier: MIT
//! SSA float cleanup adapted from Ryujinx.Graphics.Shader's Optimizer.cs
//! and InstEmitAluHelper.cs (Ryujinx Team and Contributors).
//!
//! Preserve the source pass order. Replacing a select changes both the
//! producer seen by later proofs and the uses of its operands. Only after
//! those edits do we share surviving flushes along the dominator tree.

use std::{borrow::Cow, collections::HashMap};

// OperandType, Operand's packed GPR zero, and Instruction are pinned by
// the installer. Do all float classification on the original IEEE bits.
const CONSTANT: i32 = 1;
const CBUF: i32 = 2;
const LOCAL: i32 = 4;
const REGISTER: i32 = 5;
const RZ: i32 = (1 << 24) | 255;
const MIN_NORMAL: i32 = 0x0080_0000;
const INF: i32 = 0x7f80_0000;
const FP: i32 = 1 << 16;
const ABS: i32 = FP | 1;
const ADD: i32 = FP | 2;
const AND: i32 = 20;
const OR: i32 = 23;
const CEIL: i32 = FP | 28;
const CLAMP: i32 = FP | 29;
const EQ: i32 = 32;
const LT: i32 = FP | 37;
const SELECT: i32 = 42;
const S32_TO_F: i32 = 49;
const U32_TO_F: i32 = 51;
const COPY: i32 = 53;
const EXP2: i32 = FP | 61;
const FLOOR: i32 = FP | 67;
const LOG2: i32 = FP | 81;
const MAX: i32 = FP | 89;
const MIN: i32 = FP | 92;
const MUL: i32 = FP | 95;
const NEG: i32 = FP | 98;
const RSQRT: i32 = FP | 101;
const ROUND: i32 = FP | 103;
const SHL: i32 = 104;
const SQRT: i32 = FP | 112;
const TRUNC: i32 = FP | 119;
const UNPACK_HALF: i32 = 121;
const ABS64: i32 = (2 << 16) | 1;
const NEG64: i32 = (2 << 16) | 98;

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Def {
    pub(crate) kind: i32,
    pub(crate) value: i32,
    pub(crate) inst: i32,
    pub(crate) arity: i32,
    pub(crate) a: i32,
    pub(crate) b: i32,
    pub(crate) c: i32,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Block {
    pub(crate) parent: i32,
    pub(crate) end: i32,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Use {
    pub(crate) dest: i32,
    pub(crate) user: i32,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Edit {
    pub(crate) target: i32,
    pub(crate) slot: i32, // -1 for TurnIntoCopy, otherwise the comparison source
    pub(crate) source: i32,
}

impl Def {
    fn literal(self, bits: i32) -> bool {
        self.kind == CONSTANT && self.value == bits
    }

    fn comparison(self) -> bool {
        self.inst & !0xffff == FP && matches!(self.inst & 0xffff, 32..=34 | 37 | 38 | 41)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Proof {
    NonSubnormal,
    NonNegative,
    NoNegativeZero,
}

struct Graph<'a> {
    // Row zero is a sentinel. Candidates occupy rows 1..=blocks.last().end.
    // The bridge groups use edges by candidate. Most lists are read
    // once without any changes, and many functions need no edits at all.
    defs: Cow<'a, [Def]>,
    users: Vec<Cow<'a, [Use]>>,
    edits: Vec<Edit>,
}

impl Graph<'_> {
    fn def(&self, id: i32) -> Def {
        self.defs[id as usize]
    }

    // Each sign modifier restarts the eight-operand copy walk. Track
    // the combined sign transformation without recursive wrapper calls.
    fn bits(&self, mut id: i32) -> Option<i32> {
        let (mut mask, mut xor) = (-1, 0);
        let mut copies = 0;
        for _ in 0..self.defs.len() {
            let d = self.def(id);
            match d.kind {
                CONSTANT => return Some((d.value & mask) ^ xor),
                REGISTER if d.value == RZ => return Some(xor),
                LOCAL => match d.inst {
                    COPY if copies < 7 => copies += 1,
                    ABS | NEG => {
                        copies = 0;
                        if d.inst == ABS {
                            mask = i32::MAX;
                        } else {
                            xor ^= i32::MIN & mask;
                        }
                    }
                    _ => return None,
                },
                _ => return None,
            }
            id = d.a;
        }
        None
    }

    fn normal_nonzero(&self, id: i32) -> bool {
        self.bits(id)
            .is_some_and(|bits| (MIN_NORMAL..=INF).contains(&(bits & i32::MAX)))
    }

    // abs(x) < FLT_MIN ? +0 : y. The operands x and y still need
    // proof of equivalence, which can itself involve nested flushes.
    fn flush_pair(&self, d: Def) -> Option<(i32, i32)> {
        if d.inst != SELECT || !self.def(d.b).literal(0) {
            return None;
        }
        let lt = self.def(d.a);
        let abs = self.def(lt.a);
        (lt.inst == LT && self.def(lt.b).literal(MIN_NORMAL) && abs.inst == ABS)
            .then_some((abs.a, d.c))
    }

    fn same(&self, a: i32, b: i32) -> bool {
        // Walk unary modifiers in place. Only nested flushes introduce
        // additional equivalence tests, so ordinary operands allocate nothing.
        let mut pending = Vec::new();
        let mut pair = Some((a, b, 0));
        while let Some((left, right, depth)) = pair {
            if left == right {
                pair = pending.pop();
                continue;
            }
            let x = self.def(left);
            let y = self.def(right);
            if x.kind == y.kind && matches!(x.kind, REGISTER | CONSTANT | CBUF) {
                if x.value != y.value {
                    return false;
                }
                pair = pending.pop();
                continue;
            }
            if x.inst != y.inst || depth >= self.defs.len() {
                return false;
            }
            pair = match x.inst {
                ABS | NEG | ABS64 | NEG64 => Some((x.a, y.a, depth + 1)),
                SELECT => {
                    let (Some((a, b)), Some((c, d))) = (self.flush_pair(x), self.flush_pair(y))
                    else {
                        return false;
                    };
                    pending.push((b, d, depth + 1));
                    pending.push((c, d, depth + 1));
                    Some((a, b, depth + 1))
                }
                _ => return false,
            };
        }
        true
    }

    fn flush(&self, sel: Def) -> Option<i32> {
        let (x, y) = self.flush_pair(sel)?;
        self.same(x, y).then_some(y)
    }

    fn zero_test(&self, cond: i32) -> Option<i32> {
        let eq = self.def(cond);
        let shl = self.def(eq.a);
        (eq.inst == EQ
            && self.def(eq.b).literal(0)
            && shl.inst == SHL
            && self.def(shl.b).literal(1))
        .then_some(shl.a)
    }

    fn zero_pair(&self, x: i32, op: Def) -> bool {
        (self.bits(op.a) == Some(0) && self.same(x, op.b))
            || (self.bits(op.b) == Some(0) && self.same(x, op.a))
    }

    fn protected_max(&self, sel: Def) -> bool {
        let max = self.def(sel.c);
        max.inst == MAX
            && self.bits(sel.b) == Some(0)
            && self
                .zero_test(sel.a)
                .is_some_and(|x| self.zero_pair(x, max))
    }

    fn prove(&self, id: i32, proof: Proof, depth: u8) -> bool {
        use Proof::*;
        if depth > 8 || id == 0 {
            return false;
        }
        if let Some(bits) = self.bits(id) {
            return match proof {
                NonSubnormal => bits & INF != 0 || bits & i32::MAX == 0,
                NonNegative => (0..=INF).contains(&bits),
                NoNegativeZero => bits != i32::MIN,
            };
        }
        let d = self.def(id);
        if d.kind != LOCAL {
            return false;
        }
        let recurse = |src| self.prove(src, proof, depth + 1);
        let nonnegative = |src| self.prove(src, NonNegative, depth + 1);
        match d.inst {
            COPY => recurse(d.a),
            UNPACK_HALF | FLOOR | CEIL | TRUNC | ROUND | LOG2 => proof == NonSubnormal,
            S32_TO_F | RSQRT => proof != NonNegative,
            U32_TO_F => true,
            ABS => proof != NonSubnormal || recurse(d.a),
            NEG => proof == NonSubnormal && recurse(d.a),
            EXP2 => proof != NonSubnormal,
            SQRT => proof == NonSubnormal || self.prove(d.a, NoNegativeZero, depth + 1),
            MIN | MAX => recurse(d.a) && recurse(d.b),
            CLAMP => {
                let threshold = if proof == NonSubnormal { MIN_NORMAL } else { 1 };
                if let (Some(lo), Some(hi)) = (self.bits(d.b), self.bits(d.c))
                    && (threshold..=INF).contains(&lo)
                    && (lo..=INF).contains(&hi)
                {
                    return true;
                }
                recurse(d.a) && recurse(d.b) && recurse(d.c)
            }
            ADD if proof == NonSubnormal => {
                let normal = |src| {
                    self.bits(src)
                        .is_some_and(|v| (MIN_NORMAL..=INF).contains(&v))
                };
                (normal(d.b) && nonnegative(d.a)) || (normal(d.a) && nonnegative(d.b))
            }
            ADD => nonnegative(d.a) && nonnegative(d.b),
            MUL => {
                proof != NonSubnormal
                    && (self.same(d.a, d.b) || (nonnegative(d.a) && nonnegative(d.b)))
            }
            SELECT => {
                (proof != NonNegative && self.flush(d).is_some())
                    || (proof == NoNegativeZero && self.protected_max(d))
                    || (recurse(d.b) && recurse(d.c))
            }
            _ => false,
        }
    }

    fn matches_pair(&self, pair: Def, op: Def) -> bool {
        (self.same(pair.a, op.a) && self.same(pair.b, op.b))
            || (self.same(pair.a, op.b) && self.same(pair.b, op.a))
    }

    // Raw form compares ((a | b) << 1) == 0. With a +0 operand the
    // integer simplifier has already turned the OR into its other input.
    fn minmax(&self, sel: Def) -> Result<bool, ()> {
        let Some(x) = self.zero_test(sel.a) else {
            return Ok(false);
        };
        let pair = self.def(x);
        let mm = self.def(sel.c);
        let nonzero = |id| self.bits(id).is_some_and(|bits| bits & i32::MAX != 0);
        let safe = |id| self.prove(id, Proof::NoNegativeZero, 0);
        if pair.inst == OR {
            let and = self.def(sel.b);
            let matched = match mm.inst {
                MIN => sel.b == x,
                MAX => and.inst == AND && self.matches_pair(pair, and),
                _ => false,
            };
            return Ok(matched
                && self.matches_pair(pair, mm)
                && (nonzero(pair.a) || nonzero(pair.b) || (safe(pair.a) && safe(pair.b))));
        }
        // Form B in the pinned pass fetches both sources before testing
        // the min/max opcode. Preserve that failure for unary producers.
        if mm.inst != 0 && mm.arity < 2 {
            return Err(());
        }
        let matched = match mm.inst {
            MIN => self.same(sel.b, x),
            MAX => self.bits(sel.b) == Some(0),
            _ => false,
        };
        Ok(matched && self.zero_pair(x, mm) && (nonzero(x) || safe(x)))
    }

    fn copy(&mut self, target: i32, source: i32) {
        let old = self.def(target);
        self.edits.push(Edit {
            target,
            slot: -1,
            source,
        });
        self.defs.to_mut()[target as usize] = Def {
            kind: old.kind,
            value: old.value,
            inst: COPY,
            arity: 1,
            a: source,
            ..Def::default()
        };
    }

    fn fold_comparisons(&mut self, id: i32, inner: i32) {
        let users = std::mem::take(&mut self.users[id as usize]);
        if users.is_empty() || !users.iter().all(|u| self.def(u.user).comparison()) {
            return;
        }
        if self.prove(inner, Proof::NonSubnormal, 0) {
            self.copy(id, inner);
            return;
        }
        for usage in users.iter() {
            let user = usage.user;
            let cmp = self.def(user);
            if cmp.arity != 2 {
                continue;
            }
            let slot = if cmp.a == id && self.normal_nonzero(cmp.b) {
                self.defs.to_mut()[user as usize].a = inner;
                0
            } else if cmp.b == id && self.normal_nonzero(cmp.a) {
                self.defs.to_mut()[user as usize].b = inner;
                1
            } else {
                continue;
            };
            self.edits.push(Edit {
                target: user,
                slot,
                source: inner,
            });
            if inner > id && (inner as usize) < self.users.len() {
                self.users[inner as usize]
                    .to_mut()
                    .push(Use { dest: inner, user });
            }
        }
    }

    fn fold(&mut self) -> bool {
        for target in 1..self.users.len() {
            let id = target as i32;
            let sel = self.def(id);
            if let Some(inner) = self.flush(sel) {
                self.fold_comparisons(id, inner);
                continue;
            }
            match self.minmax(sel) {
                Ok(false) => continue,
                Ok(true) => self.copy(id, sel.c),
                Err(()) => {
                    self.edits.push(Edit {
                        target: id,
                        slot: -2,
                        source: 0,
                    });
                    return false;
                }
            }
            // Every first-phase copy retains the false arm. If an earlier
            // select consumed a later one, its removed true-arm use no
            // longer blocks comparison-only simplification of that value.
            for source in [sel.a, sel.b] {
                if source > id && source != sel.c && (source as usize) < self.users.len() {
                    self.users[source as usize]
                        .to_mut()
                        .retain(|u| u.user != id);
                }
            }
        }
        true
    }

    fn share_flushes(&mut self, blocks: &[Block]) {
        // Reverse sibling insertion preserves the pinned DFS order. With
        // no entry dominator every block is its own subtree.
        let none = blocks.len();
        let mut first = vec![none; blocks.len()];
        let mut next = vec![none; blocks.len()];
        if blocks[0].parent >= 0 {
            for (i, block) in blocks.iter().enumerate() {
                if block.parent >= 0 && block.parent as usize != i {
                    next[i] = std::mem::replace(&mut first[block.parent as usize], i);
                }
            }
        }
        let mut visited = vec![false; blocks.len()];
        let mut stack = Vec::new();
        let mut added = Vec::new();
        let mut active = HashMap::new();
        for root in 0..blocks.len() {
            if visited[root] {
                continue;
            }
            stack.push((root, None));
            while let Some((block, exit)) = stack.pop() {
                if let Some(checkpoint) = exit {
                    for key in added.drain(checkpoint..) {
                        active.remove(&key);
                    }
                    continue;
                }
                if std::mem::replace(&mut visited[block], true) {
                    continue;
                }
                let checkpoint = added.len();
                let start = if block == 0 { 0 } else { blocks[block - 1].end };
                for id in start + 1..=blocks[block].end {
                    let Some(inner) = self.flush(self.def(id)) else {
                        continue;
                    };
                    let d = self.def(inner);
                    // Unlike SameFloatOperand, even registers compare by
                    // identity here. Only constants and cbufs use value.
                    let value = if matches!(d.kind, CONSTANT | CBUF) {
                        d.value
                    } else {
                        inner
                    };
                    let key = (d.kind, value);
                    match active.entry(key) {
                        std::collections::hash_map::Entry::Occupied(entry) => {
                            self.copy(id, *entry.get())
                        }
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(id);
                            added.push(key);
                        }
                    }
                }
                if added.len() > checkpoint {
                    stack.push((block, Some(checkpoint)));
                }
                let mut child = first[block];
                while child != none {
                    stack.push((child, None));
                    child = next[child];
                }
            }
        }
    }
}

pub(crate) fn optimize(defs: &[Def], blocks: &[Block], uses: &[Use]) -> Option<Vec<Edit>> {
    let n = blocks.last()?.end as usize;
    let valid = |id: i32| (id as usize) < defs.len();
    if n == 0
        || n >= defs.len()
        || defs[0].inst != 0
        || defs
            .iter()
            .any(|d| !valid(d.a) || !valid(d.b) || !valid(d.c))
        || defs[1..=n]
            .iter()
            .any(|d| d.inst != SELECT || d.a == 0 || d.b == 0 || d.c == 0)
    {
        return None;
    }
    let mut prev = 0;
    for block in blocks {
        if block.end < prev || block.parent < -1 || block.parent >= blocks.len() as i32 {
            return None;
        }
        prev = block.end;
    }
    let mut g = Graph {
        defs: Cow::Borrowed(defs),
        users: vec![Cow::Borrowed(&[]); n + 1],
        edits: Vec::new(),
    };
    for group in uses.chunk_by(|x, y| x.dest == y.dest) {
        let id = group[0].dest;
        if id <= 0 || group.iter().any(|u| !valid(u.user)) {
            return None;
        }
        let list = g.users.get_mut(id as usize)?;
        if !list.is_empty() {
            return None;
        }
        *list = Cow::Borrowed(group);
    }
    if g.fold() && n > 1 {
        g.share_flushes(blocks);
    }
    Some(g.edits)
}

/// Return the ordered edit count, or -1 for a malformed snapshot. If
/// capacity is insufficient, leave the output untouched for a retry.
///
/// # Safety
/// Each nonempty input span must be aligned, initialized and readable for
/// the supplied element count. Output must be aligned, uniquely writable
/// for capacity elements and disjoint from all input spans.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_float_opts(
    defs: *const Def,
    length: i32,
    blocks: *const Block,
    count: i32,
    uses: *const Use,
    edges: i32,
    output: *mut Edit,
    capacity: i32,
) -> i32 {
    if length <= 0
        || count <= 0
        || edges < 0
        || capacity < 0
        || defs.is_null()
        || blocks.is_null()
        || (edges > 0 && uses.is_null())
        || (capacity > 0 && output.is_null())
    {
        return -1;
    }
    // SAFETY: all nonempty inputs are pinned, with lengths supplied by
    // the managed caller; the empty edge list may have a null reference.
    let (defs, blocks, uses) = unsafe {
        (
            std::slice::from_raw_parts(defs, length as usize),
            std::slice::from_raw_parts(blocks, count as usize),
            if edges == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(uses, edges as usize)
            },
        )
    };
    let Some(edits) = optimize(defs, blocks, uses) else {
        return -1;
    };
    let Ok(size) = i32::try_from(edits.len()) else {
        return -1;
    };
    if size > 0 && size <= capacity {
        // SAFETY: the caller supplied sufficient exclusive output space.
        unsafe { std::ptr::copy_nonoverlapping(edits.as_ptr(), output, edits.len()) };
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(kind: i32, value: i32) -> Def {
        Def {
            kind,
            value,
            ..Def::default()
        }
    }

    fn op(inst: i32, a: i32, b: i32, c: i32) -> Def {
        let arity = if c != 0 {
            3
        } else if b != 0 {
            2
        } else {
            1
        };
        Def {
            kind: LOCAL,
            inst,
            arity,
            a,
            b,
            c,
            ..Def::default()
        }
    }

    fn flush(defs: &mut Vec<Def>, target: usize, src: i32) {
        let base = defs.len() as i32;
        defs.extend([
            leaf(CONSTANT, 0),
            leaf(CONSTANT, MIN_NORMAL),
            op(ABS, src, 0, 0),
            op(LT, base + 2, base + 1, 0),
        ]);
        defs[target] = op(SELECT, base + 3, base, src);
    }

    fn edits(defs: &[Def], blocks: &[Block], uses: &[Use]) -> Vec<(i32, i32, i32)> {
        optimize(defs, blocks, uses)
            .unwrap()
            .into_iter()
            .map(|edit| (edit.target, edit.slot, edit.source))
            .collect()
    }

    #[test]
    fn comparisons_distinguish_zeros_subnormals_infinities_and_nan() {
        let block = [Block { parent: 0, end: 1 }];
        for cmp in [32, 33, 34, 37, 38, 41] {
            for bits in [
                0,
                1,
                MIN_NORMAL - 1,
                MIN_NORMAL,
                INF - 1,
                INF,
                INF + 1,
                i32::MAX,
            ] {
                for sign in [0, i32::MIN] {
                    for swap in [false, true] {
                        for known in [false, true] {
                            let source = if known {
                                leaf(CONSTANT, bits | sign)
                            } else {
                                leaf(CBUF, 11)
                            };
                            let (x, y) = if swap { (3, 1) } else { (1, 3) };
                            let mut defs = vec![
                                Def::default(),
                                Def::default(),
                                source,
                                leaf(CONSTANT, bits | sign),
                                op(FP | cmp, x, y, 0),
                            ];
                            flush(&mut defs, 1, 2);
                            let uses = [Use { dest: 1, user: 4 }];
                            let expected = if known && (bits == 0 || bits >= MIN_NORMAL) {
                                vec![(1, -1, 2)]
                            } else if (MIN_NORMAL..=INF).contains(&bits) {
                                vec![(4, i32::from(swap), 2)]
                            } else {
                                vec![]
                            };
                            assert_eq!(edits(&defs, &block, &uses), expected);
                            let mixed = [uses[0], Use { dest: 1, user: 0 }];
                            assert!(edits(&defs, &block, &mixed).is_empty());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn signed_zero_guards_in_both_forms() {
        for immediate in [0, i32::MIN, 1, INF, INF + 1] {
            for inst in [MIN, MAX] {
                for simple in [true, false] {
                    for swap in [true, false] {
                        let x = if simple { 2 } else { 6 };
                        let t = if inst == MIN {
                            x
                        } else if simple {
                            3
                        } else {
                            7
                        };
                        let (a, b) = if swap { (3, 2) } else { (2, 3) };
                        let defs = [
                            Def::default(),
                            op(SELECT, 9, t, 10),
                            leaf(CONSTANT, immediate),
                            leaf(CONSTANT, 0),
                            leaf(CONSTANT, 1),
                            leaf(CONSTANT, 0),
                            op(OR, 2, 3, 0),
                            op(AND, 3, 2, 0),
                            op(SHL, x, 4, 0),
                            op(EQ, 8, 5, 0),
                            op(inst, a, b, 0),
                        ];
                        let expected = if immediate == i32::MIN {
                            vec![]
                        } else {
                            vec![(1, -1, 10)]
                        };
                        assert_eq!(edits(&defs, &[Block { parent: 0, end: 1 }], &[]), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn changing_a_comparison_can_expose_a_second_flush() {
        // First unwrap flush(abs(x)) against FLT_MIN. The same predicate
        // now makes row 2 a flush of x, removable from the last comparison.
        let mut defs = vec![
            Def::default(),
            Def::default(),
            op(SELECT, 6, 7, 3),
            leaf(LOCAL, 0),
            op(ABS, 3, 0, 0),
            leaf(CONSTANT, MIN_NORMAL),
            op(LT, 1, 5, 0),
            leaf(CONSTANT, 0),
            op(LT, 2, 5, 0),
        ];
        flush(&mut defs, 1, 4);
        let uses = [Use { dest: 1, user: 6 }, Use { dest: 2, user: 8 }];
        assert_eq!(
            edits(&defs, &[Block { parent: 0, end: 2 }], &uses),
            [(6, 0, 4), (8, 0, 3)]
        );
    }

    #[test]
    fn removing_the_only_non_comparison_use_unblocks_a_later_flush() {
        // Rows 2 and 3 are distinct, equivalent flushes. Row 1 drops its
        // true arm (row 2), so its only remaining consumer is row 10.
        let mut defs = vec![
            Def::default(),
            op(SELECT, 8, 2, 9),
            Def::default(),
            Def::default(),
            op(U32_TO_F, 0, 0, 0),
            leaf(CONSTANT, 1),
            leaf(CONSTANT, 0),
            op(SHL, 3, 5, 0),
            op(EQ, 7, 6, 0),
            op(MIN, 3, 6, 0),
            op(LT, 2, 6, 0),
        ];
        flush(&mut defs, 2, 4);
        flush(&mut defs, 3, 4);
        let uses = [Use { dest: 2, user: 1 }, Use { dest: 2, user: 10 }];
        assert_eq!(
            edits(&defs, &[Block { parent: 0, end: 2 }], &uses),
            [(1, -1, 9), (2, -1, 4)]
        );
    }

    #[test]
    fn flush_keys_keep_siblings_and_identical_register_reads_separate() {
        for kind in [REGISTER, CBUF, CONSTANT, LOCAL] {
            let mut defs = vec![Def::default(); 7];
            defs.extend([leaf(kind, 7), leaf(kind, 7)]);
            for (i, src) in [7, 8, 7, 7, 7, 7].into_iter().enumerate() {
                flush(&mut defs, i + 1, src);
            }
            let mut blocks = [
                Block { parent: 0, end: 0 },
                Block { parent: 0, end: 2 },
                Block { parent: 1, end: 3 },
                Block { parent: 0, end: 4 },
                Block { parent: -1, end: 5 },
                Block { parent: 4, end: 6 },
            ];
            let mut expected = if matches!(kind, CBUF | CONSTANT) {
                vec![(2, -1, 1)]
            } else {
                vec![]
            };
            expected.extend([(3, -1, 1), (6, -1, 5)]);
            assert_eq!(edits(&defs, &blocks, &[]), expected);
            blocks[0].parent = -1;
            expected.truncate(expected.len() - 2);
            assert_eq!(edits(&defs, &blocks, &[]), expected);
        }
    }

    #[test]
    fn deep_dominator_chain_uses_an_explicit_stack() {
        let mut defs = vec![Def::default(); 4];
        defs[3] = leaf(CBUF, 1);
        flush(&mut defs, 1, 3);
        flush(&mut defs, 2, 3);
        let mut blocks = vec![Block { parent: 0, end: 1 }; 16384];
        for (i, b) in blocks.iter_mut().enumerate().skip(1) {
            b.parent = i as i32 - 1;
        }
        blocks.last_mut().unwrap().end = 2;
        assert_eq!(edits(&defs, &blocks, &[]), [(2, -1, 1)]);
    }

    #[test]
    fn abi_reports_capacity_and_rejects_invalid_indices() {
        assert_eq!(size_of::<Def>(), 28);
        assert_eq!(size_of::<Use>(), 8);
        assert_eq!(size_of::<Block>(), 8);
        assert_eq!(size_of::<Edit>(), 12);
        let mut defs = vec![Def::default(); 5];
        defs[4] = leaf(LOCAL, 0);
        for i in 1..=3 {
            flush(&mut defs, i, 4);
        }
        let block = Block { parent: 0, end: 3 };
        let run = |defs: &[Def], out: &mut [Edit]| {
            // SAFETY: disjoint exact-size buffers and an empty use list.
            unsafe {
                feo_ryu_float_opts(
                    defs.as_ptr(),
                    defs.len() as i32,
                    &block,
                    1,
                    std::ptr::null(),
                    0,
                    out.as_mut_ptr(),
                    out.len() as i32,
                )
            }
        };
        let mut output = [Edit::default(); 2];
        assert_eq!(run(&defs, &mut output[..1]), 2);
        assert_eq!(output[0].target, 0);
        assert_eq!(run(&defs, &mut output), 2);
        assert_eq!(output.map(|e| e.target), [2, 3]);
        defs[1].a = -1;
        assert_eq!(run(&defs, &mut output), -1);
    }
}
