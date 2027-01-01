// SPDX-License-Identifier: MIT
//! Stage interfaces and SPIR-V execution modes. Derived from Ryujinx
//! CodeGen/Spirv/{Declarations,Instructions,IoMap,SpirvGenerator}.cs.
//! Copyright (c) Ryujinx Team and Contributors and copyright (c) 2026 seedds.
use super::*;
use crate::{
    ir::{
        io::{
            self as vars, FRAGMENT_OUTPUT_COLOR as COLOR, POSITION, USER_DEFINED as USER,
            USER_DEFINED_PER_VERTEX as PER_VERTEX,
        },
        storage::{INPUT, OUTPUT},
    },
    spirv_types::TABLES,
    spv_blocks as blocks, spv_declarations as decl, spv_modes,
    stage::{Stage, aggregate},
};

const VERTEX: i32 = 1;
const FRAGMENT: i32 = 5;
const LANE: i32 = vars::SUBGROUP_LANE_ID;
const ARRAY: i32 = 1 << 10;
const LOCATIONS: usize = TABLES.io[USER as usize][2] as usize;
const EXTENSIONS: [&str; 6] = [
    "SPV_KHR_physical_storage_buffer",
    "SPV_KHR_fragment_shader_barycentric",
    "SPV_EXT_fragment_shader_interlock",
    "SPV_NV_geometry_shader_passthrough",
    "SPV_EXT_shader_viewport_index_layer",
    "SPV_NV_viewport_array2",
];

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct Key {
    storage: i32,
    variable: i32,
    location: i32,
}

impl Key {
    fn builtin(storage: i32, variable: i32) -> Self {
        Self {
            storage,
            variable,
            location: 0,
        }
    }

    fn array(self, indexing: i32) -> bool {
        let flag = if self.storage >= OUTPUT { 2 } else { 1 };
        self.variable == USER && indexing & flag != 0
    }

    // For an indexed user array, location is a subscript after the outer
    // vertex index. Otherwise it chooses the variable before any subscripts.
    fn parse(inst: &Inst, indexing: i32) -> Result<(Self, &[V])> {
        let Some((&V::Const(variable), mut indices)) = inst.src.split_first() else {
            bail!("Expected constant shader I/O variable");
        };
        let mut key = Self::builtin(inst.storage, variable);
        if (variable == USER && !key.array(indexing))
            || variable == COLOR
            || (variable == PER_VERTEX && inst.storage < OUTPUT)
        {
            let Some((&V::Const(location), rest)) = indices.split_first() else {
                bail!("Expected constant location for shader I/O {variable}");
            };
            key.location = location;
            indices = rest;
        }
        Ok((key, indices))
    }

    fn row(self, defs: &Stage, indexing: i32) -> Result<decl::Io> {
        let [built_in, builtin_type, length, vertex, member] = *TABLES
            .io
            .get(self.variable as usize)
            .context("Invalid shader I/O variable")?;
        let loc = self.location as usize;
        let mut mode = 0;
        let custom_type = match self.variable {
            USER => {
                if defs.stage == FRAGMENT {
                    mode = defs
                        .imap
                        .get(loc)
                        .context("Invalid interpolation location")?[1];
                }
                if self.array(indexing) {
                    ARRAY | V4 | F32
                } else if defs.stage == VERTEX && self.storage < OUTPUT {
                    V4 | aggregate(
                        *defs
                            .attr
                            .get(loc)
                            .context("Invalid vertex input location")?,
                    )
                } else {
                    V4 | F32
                }
            }
            COLOR => {
                V4 | aggregate(
                    *defs
                        .fout
                        .get(loc)
                        .context("Invalid fragment output location")?,
                )
            }
            PER_VERTEX => V4 | F32,
            _ if builtin_type == 0 => bail!("Unknown variable {}", self.variable),
            _ => 0,
        };
        // The offline CLI translates independent stages, with no linked
        // next-stage patch map or transform feedback enabled.
        Ok(decl::Io {
            storage: self.storage,
            variable: self.variable,
            location: self.location,
            built_in,
            builtin_type,
            length,
            vertex,
            member,
            custom_type,
            mode,
            patch_location: self.location,
            ..Default::default()
        })
    }
}

#[derive(Default)]
pub(super) struct Io {
    // Value pairs are the variable ID and the aggregate type within any
    // outer vertex array. Per-vertex block members share a single variable.
    variables: HashMap<Key, (u32, i32)>,
    split: Option<[u32; LOCATIONS]>,
}

fn imap([packed, first]: [i32; 2]) -> blocks::Imap {
    blocks::Imap {
        lanes: packed.to_le_bytes(),
        first,
    }
}

pub(crate) fn io_notes(ctx: &mut Context) {
    if ctx.defs.stage != FRAGMENT
        || ctx.indexing & 1 == 0
        || !ctx
            .functions
            .iter()
            .flat_map(|f| &f.ops)
            .any(|i| i.storage == INPUT && i.src.first() == Some(&V::Const(USER)))
    {
        return;
    }
    let names = ["Unused", "Constant", "Perspective", "ScreenLinear"];
    for location in 0..LOCATIONS {
        let row = imap(ctx.defs.imap[location]);
        if blocks::interpolation(row).mixed != 0 {
            let [x, y, z, w] = row.lanes.map(|v| names[v as usize]);
            let first = names[row.first as usize];
            ctx.note(format!("Indexed fragment input location {location} has mixed component interpolation modes ({x}, {y}, {z}, {w}); using {first}."));
        }
    }
}

fn module_inputs(ctx: &Context, keys: &[Key], helpers: i32) -> spv_modes::Inputs {
    let defs = &ctx.defs;
    let input = |var| i32::from(keys.contains(&Key::builtin(INPUT, var)));
    let output = |var| i32::from(keys.contains(&Key::builtin(OUTPUT, var)));
    spv_modes::Inputs {
        stage: defs.stage,
        api: 1, // TargetApi.Vulkan
        helpers,
        patch: 1, // Triangles
        input_topology: defs.input_topology,
        output_topology: defs.output_topology,
        threads: defs.threads,
        max_vertices: defs.max_output_vertices,
        local_size: defs.local,
        sparse_buffers: i32::from(ctx.resources.storage_buffers.iter().any(|b| b.sparse)),
        physical_pointers: i32::from(ctx.resources.physical_pointers),
        float64: i32::from(!ctx.softfloat64),
        interlock: 1,
        passthrough: i32::from(defs.gp_passthrough),
        host_passthrough: i32::from(!defs.geometry),
        upper_left: 1,
        early_z: i32::from(defs.early_z),
        input_layer: input(vars::LAYER),
        primitive_id: input(vars::PRIMITIVE_ID),
        sample_id: input(vars::SAMPLE_ID),
        barycentric: input(vars::BARY_COORD),
        barycentric_no_persp: input(vars::BARY_COORD_NO_PERSP),
        output_layer: output(vars::LAYER),
        viewport_index: output(vars::VIEWPORT_INDEX),
        viewport_mask: output(vars::VIEWPORT_MASK) | input(vars::VIEWPORT_MASK),
        depth: output(vars::FRAGMENT_OUTPUT_DEPTH),
        ..Default::default()
    }
}

impl Backend<'_> {
    pub(super) fn modes(&mut self) -> Result<()> {
        let ctx = self.ctx;
        ensure!(
            (0..=FRAGMENT).contains(&ctx.defs.stage),
            "Invalid shader stage {}",
            ctx.defs.stage
        );
        let mut keys = Vec::new();
        let mut helpers = 0;
        for inst in ctx.functions.iter().flat_map(|f| &f.ops) {
            match inst.base() {
                op::LOAD | op::STORE if (1..=4).contains(&inst.storage) => {
                    let (key, _) = Key::parse(inst, ctx.indexing)?;
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                op::FSI_BEGIN | op::FSI_END => helpers |= 1 << 11,
                op::SWIZZLE_ADD => helpers |= 1 << 10,
                op::SHUFFLE..=op::SHUFFLE_XOR if inst.src.len() >= 3 => {
                    let lane = Key::builtin(INPUT, LANE);
                    if !keys.contains(&lane) {
                        keys.push(lane);
                    }
                }
                _ => {}
            }
        }
        let inputs = module_inputs(ctx, &keys, helpers);
        let mut plan = spv_modes::Plan::default();
        plan.requirements(&inputs);
        plan.execution_modes(&inputs);
        for &cap in &plan.capabilities[..plan.capability_count as usize] {
            self.m.cap(cap as u32);
        }
        // The stage planner requests ShaderViewportIndexLayerEXT for
        // vertex/tessellation outputs. Fragment inputs and geometry outputs
        // also need a capability on their ViewportIndex decoration.
        if keys.contains(&Key::builtin(INPUT, vars::VIEWPORT_INDEX))
            || (inputs.stage == 4 && inputs.viewport_index != 0)
        {
            self.m.cap(57); // MultiViewport
        }
        for &ext in &plan.extensions[..plan.extension_count as usize] {
            self.m.extension(EXTENSIONS[ext as usize]);
        }
        self.m.addressing = plan.addressing as u32;
        for mode in &plan.modes[..plan.mode_count as usize] {
            match mode.code {
                -1 => bail!("Invalid input topology \"{}\".", inputs.input_topology),
                -2 => bail!("Invalid output topology \"{}\".", inputs.output_topology),
                _ => self.m.mode(
                    self.main,
                    mode.code as u32,
                    &mode.args.map(|n| n as u32)[..mode.count as usize],
                ),
            }
        }
        let lane = Key::builtin(INPUT, LANE);
        if plan.subgroup_lane != 0 && !keys.contains(&lane) {
            keys.push(lane);
        }
        let state = decl::Interface {
            stage: inputs.stage,
            indexed: ctx.indexing & 1,
            vertices: ctx.defs.input_vertices(),
            threads: inputs.threads,
            gp_passthrough: inputs.passthrough,
            supports_passthrough: inputs.host_passthrough,
            reduced_precision: i32::from(self.reduced),
            ..Default::default()
        };
        let mut rows = keys
            .iter()
            .map(|key| key.row(&ctx.defs, ctx.indexing))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            decl::interface(&state, &mut rows),
            "Invalid SPIR-V declaration plan"
        );
        // Match the generator's input, split-input, output, patch-in,
        // patch-out order independently of the order of first use.
        let mut groups: [Vec<u32>; 4] = Default::default();
        for (key, row) in keys.into_iter().zip(rows) {
            match row.plan.action {
                decl::SKIP => continue,
                decl::SPLIT => self.declare_split(),
                _ => {
                    let var = self.declare_io(&row);
                    self.io.variables.insert(key, (var, row.plan.ty));
                    groups[(key.storage - 1) as usize].push(var);
                }
            }
        }
        self.declare_vertices(state, &mut groups);
        if let Some(inputs) = self.io.split {
            groups[0].extend(inputs);
        }
        for i in [0, 2, 1, 3] {
            self.interfaces.extend(&groups[i]);
        }
        Ok(())
    }

    fn io_array(&mut self, element: u32, count: i32) -> u32 {
        let length = self.m.constant(U32, count as u32);
        self.m.decl(28, &[element, length])
    }

    fn declare_io(&mut self, row: &decl::Io) -> u32 {
        let storage = if row.storage >= OUTPUT { 3 } else { 1 };
        let mut ty = self.m.ty(row.plan.ty & !ARRAY);
        if row.plan.ty & ARRAY != 0 {
            ty = self.io_array(ty, row.length);
        }
        if row.plan.action == decl::WRAP_ARRAY {
            ty = self.io_array(ty, row.plan.outer_length);
        }
        let pointer = self.ptr_ty(storage, ty);
        let var = self.m.global(pointer, storage);
        for [code, value] in row.plan.decorations {
            match code {
                0 => break,
                decl::LDTRAM_NAME => self
                    .m
                    .name(var, &format!("dm_pv{}_{}", value / 3, value % 3)),
                code if code < 0 => self.m.decorate(var, (-code) as u32, &[]),
                _ => self.m.decorate(var, code as u32, &[value as u32]),
            }
        }
        var
    }

    fn declare_split(&mut self) {
        let ty = self.m.ty(V4 | F32);
        let ptr = self.ptr_ty(1, ty);
        self.io.split = Some(std::array::from_fn(|i| {
            let var = self.m.global(ptr, 1);
            self.m.decorate(var, 30, &[i as u32]);
            let decoration = blocks::interpolation(imap(self.ctx.defs.imap[i])).decoration;
            if decoration != 0 {
                self.m.decorate(var, decoration as u32, &[]);
            }
            var
        }));
    }

    fn declare_vertices(&mut self, state: decl::Interface, groups: &mut [Vec<u32>; 4]) {
        let mut blocks = [blocks::VertexBlock::default(); 2];
        let count = blocks::vertices(
            &blocks::Interface {
                stage: state.stage,
                vertices: state.vertices,
                threads: state.threads,
                passthrough: state.gp_passthrough,
                host_passthrough: state.supports_passthrough,
                reduced_precision: state.reduced_precision,
                ..Default::default()
            },
            &mut blocks,
        );
        for block in &blocks[..count as usize] {
            let scalar = self.m.ty(F32);
            let members = [
                self.m.ty(F32 | V4),
                scalar,
                self.io_array(scalar, 8),
                self.io_array(scalar, 1),
            ];
            // The input and output types can carry different decorations.
            let structure = self.m.unique(30, &members);
            self.m.name(structure, "gl_PerVertex");
            let names = [
                "gl_Position",
                "gl_PointSize",
                "gl_ClipDistance",
                "gl_CullDistance",
            ];
            for (field, name) in names.iter().enumerate() {
                self.m.member_name(structure, field as u32, name);
            }
            self.m.decorate(structure, 2, &[]);
            if block.invariant != 0 {
                self.m.member_decorate(structure, 0, 18, &[]);
            }
            for (field, [builtin, _]) in block.members.iter().enumerate() {
                self.m
                    .member_decorate(structure, field as u32, 11, &[*builtin as u32]);
            }
            let ty = if block.array != 0 {
                self.io_array(structure, block.length)
            } else {
                structure
            };
            let pointer = self.ptr_ty(block.storage as u32, ty);
            let var = self.m.global(pointer, block.storage as u32);
            if block.storage == INPUT {
                self.m.name(var, "gl_in");
            }
            self.io
                .variables
                .insert(Key::builtin(block.storage, POSITION), (var, V4 | F32));
            groups[(block.storage - 1) as usize].push(var);
            if block.passthrough != 0 {
                for field in 0..4 {
                    self.m.member_decorate(structure, field, 5250, &[]);
                }
            }
        }
    }

    pub(super) fn lane(&mut self) -> Result<u32> {
        let &(var, ty) = self
            .io
            .variables
            .get(&Key::builtin(INPUT, LANE))
            .context("Missing subgroup lane input")?;
        Ok(self.op(61, ty, &[var]))
    }

    fn io_pointer(&mut self, mut key: Key, mut indices: &[V]) -> Result<(u32, i32)> {
        let storage = if key.storage >= OUTPUT { 3 } else { 1 };
        let stage = self.ctx.defs.stage;
        let [_, builtin, _, vertex, member] = TABLES.io[key.variable as usize];
        let member = if stage == FRAGMENT { -1 } else { member };
        let per_vertex = match key.storage {
            INPUT => TABLES.stages[stage as usize][1] != 0 && vertex != 0,
            OUTPUT => TABLES.stages[stage as usize][2] != 0,
            _ => false,
        };
        if member >= 0 {
            key.variable = POSITION;
        }
        let &(base, mut ty) = self
            .io
            .variables
            .get(&key)
            .with_context(|| format!("Missing shader I/O {key:?}"))?;
        let mut subscripts = [0; 4];
        let mut n = 0;
        // Interleave a constant member selector between the per-vertex
        // subscript and the vector/array component of gl_PerVertex.
        if per_vertex {
            let (&index, rest) = indices.split_first().context("Missing vertex index")?;
            subscripts[n] = self.get(index, S32)?;
            n += 1;
            indices = rest;
        }
        if member >= 0 {
            subscripts[n] = self.m.constant(S32, member as u32);
            n += 1;
            ty = builtin;
        }
        if ty & ARRAY != 0 {
            // The geometry reader writes a scalar viewport mask. SPIR-V
            // declares the mask as a single-word array, so address word 0.
            let index = if indices.is_empty() && key.variable == vars::VIEWPORT_MASK {
                V::Const(0)
            } else {
                let (&index, rest) = indices
                    .split_first()
                    .context("Missing shader I/O array index")?;
                indices = rest;
                index
            };
            subscripts[n] = self.get(index, S32)?;
            n += 1;
            ty &= !ARRAY;
        }
        if let [component] = indices {
            ensure!(ty & V4 != 0, "Unexpected scalar subscript for {key:?}");
            subscripts[n] = self.get(*component, S32)?;
            n += 1;
            ty &= 255;
        } else {
            ensure!(
                indices.is_empty(),
                "Too many shader I/O subscripts for {key:?}"
            );
        }
        let pointer = self.pointer(base, storage, ty, &subscripts[..n]);
        Ok((pointer, ty))
    }

    pub(super) fn io_op(&mut self, inst: &Inst) -> Result<()> {
        let (key, args) = Key::parse(inst, self.ctx.indexing)?;
        if inst.base() == op::STORE {
            let (&value, indices) = args.split_last().context("Missing shader output value")?;
            let (pointer, ty) = self.io_pointer(key, indices)?;
            let value = self.get(value, ty)?;
            self.m.emit(62, &[pointer, value]);
            return Ok(());
        }
        let (value, ty) = if key == Key::builtin(INPUT, USER) && self.io.split.is_some() {
            self.split_input(args)?
        } else {
            let (pointer, ty) = self.io_pointer(key, args)?;
            (self.op(61, ty, &[pointer]), ty)
        };
        self.store_result(inst, ty, value)
    }

    // A split indexed fragment input is a set of individually qualified
    // vec4s. Reading each case in its own block avoids the 256-byte private
    // array that loses data on AGX fragment-discard paths (FB25954515).
    fn split_case(&mut self, var: Option<u32>, lane: Option<i32>) -> u32 {
        match (var, lane) {
            (Some(var), Some(lane @ 0..=3)) => {
                let idx = self.m.constant(S32, lane as u32);
                let ptr = self.pointer(var, 1, F32, &[idx]);
                self.op(61, F32, &[ptr])
            }
            (Some(var), None) => self.op(61, V4 | F32, &[var]),
            (None, None) => self.m.constant(V4 | F32, 0),
            _ => self.m.constant(F32, 0),
        }
    }

    fn split_input(&mut self, args: &[V]) -> Result<(u32, i32)> {
        let (&location, rest) = args
            .split_first()
            .context("Missing fragment input location")?;
        ensure!(rest.len() <= 1, "Too many fragment input indices");
        let lane = rest.first().copied().and_then(V::constant);
        let ty = if lane.is_some() { F32 } else { V4 | F32 };
        let inputs = self.io.split.context("Missing split fragment inputs")?;
        let value = if let V::Const(i) = location {
            let var = inputs.get(i as usize).copied();
            if var.is_none() && !rest.is_empty() {
                return Ok((self.m.constant(F32, 0), F32));
            }
            self.split_case(var, lane)
        } else {
            let index = self.get(location, S32)?;
            let fallback = self.m.id();
            let merge = self.m.id();
            let mut targets = [0; 2 + 2 * LOCATIONS];
            targets[0] = index;
            targets[1] = fallback;
            for (i, case) in targets[2..].as_chunks_mut::<2>().0.iter_mut().enumerate() {
                case[0] = i as u32;
                case[1] = self.m.id();
            }
            self.m.emit(247, &[merge, 0]); // OpSelectionMerge
            self.m.emit(251, &targets); // OpSwitch
            let mut pairs = [0; 2 + 2 * LOCATIONS];
            for (i, pair) in pairs.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let label = if i < LOCATIONS {
                    targets[3 + 2 * i]
                } else {
                    fallback
                };
                self.m.emit(248, &[label]);
                pair[0] = self.split_case(inputs.get(i).copied(), lane);
                pair[1] = label;
                self.m.emit(249, &[merge]);
            }
            self.m.emit(248, &[merge]);
            self.op(245, ty, &pairs) // OpPhi
        };
        if let [component] = rest
            && lane.is_none()
        {
            let index = self.get(*component, S32)?;
            return Ok((self.op(77, F32, &[value, index]), F32));
        }
        Ok((value, ty))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::V::Const;

    fn ops(module: &[u32], opcode: u32) -> Vec<&[u32]> {
        let mut tail = &module[5..];
        let mut found = Vec::new();
        while let Some(&word) = tail.first() {
            let len = (word >> 16) as usize;
            assert!(len > 0);
            if word & 65535 == opcode {
                found.push(&tail[1..len]);
            }
            tail = &tail[len..];
        }
        found
    }

    fn finish(ctx: &mut Context) -> Result<Vec<u32>> {
        ctx.functions.push(Function {
            ops: std::mem::take(&mut ctx.ops),
            ..Default::default()
        });
        io_notes(ctx);
        emit(ctx)
    }

    fn interpolation(bits: i32) -> [i32; 2] {
        let lanes = std::array::from_fn(|i| ((bits >> (2 * i)) & 3) as u8);
        let first = lanes.iter().copied().find(|&v| v != 0).unwrap_or(0);
        [i32::from_le_bytes(lanes), i32::from(first)]
    }

    #[test]
    fn fragment_qualifiers_and_typed_color_targets() -> Result<()> {
        // The same 256 interpolation bytes and varying target types as the
        // differential Maxwell IPA batch. Check the declaration chosen by the
        // entry point, independently of numeric SPIR-V IDs.
        for bits in 0..256 {
            let location = bits % 16;
            let target = bits % 8;
            let channel = Const(bits % 4);
            let mut ctx = Context::default();
            ctx.defs.stage = FRAGMENT;
            ctx.defs.imap[location as usize] = interpolation(bits);
            ctx.defs.fout[target as usize] = bits % 3;
            ctx.defs.early_z = bits % 3 == 0;
            let value = ctx.load(INPUT, [Const(USER), Const(location), channel]);
            ctx.store(OUTPUT, [Const(COLOR), Const(target), channel, value]);
            let module = finish(&mut ctx)?;
            let entry = ops(&module, 15)[0];
            assert_eq!(entry[0], 4);
            let [input, output] = entry[4..] else {
                panic!("expected input and output")
            };
            let decorations = ops(&module, 71);
            assert!(decorations.contains(&[input, 30, location as u32].as_slice()));
            assert!(decorations.contains(&[output, 30, target as u32].as_slice()));
            let first = ctx.defs.imap[location as usize][1];
            for (mode, decoration) in [(1, 14), (3, 13)] {
                assert_eq!(
                    decorations.contains(&[input, decoration].as_slice()),
                    first == mode
                );
            }
            assert_eq!(
                ops(&module, 16).contains(&[entry[1], 9].as_slice()),
                ctx.defs.early_z
            );
            // Output variable -> pointer -> vec4 -> scalar.
            let pointer = ops(&module, 59).iter().find(|a| a[1] == output).unwrap()[0];
            let vector = ops(&module, 32).iter().find(|a| a[0] == pointer).unwrap()[2];
            let scalar = ops(&module, 23)
                .iter()
                .find(|a| a[0] == vector && a[2] == 4)
                .unwrap()[1];
            if bits % 3 == 0 {
                assert!(ops(&module, 22).contains(&[scalar, 32].as_slice()));
            } else {
                let signed = u32::from(bits % 3 == 1);
                assert!(ops(&module, 21).contains(&[scalar, 32, signed].as_slice()));
            }
        }
        Ok(())
    }

    #[test]
    fn indexed_fragment_inputs_stay_split_across_dynamic_reads() -> Result<()> {
        for bits in 0..256 {
            let mut ctx = Context {
                indexing: 1,
                ..Default::default()
            };
            ctx.defs.stage = FRAGMENT;
            let row = interpolation(bits);
            ctx.defs.imap[0] = row;
            let idx = ctx.load(INPUT, [Const(vars::SAMPLE_ID)]);
            let location = if bits & 1 == 0 { idx } else { Const(bits % 16) };
            let channel = if bits & 2 == 0 { idx } else { Const(bits % 4) };
            let value = ctx.load(INPUT, [Const(USER), location, channel]);
            ctx.store(OUTPUT, [Const(COLOR), Const(0), Const(0), value]);
            let module = finish(&mut ctx)?;
            let mixed = row[0]
                .to_le_bytes()
                .iter()
                .any(|&n| n != 0 && i32::from(n) != row[1]);
            assert_eq!(ctx.notes.len(), usize::from(mixed));
            let entry = ops(&module, 15)[0];
            assert_eq!(entry[4..].len(), 18);
            let decorations = ops(&module, 71);
            for (i, &var) in entry[5..21].iter().enumerate() {
                assert!(decorations.contains(&[var, 30, i as u32].as_slice()));
            }
            let switch = ops(&module, 251);
            let phi = ops(&module, 245);
            if location == idx {
                assert_eq!(switch[0].len(), 34);
                assert_eq!(phi[0].len(), 36);
                assert_eq!(phi[0][35], switch[0][1]); // default block
                for i in 0..16 {
                    assert_eq!(switch[0][2 + 2 * i], i as u32);
                    assert_eq!(switch[0][3 + 2 * i], phi[0][3 + 2 * i]);
                }
            } else {
                assert!(switch.is_empty() && phi.is_empty());
            }
            assert_eq!(ops(&module, 77).len(), usize::from(channel == idx));
        }
        Ok(())
    }

    #[test]
    fn viewport_inputs_and_implicit_mask_word() -> Result<()> {
        // A geometry reader emits just the value. A shader attribute store
        // also includes word zero. Both must use a scalar access chain.
        let mut vertex = Context::default();
        vertex.defs.stage = VERTEX;
        vertex.store(OUTPUT, [Const(vars::VIEWPORT_MASK), Const(3)]);
        vertex.store(OUTPUT, [Const(vars::VIEWPORT_MASK), Const(0), Const(7)]);
        let module = finish(&mut vertex)?;
        let var = ops(&module, 15)[0][4];
        let chains = ops(&module, 65);
        let words: Vec<_> = chains.iter().filter(|c| c[2] == var).collect();
        assert_eq!(words.len(), 2);
        assert_eq!(words[0][3..], words[1][3..]);
        assert_eq!(words[0].len(), 4);
        assert!(ops(&module, 17).contains(&[5255].as_slice()));

        let mut pixel = Context::default();
        pixel.defs.stage = FRAGMENT;
        let viewport = pixel.load(INPUT, [Const(vars::VIEWPORT_INDEX)]);
        let mask = pixel.load(INPUT, [Const(vars::VIEWPORT_MASK), Const(0)]);
        for (lane, value) in [viewport, mask].into_iter().enumerate() {
            pixel.store(OUTPUT, [Const(COLOR), Const(0), Const(lane as i32), value]);
        }
        let module = finish(&mut pixel)?;
        let caps = ops(&module, 17);
        assert!(caps.contains(&[57].as_slice()) && caps.contains(&[5255].as_slice()));
        Ok(())
    }

    #[test]
    fn per_vertex_block_access_and_patch_storage_are_distinct() -> Result<()> {
        for i in 0..256 {
            let mut ctx = Context::default();
            ctx.defs.stage = 2;
            ctx.defs.threads = i % 32 + 1;
            let vertex = Const(i % ctx.defs.threads);
            let plane = Const(i % 8);
            let value = ctx.load(INPUT, [Const(vars::CLIP_DISTANCE), vertex, plane]);
            ctx.store(OUTPUT, [Const(POSITION), vertex, Const(i % 4), value]);
            ctx.store(
                storage::OUTPUT_PER_PATCH,
                [Const(USER), Const(i % 16), Const(i % 4), value],
            );
            let module = finish(&mut ctx)?;
            let entry = ops(&module, 15)[0];
            assert_eq!(entry[0], 1);
            assert_eq!(entry[4..].len(), 3);
            assert!(ops(&module, 16).contains(&[entry[1], 26, ctx.defs.threads as u32].as_slice()));
            let decorations = ops(&module, 71);
            assert!(decorations.contains(&[entry[6], 15].as_slice()));
            assert!(decorations.contains(&[entry[6], 30, (i % 16) as u32].as_slice()));
            let chains = ops(&module, 65);
            for (index, fields) in [(0, 3), (1, 3), (2, 1)] {
                assert!(
                    chains
                        .iter()
                        .any(|c| c[2] == entry[4 + index] && c.len() == fields + 3)
                );
            }
        }
        Ok(())
    }
}
