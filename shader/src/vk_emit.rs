// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Emit the mesh entry point's input loads, vertex staging and final copies.
//! Instruction words go directly into the function section. Reserve result
//! IDs before interning operands so new constants retain the original order.
use super::*;

struct CopyLoop {
    header: u32,
    advance: u32,
    exit: u32,
    index: u32,
    next: u32,
}

impl Builder<'_> {
    fn reserve_ids<const N: usize>(&mut self) -> [u32; N] {
        std::array::from_fn(|_| self.alloc())
    }

    fn load_param(&mut self, code: &mut Vec<u32>, member: u32, location: Option<u32>) -> u32 {
        let [ptr, value] = self.reserve_ids();
        let field = self.uconst(member);
        let mut args = [self.p_sb_u32, ptr, self.v_geom_params, field, 0];
        let n = if let Some(loc) = location {
            args[4] = self.uconst(loc);
            5
        } else {
            4
        };
        inst(code, OP_ACCESS_CHAIN, &args[..n]);
        inst(code, OP_LOAD, &[self.t_u32, value, ptr]);
        value
    }

    // The absent-component path must not touch storage. A phi selects the
    // loaded word or zero without introducing a function-scope variable.
    fn load_word(
        &mut self,
        code: &mut Vec<u32>,
        base: u32,
        offset: u32,
        words: u32,
        component: u32,
    ) -> u32 {
        let uint = self.t_u32;
        let c = self.uconst(component);
        let [present, load, skip, merge, result] = self.reserve_ids();
        inst(code, OP_ULESS_THAN, &[self.t_bool, present, c, words]);
        inst(code, OP_SELECTION_MERGE, &[merge, 0]);
        inst(code, OP_BRANCH_CONDITIONAL, &[present, load, skip]);
        inst(code, OP_LABEL, &[load]);
        let [start, index, ptr, value] = self.reserve_ids();
        inst(code, OP_IADD, &[uint, start, base, offset]);
        inst(code, OP_IADD, &[uint, index, start, c]);
        let zero = self.uconst(0);
        inst(
            code,
            OP_ACCESS_CHAIN,
            &[self.p_sb_u32, ptr, self.v_geom_in, zero, index],
        );
        inst(code, OP_LOAD, &[uint, value, ptr]);
        inst(code, OP_BRANCH, &[merge]);
        inst(code, OP_LABEL, &[skip]);
        inst(code, OP_BRANCH, &[merge]);
        inst(code, OP_LABEL, &[merge]);
        inst(code, OP_PHI, &[uint, result, value, load, zero, skip]);
        result
    }

    fn load_attribute(
        &mut self,
        code: &mut Vec<u32>,
        base: u32,
        desc: u32,
        (element, scalar, kind, width): (u32, u32, char, u32),
    ) -> u32 {
        let [offset, words] = self.reserve_ids();
        inst(
            code,
            OP_SHIFT_RIGHT_LOGICAL,
            &[self.t_u32, offset, desc, self.uconst(4)],
        );
        inst(
            code,
            OP_BITWISE_AND,
            &[self.t_u32, words, desc, self.uconst(15)],
        );

        // The interface pass accepts one scalar or a vector of 2..=4 lanes.
        let mut args = [element, 0, 0, 0, 0, 0];
        for i in 0..width {
            let word = self.load_word(code, base, offset, words, i);
            args[i as usize + 2] = if kind == 'u' {
                word
            } else {
                let value = self.alloc();
                inst(code, OP_BITCAST, &[scalar, value, word]);
                value
            };
        }
        if width == 1 {
            return args[2];
        }
        args[1] = self.alloc();
        inst(code, OP_COMPOSITE_CONSTRUCT, &args[..width as usize + 2]);
        args[1]
    }

    // Lists start at p * vertices-per-primitive. Strips start at p and
    // reverse the first two triangle corners on odd primitives.
    fn input_vertex(&mut self, code: &mut Vec<u32>, topology: u32, p: u32, corner: u32) -> u32 {
        let uint = self.t_u32;
        match self.plan.in_verts {
            1 => p,
            2 => {
                let [strip, twice, base, index] = self.reserve_ids();
                let two = self.uconst(2);
                inst(code, OP_IEQUAL, &[self.t_bool, strip, topology, two]);
                inst(code, OP_IMUL, &[uint, twice, p, two]);
                inst(code, OP_SELECT, &[uint, base, strip, p, twice]);
                inst(code, OP_IADD, &[uint, index, base, self.uconst(corner)]);
                index
            }
            _ => {
                let [strip, triple, list] = self.reserve_ids();
                inst(
                    code,
                    OP_IEQUAL,
                    &[self.t_bool, strip, topology, self.uconst(4)],
                );
                inst(code, OP_IMUL, &[uint, triple, p, self.uconst(3)]);
                inst(code, OP_IADD, &[uint, list, triple, self.uconst(corner)]);
                let strip_index = if corner == 2 {
                    let third = self.alloc();
                    inst(code, OP_IADD, &[uint, third, p, self.uconst(2)]);
                    third
                } else {
                    let parity = self.alloc();
                    let one = self.uconst(1);
                    inst(code, OP_BITWISE_AND, &[uint, parity, p, one]);
                    if corner == 0 {
                        let first = self.alloc();
                        inst(code, OP_IADD, &[uint, first, p, parity]);
                        first
                    } else {
                        let [next, second] = self.reserve_ids();
                        inst(code, OP_IADD, &[uint, next, p, one]);
                        inst(code, OP_ISUB, &[uint, second, next, parity]);
                        second
                    }
                };
                let index = self.alloc();
                inst(code, OP_SELECT, &[uint, index, strip, strip_index, list]);
                index
            }
        }
    }

    pub(super) fn prologue(&mut self, code: &mut Vec<u32>) {
        let plan = self.plan;
        let uint = self.t_u32;
        let zero = self.uconst(0);
        for counter in [self.v_vtx_cnt, self.v_prim_cnt, self.v_strip_len] {
            inst(code, OP_STORE, &[counter, zero]);
        }
        let [ptr, group] = self.reserve_ids();
        inst(
            code,
            OP_ACCESS_CHAIN,
            &[self.p_in_u32, ptr, self.v_wgid, zero],
        );
        inst(code, OP_LOAD, &[uint, group, ptr]);

        // WorkgroupId.x combines the global primitive and invocation IDs.
        let (global, invocation) = if plan.invocations == 1 {
            (group, zero)
        } else {
            let [global, invocation] = self.reserve_ids();
            let count = self.uconst(plan.invocations);
            inst(code, OP_UDIV, &[uint, global, group, count]);
            inst(code, OP_UMOD, &[uint, invocation, group, count]);
            (global, invocation)
        };
        let [count, vertices, primitives, topology, stride, position] =
            std::array::from_fn(|i| self.load_param(code, i as u32, None));

        let [valid, ready, outside] = self.reserve_ids();
        inst(code, OP_ULESS_THAN, &[self.t_bool, valid, global, count]);
        inst(code, OP_SELECTION_MERGE, &[ready, 0]);
        inst(code, OP_BRANCH_CONDITIONAL, &[valid, ready, outside]);
        inst(code, OP_LABEL, &[outside]);
        inst(code, OP_SET_MESH_OUTPUTS_EXT, &[zero, zero]);
        inst(code, OP_RETURN, &[]);
        inst(code, OP_LABEL, &[ready]);

        let [instance, primitive] = self.reserve_ids();
        inst(code, OP_UDIV, &[uint, instance, global, primitives]);
        inst(code, OP_UMOD, &[uint, primitive, global, primitives]);
        for (input, value) in [(plan.in_prim_id, primitive), (plan.in_inv_id, invocation)] {
            if let Some((var, ty, kind)) = input {
                let value = if kind == 'i' {
                    let signed = self.alloc();
                    inst(code, OP_BITCAST, &[ty, signed, value]);
                    signed
                } else {
                    value
                };
                inst(code, OP_STORE, &[var, value]);
            }
        }
        let first = self.alloc();
        inst(code, OP_IMUL, &[uint, first, instance, vertices]);

        // Location numbers were checked against MAX_LOCS by the interface pass.
        let mut descriptors = [0; MAX_LOCS as usize];
        for &(_, location, ..) in &plan.in_locs {
            descriptors[location as usize] = self.load_param(code, 6, Some(location));
        }
        for corner in 0..plan.in_verts {
            let local = self.input_vertex(code, topology, primitive, corner);
            let [index, base] = self.reserve_ids();
            inst(code, OP_IADD, &[uint, index, first, local]);
            inst(code, OP_IMUL, &[uint, base, index, stride]);
            if let Some((var, _, _, member)) = plan.in_gl_in {
                let layout = (self.t_v4f, self.t_f32, 'f', 4);
                let value = self.load_attribute(code, base, position, layout);
                let dst = self.alloc();
                let ty = self.ptr_type(SC_PRIVATE, self.t_v4f);
                inst(
                    code,
                    OP_ACCESS_CHAIN,
                    &[ty, dst, var, self.uconst(corner), self.uconst(member)],
                );
                inst(code, OP_STORE, &[dst, value]);
            }
            for &(var, location, element, scalar, kind, width) in &plan.in_locs {
                let desc = descriptors[location as usize];
                let value = self.load_attribute(code, base, desc, (element, scalar, kind, width));
                let dst = self.alloc();
                let ty = self.ptr_type(SC_PRIVATE, element);
                inst(code, OP_ACCESS_CHAIN, &[ty, dst, var, self.uconst(corner)]);
                inst(code, OP_STORE, &[dst, value]);
            }
        }
    }

    fn stage_vertex(&mut self, code: &mut Vec<u32>, vertex: u32) {
        for i in 0..self.emitted_channels.len() {
            let Channel {
                vid,
                member,
                elem_tid,
                stg,
                ..
            } = self.emitted_channels[i];
            let source = if let Some(member) = member {
                let ptr = self.alloc();
                let ty = self.ptr_type(SC_PRIVATE, elem_tid);
                inst(code, OP_ACCESS_CHAIN, &[ty, ptr, vid, self.uconst(member)]);
                ptr
            } else {
                vid
            };
            let [value, dst] = self.reserve_ids();
            inst(code, OP_LOAD, &[elem_tid, value, source]);
            let ty = self.ptr_type(SC_PRIVATE, elem_tid);
            inst(code, OP_ACCESS_CHAIN, &[ty, dst, stg, vertex]);
            inst(code, OP_STORE, &[dst, value]);
        }
    }

    fn primitive_indices(&mut self, code: &mut Vec<u32>, vertex: u32, length: u32) -> u32 {
        let uint = self.t_u32;
        match self.plan.out_min_verts {
            3 => {
                // Strip parity resets at EndPrimitive, unlike the vertex count.
                let [a, b, prior, parity, odd, first, second, triangle] = self.reserve_ids();
                let two = self.uconst(2);
                let one = self.uconst(1);
                inst(code, OP_ISUB, &[uint, a, vertex, two]);
                inst(code, OP_ISUB, &[uint, b, vertex, one]);
                inst(code, OP_ISUB, &[uint, prior, length, two]);
                inst(code, OP_BITWISE_AND, &[uint, parity, prior, one]);
                inst(
                    code,
                    OP_INOTEQUAL,
                    &[self.t_bool, odd, parity, self.uconst(0)],
                );
                inst(code, OP_SELECT, &[uint, first, odd, b, a]);
                inst(code, OP_SELECT, &[uint, second, odd, a, b]);
                inst(
                    code,
                    OP_COMPOSITE_CONSTRUCT,
                    &[self.t_uvec3, triangle, first, second, vertex],
                );
                triangle
            }
            2 => {
                let [previous, line] = self.reserve_ids();
                inst(code, OP_ISUB, &[uint, previous, vertex, self.uconst(1)]);
                inst(
                    code,
                    OP_COMPOSITE_CONSTRUCT,
                    &[self.t_uvec2, line, previous, vertex],
                );
                line
            }
            _ => vertex,
        }
    }

    pub(super) fn emit_vertex(&mut self, code: &mut Vec<u32>) {
        let uint = self.t_u32;
        let boolean = self.t_bool;
        let [vertex, can_emit, body, done] = self.reserve_ids();
        inst(code, OP_LOAD, &[uint, vertex, self.v_vtx_cnt]);
        inst(
            code,
            OP_ULESS_THAN,
            &[boolean, can_emit, vertex, self.uconst(self.plan.max_verts)],
        );
        inst(code, OP_SELECTION_MERGE, &[done, 0]);
        inst(code, OP_BRANCH_CONDITIONAL, &[can_emit, body, done]);
        inst(code, OP_LABEL, &[body]);
        self.stage_vertex(code, vertex);

        let [length, count] = self.reserve_ids();
        inst(code, OP_LOAD, &[uint, length, self.v_strip_len]);
        inst(code, OP_LOAD, &[uint, count, self.v_prim_cnt]);
        let [enough, room, emit, start, after] = self.reserve_ids();
        let threshold = self.uconst(self.plan.out_min_verts - 1);
        let limit = self.uconst(self.plan.max_prims);
        inst(
            code,
            OP_UGREATER_THAN_EQUAL,
            &[boolean, enough, length, threshold],
        );
        inst(code, OP_ULESS_THAN, &[boolean, room, count, limit]);
        inst(code, OP_SELECT, &[boolean, emit, enough, room, enough]);
        inst(code, OP_SELECTION_MERGE, &[after, 0]);
        inst(code, OP_BRANCH_CONDITIONAL, &[emit, start, after]);
        inst(code, OP_LABEL, &[start]);

        let indices = self.primitive_indices(code, vertex, length);
        let [ptr, next] = self.reserve_ids();
        inst(
            code,
            OP_ACCESS_CHAIN,
            &[self.p_priv_prim, ptr, self.v_stg_prims, count],
        );
        inst(code, OP_STORE, &[ptr, indices]);
        let one = self.uconst(1);
        inst(code, OP_IADD, &[uint, next, count, one]);
        inst(code, OP_STORE, &[self.v_prim_cnt, next]);
        inst(code, OP_BRANCH, &[after]);
        inst(code, OP_LABEL, &[after]);

        let [next_vertex, next_length] = self.reserve_ids();
        inst(code, OP_IADD, &[uint, next_vertex, vertex, one]);
        inst(code, OP_IADD, &[uint, next_length, length, one]);
        inst(code, OP_STORE, &[self.v_vtx_cnt, next_vertex]);
        inst(code, OP_STORE, &[self.v_strip_len, next_length]);
        inst(code, OP_BRANCH, &[done]);
        inst(code, OP_LABEL, &[done]);
    }

    // The first copy needs its own predecessor block. The second starts at
    // the first loop's exit. Both loop headers select the index with OpPhi.
    fn begin_copy(
        &mut self,
        code: &mut Vec<u32>,
        count: u32,
        predecessor: Option<u32>,
    ) -> CopyLoop {
        let [header, body, advance, exit] = self.reserve_ids();
        let before = predecessor.unwrap_or_else(|| {
            let label = self.alloc();
            inst(code, OP_BRANCH, &[label]);
            inst(code, OP_LABEL, &[label]);
            label
        });
        inst(code, OP_BRANCH, &[header]);
        inst(code, OP_LABEL, &[header]);
        let [index, next, valid] = self.reserve_ids();
        inst(
            code,
            OP_PHI,
            &[self.t_u32, index, self.uconst(0), before, next, advance],
        );
        inst(code, OP_ULESS_THAN, &[self.t_bool, valid, index, count]);
        inst(code, OP_LOOP_MERGE, &[exit, advance, 0]);
        inst(code, OP_BRANCH_CONDITIONAL, &[valid, body, exit]);
        inst(code, OP_LABEL, &[body]);
        CopyLoop {
            header,
            advance,
            exit,
            index,
            next,
        }
    }

    fn copy_element(&mut self, code: &mut Vec<u32>, index: u32, channel: Option<Channel>) {
        let [src, value, dst] = self.reserve_ids();
        let (element, staging, output, private_ty, output_ty) = if let Some(c) = channel {
            (
                c.elem_tid,
                c.stg,
                c.out_v,
                self.ptr_type(SC_PRIVATE, c.elem_tid),
                self.ptr_type(SC_OUTPUT, c.elem_tid),
            )
        } else {
            (
                self.prim_elem_tid,
                self.v_stg_prims,
                self.v_out_prims,
                self.p_priv_prim,
                self.p_out_prim,
            )
        };
        inst(code, OP_ACCESS_CHAIN, &[private_ty, src, staging, index]);
        inst(code, OP_LOAD, &[element, value, src]);
        inst(code, OP_ACCESS_CHAIN, &[output_ty, dst, output, index]);
        inst(code, OP_STORE, &[dst, value]);
    }

    fn end_copy(&mut self, code: &mut Vec<u32>, loop_: &CopyLoop) {
        inst(code, OP_BRANCH, &[loop_.advance]);
        inst(code, OP_LABEL, &[loop_.advance]);
        inst(
            code,
            OP_IADD,
            &[self.t_u32, loop_.next, loop_.index, self.uconst(1)],
        );
        inst(code, OP_BRANCH, &[loop_.header]);
        inst(code, OP_LABEL, &[loop_.exit]);
    }

    pub(super) fn flush_and_return(&mut self, code: &mut Vec<u32>) {
        let [vertices, primitives] = self.reserve_ids();
        inst(code, OP_LOAD, &[self.t_u32, vertices, self.v_vtx_cnt]);
        inst(code, OP_LOAD, &[self.t_u32, primitives, self.v_prim_cnt]);
        inst(code, OP_SET_MESH_OUTPUTS_EXT, &[vertices, primitives]);

        let vertex = self.begin_copy(code, vertices, None);
        for i in 0..self.emitted_channels.len() {
            self.copy_element(code, vertex.index, Some(self.emitted_channels[i]));
        }
        self.end_copy(code, &vertex);

        let primitive = self.begin_copy(code, primitives, Some(vertex.exit));
        self.copy_element(code, primitive.index, None);
        self.end_copy(code, &primitive);
        inst(code, OP_RETURN, &[]);
    }
}
