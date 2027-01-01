// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Inspect the geometry entry point and choose the input and output channels
//! for MeshEXT lowering. Preserve declaration order, since the downstream ID
//! allocator and the entry point interface both depend on it.
use std::collections::{BTreeMap, HashMap, HashSet};

// The analyzer and the instruction writer share SPIR-V operand values.
pub(super) const OP_EXTENSION: u32 = 10;
pub(super) const OP_EXT_INST_IMPORT: u32 = 11;
pub(super) const OP_MEMORY_MODEL: u32 = 14;
pub(super) const OP_ENTRY_POINT: u32 = 15;
pub(super) const OP_EXECUTION_MODE: u32 = 16;
pub(super) const OP_CAPABILITY: u32 = 17;
pub(super) const OP_TYPE_VOID: u32 = 19;
pub(super) const OP_TYPE_BOOL: u32 = 20;
pub(super) const OP_TYPE_INT: u32 = 21;
pub(super) const OP_TYPE_FLOAT: u32 = 22;
pub(super) const OP_TYPE_VECTOR: u32 = 23;
pub(super) const OP_TYPE_ARRAY: u32 = 28;
pub(super) const OP_TYPE_RUNTIME_ARRAY: u32 = 29;
pub(super) const OP_TYPE_STRUCT: u32 = 30;
pub(super) const OP_TYPE_POINTER: u32 = 32;
pub(super) const OP_TYPE_FUNCTION: u32 = 33;
pub(super) const OP_CONSTANT: u32 = 43;
pub(super) const OP_FUNCTION: u32 = 54;
pub(super) const OP_FUNCTION_PARAMETER: u32 = 55;
pub(super) const OP_FUNCTION_END: u32 = 56;
pub(super) const OP_VARIABLE: u32 = 59;
pub(super) const OP_LOAD: u32 = 61;
pub(super) const OP_STORE: u32 = 62;
pub(super) const OP_ACCESS_CHAIN: u32 = 65;
pub(super) const OP_IN_BOUNDS_ACCESS_CHAIN: u32 = 66;
pub(super) const OP_DECORATE: u32 = 71;
pub(super) const OP_MEMBER_DECORATE: u32 = 72;
pub(super) const OP_COMPOSITE_CONSTRUCT: u32 = 80;
pub(super) const OP_COPY_OBJECT: u32 = 83;
pub(super) const OP_BITCAST: u32 = 124;
pub(super) const OP_IADD: u32 = 128;
pub(super) const OP_ISUB: u32 = 130;
pub(super) const OP_IMUL: u32 = 132;
pub(super) const OP_UDIV: u32 = 134;
pub(super) const OP_UMOD: u32 = 137;
pub(super) const OP_SELECT: u32 = 169;
pub(super) const OP_IEQUAL: u32 = 170;
pub(super) const OP_INOTEQUAL: u32 = 171;
pub(super) const OP_UGREATER_THAN_EQUAL: u32 = 174;
pub(super) const OP_ULESS_THAN: u32 = 176;
pub(super) const OP_SHIFT_RIGHT_LOGICAL: u32 = 194;
pub(super) const OP_BITWISE_AND: u32 = 199;
pub(super) const OP_EMIT_VERTEX: u32 = 218;
pub(super) const OP_END_PRIMITIVE: u32 = 219;
pub(super) const OP_EMIT_STREAM_VERTEX: u32 = 220;
pub(super) const OP_END_STREAM_PRIMITIVE: u32 = 221;
pub(super) const OP_PHI: u32 = 245;
pub(super) const OP_LOOP_MERGE: u32 = 246;
pub(super) const OP_SELECTION_MERGE: u32 = 247;
pub(super) const OP_LABEL: u32 = 248;
pub(super) const OP_BRANCH: u32 = 249;
pub(super) const OP_BRANCH_CONDITIONAL: u32 = 250;
pub(super) const OP_RETURN: u32 = 253;
pub(super) const OP_SET_MESH_OUTPUTS_EXT: u32 = 5295;

pub(super) const CAP_GEOMETRY: u32 = 2;
pub(super) const CAP_MESH_SHADING_EXT: u32 = 5283;
pub(super) const EXEC_GEOMETRY: u32 = 3;
pub(super) const EXEC_MESH_EXT: u32 = 5365;

pub(super) const EM_INVOCATIONS: u32 = 0;
pub(super) const EM_LOCAL_SIZE: u32 = 17;
pub(super) const EM_INPUT_POINTS: u32 = 19;
pub(super) const EM_INPUT_LINES: u32 = 20;
pub(super) const EM_TRIANGLES: u32 = 22;
pub(super) const EM_OUTPUT_VERTICES: u32 = 26;
pub(super) const EM_OUTPUT_POINTS: u32 = 27;
pub(super) const EM_OUTPUT_LINE_STRIP: u32 = 28;
pub(super) const EM_OUTPUT_TRIANGLE_STRIP: u32 = 29;
pub(super) const EM_OUTPUT_PRIMITIVES_EXT: u32 = 5270;
pub(super) const EM_OUTPUT_LINES_EXT: u32 = 5269;
pub(super) const EM_OUTPUT_TRIANGLES_EXT: u32 = 5298;

pub(super) const SC_INPUT: u32 = 1;
pub(super) const SC_OUTPUT: u32 = 3;
pub(super) const SC_PRIVATE: u32 = 6;
pub(super) const SC_STORAGE_BUFFER: u32 = 12;

pub(super) const DEC_BLOCK: u32 = 2;
pub(super) const DEC_ARRAY_STRIDE: u32 = 6;
pub(super) const DEC_BUILTIN: u32 = 11;
pub(super) const DEC_NO_PERSPECTIVE: u32 = 13;
pub(super) const DEC_FLAT: u32 = 14;
pub(super) const DEC_CENTROID: u32 = 16;
pub(super) const DEC_NON_WRITABLE: u32 = 24;
pub(super) const DEC_LOCATION: u32 = 30;
pub(super) const DEC_BINDING: u32 = 33;
pub(super) const DEC_DESCRIPTOR_SET: u32 = 34;
pub(super) const DEC_OFFSET: u32 = 35;
pub(super) const DEC_INTERP_COPY: &[u32] = &[DEC_FLAT, DEC_NO_PERSPECTIVE, DEC_CENTROID];

pub(super) const BUILTIN_POSITION: u32 = 0;
pub(super) const BUILTIN_POINT_SIZE: u32 = 1;
pub(super) const BUILTIN_PRIMITIVE_ID: u32 = 7;
pub(super) const BUILTIN_INVOCATION_ID: u32 = 8;
pub(super) const BUILTIN_WORKGROUP_ID: u32 = 26;
pub(super) const BUILTIN_PRIM_POINT_INDICES_EXT: u32 = 5294;
pub(super) const BUILTIN_PRIM_LINE_INDICES_EXT: u32 = 5295;
pub(super) const BUILTIN_PRIM_TRIANGLE_INDICES_EXT: u32 = 5296;
pub(super) const MAX_LOCS: u32 = 32;
const MAX_MESH_VERTS: u32 = 256;
const MAX_MESH_PRIMS: u32 = 256;
const MALFORMED: &str = "malformed SPIR-V";

// Each Location input is (variable, location, element type, scalar type,
// scalar kind, width). Output locations carry the original interpolation
// decorations, including any extra operands, in instruction order.
type InputLocation = (u32, u32, u32, u32, char, u32);
type OutputLocation = (u32, u32, u32, Vec<Vec<u32>>);
type OutputBlock = (u32, u32, BTreeMap<u32, (u32, u32)>);

#[derive(Debug, Default)]
pub(super) struct Plan {
    pub(super) entry_idx: usize,
    pub(super) entry_id: u32,
    pub(super) entry_name_words: Vec<u32>,
    pub(super) in_verts: u32,
    pub(super) out_kind: &'static str,
    pub(super) out_min_verts: u32,
    pub(super) mesh_out_mode: u32,
    pub(super) prim_idx_builtin: u32,
    pub(super) max_verts: u32,
    pub(super) max_prims: u32,
    pub(super) invocations: u32,
    pub(super) types: Vec<(u32, u32, Vec<u32>)>,
    pub(super) consts: Vec<(u32, u32, u32)>,
    pub(super) globals: Vec<u32>,
    pub(super) in_gl_in: Option<(u32, u32, u32, u32)>,
    pub(super) in_locs: Vec<InputLocation>,
    pub(super) in_prim_id: Option<(u32, u32, char)>,
    pub(super) in_inv_id: Option<(u32, u32, char)>,
    pub(super) out_per_vtx: Option<OutputBlock>,
    pub(super) out_locs: Vec<OutputLocation>,
    pub(super) out_builtins: Vec<(u32, u32, u32)>,
    pub(super) reclass_vars: HashSet<u32>,
    pub(super) used_out_members: HashSet<u32>,
}

// IDs may be sparse. Keep a declaration's original position when the same
// ID is seen again, with the latest value taking precedence.
#[derive(Default)]
struct Table<T> {
    rows: Vec<T>,
    index: HashMap<u32, usize>,
}

impl<T> Table<T> {
    fn insert(&mut self, id: u32, row: T) {
        let slot = *self.index.entry(id).or_insert(self.rows.len());
        if let Some(old) = self.rows.get_mut(slot) {
            *old = row;
        } else {
            self.rows.push(row);
        }
    }

    fn get(&self, id: u32) -> Option<&T> {
        self.rows.get(*self.index.get(&id)?)
    }
}

#[derive(Default)]
struct Decorations<'a> {
    block: bool,
    builtin: Option<u32>,
    location: Option<u32>,
    interpolation: Vec<&'a [u32]>,
}

#[derive(Default)]
struct Module<'a> {
    entry: Option<(usize, u32, &'a [u32])>,
    modes: HashMap<(u32, u32), &'a [u32]>,
    types: Table<(u32, u32, &'a [u32])>,
    consts: Table<(u32, u32, u32)>,
    globals: Table<(u32, u32, u32)>,
    decs: HashMap<u32, Decorations<'a>>,
    members: HashMap<(u32, u32), u32>,
}

impl<'a> Module<'a> {
    fn read(ops: &[(u32, &'a [u32])]) -> Result<Self, String> {
        let mut module = Self::default();
        let mut in_function = false;
        for (index, &(op, a)) in ops.iter().enumerate() {
            let word = |n: usize| a.get(n).copied().ok_or(MALFORMED);
            match op {
                OP_FUNCTION => in_function = true,
                OP_FUNCTION_END => in_function = false,
                OP_ENTRY_POINT if word(0)? == EXEC_GEOMETRY => {
                    if module.entry.is_some() {
                        return Err("multiple geometry entry points".into());
                    }
                    let id = word(1)?;
                    // The name ends at the first word containing a NUL byte.
                    // The remainder of the instruction is the old interface.
                    let name = &a[2..];
                    let end = name
                        .iter()
                        .position(|w| w.to_le_bytes().contains(&0))
                        .map_or(name.len(), |i| i + 1);
                    module.entry = Some((index, id, &name[..end]));
                }
                OP_EXECUTION_MODE => {
                    module.modes.insert((word(0)?, word(1)?), &a[2..]);
                }
                OP_DECORATE => {
                    let d = module.decs.entry(word(0)?).or_default();
                    match word(1)? {
                        DEC_BLOCK => d.block = true,
                        DEC_BUILTIN => d.builtin = Some(word(2)?),
                        DEC_LOCATION => d.location = Some(word(2)?),
                        kind if DEC_INTERP_COPY.contains(&kind) => d.interpolation.push(&a[1..]),
                        _ => {}
                    }
                }
                OP_MEMBER_DECORATE if word(2)? == DEC_BUILTIN => {
                    module.members.insert((a[0], a[1]), word(3)?);
                }
                _ if in_function => {}
                OP_TYPE_VOID
                | OP_TYPE_BOOL
                | OP_TYPE_INT
                | OP_TYPE_FLOAT
                | OP_TYPE_VECTOR
                | OP_TYPE_ARRAY
                | OP_TYPE_RUNTIME_ARRAY
                | OP_TYPE_STRUCT
                | OP_TYPE_POINTER
                | OP_TYPE_FUNCTION => {
                    let id = word(0)?;
                    // The writer builds its pointer and array caches from all
                    // declarations, including types unused by the interface.
                    if matches!(op, OP_TYPE_POINTER | OP_TYPE_ARRAY) && a.len() < 3 {
                        return Err(MALFORMED.into());
                    }
                    module.types.insert(id, (id, op, &a[1..]));
                }
                OP_CONSTANT if a.len() == 3 => module.consts.insert(a[1], (a[1], a[0], a[2])),
                OP_VARIABLE => {
                    let (tid, id, storage) = (word(0)?, word(1)?, word(2)?);
                    module.globals.insert(id, (id, tid, storage));
                }
                _ => {}
            }
        }
        Ok(module)
    }

    fn topology(&self) -> Result<Plan, String> {
        let (entry_idx, entry_id, name) = self.entry.ok_or("no geometry entry point")?;
        let mode = |m| self.modes.get(&(entry_id, m)).copied();
        let in_verts = if mode(EM_INPUT_POINTS).is_some() {
            1
        } else if mode(EM_INPUT_LINES).is_some() {
            2
        } else if mode(EM_TRIANGLES).is_some() {
            3
        } else {
            return Err("unsupported geometry input primitive".into());
        };
        let (out_kind, out_min_verts, mesh_out_mode, prim_idx_builtin) =
            if mode(EM_OUTPUT_POINTS).is_some() {
                (
                    "points",
                    1,
                    EM_OUTPUT_POINTS,
                    BUILTIN_PRIM_POINT_INDICES_EXT,
                )
            } else if mode(EM_OUTPUT_LINE_STRIP).is_some() {
                (
                    "lines",
                    2,
                    EM_OUTPUT_LINES_EXT,
                    BUILTIN_PRIM_LINE_INDICES_EXT,
                )
            } else if mode(EM_OUTPUT_TRIANGLE_STRIP).is_some() {
                (
                    "triangles",
                    3,
                    EM_OUTPUT_TRIANGLES_EXT,
                    BUILTIN_PRIM_TRIANGLE_INDICES_EXT,
                )
            } else {
                return Err("unsupported geometry output primitive".into());
            };
        let max_verts = *mode(EM_OUTPUT_VERTICES)
            .and_then(|a| a.first())
            .ok_or("missing OutputVertices")?;
        let invocations = *mode(EM_INVOCATIONS)
            .unwrap_or(&[1])
            .first()
            .ok_or(MALFORMED)?;
        if !(1..=MAX_MESH_VERTS).contains(&max_verts) || invocations == 0 {
            return Err(format!(
                "unsupported OutputVertices={max_verts} / Invocations={invocations}"
            ));
        }
        let max_prims = max_verts.saturating_sub(out_min_verts - 1).max(1);
        if max_prims > MAX_MESH_PRIMS {
            return Err(format!("unsupported OutputPrimitivesEXT={max_prims}"));
        }
        Ok(Plan {
            entry_idx,
            entry_id,
            entry_name_words: name.to_vec(),
            in_verts,
            out_kind,
            out_min_verts,
            mesh_out_mode,
            prim_idx_builtin,
            max_verts,
            max_prims,
            invocations,
            ..Plan::default()
        })
    }

    fn ty(&self, id: u32) -> Option<(u32, &'a [u32])> {
        self.types.get(id).map(|&(_, op, args)| (op, args))
    }

    fn constant(&self, id: u32) -> Option<u32> {
        self.consts.get(id).map(|&(_, _, value)| value)
    }

    // The capture buffer stores 32-bit words. Integer signedness determines
    // whether the lowerer needs to bitcast a loaded word.
    fn scalar_or_vector(&self, id: u32) -> Option<(u32, char, u32)> {
        let (scalar, width) = match self.ty(id)? {
            (OP_TYPE_VECTOR, &[scalar, width @ 2..=4, ..]) => (scalar, width),
            _ => (id, 1),
        };
        let kind = match self.ty(scalar)? {
            (OP_TYPE_FLOAT, [32]) => 'f',
            (OP_TYPE_INT, [32, 0, ..]) => 'u',
            (OP_TYPE_INT, [32, _, ..]) => 'i',
            _ => return None,
        };
        Some((scalar, kind, width))
    }

    fn block(&self, id: u32) -> Option<&'a [u32]> {
        match self.ty(id)? {
            (OP_TYPE_STRUCT, fields) if self.decs.get(&id)?.block => Some(fields),
            _ => None,
        }
    }

    fn input(
        &self,
        plan: &mut Plan,
        vid: u32,
        tid: u32,
        d: &Decorations<'_>,
    ) -> Result<(), String> {
        if let Some(builtin) = d.builtin {
            if let Some((_, kind @ ('i' | 'u'), 1)) = self.scalar_or_vector(tid) {
                let var = Some((vid, tid, kind));
                match builtin {
                    BUILTIN_PRIMITIVE_ID => plan.in_prim_id = var,
                    BUILTIN_INVOCATION_ID => plan.in_inv_id = var,
                    _ => return Err(format!("unsupported geometry input BuiltIn {builtin}")),
                }
                return Ok(());
            }
            return Err(format!("unsupported geometry input BuiltIn {builtin}"));
        }

        let Some((OP_TYPE_ARRAY, &[element, len])) = self.ty(tid) else {
            return Err("non-array geometry input variable".into());
        };
        if self.constant(len) != Some(plan.in_verts) {
            return Err("geometry input array length mismatch".into());
        }
        if let Some(fields) = self.block(element) {
            let position = (0..fields.len() as u32)
                .rev()
                .find(|&i| self.members.get(&(element, i)) == Some(&BUILTIN_POSITION))
                .ok_or("input Block without Position")?;
            plan.in_gl_in = Some((vid, tid, element, position));
        } else if let Some(loc) = d.location {
            let Some((scalar, kind, width)) =
                self.scalar_or_vector(element).filter(|_| loc < MAX_LOCS)
            else {
                return Err(format!("unsupported geometry input Location {loc}"));
            };
            plan.in_locs.push((vid, loc, element, scalar, kind, width));
        } else {
            return Err("undecorated geometry input variable".into());
        }
        Ok(())
    }

    fn output(
        &self,
        plan: &mut Plan,
        vid: u32,
        tid: u32,
        d: &Decorations<'_>,
    ) -> Result<(), String> {
        if let Some(builtin) = d.builtin {
            if !matches!(builtin, BUILTIN_POSITION | BUILTIN_POINT_SIZE) {
                return Err(format!("unsupported geometry output BuiltIn {builtin}"));
            }
            plan.out_builtins.push((vid, builtin, tid));
        } else if let Some(fields) = self.block(tid) {
            let mut members = BTreeMap::new();
            for (index, &field) in fields.iter().enumerate() {
                let index = index as u32;
                if let Some(&bi @ (BUILTIN_POSITION | BUILTIN_POINT_SIZE)) =
                    self.members.get(&(tid, index))
                {
                    members.insert(bi, (index, field));
                }
            }
            if !members.contains_key(&BUILTIN_POSITION) {
                return Err("output Block without Position".into());
            }
            plan.out_per_vtx = Some((vid, tid, members));
        } else if let Some(loc) = d.location {
            if loc >= MAX_LOCS || self.scalar_or_vector(tid).is_none() {
                return Err(format!("unsupported geometry output Location {loc}"));
            }
            let interpolation = d.interpolation.iter().map(|a| a.to_vec()).collect();
            plan.out_locs.push((vid, loc, tid, interpolation));
        } else {
            return Err("undecorated geometry output variable".into());
        }
        Ok(())
    }

    fn classify(&self, plan: &mut Plan) -> Result<(), String> {
        let empty = Decorations::default();
        for &(vid, pointer, storage) in &self.globals.rows {
            plan.globals.push(vid);
            if !matches!(storage, SC_INPUT | SC_OUTPUT) {
                continue;
            }
            let Some((OP_TYPE_POINTER, &[_, tid, ..])) = self.ty(pointer) else {
                return Err("invalid interface pointer type".into());
            };
            let d = self.decs.get(&vid).unwrap_or(&empty);
            if storage == SC_INPUT {
                self.input(plan, vid, tid, d)?;
            } else {
                self.output(plan, vid, tid, d)?;
            }
            plan.reclass_vars.insert(vid);
        }
        Ok(())
    }

    fn used_members(&self, plan: &mut Plan, ops: &[(u32, &[u32])]) -> Result<(), String> {
        let Some((variable, _, members)) = &plan.out_per_vtx else {
            return Ok(());
        };
        for &(op, args) in ops {
            match (op, args) {
                (OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN, [_, _, base, index, ..])
                    if base == variable =>
                {
                    if let Some(member) = self.constant(*index) {
                        plan.used_out_members.insert(member);
                    }
                }
                (OP_STORE, [target, ..]) if target == variable => {
                    plan.used_out_members.insert(0);
                }
                _ => {}
            }
        }
        if plan.used_out_members.is_empty() {
            let &(position, _) = members
                .get(&BUILTIN_POSITION)
                .ok_or("output Block without Position")?;
            plan.used_out_members.insert(position);
        }
        Ok(())
    }
}

fn check_emits(ops: &[(u32, &[u32])], entry: u32) -> Result<(), String> {
    let mut current = None;
    for &(op, args) in ops {
        match op {
            OP_FUNCTION => current = Some(*args.get(1).ok_or(MALFORMED)?),
            OP_FUNCTION_END => current = None,
            OP_EMIT_STREAM_VERTEX | OP_END_STREAM_PRIMITIVE => {
                return Err("multi-stream geometry emit not supported".into());
            }
            OP_EMIT_VERTEX | OP_END_PRIMITIVE if current != Some(entry) => {
                return Err(
                    "OpEmitVertex/OpEndPrimitive inside helper function not supported".into(),
                );
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn inspect(ops: &[(u32, &[u32])]) -> Result<Plan, String> {
    let module = Module::read(ops)?;
    let mut plan = module.topology()?;
    check_emits(ops, plan.entry_id)?;
    module.classify(&mut plan)?;
    module.used_members(&mut plan, ops)?;
    plan.types = module
        .types
        .rows
        .into_iter()
        .map(|(tid, op, args)| (tid, op, args.to_vec()))
        .collect();
    plan.consts = module.consts.rows;
    Ok(plan)
}
