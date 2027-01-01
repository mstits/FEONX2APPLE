// SPDX-License-Identifier: MIT
//! Offline shader definitions, output initialization and stage entry/exit IR.
//! Adapted from Ryujinx.Graphics.Shader/Translation/{ShaderDefinitions,
//! Translator,EmitterContext,EmitterContextInsts}.cs and nxnative dmsh_xlate.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::cli::integer;
use crate::ir::{Context, Inst, Texture, V, V::Const, gpr, io, op, storage};
use crate::{cli, driver_pass, emitter_context, header, shader_context};
use anyhow::{Result, anyhow};
use serde_json::Value;
use std::mem::MaybeUninit;

const VERTEX: i32 = 1;
const GEOMETRY: i32 = 4;
const FRAGMENT: i32 = 5;
const VIEWPORT_MASK: i32 = 1 << 8;
const ONE: i32 = 1.0_f32.to_bits() as i32;
const INDEX_ERROR: &str = "IndexOutOfRangeException: Index was outside the bounds of the array.";

/// Metadata shared by decoding, instruction replay and the SPIR-V backend.
#[derive(Debug, Default, Clone)]
pub(crate) struct Stage {
    pub(crate) stage: i32,
    pub(crate) header_size: usize,
    pub(crate) local: [i32; 3],
    pub(crate) shared: i32,
    pub(crate) lmem: i32,
    pub(crate) input_topology: i32,
    pub(crate) output_topology: i32,
    pub(crate) max_output_vertices: i32,
    pub(crate) threads: i32,
    pub(crate) gp_passthrough: bool,
    pub(crate) index_stride: i32,
    // Packed byte per component followed by the first used interpolation.
    pub(crate) imap: [[i32; 2]; 32],
    pub(crate) omap: i32,
    pub(crate) omap_depth: bool,
    pub(crate) per_patch: i32,
    pub(crate) output_words: Vec<i32>,
    pub(crate) attr: [i32; 32],
    pub(crate) fout: [i32; 8],
    pub(crate) early_z: bool,
    // The offline host requests compute lowering by specifying the topology.
    pub(crate) geometry: bool,
    pub(crate) depth_base: i32,
    pub(crate) extra_vertices: i32,
}

impl Stage {
    pub(crate) fn input_vertices(&self) -> i32 {
        match self.input_topology {
            1 => 2,
            2 => 4,
            3 => 3,
            4 => 6,
            _ => 1,
        }
    }

    pub(crate) fn depth_register(&self) -> i32 {
        // Active targets consume a vec4. The next scalar is the sample mask.
        self.depth_base + 1
    }

    pub(crate) fn vertices_per_primitive(&self) -> i32 {
        self.extra_vertices + 1
    }
}

/// Convert job attribute types to the SPIR-V planner's scalar AggregateType.
pub(crate) fn aggregate(ty: i32) -> i32 {
    match ty {
        1 => 5, // S32
        2 => 6, // U32
        _ => 3, // FP32
    }
}

fn optional_integer(v: &Value, default: i32) -> Result<i32> {
    if v.is_null() { Ok(default) } else { integer(v) }
}

fn attribute_types<const N: usize>(v: &Value) -> Result<[i32; N]> {
    let mut slots = [0; N];
    if let Some(types) = v.as_object() {
        for (name, ty) in types {
            let index = name.trim().parse::<i32>().map_err(|e| match e.kind() {
                std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow => {
                    anyhow!(
                        "OverflowException: Value was either too large or too small for an Int32."
                    )
                }
                _ => anyhow!(
                    "FormatException: The input string '{name}' was not in a correct format."
                ),
            })?;
            let slot = slots
                .get_mut(index as usize)
                .ok_or_else(|| anyhow!(INDEX_ERROR))?;
            *slot = match ty.as_str() {
                Some("sint") => 1,
                Some("uint") => 2,
                Some(_) => 0,
                None if ty.is_null() => 0,
                None => return Err(cli::conversion_error(ty, "String")),
            };
        }
    }
    Ok(slots)
}

/// Compute images are headerless. For graphics, always use the stage in the
/// SPH, including the zero-encoded first vertex program. Both architectures
/// have the same 80-byte common prefix but different instruction offsets.
pub(crate) fn parse(job: &Value, code: &[u8]) -> Result<Stage> {
    let geometry = !job["geometry_topology"].is_null();
    if job["stage"] == "cs" {
        let mut local = [1; 3];
        if let Some(dims) = job["local"].as_array() {
            for (axis, n) in local.iter_mut().zip(dims) {
                *axis = integer(n)?;
            }
        }
        let bytes = optional_integer(&job["lmem"], 0)?;
        return Ok(Stage {
            local,
            lmem: if bytes > 0 { bytes } else { 0x1000 },
            shared: optional_integer(&job["shared"], 0)?,
            geometry,
            ..Stage::default()
        });
    }

    let prefix = code.first_chunk().ok_or_else(|| anyhow!(INDEX_ERROR))?;
    let mut fields = [0; header::CAPACITY];
    let count = header::ShaderHeader(prefix).decode(&mut fields);
    let stage = fields[2];
    let gp_passthrough = stage == GEOMETRY && fields[7] != 0;
    let attr = attribute_types(&job["attr"])?;
    let fout = attribute_types(&job["fout"])?;
    let early_z = match &job["early_fragment_tests"] {
        Value::Null => false,
        Value::Bool(test) => *test,
        v => return Err(cli::conversion_error(v, "Boolean")),
    };
    let input_topology = optional_integer(&job["geometry_topology"], 3)? as u8 as i32;
    let [
        output_topology,
        max_output_vertices,
        stride,
        extra_vertices,
        depth_base,
    ] = shader_context::shape([
        input_topology,
        i32::from(gp_passthrough),
        fields[16],
        fields[17],
        fields[20],
    ]);
    let mut imap = [[0; 2]; 32];
    imap.copy_from_slice(fields[header::SCALARS..header::OUTPUTS].as_chunks::<2>().0);
    Ok(Stage {
        stage,
        header_size: if job["arch"] == "sm86" {
            0x80
        } else {
            header::SIZE
        },
        lmem: fields[11] + fields[13] + fields[15] / 32,
        input_topology,
        output_topology,
        max_output_vertices,
        threads: fields[14],
        gp_passthrough,
        index_stride: if geometry {
            max_output_vertices * 2
        } else {
            stride
        },
        imap,
        omap: fields[20],
        omap_depth: fields[22] != 0,
        per_patch: fields[12],
        output_words: fields[header::OUTPUTS..header::OUTPUTS + count].to_vec(),
        attr,
        fout,
        early_z,
        geometry,
        depth_base,
        extra_vertices,
        ..Stage::default()
    })
}

/// Convert planned rows to ordinary IR. Branch destinations share the same
/// label as the subsequent mark. Texture samples here are reads of the fixed
/// index or topology remap buffer, outside the game's texture binding space.
fn replay(ctx: &mut Context, request: &[i32], capacity: usize) -> Result<bool> {
    const INLINE: usize = 96;
    let mut small = [MaybeUninit::uninit(); INLINE];
    let mut large;
    let scratch = if capacity <= INLINE {
        &mut small[..capacity]
    } else {
        large = Vec::with_capacity(capacity);
        &mut large.spare_capacity_mut()[..capacity]
    };
    let (keep, rows) = emitter_context::stage_rows(request, &[], scratch)
        .ok_or_else(|| anyhow!("InvalidOperationException: Invalid shader stage plan"))?;
    let mut local = [V::Undef; INLINE];
    let mut overflow;
    let values = if rows.len() <= INLINE {
        &mut local[..rows.len()]
    } else {
        overflow = vec![V::Undef; rows.len()];
        &mut overflow[..]
    };
    ctx.ops.reserve(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let [opcode, kind, dest, tags, ..] = *row;
        values[index] = match opcode {
            -1 => ctx.label(),
            -2 => gpr(kind),
            -3 => Const(kind),
            op::EMIT_VERTEX => {
                emit_vertex(ctx);
                V::Undef
            }
            op::END_PRIMITIVE => {
                end_primitive(ctx);
                V::Undef
            }
            _ => {
                let result = match dest {
                    -1 => V::Undef,
                    -2 => ctx.local(),
                    id => values[id as usize],
                };
                let mut inst = Inst {
                    op: opcode,
                    storage: kind,
                    ..Inst::default()
                };
                if result != V::Undef {
                    inst.dst = vec![result];
                }
                let count = (tags & 7) as usize;
                inst.src = row[4..4 + count]
                    .iter()
                    .enumerate()
                    .map(|(j, &id)| {
                        if tags & (8 << j) != 0 {
                            values[id as usize]
                        } else {
                            Const(id)
                        }
                    })
                    .collect();
                if opcode == op::TEXTURE_SAMPLE {
                    inst.storage = storage::NONE;
                    inst.index = 1;
                    inst.tex = Some(Texture {
                        ty: 2,         // TextureBuffer
                        flags: 1 << 3, // IntCoords
                        set: 2,
                        binding: kind,
                        ..Texture::default()
                    });
                }
                ctx.push(inst);
                result
            }
        };
    }
    Ok(keep)
}

/// Geometry compute writes at most the declared number of vertices. An
/// extra EmitVertex must leave both the open flag and counters unchanged.
pub(crate) fn emit_vertex(ctx: &mut Context) {
    if !ctx.defs.geometry {
        ctx.write(op::EMIT_VERTEX, [], []);
        return;
    }
    let end = ctx.label();
    let count = ctx.load(
        storage::LOCAL_MEMORY,
        [Const(ctx.geometry.layout.vertex_count)],
    );
    let full = ctx.add(
        op::COMPARE_GREATER_OR_EQUAL_U32,
        [count, Const(ctx.defs.max_output_vertices)],
    );
    ctx.write(op::BRANCH_IF_TRUE, [end], [full]);
    ctx.store(
        storage::LOCAL_MEMORY,
        [Const(ctx.geometry.primitive_open), Const(1)],
    );
    ctx.write(op::EMIT_VERTEX, [], []);
    ctx.write(op::MARK_LABEL, [end], []);
}

/// A restart index is needed only if at least one vertex was appended.
pub(crate) fn end_primitive(ctx: &mut Context) {
    if !ctx.defs.geometry {
        ctx.write(op::END_PRIMITIVE, [], []);
        return;
    }
    let end = ctx.label();
    let flag = Const(ctx.geometry.primitive_open);
    let open = ctx.load(storage::LOCAL_MEMORY, [flag]);
    let empty = ctx.add(op::COMPARE_EQUAL, [open, Const(0)]);
    ctx.write(op::BRANCH_IF_TRUE, [end], [empty]);
    ctx.store(storage::LOCAL_MEMORY, [flag, Const(0)]);
    ctx.write(op::END_PRIMITIVE, [], []);
    ctx.write(op::MARK_LABEL, [end], []);
}

fn compute_start(ctx: &mut Context) -> Result<()> {
    let g = &ctx.geometry;
    let layout = &g.layout;
    let stride = if ctx.defs.stage == GEOMETRY {
        layout.output_words
    } else {
        -1
    };
    let mut request = [0; 13 + 34];
    request[..13].copy_from_slice(&[
        0,
        ctx.defs.stage,
        ONE,
        layout.info,
        ctx.defs.input_vertices(),
        layout.vertex_rate,
        layout.instance_rate,
        layout.remap,
        layout.vertex_count,
        layout.index_count,
        g.primitive_open,
        layout.vertex_data,
        stride,
    ]);
    let mut n = 13;
    if stride >= 0 {
        // Undefined outputs start at zero, except point size and vector W.
        let mut set_one = |var, location, component| {
            if let Some(offset) = g.offset(storage::OUTPUT, var, location, component) {
                request[n] = offset;
                n += 1;
            }
        };
        set_one(io::POSITION, 0, 3);
        set_one(io::POINT_SIZE, 0, 0);
        for slot in 0..32 {
            set_one(io::USER_DEFINED, slot, 3);
        }
    }
    replay(ctx, &request[..n], 48 + stride.max(0) as usize + n - 13)?;
    Ok(())
}

/// EmitStart runs at each function entry. Only the main function initializes
/// outputs. Each offline job describes an unlinked stage so there is no
/// downstream component map, patch linkage or fixed-function remap to merge.
pub(crate) fn start(ctx: &mut Context, main: bool) -> Result<()> {
    let stage = ctx.defs.stage;
    if ctx.defs.geometry {
        compute_start(ctx)?;
    } else if stage == VERTEX {
        ctx.store(storage::OUTPUT, [Const(io::POINT_SIZE), Const(ONE)]);
    }
    if !main || matches!(stage, 0 | FRAGMENT) {
        return Ok(());
    }
    let mut flags = 0;
    if stage == VERTEX && ctx.clip_distances != 0 {
        flags |= 2;
    }
    if ctx.defs.gp_passthrough && ctx.defs.geometry && ctx.features & VIEWPORT_MASK != 0 {
        flags |= 4;
    }
    if ctx.indexing & 2 != 0 {
        flags |= 8;
    }
    driver_pass::stores(stage, flags, 0, 0, &mut [], &[], |store| {
        let mut src = Vec::with_capacity(store.count as usize + 2);
        src.push(Const(store.variable));
        for &index in &store.indices[..store.count as usize] {
            src.push(if index == i32::MIN {
                ctx.load(storage::INPUT, [Const(io::INVOCATION_ID)])
            } else {
                Const(index)
            });
        }
        src.push(Const(store.value));
        ctx.store(store.storage, src);
    });
    Ok(())
}

/// Called before a main-program exit. The offline host uses native BGRA,
/// keeps NVN depth unchanged and handles the GL depth variant in MSL.
pub(crate) fn finish(ctx: &mut Context) -> Result<bool> {
    let defs = &ctx.defs;
    if defs.stage == FRAGMENT {
        // Metal supports BGRA and offline jobs always pass the alpha test.
        // Emit this common path directly, without temporary row references.
        let mask = defs.omap;
        ctx.ops
            .reserve(mask.count_ones() as usize + usize::from(defs.omap_depth));
        if defs.omap_depth {
            ctx.store(
                storage::OUTPUT,
                [Const(io::FRAGMENT_OUTPUT_DEPTH), gpr(defs.depth_register())],
            );
        }
        emitter_context::fragment_colors(mask, |target, component, register| {
            ctx.store(
                storage::OUTPUT,
                [
                    Const(io::FRAGMENT_OUTPUT_COLOR),
                    Const(target),
                    Const(component),
                    gpr(register),
                ],
            );
        });
        return Ok(true);
    }

    if !defs.geometry {
        return Ok(true);
    }
    if defs.stage == GEOMETRY && defs.gp_passthrough {
        // Passthrough synthesizes a primitive without adjacent vertices.
        // Fixed input provides all attributes not explicitly written here.
        let vertices = if (0..=4).contains(&defs.input_topology) {
            defs.vertices_per_primitive() as usize
        } else {
            1
        };
        let mut request = [!ctx.outputs; 6];
        request[0] = 2;
        request[1] = defs.input_topology;
        request[2] = i32::from(ctx.features & VIEWPORT_MASK != 0);
        replay(ctx, &request[..3 + vertices], 6 + vertices * (33 * 8 + 1))?;
    }
    let g = &ctx.geometry.layout;
    match ctx.defs.stage {
        VERTEX => {
            let spec = [3, g.info, g.vertex_buffer, g.vertex_data, g.output_words];
            replay(ctx, &spec, 6 + 3 * g.output_words as usize)?;
        }
        GEOMETRY => {
            let spec = [
                4,
                g.info,
                g.geometry_indices,
                g.index_count,
                1,
                ctx.defs.index_stride,
                ctx.defs.threads,
            ];
            replay(ctx, &spec, 24)?;
        }
        _ => {}
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn graphics(stage: u8) -> [u8; 128] {
        let mut code = [0; 128];
        code[1] = stage << 2;
        code
    }

    #[test]
    fn fragment_registers_follow_active_targets_not_channel_count() -> Result<()> {
        for seed in 0..512i32 {
            let mut code = graphics(5);
            let mask = if seed == 1 {
                -1
            } else {
                seed.wrapping_mul(0x6543_21af)
            };
            let arch = if seed & 1 != 0 { "sm86" } else { "sm50" };
            code[72..76].copy_from_slice(&mask.to_le_bytes());
            code[76] = (seed >> 1) as u8;
            for (slot, value) in code[24..56].iter_mut().enumerate() {
                *value = (seed as u8).wrapping_add(slot as u8);
            }
            let job = json!({
                "stage": "ps", "arch": arch,
                "early_fragment_tests": seed & 16 != 0,
                "fout": { "2": "sint", "5": "uint", "7": "float" }
            });
            let defs = parse(&job, &code)?;
            assert_eq!(defs.header_size, if arch == "sm86" { 128 } else { 80 });
            assert!(defs.output_words.is_empty());
            assert_eq!(defs.early_z, seed & 16 != 0);
            assert_eq!(defs.fout.map(aggregate), [3, 3, 5, 3, 3, 6, 3, 3]);
            for (i, row) in defs.imap.iter().enumerate() {
                let bytes = [0, 2, 4, 6].map(|s| (code[24 + i] >> s) & 3);
                let first = bytes.iter().copied().find(|&v| v != 0).unwrap_or(0);
                assert_eq!(*row, [i32::from_le_bytes(bytes), first.into()]);
            }
            let mut ctx = Context {
                defs,
                ..Context::default()
            };
            start(&mut ctx, true)?;
            assert!(ctx.ops.is_empty());
            assert_eq!(ctx.defs.omap, mask);
            assert!(finish(&mut ctx)?);
            let mut base = 0;
            let mut expected = Vec::new();
            for target in 0..8 {
                let word = (mask >> (target * 4)) & 15;
                if word == 0 {
                    continue;
                }
                for channel in 0..4 {
                    if word & (1 << channel) != 0 {
                        expected.push(vec![
                            Const(io::FRAGMENT_OUTPUT_COLOR),
                            Const(target),
                            Const(channel),
                            V::Reg(base + channel, 1),
                        ]);
                    }
                }
                base += 4;
            }
            if seed & 4 != 0 {
                expected.insert(
                    0,
                    vec![Const(io::FRAGMENT_OUTPUT_DEPTH), V::Reg(base + 1, 1)],
                );
            }
            assert_eq!(ctx.ops.len(), expected.len());
            for (inst, src) in ctx.ops.iter().zip(expected) {
                assert_eq!((inst.op, inst.storage), (op::STORE, storage::OUTPUT));
                assert_eq!(inst.src, src);
            }
        }
        Ok(())
    }

    #[test]
    fn vertex_starts_with_point_size_and_initialized_outputs() -> Result<()> {
        for seed in 0..512 {
            let mut bytes = graphics((seed & 1) as u8);
            let low: i32 = 2 * seed;
            let high: i32 = seed + 9;
            let crs: i32 = seed * 43 + 1;
            bytes[4..8].copy_from_slice(&low.to_le_bytes());
            bytes[8..12].copy_from_slice(&high.to_le_bytes());
            bytes[12..16].copy_from_slice(&crs.to_le_bytes());
            bytes[7] = seed as u8;
            let bit = seed as usize % 240;
            bytes[50 + bit / 8] |= 1 << (bit % 8);
            let defs = parse(
                &json!({"stage":"vs","attr":{"0":"sint","31":"uint"}}),
                &bytes,
            )?;
            assert_eq!(defs.stage, VERTEX);
            assert_eq!(defs.attr[0], 1);
            assert_eq!(defs.attr[31], 2);
            assert_eq!(defs.header_size, 0x50);
            assert_eq!(defs.output_words, [bit as i32 * 4]);
            assert_eq!(defs.per_patch, seed & 255);
            assert_eq!(defs.lmem, low + high + crs / 32);
            let mut ctx = Context {
                defs,
                clip_distances: seed as u8,
                ..Context::default()
            };
            start(&mut ctx, seed < 256)?;
            assert!(finish(&mut ctx)?);
            assert_eq!(ctx.ops[0].src, [Const(io::POINT_SIZE), Const(ONE)]);
            if seed >= 256 {
                assert_eq!(ctx.ops.len(), 1);
                continue;
            }
            assert_eq!(ctx.ops.len(), if seed == 0 { 5 } else { 13 });
            for (axis, inst) in ctx.ops[1..5].iter().enumerate() {
                let value = if axis == 3 { ONE } else { 0 };
                assert_eq!(
                    inst.src,
                    [Const(io::POSITION), Const(axis as i32), Const(value)]
                );
            }
            for (i, inst) in ctx.ops[5..].iter().enumerate() {
                assert_eq!(
                    inst.src,
                    [Const(io::CLIP_DISTANCE), Const(i as i32), Const(0)]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn compute_has_no_header_or_implicit_graphics_stores() -> Result<()> {
        for i in 0..512i32 {
            let dims = [i, i + 1, i + 2, i + 3];
            let n = i as usize % 5;
            let job = json!({
                "stage":"cs", "local": &dims[..n], "shared": i * 64,
                "lmem": i - 256, "attr":{"invalid": 12}
            });
            let defs = parse(&job, &[])?;
            assert_eq!(defs.header_size, 0);
            assert_eq!(
                defs.local,
                std::array::from_fn(|j| if j < n { dims[j] } else { 1 })
            );
            assert_eq!(defs.lmem, if i > 256 { i - 256 } else { 4096 });
            assert_eq!(defs.shared, i * 64);
            let mut ctx = Context {
                defs,
                ..Context::default()
            };
            start(&mut ctx, true)?;
            assert!(finish(&mut ctx)?);
            assert!(ctx.ops.is_empty());
        }
        Ok(())
    }

    #[test]
    fn capture_replays_adjacent_inputs_and_guards_empty_primitives() -> Result<()> {
        const INPUTS: [&[i32]; 5] = [&[0], &[0, 1], &[1, 2], &[0, 1, 2], &[0, 2, 4]];
        for seed in 0..256i32 {
            let topology = seed as usize % INPUTS.len();
            let mut code = graphics(4);
            code[3] = 1; // GP passthrough
            code[11] = 1 + (seed % 32) as u8;
            let defs = parse(&json!({"stage":"gs", "geometry_topology":topology}), &code)?;
            assert_eq!(defs.max_output_vertices as usize, INPUTS[topology].len());
            assert_eq!(defs.index_stride, 2 * defs.max_output_vertices);
            let mut ctx = Context {
                defs,
                features: if seed & 1 != 0 { VIEWPORT_MASK } else { 0 },
                outputs: seed.wrapping_mul(0x7362_518a),
                ..Context::default()
            };
            let g = &mut ctx.geometry.layout;
            g.info = 1;
            g.vertex_count = 5;
            g.index_count = 6;
            g.geometry_indices = 7;
            g.output_words = 8 + seed % 128;
            ctx.geometry.primitive_open = 9;
            start(&mut ctx, true)?;
            let samples: Vec<_> = ctx.ops.iter().filter_map(|i| i.tex.as_ref()).collect();
            assert_eq!(samples.len(), [1, 2, 4, 3, 6][topology]);
            for s in samples {
                assert_eq!((s.set, s.binding, s.ty, s.flags), (2, 1, 2, 8));
            }
            let prologue = ctx.ops.len();
            assert!(finish(&mut ctx)?);
            let ops = &ctx.ops[prologue..];
            let positions: Vec<_> = ops
                .iter()
                .filter_map(|i| match i.src.as_slice() {
                    [Const(io::POSITION), Const(vertex), Const(0)] if i.op == op::LOAD => {
                        Some(*vertex)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(positions, INPUTS[topology]);
            let inputs = ops
                .iter()
                .filter(|i| i.op == op::LOAD && i.src.first() == Some(&Const(io::USER_DEFINED)))
                .count();
            assert_eq!(
                inputs,
                4 * positions.len() * ctx.outputs.count_zeros() as usize
            );
            let triggers: Vec<_> = ops
                .windows(6)
                .filter(|row| matches!(row[4].op, op::EMIT_VERTEX | op::END_PRIMITIVE))
                .collect();
            assert_eq!(triggers.len(), positions.len() + 1);
            for (i, row) in triggers.into_iter().enumerate() {
                let open = i < positions.len();
                assert_eq!(row[0].src, [Const(if open { 5 } else { 9 })]);
                assert_eq!(
                    row[1].src[1],
                    Const(if open {
                        ctx.defs.max_output_vertices
                    } else {
                        0
                    })
                );
                assert_eq!(row[2].op, op::BRANCH_IF_TRUE);
                assert_eq!(row[2].src, row[1].dst);
                assert_eq!(row[3].src, [Const(9), Const(i32::from(open))]);
                assert_eq!(
                    row[4].op,
                    if open {
                        op::EMIT_VERTEX
                    } else {
                        op::END_PRIMITIVE
                    }
                );
                assert_eq!(row[5].op, op::MARK_LABEL);
                assert_eq!(row[2].dst, row[5].dst);
            }
            assert!(ops.iter().any(|i| i.op == op::STORE
                && i.storage == storage::STORAGE_BUFFER
                && i.src[0] == Const(7)
                && i.src.last() == Some(&Const(-1))));
        }
        Ok(())
    }

    #[test]
    fn tessellation_keeps_sparse_header_words_in_byte_order() -> Result<()> {
        for seed in 0..256usize {
            let mut bytes = graphics(if seed & 1 == 0 { 2 } else { 3 });
            bytes[7] = seed as u8;
            bytes[11] = 1 + (seed % 32) as u8;
            let mut expected = Vec::new();
            for (i, byte) in bytes[50..80].iter_mut().enumerate() {
                *byte = (seed.wrapping_mul(i + 31) ^ i) as u8;
                for bit in 0..8 {
                    if *byte & (1 << bit) != 0 {
                        expected.push((i * 32 + bit * 4) as i32);
                    }
                }
            }
            let defs = parse(&json!({"arch":"sm86", "stage":"hs"}), &bytes)?;
            assert_eq!(defs.stage, 2 + (seed & 1) as i32);
            assert_eq!(defs.output_words, expected);
            assert_eq!(defs.per_patch, seed as i32);
            assert_eq!(defs.threads, 1 + (seed as i32 % 32));
            let mut ctx = Context {
                defs,
                ..Context::default()
            };
            start(&mut ctx, true)?;
            assert!(finish(&mut ctx)?);
            assert!(ctx.ops.is_empty());
        }
        Ok(())
    }

    #[test]
    fn vertex_capture_reads_index_and_exports_every_reserved_word() -> Result<()> {
        for seed in 0..256i32 {
            let defs = parse(
                &json!({"stage":"vs", "geometry_topology":seed%5}),
                &graphics(1),
            )?;
            let mut ctx = Context {
                defs,
                ..Context::default()
            };
            let g = &mut ctx.geometry.layout;
            g.info = 1;
            g.vertex_buffer = 3;
            g.vertex_rate = 6;
            g.instance_rate = 7;
            g.vertex_data = 8;
            let stride = 5 + seed % 129;
            g.output_words = stride;
            start(&mut ctx, true)?;
            let samples: Vec<_> = ctx.ops.iter().filter_map(|i| i.tex.as_ref()).collect();
            assert_eq!(samples.len(), 1);
            assert_eq!((samples[0].set, samples[0].binding), (2, 0));
            let base = ctx.ops.len();
            assert!(finish(&mut ctx)?);
            assert_eq!(ctx.ops.len() - base, 6 + 3 * stride as usize);
            for (offset, trio) in ctx.ops[base + 6..].as_chunks::<3>().0.iter().enumerate() {
                assert_eq!(trio[0].op, op::ADD);
                assert_eq!(trio[0].src[1], Const(offset as i32));
                assert_eq!(trio[1].src, [Const(8), Const(offset as i32)]);
                assert_eq!(trio[2].storage, storage::STORAGE_BUFFER);
                assert_eq!(
                    trio[2].src,
                    [Const(3), Const(0), trio[0].dst[0], trio[1].dst[0]]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn malformed_jobs_do_not_alias_valid_attribute_slots() {
        let bytes = graphics(1);
        for seed in 0..256 {
            let job = json!({"stage":"vs", "attr":{(32+seed).to_string():"uint"}});
            assert_eq!(parse(&job, &bytes).unwrap_err().to_string(), INDEX_ERROR);
            let job = json!({"stage":"ps", "fout":{(-1-seed).to_string():"float"}});
            assert_eq!(parse(&job, &bytes).unwrap_err().to_string(), INDEX_ERROR);
            let job = json!({"stage":"cs","local":[1,2,seed.to_string()]});
            assert!(
                parse(&job, &[])
                    .unwrap_err()
                    .to_string()
                    .contains("System.Int32")
            );
        }
        for end in 0..80 {
            assert_eq!(
                parse(&json!({"stage":"ps"}), &bytes[..end])
                    .unwrap_err()
                    .to_string(),
                INDEX_ERROR
            );
        }
        for (job, expected) in [
            (json!({"attr":{"abc":"float"}}), "FormatException"),
            (json!({"attr":{"4294967295":"float"}}), "OverflowException"),
            (json!({"early_fragment_tests":1}), "System.Boolean"),
            (
                json!({"stage":"cs","local":[null]}),
                "NullReferenceException",
            ),
            (json!({"fout":{"0":1}}), "System.String"),
        ] {
            assert!(
                parse(&job, &bytes)
                    .unwrap_err()
                    .to_string()
                    .contains(expected)
            );
        }
    }
}
