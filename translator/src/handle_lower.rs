// SPDX-License-Identifier: MIT
//! Static and dynamic texture handle lowering from Ryujinx.Graphics.Shader's
//! BindlessElimination.cs and TextureHandle.cs. Copyright (c) Ryujinx Team
//! and Contributors and nxnative contributors.

use crate::handles;

// Pinned OperandType, Instruction and StorageKind discriminants. The
// bridge uses -1 for a phi and 0 for an operand with no assignment.
const CONSTANT: u32 = 1;
const CBUF: u32 = 2;
const LOCAL: u32 = 4;
const UNDEFINED: u32 = 6;
const PHI: u32 = u32::MAX;
const AND: u32 = 20;
const OR: u32 = 23;
const CALL: u32 = 27;
const COPY: u32 = 53;
const IMAGE_LOAD: u32 = 75;
const IMAGE_STORE: u32 = 76;
const IMAGE_ATOMIC: u32 = 77;
const LOAD: u32 = 79;
const LOD: u32 = 80;
const SHL: u32 = 104;
const SHR: u32 = 106;
const SHUFFLE: u32 = 107;
const SAMPLE: u32 = 116;
const QUERY_SAMPLES: u32 = 117;
const QUERY_SIZE: u32 = 118;
const INPUT: u32 = 1;
const CONSTANT_BUFFER: u32 = 5;
const STORAGE_BUFFER: u32 = 6;

const TEXTURE_MASK: u32 = 0xfffff;
const TEXTURE_BUFFER: u32 = 2;
const ROW_WRAP: u32 = 1 << 9;
const ATOMIC_METAL: u32 = 1 << 23;
const DIRECT_HANDLE: u32 = 4 << 28;
const SLOTS: u32 = 32;

#[derive(Clone, Copy)]
struct Node<'a> {
    ty: u32,
    value: u32,
    op: u32,
    storage: u32,
    slot: u32,
    resolved: u32,
    args: &'a [u32],
}

impl Node<'_> {
    // Map to the smaller operand vocabulary of the provenance pass. In
    // particular a static compute uniform still counts as a memory load
    // when deciding whether *another* path may be a pooled access.
    fn provenance(self, has_literals: bool, out: &mut Vec<u32>) {
        let (tag, edges) = match (self.op, self.storage) {
            (PHI, _) => (4, self.args.len()),
            (COPY, 0) => (5, 1),
            (AND, _) => (6, 2),
            (OR, _) => (7, 2),
            (LOAD, INPUT | STORAGE_BUFFER) => (9, 0),
            (LOAD, CONSTANT_BUFFER) if has_literals && self.slot == 1 => (10, 0),
            (LOAD, _) => (8, 0),
            (COPY | CALL, _) => (11, 0),
            _ => (
                match self.ty {
                    CBUF => 1,
                    CONSTANT => 2,
                    UNDEFINED => 3,
                    _ => 0,
                },
                0,
            ),
        };
        out.extend([tag, self.value, edges as u32]);
        out.extend_from_slice(&self.args[..edges]);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Buffer(u32);

impl Buffer {
    fn slot(self) -> u32 {
        self.0 >> 27
    }
    fn offset(self) -> u32 {
        self.0 & ((1 << 27) - 1)
    }
    fn sampler(self) -> bool {
        self.slot() == 2 && (0x568..0x968).contains(&(self.offset() * 4))
    }
    fn binding(self) -> Binding {
        Binding {
            slots: self.slot(),
            handle: self.offset(),
        }
    }

    // PackSlots reserves a zero upper half for a shared slot. Preserve
    // PackOffsets' unchecked left shifts, including large input offsets.
    fn pair(self, slot: u32, offset: u32, kind: u32) -> Binding {
        Binding {
            slots: self.slot() | ((slot + 1) << 16),
            handle: self.offset() | (offset << 14) | (kind << 28),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Binding {
    slots: u32,
    handle: u32,
}

#[derive(Clone, Copy)]
enum Value {
    Buffer(Buffer),
    Constant(u32),
    Expr(u32),
}

struct Graph<'a> {
    nodes: Vec<Node<'a>>,
    stack: Vec<u32>,
    seen: Vec<u32>,
    generation: u32,
}

impl<'a> Graph<'a> {
    fn parse(mut data: &'a [u32]) -> Option<Self> {
        let mut nodes = Vec::with_capacity(data.len() / 7);
        while !data.is_empty() {
            let (&[ty, value, op, storage, slot, resolved, n], rest) =
                data.split_first_chunk::<7>()?;
            let (args, next) = rest.split_at_checked(n as usize)?;
            let valid = match op {
                PHI => true,
                COPY | SHUFFLE => n == 1,
                AND | OR | SHL | SHR => n == 2,
                LOAD if storage == STORAGE_BUFFER => matches!(n, 0 | 3),
                _ => n == 0,
            };
            if !valid {
                return None;
            }
            nodes.push(Node {
                ty,
                value,
                op,
                storage,
                slot,
                resolved,
                args,
            });
            data = next;
        }
        if nodes.iter().any(|node| {
            node.resolved as usize >= nodes.len()
                || node.args.iter().any(|&id| id as usize >= nodes.len())
        }) {
            return None;
        }
        Some(Self {
            nodes,
            stack: Vec::new(),
            seen: Vec::new(),
            generation: 0,
        })
    }

    fn node(&self, id: u32) -> Node<'a> {
        self.nodes[id as usize]
    }

    fn immediate(&self, id: u32) -> Option<u32> {
        let node = self.node(id);
        (node.ty == CONSTANT).then_some(node.value)
    }

    // An indirect c0 uniform descriptor maps to the corresponding game
    // buffer. Either the word offset or its pre-folded byte >> 2 form is
    // legal. This substitution never changes the original storage load.
    fn uniform(&self, node: Node<'_>) -> Option<Buffer> {
        let &[binding, field, offset] = node.args else {
            return None;
        };
        if node.op != LOAD
            || node.storage != STORAGE_BUFFER
            || node.slot >= 14
            || self.immediate(binding).is_none()
            || self.immediate(field) != Some(0)
        {
            return None;
        }
        let shift = self.node(offset);
        let word = if shift.op == SHR && self.immediate(shift.args[1]) == Some(2) {
            self.immediate(shift.args[0])? >> 2
        } else {
            self.immediate(offset)?
        };
        (word < 0x10000 / 4).then_some(Buffer(((node.slot + 3) << 27) | word))
    }

    fn value(&self, id: u32) -> Value {
        let node = self.node(id);
        match node.ty {
            CBUF => Value::Buffer(Buffer(node.value)),
            CONSTANT => Value::Constant(node.value),
            _ => self.uniform(node).map_or(Value::Expr(id), Value::Buffer),
        }
    }

    // Phi equivalence is intentionally narrower than semantic equality:
    // compare the original, ordered operands before resolving uniforms.
    fn same_or(&self, a: u32, b: u32) -> bool {
        if a == b {
            return true;
        }
        let (x, y) = (self.node(a), self.node(b));
        if x.ty != LOCAL || y.ty != LOCAL || x.op != OR || y.op != OR {
            return false;
        }
        x.args.iter().zip(y.args).enumerate().all(|(i, (&a, &b))| {
            let (x, y) = (self.node(a), self.node(b));
            x.ty == y.ty && x.value == y.value && (x.ty == CBUF || (i == 1 && x.ty == CONSTANT))
        })
    }

    fn combination(&mut self, id: u32) -> Option<u32> {
        if self.node(id).op != PHI {
            return (self.node(id).op == OR).then_some(id);
        }
        // Follow loops iteratively. Inspect the current phi's direct
        // operands first and visit nested phis in reverse source order.
        self.generation += 1;
        self.seen.resize(self.nodes.len(), 0);
        self.stack.clear();
        self.stack.push(id);
        let mut first = None;
        while let Some(id) = self.stack.pop() {
            if self.seen[id as usize] == self.generation {
                continue;
            }
            self.seen[id as usize] = self.generation;
            for &arg in self.node(id).args {
                match self.node(arg).op {
                    PHI => self.stack.push(arg),
                    OR if first.is_none() => first = Some(arg),
                    OR if self.same_or(first?, arg) => {}
                    _ => return None,
                }
            }
        }
        first
    }

    fn masked(&self, id: u32, mask: u32) -> Option<Buffer> {
        let node = self.node(id);
        if node.op != AND {
            return None;
        }
        match (self.value(node.args[0]), self.value(node.args[1])) {
            // Both words come from buffers. Prefer a non-literal bank.
            (Value::Buffer(a), Value::Buffer(b)) => Some(if a.slot() == 1 { b } else { a }),
            (Value::Buffer(a), Value::Constant(m)) | (Value::Constant(m), Value::Buffer(a))
                if m == mask =>
            {
                Some(a)
            }
            _ => None,
        }
    }

    fn shifted_sampler(&self, id: u32) -> Option<Buffer> {
        let node = self.node(id);
        if node.op == SHL
            && self.immediate(node.args[1]) == Some(20)
            && let Value::Buffer(sampler) = self.value(node.args[0])
        {
            return Some(sampler);
        }
        None
    }

    fn pair(&self, mut x: Value, mut y: Value) -> Option<Binding> {
        use Value::{Buffer as Word, Constant, Expr};
        if matches!(x, Constant(_)) && !matches!(y, Constant(_)) {
            std::mem::swap(&mut x, &mut y);
        }
        if matches!(x, Word(a) if a.sampler()) && !matches!(y, Word(b) if b.sampler()) {
            std::mem::swap(&mut x, &mut y);
        }
        match (x, y) {
            (Word(t), Word(s)) => Some(t.pair(s.slot(), s.offset(), 1)),
            (Word(t), Constant(c)) if c & TEXTURE_MASK == 0 => Some(t.pair(0, c >> 20, 3)),
            (Word(t), Expr(id)) | (Expr(id), Word(t)) => {
                let s = self.shifted_sampler(id)?;
                Some(t.pair(s.slot(), s.offset(), 2))
            }
            (Expr(a), Expr(b)) => {
                let try_masks = |x, y| {
                    let t = self.masked(x, TEXTURE_MASK)?;
                    let s = self.masked(y, !TEXTURE_MASK)?;
                    Some(t.pair(s.slot(), s.offset(), 1))
                };
                try_masks(a, b).or_else(|| try_masks(b, a))
            }
            _ => None,
        }
    }

    fn direct(&mut self, root: Root) -> Option<Binding> {
        let mut handle = self.node(root.id);
        if !root.image() && handle.op == SHUFFLE {
            handle = self.node(handle.args[0]);
        }
        if let Value::Buffer(buffer) = self.value(handle.resolved) {
            return Some(buffer.binding());
        }
        if root.image() {
            return None;
        }
        let or = self.combination(handle.resolved)?;
        let args = self.node(or).args;
        self.pair(
            self.value(self.node(args[0]).resolved),
            self.value(self.node(args[1]).resolved),
        )
    }
}

// Each block starts with four accessor facts and the pass number, then a
// five-word record per bindless texture operation. The variable-size SSA
// graph follows. The bridge retains the actual operands and use lists.
#[derive(Clone, Copy)]
struct Root {
    id: u32,
    inst: u32,
    ty: u32,
    flags: u32,
    format: u32,
}

impl Root {
    fn parse([id, inst, ty, flags, format]: [u32; 5], total: usize) -> Option<Self> {
        if id as usize >= total
            || !(inst == SAMPLE
                || matches!(
                    inst & 0xffff,
                    IMAGE_LOAD | IMAGE_STORE | IMAGE_ATOMIC | LOD | QUERY_SAMPLES | QUERY_SIZE
                ))
        {
            return None;
        }
        Some(Self {
            id,
            inst,
            ty,
            flags,
            format,
        })
    }

    fn image(self) -> bool {
        matches!(self.inst & 0xffff, IMAGE_LOAD | IMAGE_STORE | IMAGE_ATOMIC)
    }

    fn pooled(self) -> bool {
        self.image() || self.ty & 255 != TEXTURE_BUFFER
    }

    fn metadata(self) -> bool {
        matches!(self.inst, QUERY_SAMPLES | QUERY_SIZE)
    }

    fn provenance_flags(self, defer: bool) -> u32 {
        let store = matches!(self.inst & 0xffff, IMAGE_STORE | IMAGE_ATOMIC);
        u32::from(self.pooled())
            | (u32::from(self.image()) << 1)
            | (u32::from(store) << 2)
            | (u32::from(defer) << 3)
    }

    fn options(self) -> u32 {
        let mut options = 0;
        if self.ty == TEXTURE_BUFFER || self.metadata() {
            options |= RETYPE;
        }
        if !self.image() && self.flags & (8 | 32) == 8 {
            options |= INSERT_LOD;
        }
        options
    }

    fn fallback(self, caps: &[u32; 5], access: u32, row: &mut [u32]) {
        let atomic = self.inst == IMAGE_ATOMIC && self.flags & ATOMIC_METAL != 0;
        if atomic && self.format == 0 {
            if matches!((self.flags >> 16) & 15, 1 | 2) {
                row[0] = SIGN_REQUIRED;
                return;
            }
            row[3] |= UNSIGNED;
        }
        if caps[0] == 0 || (!self.pooled() && access == 0) {
            row[0] = if atomic { UNSUPPORTED_ATOMIC } else { REJECT };
            return;
        }
        if self.pooled() && caps[1] as i32 > SLOTS as i32 && self.metadata() {
            row[0] = POOL_QUERY;
            return;
        }
        row[0] = if self.pooled() {
            POOL
        } else if access == 2 {
            C2_SLOTS
        } else {
            SLOT_ARRAY
        };
        row[2] = DIRECT_HANDLE | u32::from(self.pooled() && self.flags & ROW_WRAP != 0);
        let length = |n| {
            if self.pooled() {
                (n as i32).max(2) as u32
            } else {
                SLOTS
            }
        };
        row[4] = length(caps[1]);
        if !self.image() {
            row[5] = length(caps[2]);
        }
    }
}

// Access modes and option bits are shared with the managed replay.
pub(crate) const DIRECT: u32 = 0;
pub(crate) const DEFER: u32 = 1;
pub(crate) const POOL: u32 = 2;
pub(crate) const POOL_QUERY: u32 = 3;
pub(crate) const SLOT_ARRAY: u32 = 4;
pub(crate) const C2_SLOTS: u32 = 5;
pub(crate) const REJECT: u32 = 6;
pub(crate) const SIGN_REQUIRED: u32 = 7;
pub(crate) const UNSUPPORTED_ATOMIC: u32 = 8;
pub(crate) const RETYPE: u32 = 1;
pub(crate) const INSERT_LOD: u32 = 2;
pub(crate) const UNSIGNED: u32 = 4;
pub(crate) const PLAN: usize = 8;

pub(crate) fn lower(input: &[u32], count: usize) -> Option<Vec<u32>> {
    let (caps, rest) = input.split_first_chunk::<5>()?;
    let (roots, data) = rest.split_at_checked(count.checked_mul(5)?)?;
    let mut graph = Graph::parse(data)?;
    let mut plans = vec![0; count * PLAN];
    let mut unresolved = Vec::new();
    let mut facts = Vec::new();
    for (i, &record) in roots.as_chunks::<5>().0.iter().enumerate() {
        let root = Root::parse(record, graph.nodes.len())?;
        let row = &mut plans[i * PLAN..][..PLAN];
        row[3] = root.options();
        if let Some(binding) = graph.direct(root) {
            row[0] = DIRECT;
            row[1] = binding.slots;
            row[2] = binding.handle;
        } else {
            unresolved.push((i, root));
            facts.extend([root.id, root.provenance_flags(caps[4] != 0)]);
        }
    }
    if unresolved.is_empty() {
        return Some(plans);
    }

    // Reuse the proven c2/phi analysis on unresolved roots only. Its IDs
    // refer to the same operand objects as the direct binding pass.
    for node in &graph.nodes {
        node.provenance(caps[3] != 0, &mut facts);
    }
    let paths = handles::analyze(&facts, unresolved.len())?;
    for ((i, root), &[access, n, start]) in unresolved.into_iter().zip(paths.as_chunks::<3>().0) {
        let pos = i * PLAN;
        if n == u32::MAX {
            plans[pos] = DEFER;
            continue;
        }
        // The live resource manager may reject every candidate on shape.
        // Always carry the fallback so the bridge can decide in source order.
        root.fallback(caps, access, &mut plans[pos..pos + PLAN]);
        if n == 0 {
            continue;
        }
        plans[pos + 6] = u32::try_from(plans.len()).ok()?;
        plans[pos + 7] = n;
        let pairs = paths.get(start as usize..)?.get(..2 * n as usize)?;
        for &[t, s] in pairs.as_chunks::<2>().0 {
            let b = if s == u32::MAX {
                Buffer(graph.node(t).value).binding()
            } else {
                graph.pair(graph.value(t), graph.value(s))?
            };
            plans.extend([t, s, b.slots, b.handle]);
        }
    }
    Some(plans)
}

/// Lower a block of texture accesses. The output is eight words per
/// instruction (action, slot, offset, options, texture and sampler lengths,
/// candidate start and count), followed by candidate records. Return -1 for
/// invalid input, otherwise the required word count. Short output is unchanged.
///
/// # Safety
/// The caller must supply initialized input and an exclusive, disjoint
/// output, each aligned and valid for its stated number of u32s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_ryu_handle_lower(
    data: *const u32,
    words: i32,
    count: i32,
    output: *mut u32,
    capacity: i32,
) -> i32 {
    if data.is_null() || output.is_null() || words <= 0 || count <= 0 || capacity < 0 {
        return -1;
    }
    // SAFETY: The managed bridge pins an initialized list for this call.
    let data = unsafe { std::slice::from_raw_parts(data, words as usize) };
    let Some(plans) = lower(data, count as usize) else {
        return -1;
    };
    let Ok(required) = i32::try_from(plans.len()) else {
        return -1;
    };
    if required <= capacity {
        // SAFETY: The private plan fits the caller's disjoint output span.
        unsafe { std::ptr::copy_nonoverlapping(plans.as_ptr(), output, plans.len()) };
    }
    required
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: [u32; 5] = [1, 1024, 256, 1, 0];

    #[derive(Default)]
    struct Batch {
        data: Vec<u32>,
        nodes: u32,
    }

    impl Batch {
        fn add(
            &mut self,
            ty: u32,
            value: u32,
            op: u32,
            storage: u32,
            slot: u32,
            args: &[u32],
        ) -> u32 {
            let id = self.nodes;
            self.nodes += 1;
            self.data
                .extend([ty, value, op, storage, slot, id, args.len() as u32]);
            self.data.extend(args);
            id
        }
        fn expr(&mut self, op: u32, args: &[u32]) -> u32 {
            self.add(LOCAL, 0, op, 0, u32::MAX, args)
        }
        fn imm(&mut self, value: u32) -> u32 {
            self.add(CONSTANT, value, 0, 0, u32::MAX, &[])
        }
        fn word(&mut self, slot: u32, offset: u32) -> u32 {
            self.add(CBUF, (slot << 27) | offset, 0, 0, u32::MAX, &[])
        }
        fn run(&self, caps: [u32; 5], roots: &[[u32; 5]]) -> Vec<u32> {
            let mut input = caps.to_vec();
            input.extend(roots.as_flattened());
            input.extend(&self.data);
            let mut small = [42; 7];
            let n = call(&input, roots.len() as i32, &mut small);
            assert!(n >= roots.len() as i32 * 8);
            assert_eq!(small, [42; 7]);
            let mut out = vec![0xfeedface; n as usize + 1];
            assert_eq!(call(&input, roots.len() as i32, &mut out), n);
            assert_eq!(out.pop(), Some(0xfeedface));
            out
        }
    }

    fn call(input: &[u32], count: i32, out: &mut [u32]) -> i32 {
        // SAFETY: The disjoint slices have the indicated lengths.
        unsafe {
            feo_ryu_handle_lower(
                input.as_ptr(),
                input.len() as i32,
                count,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        }
    }

    #[test]
    fn direct_bindings_match_packed_slots_and_offsets() {
        let mut b = Batch::default();
        let mut roots = Vec::new();
        let mut expected = Vec::new();
        for i in 0..2048 {
            let bank = 3 + i % 29;
            let offset = (i * 65537) & 0x7ffffff;
            let tex = b.word(bank, offset);
            let sampler = b.word(2, 346 + i % 256);
            let shift = b.imm(20);
            let tmask = b.imm(0xfffff);
            let smask = b.imm(0xfff00000);
            let id = 4095 - i;
            let (x, y, kind) = match i % 5 {
                0 => (sampler, tex, 1),
                1 => (tex, b.expr(SHL, &[sampler, shift]), 2),
                2 => (b.imm(id << 20), tex, 3),
                3 => (
                    b.expr(AND, &[sampler, smask]),
                    b.expr(AND, &[tmask, tex]),
                    1,
                ),
                _ => {
                    let literal = b.word(1, i);
                    (
                        b.expr(AND, &[literal, tex]),
                        b.expr(AND, &[literal, sampler]),
                        1,
                    )
                }
            };
            let or = b.expr(OR, &[x, y]);
            roots.push([or, SAMPLE, 2, 9, 0]);
            let (high, second) = if kind == 3 {
                (1, id)
            } else {
                (3, 346 + i % 256)
            };
            expected.extend([
                0,
                bank + high * 65536,
                (kind << 28) | (second << 14) | offset,
                3,
                0,
                0,
                0,
                0,
            ]);
        }
        assert_eq!(b.run(CAPS, &roots), expected);
    }

    #[test]
    fn compute_uniform_bounds_and_preshifted_offsets() {
        for slot in 0..16 {
            for byte in [0, 1, 3, 4, 65532, 65535, 65536, u32::MAX] {
                for scale in [1, 2, 3] {
                    let mut b = Batch::default();
                    let binding = b.imm(100 + slot);
                    let field = b.imm(0);
                    let index = b.imm(byte);
                    let bits = b.imm(scale);
                    let shifted = b.expr(SHR, &[index, bits]);
                    let mut roots = Vec::new();
                    for i in [index, shifted] {
                        let id = b.add(LOCAL, 0, LOAD, STORAGE_BUFFER, slot, &[binding, field, i]);
                        roots.push([id, IMAGE_LOAD, 3, 0, 0]);
                    }
                    let out = b.run(CAPS, &roots);
                    for (i, &offset) in [byte, byte >> 2].iter().enumerate() {
                        let row = &out[8 * i..8 * i + 8];
                        if slot < 14 && offset < 16384 && (i == 0 || scale == 2) {
                            assert_eq!(row, &[0, slot + 3, offset, 0, 0, 0, 0, 0]);
                        } else {
                            assert_eq!(row, &[2, 0, 0x40000000, 0, 1024, 0, 0, 0]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn resolve_guards_shuffles_and_cyclic_phi_equality() {
        let mut b = Batch::default();
        let tex = b.word(5, 4);
        let sm = b.imm(0x10400000);
        let first = b.expr(OR, &[tex, sm]);
        let same_tex = b.word(5, 4);
        let same_sm = b.imm(0x10400000);
        let same = b.expr(OR, &[same_tex, same_sm]);
        let swapped = b.expr(OR, &[same_sm, same_tex]);
        let back = b.nodes;
        let phi = b.expr(PHI, &[back, first, same]);
        let shuffle = b.expr(SHUFFLE, &[phi]);
        let mixed = b.expr(PHI, &[phi, swapped]);
        let pos = b.data.len();
        let guarded = b.expr(PHI, &[tex, swapped]);
        b.data[pos + 5] = tex;
        let result = b.run(
            CAPS,
            &[
                [shuffle, SAMPLE, 3, 0, 0],
                [shuffle, IMAGE_LOAD, 3, 0, 0],
                [mixed, SAMPLE, 3, 0, 0],
                [guarded, IMAGE_LOAD, 3, 0, 0],
            ],
        );
        assert_eq!(&result[..8], &[0, 65541, 0x30410004, 0, 0, 0, 0, 0]);
        assert_eq!(result[8], POOL);
        assert_eq!(result[16], POOL);
        assert_eq!(&result[24..32], &[0, 5, 4, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn retain_live_shape_fallback_and_deferred_candidate_order() {
        let mut b = Batch::default();
        let t0 = b.word(2, 8);
        let t1 = b.word(2, 90);
        let s = b.word(2, 346);
        let pair = b.expr(OR, &[s, t1]);
        let bad = b.expr(0, &[]);
        let phi = b.expr(PHI, &[bad, pair, t1, t0]);
        let roots = [[phi, SAMPLE, 3, 0, 0], [phi, IMAGE_STORE, 3, 0, 0]];
        let out = b.run(CAPS, &roots);
        assert_eq!(&out[..8], &[2, 0, 0x40000000, 0, 1024, 256, 16, 2]);
        assert_eq!(&out[8..16], &[2, 0, 0x40000000, 0, 1024, 0, 0, 0]);
        assert_eq!(&out[16..], &[t0, u32::MAX, 2, 8, t1, s, 196610, 0x1056805a]);
        let deferred = b.run([1, 1024, 256, 1, 1], &roots);
        assert_eq!(deferred[0], DEFER);
        assert_eq!(deferred.len(), 16);
    }

    #[test]
    fn dynamic_pool_and_atomic_policies() {
        let mut b = Batch::default();
        let x = b.expr(0, &[]);
        for n in 0..512 {
            let atomic = n % 16;
            let known = n / 16 % 2;
            let support = n / 32 % 2;
            let length = [0, 1, 2, 31, 32, 33, 4096, u32::MAX][n as usize / 64];
            let result = b.run(
                [support, length, 1, 1, 0],
                &[
                    [x, IMAGE_ATOMIC, 3, 0x800000 | atomic << 16, known],
                    [x, QUERY_SIZE, 3, 0, 0],
                    [x, SAMPLE, 3, 512, 0],
                    [x, SAMPLE, 2, 0, 0],
                ],
            );
            if known == 0 && matches!(atomic, 1 | 2) {
                assert_eq!(result[0], SIGN_REQUIRED);
            } else {
                assert_eq!(
                    result[0],
                    if support == 0 {
                        UNSUPPORTED_ATOMIC
                    } else {
                        POOL
                    }
                );
                assert_eq!(result[3], if known == 0 { UNSIGNED } else { 0 });
            }
            let query = if support == 0 {
                REJECT
            } else if (length as i32) > 32 {
                POOL_QUERY
            } else {
                POOL
            };
            assert_eq!(result[8], query);
            if support != 0 {
                assert_eq!(
                    &result[18..22],
                    &[0x40000001, 0, (length as i32).max(2) as u32, 2]
                );
            }
            assert_eq!(result[24], REJECT);
        }
    }

    #[test]
    fn reject_truncated_and_invalid_graphs_without_writes() {
        let mut b = Batch::default();
        let value = b.word(2, 8);
        let mut data = CAPS.to_vec();
        data.extend([value, SAMPLE, 2, 0, 0]);
        data.extend(b.data);
        let mut out = [42; 8];
        for length in 0..data.len() {
            assert_eq!(call(&data[..length], 1, &mut out), -1);
        }
        for (field, bad) in [(5, 1), (6, 2), (12, OR), (15, 1), (16, u32::MAX)] {
            let mut broken = data.clone();
            broken[field] = bad;
            assert_eq!(call(&broken, 1, &mut out), -1);
        }
        assert_eq!(call(&data, 0, &mut out), -1);
        assert_eq!(out, [42; 8]);
    }
}
