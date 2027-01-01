// SPDX-License-Identifier: MIT
//! Shader operands and per-invocation storage for SPIR-V generation.
//! Adapted from Ryujinx.Graphics.Shader/CodeGen/Spirv/CodeGenContext.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;

const PRIVATE: u32 = 6;
const FUNCTION: u32 = 7;

#[derive(Clone, Copy)]
enum Place {
    // Direct values start undefined. The first access must be a write
    // and every access must belong to this same basic block.
    Direct { block: usize, id: u32, ty: i32 },
    // An explicit same-block temporary starts with the type of its producer.
    Temporary { block: usize, ty: i32 },
    // Pointer variables are declared on first use. A 32-bit register can
    // hold a float, integer or predicate with no numeric conversion.
    Variable { ptr: u32, ty: i32 },
}

const UNALLOCATED: Place = Place::Variable { ptr: 0, ty: S32 };

impl Place {
    fn addressable(&mut self) {
        match *self {
            Self::Direct { ty, .. } | Self::Temporary { ty, .. } => {
                *self = Self::Variable { ptr: 0, ty };
            }
            Self::Variable { .. } => (),
        }
    }

    fn storage_type(&mut self) -> &mut i32 {
        match self {
            Self::Direct { ty, .. } | Self::Temporary { ty, .. } | Self::Variable { ty, .. } => ty,
        }
    }
}

#[derive(Default)]
pub(super) struct Values {
    pub(super) args: Vec<u32>,
    places: HashMap<V, Place>,
    // A register accessed from multiple shader functions lives in Private
    // storage so a callee's writes are visible when control returns.
    shared: HashMap<V, u32>,
}

impl Values {
    pub(super) fn new(functions: &[Function]) -> Self {
        let mut values = Self::default();
        if functions.len() > 1 {
            let mut owners = HashMap::new();
            for f in functions {
                for inst in &f.ops {
                    for &v in inst.src.iter().chain(&inst.dst) {
                        if matches!(v, V::Reg(..)) && *owners.entry(v).or_insert(f.id) != f.id {
                            values.shared.insert(v, 0);
                        }
                    }
                }
            }
        }
        values
    }

    // A synthetic continue can bypass a backedge test's original definition.
    // The loop pass requests storage before the first instruction is emitted.
    pub(super) fn indirect(&mut self, v: V) {
        if let Some(place) = self.places.get_mut(&v) {
            place.addressable();
        }
    }

    // A call already owns a distinct Function pointer for each out argument.
    // A block-local output can use it directly. Loading into another local
    // here would create unused Metal temporaries for unconsumed tuple lanes.
    pub(super) fn bind_output(&mut self, v: V, ptr: u32) -> bool {
        if let Some(place @ Place::Temporary { .. }) = self.places.get_mut(&v) {
            *place = Place::Variable { ptr, ty: S32 };
            true
        } else {
            false
        }
    }

    pub(super) fn start(&mut self, code: &[Inst], debug: bool) {
        self.args.clear();
        self.places.clear();
        let mut block = 0;
        for inst in code {
            // Keep a predicate logical through branch joins. An operand
            // written by any untyped operation needs full 32-bit storage.
            let ty = if matches!(inst.base(),
                op::COMPARE_EQUAL..=op::COMPARE_NOT_EQUAL | op::IS_NAN |
                op::LOGICAL_AND..=op::LOGICAL_OR | op::VOTE_ALL..=op::VOTE_ANY
            ) {
                BOOL
            } else {
                S32
            };
            for (values, write) in [(&inst.src, false), (&inst.dst, true)] {
                for &v in values {
                    if !matches!(v, V::Local(_) | V::Reg(..)) {
                        continue;
                    }
                    self.places
                        .entry(v)
                        .and_modify(|place| {
                            if write && ty == S32 {
                                *place.storage_type() = S32;
                            }
                            // Mutable helper locals may alternate between a
                            // predicate and an integer. Do not infer their type
                            // from only the first write, even in debug mode.
                            if (write && matches!(v, V::Local(_)))
                                || matches!(*place,
                                Place::Direct { block: first, .. } |
                                Place::Temporary { block: first, .. } if first != block)
                            {
                                place.addressable();
                            }
                        })
                        .or_insert_with(|| {
                            if !write || self.shared.contains_key(&v) {
                                UNALLOCATED
                            } else if matches!(v, V::Local(_))
                                && (debug || !crate::ast_optimizer::movable(inst.op))
                            {
                                Place::Temporary { block, ty }
                            } else {
                                Place::Direct { block, id: 0, ty }
                            }
                        });
                }
            }
            if matches!(
                inst.base(),
                op::MARK_LABEL | op::BRANCH..=op::BRANCH_IF_TRUE | op::RETURN | op::DISCARD
            ) {
                block += 1;
            }
        }
    }
}

impl Backend<'_> {
    // GPU predicates encode true as all ones. OpBitcast cannot take a
    // logical operand, so convert through a signed integer of equal width.
    pub(super) fn cast(&mut self, from: i32, to: i32, id: u32) -> u32 {
        if from == to {
            return id;
        }
        let shape = from & V4;
        if from & 255 == BOOL {
            let integer = S32 | shape;
            let yes = self.m.constant(integer, u32::MAX);
            let no = self.m.constant(integer, 0);
            let bits = self.op(169, integer, &[id, yes, no]);
            return self.cast(integer, to, bits);
        }
        if to & 255 == BOOL {
            let integer = S32 | (to & V4);
            let bits = self.cast(from, integer, id);
            let zero = self.m.constant(integer, 0);
            return self.op(171, to, &[bits, zero]);
        }
        if shape == to & V4 {
            // A scalar constant consumed as FP64 is a widened FP32. Packed
            // doubles instead have different vector shapes and bitcast below.
            if from & 255 == F64 {
                let single = self.op(115, F32 | shape, &[id]);
                return self.cast(F32 | shape, to, single);
            }
            if to & 255 == F64 {
                let single = self.cast(from, F32 | shape, id);
                return self.op(115, to, &[single]);
            }
        }
        self.op(124, to, &[id])
    }

    fn argument(&self, index: i32) -> Result<u32> {
        self.values
            .args
            .get(index as usize)
            .copied()
            .context("Argument outside function signature")
    }

    fn variable(&mut self, v: V, ty: i32) -> Place {
        let (ptr, ty) = if let Some(slot) = self.values.shared.get_mut(&v) {
            if *slot == 0 {
                let word = self.m.ty(S32);
                let ty = self.m.decl(32, &[PRIVATE, word]);
                let zero = self.m.constant(S32, 0);
                *slot = self.m.initialized_global(ty, PRIVATE, zero);
            }
            (*slot, S32)
        } else {
            let ty = if matches!(ty, F32 | U32) { S32 } else { ty };
            let elem = self.m.ty(ty);
            let ptr_ty = self.ptr_ty(FUNCTION, elem);
            let zero = self.m.constant(ty, 0);
            (self.m.variable(ptr_ty, Some(zero)), ty)
        };
        let place = Place::Variable { ptr, ty };
        self.values.places.insert(v, place);
        place
    }

    pub(super) fn get_typed(&mut self, v: V) -> Result<(u32, i32)> {
        let place = match v {
            V::Undef => return Ok((self.m.constant(S32, 0), S32)),
            V::Const(bits) => return Ok((self.m.constant(S32, bits as u32), S32)),
            V::Cbuf(slot, offset) => return self.cbuf(slot, offset),
            V::Arg(index) => Place::Variable {
                ptr: self.argument(index)?,
                ty: S32,
            },
            V::Reg(index, kind) if reg(index, kind) != v => {
                return self.get_typed(reg(index, kind));
            }
            V::Reg(..) | V::Local(_) => match self.values.places.get(&v).copied() {
                Some(Place::Variable { ptr: 0, ty }) => self.variable(v, ty),
                None => self.variable(v, S32),
                Some(place) => place,
            },
            V::Label(_) => bail!("Label used as a value"),
        };
        match place {
            Place::Temporary { .. } => bail!("Read of {v:?} before definition"),
            Place::Direct { id, ty, .. } => {
                ensure!(id != 0, "Read of {v:?} before definition");
                Ok((id, ty))
            }
            Place::Variable { ptr, ty } => Ok((self.op(61, ty, &[ptr]), ty)),
        }
    }

    pub(super) fn get(&mut self, v: V, ty: i32) -> Result<u32> {
        match v {
            V::Undef => Ok(self.m.constant(ty, 0)),
            V::Const(bits) => Ok(self.m.constant(ty, bits as u32)),
            _ => {
                let (id, from) = self.get_typed(v)?;
                Ok(self.cast(from, ty, id))
            }
        }
    }

    pub(super) fn put(&mut self, v: V, ty: i32, id: u32) -> Result<()> {
        let dest = match v {
            V::Undef | V::Const(_) => return Ok(()),
            V::Reg(index, kind) if reg(index, kind) != v => return Ok(()),
            V::Reg(..) | V::Local(_) => match self.values.places.get_mut(&v) {
                Some(place @ Place::Temporary { .. }) => {
                    // Keep loads and other non-movable operations at their IR
                    // evaluation point. Debug mode also retains arithmetic
                    // intermediates for the Metal shader debugger.
                    let element = self.m.ty(ty);
                    let pointer = self.m.decl(32, &[FUNCTION, element]);
                    *place = Place::Variable {
                        ptr: self.m.variable(pointer, None),
                        ty,
                    };
                    *place
                }
                Some(place @ Place::Direct { .. }) => {
                    *place = Place::Direct { block: 0, id, ty };
                    return Ok(());
                }
                Some(Place::Variable { ptr: 0, ty: stored }) => {
                    let storage = if ty == BOOL { *stored } else { ty };
                    self.variable(v, storage)
                }
                None => self.variable(v, ty),
                Some(place) => *place,
            },
            V::Arg(index) => Place::Variable {
                ptr: self.argument(index)?,
                ty: S32,
            },
            _ => bail!("Invalid assignment target {v:?}"),
        };
        let Place::Variable { ptr, ty: target } = dest else {
            unreachable!()
        };
        let value = self.cast(ty, target, id);
        self.m.emit(62, &[ptr, value]);
        Ok(())
    }

    pub(super) fn store_result(&mut self, inst: &Inst, ty: i32, id: u32) -> Result<()> {
        match inst.dst.as_slice() {
            [] => Ok(()),
            &[dst] => {
                // StructuredProgram represents scalar storage loads as FP32
                // bit patterns. The subsequent Metal sparse atomic and
                // subword-store passes recognize this typed snapshot.
                if inst.op == op::LOAD
                    && inst.storage == storage::STORAGE_BUFFER
                    && matches!(ty, U32 | S32)
                    && matches!(dst, V::Local(_))
                {
                    let bits = self.cast(ty, F32, id);
                    self.put(dst, F32, bits)
                } else {
                    self.put(dst, ty, id)
                }
            }
            dests => {
                ensure!(
                    dests.len() == 1 + ((ty & V4) >> 8) as usize,
                    "Invalid result width for {}",
                    inst.op
                );
                for (index, &dst) in dests.iter().enumerate() {
                    let word = self.op(81, ty & 255, &[id, index as u32]);
                    self.put(dst, ty & 255, word)?;
                }
                Ok(())
            }
        }
    }
}
