// SPDX-License-Identifier: MIT
//! Buffer layouts, memory instructions and sparse page-table helpers.
//! Adapted from Ryujinx.Graphics.Shader/CodeGen/Spirv/{Declarations,Instructions}.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;
use crate::spv_declarations::{self, Field};
use crate::spv_resources::{Descriptor, plan_resources};
use crate::spv_store as code;

const UNIFORM: u32 = 2;
const WORKGROUP: u32 = 4;
const PRIVATE: u32 = 6;
const PHYSICAL: u32 = 5349;
const ARRAY: i32 = 1 << 10;
const UINT4: i32 = U32 | V4;
const UNIFORM_SIZES: i32 = 25;
const IMAGE_BIASES: i32 = 26;
const STORAGE_LENGTHS: i32 = 27;
const STORAGE_SLOTS: i32 = 32;

#[derive(Default)]
pub(super) struct Memory {
    // IDs and indices into the corresponding tables in Resources.
    constants: HashMap<i32, (u32, usize)>,
    buffers: HashMap<i32, (u32, usize)>,
    private: Vec<u32>,
    shared: Vec<u32>,
    // Lazily allocated function IDs, in address, load, store order.
    helpers: [u32; 3],
    row_lanes: std::collections::HashSet<i32>,
}

// Buffer types with different layouts must not be interned together. In
// particular a uint[] in a std140 block and a std430 block has strides 16
// and 4 respectively. Private arrays carry no stride decoration at all.
#[derive(Default)]
struct BlockTypes {
    arrays: HashMap<(u32, i32, i32), u32>,
    blocks: HashMap<(i32, Vec<(u32, i32)>), u32>,
}

impl BlockTypes {
    fn declare(&mut self, m: &mut Module, block: i32, fields: &[Field]) -> u32 {
        let mut members = Vec::with_capacity(fields.len());
        for field in fields {
            let element = m.ty(field.ty & !ARRAY);
            let member = if field.stride < 0 {
                element
            } else {
                *self
                    .arrays
                    .entry((element, field.length, field.stride))
                    .or_insert_with(|| {
                        let id = if field.length == 0 {
                            m.unique(29, &[element])
                        } else {
                            let len = m.constant(U32, field.length as u32);
                            m.unique(28, &[element, len])
                        };
                        m.decorate(id, 6, &[field.stride as u32]); // ArrayStride
                        id
                    })
            };
            members.push((member, field.offset));
        }
        *self
            .blocks
            .entry((block, members))
            .or_insert_with_key(|(_, members)| {
                let types = members.iter().map(|&(ty, _)| ty).collect::<Vec<_>>();
                let id = m.unique(30, &types);
                m.decorate(id, block as u32, &[]);
                for (i, &(_, offset)) in members.iter().enumerate() {
                    m.member_decorate(id, i as u32, 35, &[offset as u32]); // Offset
                }
                id
            })
    }
}

impl Memory {
    // A masked lane is always within the vec4. The uniform bound is
    // rounded to 256 bytes, so a row comparison suffices. Limit this to
    // locals with a single definition across the translated functions.
    fn collect_row_lanes(&mut self, functions: &[Function]) {
        let mut definitions = HashMap::new();
        for inst in functions.iter().flat_map(|f| &f.ops) {
            for &dst in &inst.dst {
                if let V::Local(id) = dst {
                    let masked = inst.base() == op::BITWISE_AND
                        && inst.src.iter().any(|v| matches!(v, V::Const(0..=3)));
                    definitions
                        .entry(id)
                        .and_modify(|unique| *unique = false)
                        .or_insert(masked);
                }
            }
        }
        self.row_lanes.extend(
            definitions
                .into_iter()
                .filter_map(|(id, masked)| masked.then_some(id)),
        );
    }
}

impl Backend<'_> {
    pub(super) fn declare_memory(&mut self) -> Result<()> {
        let r = &self.ctx.resources;
        if r.constant_binding(UNIFORM_SIZES).is_some() {
            self.mem.collect_row_lanes(&self.ctx.functions);
        }
        let mut types = BlockTypes::default();
        let mut fields = Vec::new();
        for (kind, buffers) in [(0, &r.constants), (1, &r.storage_buffers)] {
            let mut rows = buffers
                .iter()
                .map(|b| Descriptor {
                    kind,
                    set: b.set,
                    flags: i32::from(b.coherent),
                    ..Default::default()
                })
                .collect::<Vec<_>>();
            plan_resources(&mut rows, 1, true);
            for (index, (buffer, row)) in buffers.iter().zip(rows).enumerate() {
                fields.clear();
                for (n, field) in buffer.fields.iter().enumerate() {
                    ensure!(field.length >= 0, "negative buffer field length");
                    fields.push(Field {
                        ty: field.ty,
                        length: field.length,
                        layout: if n == 0 { kind } else { -1 },
                        ..Default::default()
                    });
                }
                spv_declarations::layout(&mut fields);
                let ty = types.declare(&mut self.m, row.plan.block, &fields);
                let pointer = self.ptr_ty(UNIFORM, ty);
                let id = self.m.global(pointer, UNIFORM);
                self.m.name(id, &buffer.name);
                self.m.decorate(id, 34, &[row.plan.set as u32]);
                self.m.decorate(id, 33, &[buffer.binding as u32]);
                if row.plan.coherent != 0 {
                    self.m.decorate(id, 23, &[]);
                }
                let table = if kind == 0 {
                    &mut self.mem.constants
                } else {
                    &mut self.mem.buffers
                };
                ensure!(
                    table.insert(buffer.binding, (id, index)).is_none(),
                    "duplicate buffer binding {}",
                    buffer.binding
                );
            }
        }

        for (storage, memories) in [(PRIVATE, &r.locals), (WORKGROUP, &r.shared)] {
            for memory in memories {
                let mut ty = self.m.ty(memory.ty & !ARRAY);
                if memory.ty & ARRAY != 0 {
                    ensure!(memory.words > 0, "empty {} array", memory.name);
                    let length = self.m.constant(U32, memory.words as u32);
                    ty = self.m.decl(28, &[ty, length]);
                }
                let ptr = self.ptr_ty(storage, ty);
                let id = if memory.zero {
                    let init = self.m.null(ty);
                    self.m.initialized_global(ptr, storage, init)
                } else {
                    self.m.global(ptr, storage)
                };
                if storage == PRIVATE {
                    self.mem.private.push(id);
                } else {
                    self.mem.shared.push(id);
                }
            }
        }
        Ok(())
    }

    pub(super) fn cbuf_ptr(&self, binding: i32) -> Result<u32> {
        self.mem
            .constants
            .get(&binding)
            .map(|&(id, _)| id)
            .with_context(|| format!("undeclared constant buffer binding {binding}"))
    }

    fn table_ptr(&self, slot: i32) -> Result<u32> {
        let binding = self
            .ctx
            .resources
            .constant_binding(slot)
            .with_context(|| format!("unbound constant buffer slot {slot}"))?;
        self.cbuf_ptr(binding)
    }

    pub(super) fn private_array(&self, id: i32) -> Result<(u32, i32)> {
        let index = id as usize;
        let &var = self
            .mem
            .private
            .get(index)
            .context("undeclared private array")?;
        let spec = &self.ctx.resources.locals[index];
        ensure!(
            spec.ty == U32 | ARRAY,
            "expected a uint array in local memory {id}"
        );
        Ok((var, spec.words))
    }

    pub(super) fn bias(&mut self, element: u32, component: u32) -> Result<u32> {
        let buffer = self.table_ptr(IMAGE_BIASES)?;
        let field = self.m.constant(S32, 0);
        let ptr = self.pointer(buffer, UNIFORM, U32, &[field, element, component]);
        Ok(self.op(61, U32, &[ptr]))
    }

    // Fixed offsets use the zero padding guaranteed by the host based on
    // the reflected extent. Never generate a new read past that extent.
    pub(super) fn cbuf(&mut self, slot: i32, offset: i32) -> Result<(u32, i32)> {
        let binding = self
            .ctx
            .resources
            .constant_binding(slot)
            .with_context(|| format!("unbound constant buffer slot {slot}"))?;
        let &(id, index) = self
            .mem
            .constants
            .get(&binding)
            .context("undeclared constant buffer")?;
        let buffer = &self.ctx.resources.constants[index];
        check_fixed(buffer.bounded, buffer.fixed_words, offset)?;
        let ty = buffer.fields.first().context("empty constant buffer")?.ty & 255;
        let zero = self.m.constant(S32, 0);
        let row = self.m.constant(S32, (offset >> 2) as u32);
        let lane = self.m.constant(S32, (offset & 3) as u32);
        let ptr = self.pointer(id, UNIFORM, ty, &[zero, row, lane]);
        let load = self.op(61, ty, &[ptr]);
        Ok((load, ty))
    }
}

fn check_fixed(index: i32, extent: i32, word: i32) -> Result<()> {
    ensure!(
        index < 0 || (0..extent).contains(&word),
        "fixed uniform word {word} outside the reflected extent of {extent} words"
    );
    Ok(())
}

// The existing lowering table uses a separate register file for each
// instruction. A pointer plan may export four slots to the access plan.
// Slots are SPIR-V IDs except where the step itself carries a literal.
struct Access<'a> {
    src: &'a [V],
    scalar: i32,
    storage: u32,
    index: i32,
    atomic: u32,
    value: u32,
    compare: u32,
    ids: [u32; code::SIZE + code::BASE as usize],
}

impl<'a> Access<'a> {
    fn new(src: &'a [V]) -> Self {
        Self {
            src,
            scalar: U32,
            storage: UNIFORM,
            index: 0,
            atomic: 0,
            value: 0,
            compare: 0,
            ids: [0; code::SIZE + code::BASE as usize],
        }
    }
}

fn table_index(index: i32, [stride, displacement, part, ..]: [u8; 5]) -> u32 {
    let k = index
        .wrapping_mul(i32::from(stride))
        .wrapping_add(i32::from(displacement));
    (match part {
        0 => k >> 2,
        1 => k & 3,
        2 => STORAGE_SLOTS / 2 + k,
        _ => k,
    }) as u32
}

impl Backend<'_> {
    fn sparse_id(&mut self, kind: usize) -> u32 {
        let func = &mut self.mem.helpers[kind];
        if *func == 0 {
            *func = self.m.id();
            let name = [
                "dmsh_sparse_storage_address",
                "dmsh_sparse_storage_load",
                "dmsh_sparse_storage_store",
            ][kind];
            self.m.name(*func, name);
        }
        *func
    }

    // Emit shared helper bodies after all call sites are known. Their call
    // signatures are ordered as in the first three programs in spv_store.
    pub(super) fn sparse_helpers(&mut self) -> Result<()> {
        if self.mem.helpers == [0; 3] {
            return Ok(());
        }
        let word = self.m.ty(U32);
        let wide = self.m.decl(21, &[64, 0]);
        let boolean = self.m.ty(BOOL);
        let meta = self.m.ty(UINT4);
        let zero = self.m.constant64(wide, 0);
        for (plan, id) in self.mem.helpers.into_iter().enumerate() {
            if id == 0 {
                continue;
            }
            let signature: &[u32] = match plan {
                0 => &[wide, word, meta],
                1 => &[word, boolean, word, meta, word],
                _ => &[self.m.ty(1), word, meta, word],
            };
            let func_ty = self.m.decl(33, signature);
            self.m.emit(54, &[signature[0], id, 0, func_ty]);
            let mut access = Access::new(&[]);
            access.ids[1..6].copy_from_slice(&[word, wide, boolean, meta, zero]);
            self.storage_plan(plan, &mut access)?;
        }
        Ok(())
    }

    fn storage_plan(&mut self, plan: usize, access: &mut Access<'_>) -> Result<u32> {
        let ids = &mut access.ids;
        for (pc, step) in code::TABLE[plan].iter().enumerate() {
            let dst = pc + usize::from(code::BASE);
            let [a, b, c, d, ..] = step.args;
            let ty = ids[usize::from(step.ty)];
            let op = step.op as u32;
            ids[dst] = match step.op {
                0 => return Ok(ids[dst - 1]),
                code::TYPE => match a {
                    0 => self.m.ty(access.scalar),
                    1 => self.m.ty(1),
                    2 => self.m.ty(BOOL),
                    6 => self.m.ty(U32),
                    _ => self.m.decl(21, &[64, 0]),
                },
                code::VECTOR => self.m.decl(23, &[ty, u32::from(a)]),
                code::POINTER => {
                    let storage = match a {
                        0 => UNIFORM,
                        1 => PHYSICAL,
                        2 => 1, // Input
                        _ => access.storage,
                    };
                    self.ptr_ty(storage, ty)
                }
                code::LITERAL => self.m.literal(ty, u32::from(u16::from_le_bytes([a, b]))),
                code::CONSTANT_64 => self.m.constant64(ty, if a == 0 { 0 } else { !3 }),
                code::ZERO => {
                    ensure!(
                        a != 1 || matches!(access.scalar, F32 | S32 | U32),
                        "unsupported bounded uniform type {}",
                        access.scalar
                    );
                    self.m.literal(ty, 0)
                }
                code::INDEX => self.m.literal(ty, table_index(access.index, step.args)),
                code::SOURCE => {
                    let index = usize::from(a) + if b == 2 { access.index as usize } else { 0 };
                    let &source = access
                        .src
                        .get(index)
                        .context("missing memory address operand")?;
                    self.get(source, if b == 1 { U32 } else { S32 })?
                }
                code::AS_BITS => {
                    let value = ids[usize::from(a)];
                    if access.scalar == U32 {
                        value
                    } else {
                        let target = if ty == 0 { self.m.ty(U32) } else { ty };
                        self.m.result(124, target, &[value])
                    }
                }
                code::HELPER => self.sparse_id(usize::from(a)),
                code::ADD_LABEL => {
                    self.m.emit(248, &[ids[usize::from(a)]]);
                    0
                }
                code::ATOMIC => {
                    let ptr = ids[usize::from(a)];
                    if access.atomic == 230 {
                        self.m.result(
                            230,
                            ty,
                            &[ptr, ids[5], ids[6], ids[6], access.value, access.compare],
                        )
                    } else {
                        self.m
                            .result(access.atomic, ty, &[ptr, ids[5], ids[6], access.value])
                    }
                }
                code::EXPORT => {
                    let exported = [a, b, c, d].map(|slot| ids[usize::from(slot)]);
                    ids[1..5].copy_from_slice(&exported);
                    return Ok(ids[1]);
                }
                code::CONSTANT_COMPOSITE => self
                    .m
                    .composite(ty, &[a, b, c, d].map(|slot| ids[usize::from(slot)])),
                code::LABEL => self.m.id(),
                code::MERGE => {
                    self.m.emit(op, &[ids[usize::from(a)], 0]);
                    0
                }
                code::EXTRACT => self.m.result(op, ty, &[ids[usize::from(a)], u32::from(b)]),
                code::LOAD => {
                    let operands = [ids[usize::from(a)], 2, u32::from(c)];
                    self.m
                        .result(op, ty, &operands[..if c == 0 { 1 } else { 3 }])
                }
                code::STORE => {
                    let operands = [ids[usize::from(a)], ids[usize::from(b)], 2, u32::from(c)];
                    self.m.emit(op, &operands[..if c == 0 { 2 } else { 4 }]);
                    0
                }
                _ => {
                    // Generic SPIR-V instructions in the table take one ID
                    // per nonzero input slot. A zero result type is an effect.
                    let args = step.args.map(|slot| ids[usize::from(slot)]);
                    let len = step.args.iter().position(|&s| s == 0).unwrap_or(args.len());
                    if ty == 0 {
                        self.m.emit(op, &args[..len]);
                        0
                    } else {
                        self.m.result(op, ty, &args[..len])
                    }
                }
            };
        }
        bail!("unterminated storage plan {plan}")
    }

    fn vector_load(&mut self, inst: &Inst) -> Result<()> {
        let [_, _, V::Const(count), V::Const(memory), ..] = inst.src.as_slice() else {
            bail!("physical vector load requires constant width and destination memory");
        };
        let count = *count;
        let memory = *memory;
        ensure!(
            (2..=4).contains(&count),
            "invalid physical vector width {count}"
        );
        let mut access = Access::new(&inst.src);
        let vector = U32 | ((count - 1) << 8);
        access.ids[1] = self.m.ty(vector);
        let plan = if memory < 0 { 19 } else { 17 };
        let id = self.storage_plan(plan + usize::from(inst.src.len() >= 5), &mut access)?;
        if memory < 0 {
            return self.store_result(inst, vector, id);
        }
        let (base, length) = self.private_array(memory)?;
        ensure!(count - 1 <= length, "vector load overflows private scratch");
        for index in 1..count as u32 {
            let offset = self.m.constant(S32, index - 1);
            let ptr = self.pointer(base, PRIVATE, U32, &[offset]);
            let word = self.op(81, U32, &[id, index]);
            self.m.emit(62, &[ptr, word]);
        }
        let first = self.op(81, U32, &[id, 0]);
        self.store_result(inst, U32, first)
    }
}

impl Backend<'_> {
    fn dynamic_uniform(&mut self, access: &mut Access<'_>, id: u32, slot: i32) -> Result<u32> {
        access.index = slot;
        access.ids[1] = self.table_ptr(UNIFORM_SIZES)?;
        access.ids[2] = id;
        access.ids[3] = self.m.ty(access.scalar);
        access.ids[4] = self.m.ty(U32);
        access.ids[5] = self.m.ty(S32);
        let in_row = matches!(access.src[3], V::Const(0..=3))
            || matches!(access.src[3], V::Local(id) if self.mem.row_lanes.contains(&id));
        self.storage_plan(if in_row { 6 } else { 5 }, access)
    }

    fn bounded_storage(
        &mut self,
        access: &mut Access<'_>,
        id: u32,
        slot: i32,
        sparse: bool,
    ) -> Result<()> {
        ensure!(
            (0..STORAGE_SLOTS).contains(&slot),
            "invalid length slot {slot}"
        );
        access.index = slot;
        access.ids[1] = self.table_ptr(STORAGE_LENGTHS)?;
        access.ids[2] = id;
        access.ids[4] = self.m.ty(U32);
        access.ids[5] = self.m.ty(S32);
        self.storage_plan(if sparse { 4 } else { 3 }, access)?;
        Ok(())
    }

    fn chain(&mut self, access: &mut Access<'_>, base: u32, end: usize) -> Result<()> {
        access.index = 1; // skip the binding or memory ID
        access.ids[1] = base;
        let count = end - 1;
        if count != 0 {
            ensure!(count <= 3, "invalid memory access rank {count}");
            access.ids[1] = self.storage_plan(29 + count, access)?;
        }
        Ok(())
    }

    fn emit_atomic(&mut self, inst: &Inst, access: &mut Access<'_>, bounded: bool) -> Result<u32> {
        let len = access.src.len();
        access.atomic = if inst.base() == op::ATOMIC_COMPARE_AND_SWAP {
            access.compare = self.get(access.src[len - 2], access.scalar)?;
            230 // OpAtomicCompareExchange
        } else {
            let rule = crate::spv_dispatch::TABLE[inst.base() as usize][0];
            ensure!(
                rule.flags & crate::spv_dispatch::ATOMIC != 0,
                "invalid atomic opcode"
            );
            u32::from(rule.opcode)
        };
        access.value = self.get(access.src[len - 1], access.scalar)?;
        access.ids[5] = self.m.constant(U32, 1); // Device scope
        access.ids[6] = self.m.constant(U32, 0); // Relaxed
        access.ids[7] = self.m.ty(access.scalar);
        let plan = if !bounded {
            11
        } else if access.ids[3] == 0 {
            12
        } else {
            13
        };
        self.storage_plan(plan, access)
    }

    fn emit_access(&mut self, inst: &Inst, access: &mut Access<'_>, bounded: bool) -> Result<u32> {
        let store = inst.base() == op::STORE;
        let value_or_ty = if store {
            self.get(access.src[access.src.len() - 1], access.scalar)?
        } else {
            self.m.ty(access.scalar)
        };
        let plan = if bounded {
            access.ids[5] = self.m.ty(access.scalar);
            access.ids[6] = value_or_ty;
            (if store { 9 } else { 7 }) + usize::from(access.ids[3] != 0)
        } else {
            access.ids[2] = value_or_ty;
            (if store { 23 } else { 21 }) + usize::from(inst.storage == storage::GLOBAL_MEMORY)
        };
        self.storage_plan(plan, access)
    }

    pub(super) fn memory(&mut self, inst: &Inst) -> Result<()> {
        let opcode = inst.base();
        let values = match opcode {
            op::LOAD => 0,
            op::ATOMIC_COMPARE_AND_SWAP => 2,
            op::STORE | op::ATOMIC_ADD..=op::ATOMIC_XOR => 1,
            _ => bail!("invalid memory opcode {opcode}"),
        };
        let src = &inst.src;
        ensure!(src.len() > values, "missing memory address");
        let end = src.len() - values;
        let mut access = Access::new(src);
        let mut bounded = false;
        match inst.storage {
            storage::GLOBAL_MEMORY_VECTOR => {
                ensure!(opcode == op::LOAD, "expected a physical vector load");
                return self.vector_load(inst);
            }
            storage::GLOBAL_MEMORY => {
                ensure!(
                    end == 2 || (opcode == op::LOAD && (3..=4).contains(&end)),
                    "invalid physical address"
                );
                let aligned = matches!(src.get(3), Some(V::Const(n)) if *n != 0);
                let plan = if end == 2 {
                    14
                } else if aligned {
                    16
                } else {
                    15
                };
                access.ids[1] = self.storage_plan(plan, &mut access)?;
            }
            storage::LOCAL_MEMORY | storage::SHARED_MEMORY => {
                let id = src[0].constant().context("nonconstant shader memory ID")? as usize;
                let (ids, specs) = if inst.storage == storage::LOCAL_MEMORY {
                    access.storage = PRIVATE;
                    (&self.mem.private, &self.ctx.resources.locals)
                } else {
                    access.storage = WORKGROUP;
                    (&self.mem.shared, &self.ctx.resources.shared)
                };
                let &base = ids.get(id).context("undeclared shader memory")?;
                let spec = &specs[id];
                ensure!(
                    end == 1 + usize::from(spec.ty & ARRAY != 0),
                    "invalid index count for {}",
                    spec.name
                );
                access.scalar = spec.ty & 255;
                self.chain(&mut access, base, end)?;
            }
            storage::CONSTANT_BUFFER | storage::STORAGE_BUFFER => {
                let [V::Const(binding), V::Const(field), ..] = src[..end] else {
                    bail!("buffer access requires constant binding and field");
                };
                let uniform = inst.storage == storage::CONSTANT_BUFFER;
                let (ids, buffers) = if uniform {
                    ensure!(opcode == op::LOAD, "invalid uniform buffer write");
                    (&self.mem.constants, &self.ctx.resources.constants)
                } else {
                    (&self.mem.buffers, &self.ctx.resources.storage_buffers)
                };
                let &(base, index) = ids
                    .get(&binding)
                    .with_context(|| format!("undeclared buffer {binding}"))?;
                let descriptor = &buffers[index];
                let field = descriptor
                    .fields
                    .get(field as usize)
                    .context("invalid buffer field")?;
                access.scalar = field.ty & 255;
                let rank = usize::from(field.ty & ARRAY != 0) + usize::from(field.ty & V4 != 0);
                ensure!(
                    end == 2 + rank,
                    "invalid index count for {}.{}",
                    descriptor.name,
                    field.name
                );
                if descriptor.bounded >= 0 {
                    if uniform {
                        ensure!(end == 4, "invalid bounded uniform address");
                        if let (V::Const(row), V::Const(lane)) = (src[2], src[3]) {
                            let word = row
                                .checked_mul(4)
                                .and_then(|n| n.checked_add(lane))
                                .context("uniform offset overflow")?;
                            check_fixed(descriptor.bounded, descriptor.fixed_words, word)?;
                        } else {
                            let result =
                                self.dynamic_uniform(&mut access, base, descriptor.bounded)?;
                            return self.store_result(inst, access.scalar, result);
                        }
                    } else {
                        ensure!(end == 3, "invalid bounded storage address");
                        self.bounded_storage(
                            &mut access,
                            base,
                            descriptor.bounded,
                            descriptor.sparse,
                        )?;
                        bounded = true;
                    }
                }
                if !bounded {
                    self.chain(&mut access, base, end)?;
                }
            }
            _ => bail!("unlowered shader memory kind {}", inst.storage),
        }
        let result = if matches!(opcode, op::LOAD | op::STORE) {
            self.emit_access(inst, &mut access, bounded)?
        } else {
            self.emit_atomic(inst, &mut access, bounded)?
        };
        if opcode == op::STORE {
            Ok(())
        } else {
            self.store_result(inst, access.scalar, result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use V::{Cbuf, Const as C, Local as L};
    use storage::{
        CONSTANT_BUFFER, GLOBAL_MEMORY, GLOBAL_MEMORY_VECTOR, SHARED_MEMORY, STORAGE_BUFFER,
    };

    fn instruction(op: i32, storage: i32, dst: impl Into<Vec<V>>, src: impl Into<Vec<V>>) -> Inst {
        Inst {
            storage,
            ..Inst::new(op, dst, src)
        }
    }

    fn module(ctx: &mut Context, code: Vec<Inst>) -> Result<Vec<u32>> {
        ctx.defs.local = [32, 1, 1];
        ctx.job = serde_json::json!({ "debug": false });
        ctx.functions.push(Function {
            ops: code,
            ..Function::default()
        });
        crate::resources::finalize(ctx)?;
        crate::backend::emit(ctx)
    }

    fn instructions(words: &[u32], opcode: u32) -> impl Iterator<Item = &[u32]> {
        let mut body = &words[5..];
        std::iter::from_fn(move || {
            let n = (*body.first()? >> 16) as usize;
            assert!(n > 0 && n <= body.len());
            let (inst, tail) = body.split_at(n);
            body = tail;
            Some(inst)
        })
        .filter(move |inst| inst[0] & 0xffff == opcode)
    }

    #[test]
    fn fixed_uniform_to_shared_preserves_word_and_lane() -> Result<()> {
        // MOV R0, c[slot][word*4] followed by STS [RZ+address*4], R0.
        for i in 0..256 {
            let (slot, word, address) = (3 + i % 14, i * 67 % 16384, i * 13 % 1024);
            let mut ctx = Context::default();
            let mem = ctx.resources.memory(1, 4096);
            let store = instruction(
                op::STORE,
                SHARED_MEMORY,
                [],
                [C(mem), C(address), Cbuf(slot, word)],
            );
            let words = module(&mut ctx, vec![store])?;
            assert!(ctx.resources.constant_binding(UNIFORM_SIZES).is_none());
            let constants: HashMap<_, _> = instructions(&words, 43).map(|i| (i[2], i[3])).collect();
            let chains: Vec<_> = instructions(&words, 65).collect();
            assert_eq!(chains.len(), 2);
            let shared = chains.iter().find(|i| i.len() == 5).unwrap();
            let uniform = chains.iter().find(|i| i.len() == 7).unwrap();
            assert_eq!(constants[&shared[4]], address as u32);
            assert_eq!(constants[&uniform[4]], 0);
            assert_eq!(constants[&uniform[5]], word as u32 / 4);
            assert_eq!(constants[&uniform[6]], word as u32 % 4);
            let load = instructions(&words, 61).next().unwrap();
            let cast = instructions(&words, 124).next().unwrap();
            let store = instructions(&words, 62).next().unwrap();
            assert_eq!(load[3], uniform[2]);
            assert_eq!(cast[3], load[2]);
            assert_eq!(store[1..], [shared[2], cast[2]]);
            assert_eq!(instructions(&words, 169).count(), 0);
            let buffer = ctx
                .resources
                .constants
                .iter_mut()
                .find(|b| b.slot == slot)
                .unwrap();
            assert_eq!(buffer.fixed_words, word + 1);
            buffer.fixed_words -= 1;
            assert!(crate::backend::emit(&ctx).is_err());
        }
        Ok(())
    }

    #[test]
    fn bounded_access_and_sparse_helpers_match_the_binding_class() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            let slot = 3 + i % 14;
            let bank = [0, 4, 255][i as usize % 3];
            let cb = ctx.resources.constant(slot);
            let sb = ctx.resources.storage(bank, i * 4, true).unwrap();
            let sparse = bank == 0;
            let bounded = bank != 255;
            let address = C(i * 13 % 1024);
            let mut args = vec![C(sb), C(0), address];
            let op = op::ATOMIC_ADD + i % 10;
            if op == op::ATOMIC_COMPARE_AND_SWAP {
                args.push(C(i + 245));
            }
            args.push(C(i * 37));
            let lane = if i % 2 == 0 { L(1) } else { L(2) };
            let words = module(
                &mut ctx,
                vec![
                    Inst::new(op::BITWISE_AND, [L(1)], [Cbuf(slot, i), C(3)]),
                    Inst::new(op::COPY, [L(2)], [L(1)]),
                    instruction(
                        op::LOAD,
                        CONSTANT_BUFFER,
                        [L(3)],
                        [C(cb), C(0), Cbuf(slot, i), lane],
                    ),
                    instruction(op::STORE, STORAGE_BUFFER, [], [C(sb), C(0), address, L(3)]),
                    instruction(op::LOAD, STORAGE_BUFFER, [L(4)], [C(sb), C(0), address]),
                    instruction(op, STORAGE_BUFFER, [L(5)], args),
                ],
            )?;
            assert_eq!(
                ctx.resources.constant_binding(STORAGE_LENGTHS).is_some(),
                bounded
            );
            assert!(ctx.resources.constant_binding(UNIFORM_SIZES).is_some());
            // Dynamic lanes with no direct mask definition need a full word comparison.
            assert_eq!(instructions(&words, 197).count(), i as usize % 2);
            assert_eq!(instructions(&words, 54).count(), if sparse { 4 } else { 1 });
            assert_eq!(instructions(&words, 57).count(), if sparse { 3 } else { 0 });
            assert_eq!(
                instructions(&words, 245).count(),
                usize::from(bounded) + usize::from(sparse)
            );
            let atomic = [234, 240, 230, 236, 237, 238, 239, 241, 229, 242][i as usize % 10];
            assert_eq!(
                instructions(&words, atomic).count(),
                1 + usize::from(sparse)
            );
            assert_eq!(words, crate::backend::emit(&ctx)?);
        }
        Ok(())
    }

    #[test]
    fn physical_access_alignment_and_vector_scratch() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            ctx.resources.physical_pointers = true;
            let memory = ctx.resources.memory(8, 0);
            let direct = i % 2 == 0;
            let n = 2 + i % 3;
            let mut src = vec![
                C(i * 16),
                C(i + 2),
                C(n),
                C(if direct { -1 } else { memory }),
            ];
            if i % 5 != 0 {
                src.push(C(16));
            }
            let dst = (0..if direct { n } else { 1 }).map(L).collect::<Vec<_>>();
            let words = module(
                &mut ctx,
                vec![
                    instruction(op::LOAD, GLOBAL_MEMORY_VECTOR, dst, src),
                    instruction(op::STORE, GLOBAL_MEMORY, [], [C(i * 16), C(i + 2), L(0)]),
                ],
            )?;
            assert_eq!(instructions(&words, 14).next().unwrap()[1], 5348);
            let load = instructions(&words, 61).next().unwrap();
            assert_eq!(load[4..], [2, if direct { 16 } else { 4 }]);
            // Non-movable loads snapshot each IR destination in Function
            // storage. Count these separately from the private scratch
            // and the final physical store, whose alignment is observable.
            let locals: Vec<_> = instructions(&words, 59)
                .filter(|var| var[3] == 7)
                .map(|var| var[2])
                .collect();
            let (snapshots, stores): (Vec<_>, Vec<_>) =
                instructions(&words, 62).partition(|store| locals.contains(&store[1]));
            assert_eq!(snapshots.len(), if direct { n as usize } else { 1 });
            assert_eq!(snapshots.len(), locals.len());
            assert_eq!(stores.len(), if direct { 1 } else { n as usize });
            assert_eq!(stores.last().unwrap()[3..], [2, 4]);
            assert_eq!(instructions(&words, 81).count(), n as usize);
            assert_eq!(instructions(&words, 120).count(), 2);
        }
        Ok(())
    }

    #[test]
    fn ampere_memory_widths_fences_and_atomic_retries() -> Result<()> {
        // These instruction signatures were measured against the pinned
        // translator. Exercise the decoder and transforms as well as the
        // memory emitter. All paths write R0 to observable shared memory.
        for i in 0..256u64 {
            let job = serde_json::json!({
                "arch": "sm86", "stage": "cs", "debug": false,
                "shared": 4096, "lmem": 4096, "local": [i%64+1, 1, 1]
            });
            let compile = |body: &[(u64, u64)]| -> Result<Vec<u32>> {
                let mut code = Vec::new();
                let mut emit = |lo: u64, hi: u64| {
                    code.extend((lo | (7 << 12)).to_le_bytes());
                    code.extend((hi | 0x000f_ea00_0000_0000).to_le_bytes());
                };
                emit(0x919 | (6 << 16), 0x2100); // S2R R6, SR_TID.X
                for &(lo, hi) in body {
                    emit(lo, hi);
                }
                emit(0x388 | (255 << 24) | (((i + 427) % 1024) << 42), 4 << 9);
                emit(0x94d, 7 << 23);
                Ok(crate::translate(&job, &code, Default::default(), false)?.1)
            };

            let size = i % 7;
            let pos = i * 16
                + match size {
                    0 | 1 => i & 3,
                    2 | 3 => (i & 1) * 2,
                    _ => 0,
                };
            let base = (255 << 24) | (pos << 40);
            for (store, load, shared) in [(0x388, 0x984, true), (0x387, 0x983, false)] {
                let words = compile(&[
                    (store | base | (6 << 32), size << 9),
                    (load | base, size << 9),
                ])?;
                // Narrow shared updates retry compare-and-swap. Local
                // updates can insert directly into the existing word.
                assert_eq!(instructions(&words, 225).count(), usize::from(shared));
                assert_eq!(instructions(&words, 201).count(), usize::from(size < 4));
                assert_eq!(
                    instructions(&words, 230).count(),
                    usize::from(shared && size < 4)
                );
                assert_eq!(
                    instructions(&words, 202).count(),
                    usize::from(matches!(size, 1 | 3))
                );
            }

            let addr = (255 << 24) | (6 << 32) | (i << 42);
            let mode = i % 9;
            let sign = i & 1;
            let words = compile(&[(0x38c | addr, (mode << 23) | (sign << 9))])?;
            let atomic = [234, 237 - sign, 239 - sign, 230, 230, 240, 241, 242, 229][mode as usize];
            assert_eq!(instructions(&words, atomic as u32).count(), 1);
            assert_eq!(
                instructions(&words, 246).count(),
                usize::from(matches!(mode, 3 | 4))
            );

            // ATOMS.CAS can return either the previous word or a success bit.
            let cas = compile(&[(0x38d | addr, 6 | (sign << 23))])?;
            assert_eq!(instructions(&cas, 230).count(), 1);
            assert_eq!(instructions(&cas, 169).count(), sign as usize);
        }
        Ok(())
    }
}
