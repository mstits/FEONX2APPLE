// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Lower a geometry shader to a one-thread MeshEXT workgroup per primitive.
//! Input vertices come from the paired vertex capture pass. The original
//! shader uses private variables until a Return flushes the assembled strip.
//! Declaration and ID order matter because modules participate in cache keys.

#[path = "vk_emit.rs"]
mod emit;
#[path = "vk_interface.rs"]
mod interface;
use interface::*;
use std::{
    collections::{HashMap, HashSet},
    ffi::{CString, c_char},
    ptr,
};

type Op<'a> = (u32, &'a [u32]);
const MALFORMED: &str = "malformed SPIR-V";

fn parse(words: &[u32]) -> Result<Vec<Op<'_>>, String> {
    let mut rest = words.get(5..).unwrap_or_default();
    let mut ops = Vec::with_capacity(rest.len() / 4);
    while let Some(&head) = rest.first() {
        let count = (head >> 16) as usize;
        ops.push((head & 0xffff, rest.get(1..count).ok_or(MALFORMED)?));
        rest = &rest[count..];
    }
    Ok(ops)
}

fn inst(out: &mut Vec<u32>, op: u32, args: &[u32]) {
    out.push(((args.len() + 1) as u32) << 16 | op);
    out.extend_from_slice(args);
}

// All caches are local to one module. Search basic types in declaration
// order. The final declaration wins for duplicate pointers and constants.
#[derive(Default)]
struct Declarations {
    next_id: u32,
    overflow: bool,
    t_u32: u32,
    constants: HashMap<u32, u32>,
    pointers: HashMap<(u32, u32), u32>,
    arrays: HashMap<(u32, u32), u32>,
    vars: Vec<u32>,
    decorations: Vec<u32>,
}

impl Declarations {
    fn alloc(&mut self) -> u32 {
        let id = self.next_id;
        if id == u32::MAX {
            self.overflow = true;
        } else {
            self.next_id += 1;
        }
        id
    }

    fn define(&mut self, op: u32, args: &[u32]) -> u32 {
        let id = self.alloc();
        self.vars.extend([((args.len() + 2) as u32) << 16 | op, id]);
        self.vars.extend_from_slice(args);
        id
    }

    fn basic(&mut self, plan: &Plan, op: u32, args: &[u32]) -> u32 {
        plan.types
            .iter()
            .find_map(|(id, ty, a)| (*ty == op && (op == OP_TYPE_BOOL || a == args)).then_some(*id))
            .unwrap_or_else(|| self.define(op, args))
    }

    fn index(&mut self, plan: &Plan) {
        let mut lengths = HashMap::new();
        for &(id, tid, val) in &plan.consts {
            if tid == self.t_u32 {
                self.constants.insert(val, id);
                lengths.insert(id, val);
            }
        }
        for (id, ty, a) in &plan.types {
            match (*ty, a.as_slice()) {
                (OP_TYPE_POINTER, [sc, t, ..]) => {
                    self.pointers.insert((*sc, *t), *id);
                }
                (OP_TYPE_ARRAY, [t, c, ..]) => {
                    if let Some(len) = lengths.get(c) {
                        self.arrays.insert((*t, *len), *id);
                    }
                }
                _ => (),
            }
        }
    }

    fn uconst(&mut self, val: u32) -> u32 {
        if let Some(&id) = self.constants.get(&val) {
            return id;
        }
        let id = self.alloc();
        inst(&mut self.vars, OP_CONSTANT, &[self.t_u32, id, val]);
        self.constants.insert(val, id);
        id
    }

    fn ptr_type(&mut self, sc: u32, elem: u32) -> u32 {
        if let Some(&id) = self.pointers.get(&(sc, elem)) {
            return id;
        }
        let id = self.define(OP_TYPE_POINTER, &[sc, elem]);
        self.pointers.insert((sc, elem), id);
        id
    }

    fn array(&mut self, elem: u32, count: u32) -> u32 {
        if let Some(&id) = self.arrays.get(&(elem, count)) {
            return id;
        }
        let id = self.alloc();
        let length = self.uconst(count);
        inst(&mut self.vars, OP_TYPE_ARRAY, &[id, elem, length]);
        self.arrays.insert((elem, count), id);
        id
    }

    fn decorate(&mut self, args: &[u32]) {
        inst(&mut self.decorations, OP_DECORATE, args);
    }

    fn variable(&mut self, id: u32, sc: u32, t: u32) {
        let ptr = self.ptr_type(sc, t);
        inst(&mut self.vars, OP_VARIABLE, &[ptr, id, sc]);
    }

    fn buffer(&mut self, members: &[u32], set: u32, binding: u32) -> u32 {
        let t = self.define(OP_TYPE_STRUCT, members);
        self.decorate(&[t, DEC_BLOCK]);
        for m in 0..members.len() as u32 {
            inst(
                &mut self.decorations,
                OP_MEMBER_DECORATE,
                &[t, m, DEC_OFFSET, m * 4],
            );
            inst(
                &mut self.decorations,
                OP_MEMBER_DECORATE,
                &[t, m, DEC_NON_WRITABLE],
            );
        }
        let v = self.alloc();
        self.variable(v, SC_STORAGE_BUFFER, t);
        self.decorate(&[v, DEC_DESCRIPTOR_SET, set]);
        self.decorate(&[v, DEC_BINDING, binding]);
        self.decorate(&[v, DEC_NON_WRITABLE]);
        v
    }

    // Reserve both IDs before synthesizing pointer types. The two arrays
    // share a shape but only the output array has interface decorations.
    fn staging(&mut self, elem: u32, count: u32, dec: u32, value: u32) -> (u32, u32) {
        let t = self.array(elem, count);
        let stage = self.alloc();
        let output = self.alloc();
        self.variable(stage, SC_PRIVATE, t);
        self.variable(output, SC_OUTPUT, t);
        self.decorate(&[output, dec, value]);
        (stage, output)
    }
}

#[derive(Clone, Copy)]
struct Channel {
    vid: u32,
    member: Option<u32>,
    elem_tid: u32,
    stg: u32,
    out_v: u32,
}

struct Builder<'a> {
    plan: &'a Plan,
    decl: Declarations,
    emitted_channels: Vec<Channel>,
    io_ptr_to_priv: HashMap<u32, u32>,
    t_bool: u32,
    t_u32: u32,
    t_f32: u32,
    t_uvec3: u32,
    t_uvec2: u32,
    t_v4f: u32,
    v_geom_in: u32,
    v_geom_params: u32,
    v_wgid: u32,
    v_vtx_cnt: u32,
    v_prim_cnt: u32,
    v_strip_len: u32,
    prim_elem_tid: u32,
    v_stg_prims: u32,
    v_out_prims: u32,
    p_sb_u32: u32,
    p_in_u32: u32,
    p_priv_prim: u32,
    p_out_prim: u32,
}

impl<'a> Builder<'a> {
    fn new(plan: &'a Plan, start: u32, set: u32) -> Self {
        let mut decl = Declarations {
            next_id: start,
            ..Default::default()
        };
        let t_bool = decl.basic(plan, OP_TYPE_BOOL, &[]);
        let t_u32 = decl.basic(plan, OP_TYPE_INT, &[32, 0]);
        decl.t_u32 = t_u32;
        let t_f32 = decl.basic(plan, OP_TYPE_FLOAT, &[32]);
        let t_uvec3 = decl.basic(plan, OP_TYPE_VECTOR, &[t_u32, 3]);
        let t_uvec2 = if plan.out_min_verts == 2 {
            decl.basic(plan, OP_TYPE_VECTOR, &[t_u32, 2])
        } else {
            0
        };
        let t_v4f = decl.basic(plan, OP_TYPE_VECTOR, &[t_f32, 4]);
        decl.index(plan);

        // Binding 28 is the captured vertex stream. Binding 29 holds six
        // primitive, stride and position fields followed by location offsets.
        let words = decl.define(OP_TYPE_RUNTIME_ARRAY, &[t_u32]);
        decl.decorate(&[words, DEC_ARRAY_STRIDE, 4]);
        let v_geom_in = decl.buffer(&[words], set, 28);
        let loc = decl.alloc();
        let n = decl.uconst(MAX_LOCS);
        inst(&mut decl.vars, OP_TYPE_ARRAY, &[loc, t_u32, n]);
        decl.decorate(&[loc, DEC_ARRAY_STRIDE, 4]);
        let v_geom_params = decl.buffer(&[t_u32, t_u32, t_u32, t_u32, t_u32, t_u32, loc], set, 29);
        let v_wgid = decl.alloc();
        decl.variable(v_wgid, SC_INPUT, t_uvec3);
        decl.decorate(&[v_wgid, DEC_BUILTIN, BUILTIN_WORKGROUP_ID]);

        decl.ptr_type(SC_PRIVATE, t_u32);
        let [v_vtx_cnt, v_prim_cnt, v_strip_len] = std::array::from_fn(|_| {
            let id = decl.alloc();
            decl.variable(id, SC_PRIVATE, t_u32);
            id
        });
        let mut emitted_channels = Vec::new();
        if let Some((vid, _, members)) = &plan.out_per_vtx {
            for (&bi, &(m, elem_tid)) in members {
                if plan.used_out_members.contains(&m) {
                    let (stg, out_v) = decl.staging(elem_tid, plan.max_verts, DEC_BUILTIN, bi);
                    emitted_channels.push(Channel {
                        vid: *vid,
                        member: Some(m),
                        elem_tid,
                        stg,
                        out_v,
                    });
                }
            }
        }
        for &(vid, bi, elem_tid) in &plan.out_builtins {
            let (stg, out_v) = decl.staging(elem_tid, plan.max_verts, DEC_BUILTIN, bi);
            emitted_channels.push(Channel {
                vid,
                member: None,
                elem_tid,
                stg,
                out_v,
            });
        }
        for (vid, loc, elem_tid, interp) in &plan.out_locs {
            let (stg, out_v) = decl.staging(*elem_tid, plan.max_verts, DEC_LOCATION, *loc);
            for d in interp {
                decl.decorate(&[&[out_v][..], d].concat());
            }
            emitted_channels.push(Channel {
                vid: *vid,
                member: None,
                elem_tid: *elem_tid,
                stg,
                out_v,
            });
        }
        let prim_elem_tid = match plan.out_min_verts {
            3 => t_uvec3,
            2 => t_uvec2,
            _ => t_u32,
        };
        let (v_stg_prims, v_out_prims) = decl.staging(
            prim_elem_tid,
            plan.max_prims,
            DEC_BUILTIN,
            plan.prim_idx_builtin,
        );
        let p_sb_u32 = decl.ptr_type(SC_STORAGE_BUFFER, t_u32);
        let p_in_u32 = decl.ptr_type(SC_INPUT, t_u32);
        let p_priv_prim = decl.ptr_type(SC_PRIVATE, prim_elem_tid);
        let p_out_prim = decl.ptr_type(SC_OUTPUT, prim_elem_tid);
        let mut io_ptr_to_priv = HashMap::new();
        for (tid, op, a) in &plan.types {
            if let (OP_TYPE_POINTER, [SC_INPUT | SC_OUTPUT, elem, ..]) = (*op, a.as_slice()) {
                io_ptr_to_priv.insert(*tid, decl.ptr_type(SC_PRIVATE, *elem));
            }
        }
        for c in &emitted_channels {
            decl.ptr_type(SC_PRIVATE, c.elem_tid);
            decl.ptr_type(SC_OUTPUT, c.elem_tid);
        }
        if plan.in_gl_in.is_some() {
            decl.ptr_type(SC_PRIVATE, t_v4f);
        }
        for &(_, _, tid, ..) in &plan.in_locs {
            decl.ptr_type(SC_PRIVATE, tid);
        }
        Self {
            plan,
            decl,
            emitted_channels,
            io_ptr_to_priv,
            t_bool,
            t_u32,
            t_f32,
            t_uvec3,
            t_uvec2,
            t_v4f,
            v_geom_in,
            v_geom_params,
            v_wgid,
            v_vtx_cnt,
            v_prim_cnt,
            v_strip_len,
            prim_elem_tid,
            v_stg_prims,
            v_out_prims,
            p_sb_u32,
            p_in_u32,
            p_priv_prim,
            p_out_prim,
        }
    }

    fn alloc(&mut self) -> u32 {
        self.decl.alloc()
    }
    fn uconst(&mut self, val: u32) -> u32 {
        self.decl.uconst(val)
    }
    fn ptr_type(&mut self, sc: u32, elem: u32) -> u32 {
        self.decl.ptr_type(sc, elem)
    }

    fn functions(&mut self, ops: &[Op<'_>]) -> Result<Vec<u32>, String> {
        let mut code = Vec::new();
        let mut entry = false;
        let mut first_label = true;
        let mut waiting = false;
        for &(op, a) in ops {
            match op {
                OP_FUNCTION => entry = *a.get(1).ok_or(MALFORMED)? == self.plan.entry_id,
                OP_FUNCTION_END => entry = false,
                OP_LABEL if entry && first_label => {
                    first_label = false;
                    waiting = true;
                    inst(&mut code, op, a);
                    continue;
                }
                _ => (),
            }
            // Local variables must directly follow the entry label.
            if entry && waiting && op != OP_VARIABLE {
                waiting = false;
                self.prologue(&mut code);
            }
            if matches!(
                op,
                OP_ACCESS_CHAIN
                    | OP_IN_BOUNDS_ACCESS_CHAIN
                    | OP_COPY_OBJECT
                    | OP_SELECT
                    | OP_PHI
                    | OP_FUNCTION_PARAMETER
            ) && let Some(&t) = self.io_ptr_to_priv.get(a.first().ok_or(MALFORMED)?)
            {
                if op == OP_FUNCTION_PARAMETER {
                    return Err(
                        "helper function parameter with Input/Output pointer not supported".into(),
                    );
                }
                let offset = code.len();
                inst(&mut code, op, a);
                code[offset + 1] = t;
                continue;
            }
            match op {
                OP_EMIT_VERTEX if entry => self.emit_vertex(&mut code),
                OP_END_PRIMITIVE if entry => {
                    inst(&mut code, OP_STORE, &[self.v_strip_len, self.uconst(0)])
                }
                OP_RETURN if entry => self.flush_and_return(&mut code),
                _ => inst(&mut code, op, a),
            }
        }
        if self.decl.overflow {
            return Err("SPIR-V identifier bound overflow".into());
        }
        Ok(code)
    }

    fn entry_point(&self, out: &mut Vec<u32>) -> Result<(), String> {
        let mut seen = HashSet::new();
        let mut args = vec![EXEC_MESH_EXT, self.plan.entry_id];
        args.extend_from_slice(&self.plan.entry_name_words);
        let ids = self
            .plan
            .globals
            .iter()
            .copied()
            .chain([
                self.v_geom_in,
                self.v_geom_params,
                self.v_wgid,
                self.v_vtx_cnt,
                self.v_prim_cnt,
                self.v_strip_len,
            ])
            .chain(self.emitted_channels.iter().map(|c| c.stg))
            .chain(self.emitted_channels.iter().map(|c| c.out_v))
            .chain([self.v_out_prims, self.v_stg_prims]);
        args.extend(ids.filter(|g| seen.insert(*g)));
        if args.len() >= u16::MAX as usize {
            return Err("SPIR-V entry point too large".into());
        }
        inst(out, OP_ENTRY_POINT, &args);
        Ok(())
    }

    fn omit(&self, op: u32, a: &[u32]) -> bool {
        let p = self.plan;
        let block = |id| {
            p.in_gl_in.is_some_and(|v| v.2 == id)
                || p.out_per_vtx.as_ref().is_some_and(|v| v.1 == id)
        };
        match (op, a) {
            (OP_EXECUTION_MODE, [id, mode, ..]) => {
                *id == p.entry_id
                    && matches!(
                        *mode,
                        EM_INPUT_POINTS
                            | EM_INPUT_LINES
                            | EM_TRIANGLES
                            | EM_INVOCATIONS
                            | EM_OUTPUT_POINTS
                            | EM_OUTPUT_LINE_STRIP
                            | EM_OUTPUT_TRIANGLE_STRIP
                    )
            }
            (OP_DECORATE, [id, d, ..]) => {
                (p.reclass_vars.contains(id)
                    && (matches!(*d, DEC_LOCATION | DEC_BUILTIN) || DEC_INTERP_COPY.contains(d)))
                    || (block(*id) && *d == DEC_BLOCK)
            }
            (OP_MEMBER_DECORATE, [id, _, DEC_BUILTIN, ..]) => block(*id),
            _ => false,
        }
    }

    fn assemble(mut self, words: &[u32], ops: &[Op<'_>]) -> Result<Vec<u32>, String> {
        const MESH: [u32; 5] = [
            u32::from_le_bytes(*b"SPV_"),
            u32::from_le_bytes(*b"EXT_"),
            u32::from_le_bytes(*b"mesh"),
            u32::from_le_bytes(*b"_sha"),
            u32::from_le_bytes(*b"der\0"),
        ];
        let mut caps = 0;
        let mut modes = 0;
        let mut decs = 0;
        let mut has_ext = false;
        let first = ops
            .iter()
            .position(|(op, _)| *op == OP_FUNCTION)
            .unwrap_or(ops.len());
        let (preamble, funcs) = ops.split_at(first);
        for (idx, &(op, a)) in preamble.iter().enumerate() {
            match op {
                OP_CAPABILITY => caps = idx + 1,
                OP_EXTENSION | OP_EXT_INST_IMPORT | OP_MEMORY_MODEL | OP_ENTRY_POINT
                | OP_EXECUTION_MODE => {
                    modes = idx + 1;
                    has_ext |= op == OP_EXTENSION && a == MESH;
                }
                OP_DECORATE | OP_MEMBER_DECORATE => decs = idx + 1,
                _ => (),
            }
        }
        modes = modes.max(caps);
        decs = decs.max(modes);

        // Lower functions first. The generated code can add constants and
        // pointer types that must precede every original global variable.
        let code = self.functions(funcs)?;
        let mut out = Vec::with_capacity(
            words.len() + self.decl.vars.len() + self.decl.decorations.len() + code.len(),
        );
        out.extend([
            words[0],
            words[1].max(0x10500),
            words[2],
            self.decl.next_id,
            words[4],
        ]);
        let mut globals = Vec::new();
        for idx in 0..=first {
            if idx == caps && !has_ext {
                inst(&mut out, OP_EXTENSION, &MESH);
            }
            if idx == modes {
                let id = self.plan.entry_id;
                inst(&mut out, OP_EXECUTION_MODE, &[id, EM_LOCAL_SIZE, 1, 1, 1]);
                inst(
                    &mut out,
                    OP_EXECUTION_MODE,
                    &[id, EM_OUTPUT_PRIMITIVES_EXT, self.plan.max_prims],
                );
                inst(&mut out, OP_EXECUTION_MODE, &[id, self.plan.mesh_out_mode]);
            }
            if idx == decs {
                out.extend_from_slice(&self.decl.decorations);
            }
            let Some(&(op, a)) = preamble.get(idx) else {
                break;
            };
            if op == OP_CAPABILITY && a == [CAP_GEOMETRY] {
                inst(&mut out, op, &[CAP_MESH_SHADING_EXT]);
            } else if idx == self.plan.entry_idx {
                self.entry_point(&mut out)?;
            } else if op == OP_VARIABLE {
                let [tid, id, _, ..] = a else {
                    return Err(MALFORMED.into());
                };
                let base = globals.len();
                inst(&mut globals, op, a);
                if self.plan.reclass_vars.contains(id) {
                    globals[base + 1] = *self.io_ptr_to_priv.get(tid).ok_or(MALFORMED)?;
                    globals[base + 3] = SC_PRIVATE;
                }
            } else if !self.omit(op, a) {
                inst(&mut out, op, a);
            }
        }
        out.extend(self.decl.vars);
        out.extend(globals);
        out.extend(code);
        Ok(out)
    }
}

fn lower(words: &[u32], set: u32) -> Result<(Vec<u32>, [u32; 5]), String> {
    let ops = parse(words)?;
    let plan = inspect(&ops)?;
    let output = Builder::new(&plan, words[3], set).assemble(words, &ops)?;
    let topology = match plan.out_kind {
        "points" => 1,
        "lines" => 2,
        "triangles" => 3,
        _ => return Err(MALFORMED.into()),
    };
    Ok((
        output,
        [
            plan.in_verts,
            topology,
            plan.max_verts,
            plan.max_prims,
            plan.invocations,
        ],
    ))
}

/// Return null on success. The caller owns either the output module
/// (feo_vk_words_free) or the diagnostic string (feo_shader_free).
///
/// # Safety
/// For non-empty input, supply an aligned slice of count words. The three
/// writable outputs are independent of one another and of the input.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_vk_mesh(
    input: *const u32,
    count: usize,
    set: u32,
    out: *mut *mut u32,
    length: *mut usize,
    info: *mut [u32; 5],
) -> *mut c_char {
    let result = std::panic::catch_unwind(|| {
        if (input.is_null() && count != 0)
            || count > isize::MAX as usize / 4
            || out.is_null()
            || length.is_null()
            || info.is_null()
        {
            return Err(MALFORMED.into());
        }
        let words = if count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(input, count) }
        };
        lower(words, set)
    })
    .unwrap_or_else(|_| Err(MALFORMED.into()));
    match result {
        Ok((words, meta)) => {
            let data = words.into_boxed_slice();
            unsafe {
                info.write(meta);
                length.write(data.len());
                out.write(Box::into_raw(data).cast());
            }
            ptr::null_mut()
        }
        Err(reason) => CString::new(reason).unwrap_or_default().into_raw(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn exhausted_ids_and_truncated_ops_preserve_caller_outputs() {
        let mut words = vec![0x0723_0203, 0x10000, 0, u32::MAX, 0];
        inst(&mut words, OP_ENTRY_POINT, &[EXEC_GEOMETRY, 1, 0]);
        inst(&mut words, OP_EXECUTION_MODE, &[1, EM_INPUT_POINTS]);
        inst(&mut words, OP_EXECUTION_MODE, &[1, EM_OUTPUT_POINTS]);
        inst(&mut words, OP_EXECUTION_MODE, &[1, EM_OUTPUT_VERTICES, 1]);
        for (input, reason) in [
            (words.as_slice(), "SPIR-V identifier bound overflow"),
            (&words[..words.len() - 1], MALFORMED),
            (&[][..], "no geometry entry point"),
        ] {
            let mut ptr = ptr::null_mut();
            let mut len = 123;
            let mut meta = [0xDEAD; 5];
            let raw = if input.is_empty() {
                ptr::null()
            } else {
                input.as_ptr()
            };
            // SAFETY: all output arguments refer to separate live storage,
            // and each returned error is released exactly once.
            unsafe {
                let error = feo_vk_mesh(raw, input.len(), 7, &mut ptr, &mut len, &mut meta);
                assert!(!error.is_null());
                assert_eq!(CStr::from_ptr(error).to_bytes(), reason.as_bytes());
                crate::feo_shader_free(error);
            }
            assert!(ptr.is_null());
            assert_eq!(len, 123);
            assert_eq!(meta, [0xDEAD; 5]);
        }
    }
}
