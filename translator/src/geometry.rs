// SPDX-License-Identifier: MIT
//! Translate vertex and geometry programs to capture kernels and build the
//! vertex shader which reads back the compact output of each invocation.
//! Adapted from Ryujinx.Graphics.Shader/Translation/{ResourceReservations,
//! TranslatorContext,Transforms/GeometryToCompute}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use crate::{
    decode_native::Decoded,
    geometry_lower::{self, Layout, Request, Row},
    ir::{Context, Function, Inst, Texture, V, io, op, storage},
    resource_manager, resource_plan, resources, shader_context,
    stage::Stage,
};
use anyhow::{Context as _, Result};
use std::mem;

const VERTEX: i32 = 1;
const GEOMETRY: i32 = 4;
const AS_COMPUTE: i32 = 1 << 13;

// The capture buffer has sixteen system words (one unused) and thirty-two
// float4s. The output has only those words needed by this particular shader.
const WORDS: usize = 16 + 32 * 4;
const HEADER: usize = 14;

#[derive(Clone, Debug, Default)]
pub(crate) struct Reservations {
    pub(crate) layout: Layout,
    pub(crate) primitive_open: i32,
    texture_base: i32,
    reverse: Vec<u8>,
}

impl Reservations {
    pub(crate) fn offset(
        &self,
        storage: i32,
        variable: i32,
        location: i32,
        component: i32,
    ) -> Option<i32> {
        let index = resource_manager::io_index(storage, variable, location, component)?;
        self.reverse.get(index)?.checked_sub(1).map(i32::from)
    }

    fn new(defs: &Stage, decoded: &Decoded, entries: &mut [[i32; 5]]) -> Result<Self> {
        let mut plan = [0; HEADER + 2 * WORDS];
        plan[1] = 1; // vertex pipeline running as compute
        plan[2] = 2; // fixed capture input, independent of the preceding stage
        let features = decoded.features;
        // RtLayer, ViewportIndex and ViewportMask are all supported here.
        plan[6] = ((features >> 5) & 1) | ((features >> 6) & 6);
        plan[7] = i32::from(decoded.clip_distances);
        // The independent vertex stage may write any of the 32 locations.
        // A passthrough program copies each unwritten location verbatim.
        plan[8] = if defs.gp_passthrough {
            -1
        } else {
            decoded.output_mask()
        };
        resource_plan::reservations(&mut plan).context("Invalid resource reservations")?;

        let mut reverse = vec![0; 2 * WORDS];
        resources::io_entries(&plan[HEADER..], plan[12], plan[13], entries, &mut reverse)
            .context("Invalid geometry resource map")?;
        Ok(Self {
            layout: Layout {
                geometry: i32::from(defs.stage == GEOMETRY),
                fixed: 1,
                info: plan[4],
                vertex_buffer: plan[5],
                geometry_vertices: plan[6],
                geometry_indices: plan[7],
                input_words: plan[12],
                output_words: plan[13],
                threads: defs.threads,
                max_vertices: defs.max_output_vertices,
                index_stride: defs
                    .index_stride
                    .checked_mul(defs.threads)
                    .context("Geometry index stride overflow")?,
                ..Layout::default()
            },
            primitive_open: 0,
            texture_base: plan[11],
            reverse,
        })
    }
}

/// Assign memory IDs before the stage prologue and shader-local allocations.
/// Descriptor set 1 holds the auxiliary buffers, set 2 the fetch textures.
pub(crate) fn prepare(ctx: &mut Context, decoded: &Decoded) -> Result<()> {
    let mut r = Reservations::new(&ctx.defs, decoded, &mut [[0; 5]; 2 * WORDS])?;
    let stage = ctx.defs.stage;
    let inputs = if stage == VERTEX {
        decoded.input_mask()
    } else {
        0
    };
    ctx.resources.vertex_resources(stage, inputs, false);
    let l = &mut r.layout;
    [
        l.vertex_data,
        l.vertex_rate,
        l.instance_rate,
        l.remap,
        l.vertex_count,
        l.index_count,
        r.primitive_open,
    ] = ctx
        .resources
        .alloc_vertex(stage, ctx.defs.input_vertices(), l.output_words);
    ctx.geometry_stride = l.output_words;
    ctx.geometry = r;
    ctx.features |= AS_COMPUTE;
    Ok(())
}

/// Without a fixed index, the legacy IO operand has value zero for a local.
/// The primitive vertex itself remains an operand and is evaluated at run time.
fn io_value(v: V) -> i32 {
    match v {
        V::Const(value) | V::Arg(value) => value,
        V::Reg(index, bank) => (bank << 24) | index,
        V::Cbuf(slot, word) => (slot << 27) | word,
        _ => 0,
    }
}

fn request(ctx: &Context, inst: &Inst) -> Result<Option<Request>> {
    let r = &ctx.geometry;
    let geometry = r.layout.geometry != 0;
    match (inst.op, inst.storage) {
        (op::EMIT_VERTEX | op::END_PRIMITIVE, _) if geometry => {
            return Ok(Some([inst.op, inst.storage, 0, 0, 0, 0, 0, 0]));
        }
        (op::LOAD, storage::INPUT) | (op::LOAD | op::STORE, storage::OUTPUT) => {}
        _ => return Ok(None),
    }

    let src = &inst.src;
    let variable = io_value(*src.first().context("Missing geometry IO variable")?);
    let mut args = [inst.op, inst.storage, variable, 0, 0, 0, 0, 0];
    let user = variable == io::USER_DEFINED;
    let location = if user {
        io_value(*src.get(1).context("Missing geometry attribute location")?)
    } else {
        0
    };
    if geometry || inst.storage == storage::OUTPUT {
        let component = if user || matches!(variable, io::CLIP_DISTANCE | io::POSITION) {
            let skip = usize::from(inst.op == op::STORE);
            io_value(
                *src.iter()
                    .rev()
                    .nth(skip)
                    .context("Missing geometry IO component")?,
            )
        } else {
            0
        };
        if let Some(offset) = r.offset(inst.storage, variable, location, component) {
            args[6] = 1;
            args[7] = offset;
        }
    } else if user {
        args[3] = location;
        args[4] = io_value(*src.get(2).context("Missing vertex attribute component")?);
        args[5] = *ctx
            .defs
            .attr
            .get(location as usize)
            .context("Invalid vertex attribute location")?;
    }
    Ok(Some(args))
}

// Only EmitVertex can expand in proportion to the number of output words.
// Keep one temporary arena per program, even for heavily unrolled shaders.
struct Scratch {
    rows: Vec<Row>,
    temps: Vec<V>,
}

impl Scratch {
    fn new(stride: i32) -> Self {
        let count = 29 + 3 * stride as usize;
        Self {
            rows: vec![[0; 9]; count],
            temps: vec![V::Undef; count],
        }
    }

    fn replay(&mut self, ctx: &mut Context, original: Inst, out: &mut Vec<Inst>) -> Result<()> {
        let Some(args) = request(ctx, &original)? else {
            out.push(original);
            return Ok(());
        };
        let size = geometry_lower::plan(ctx.geometry.layout, args, &mut self.rows)
            .context("Invalid compute lowering plan")?;
        let mut keep = size == 0;
        out.reserve(size);
        for (i, &[_, code, kind, dest, tags, ref values @ ..]) in
            self.rows[..size].iter().enumerate()
        {
            if code <= 0 {
                if code == 0 {
                    let direction = if kind == storage::INPUT {
                        "input"
                    } else {
                        "output"
                    };
                    ctx.note(format!("Invalid {direction} \"{}\".", io::name(args[2])));
                }
                keep = true;
                continue;
            }
            let dst = match dest {
                -1 => vec![
                    *original
                        .dst
                        .first()
                        .context("Missing geometry IO destination")?,
                ],
                0 => Vec::new(),
                _ => {
                    self.temps[i] = ctx.local();
                    vec![self.temps[i]]
                }
            };
            let count = (tags & 7) as usize;
            let mut src = Vec::with_capacity(count);
            for (j, &n) in values[..count].iter().enumerate() {
                src.push(match (tags >> (3 + 2 * j)) & 3 {
                    0 => V::Const(n),
                    1 => self.temps[n as usize],
                    2 => *original
                        .src
                        .get(n as usize)
                        .context("Missing primitive vertex")?,
                    _ => *original
                        .src
                        .last()
                        .context("Missing geometry output value")?,
                });
            }
            let mut inst = Inst::new(code, dst, src);
            if code == op::TEXTURE_SAMPLE {
                inst.index = kind;
                inst.tex = Some(Texture {
                    ty: 2,    // TextureBuffer
                    flags: 8, // IntCoords
                    set: 2,
                    binding: ctx.geometry.texture_base + args[3],
                    cbuf_slot: -1,
                    ..Texture::default()
                });
            } else {
                inst.storage = kind;
            }
            out.push(inst);
        }
        if keep {
            out.push(original);
        }
        Ok(())
    }
}

/// Convert only the original operators. Loads/stores introduced here already
/// address the captured vertex data and must not themselves be rewritten.
pub(crate) fn lower(ctx: &mut Context) -> Result<()> {
    // A topology request always selects the fixed compute workgroup.
    // Only vertex and geometry stages have graphics IO to remap.
    if matches!(ctx.defs.stage, VERTEX | GEOMETRY) {
        let mut scratch = Scratch::new(ctx.geometry.layout.output_words);
        for index in 0..ctx.functions.len() {
            let ops = mem::take(&mut ctx.functions[index].ops);
            let mut lowered = Vec::with_capacity(ops.len());
            for inst in ops {
                scratch.replay(ctx, inst, &mut lowered)?;
            }
            ctx.functions[index].ops = lowered;
        }
    }
    ctx.defs.stage = 0;
    ctx.defs.local = [32, 1, 1];
    Ok(())
}

/// Build the paired reader from the same packed output map. Geometry has
/// already folded the instance into its vertex index, unlike vertex capture.
pub(crate) fn reader(ctx: &mut Context, decoded: &Decoded) -> Result<()> {
    let mut entries = [[0; 5]; 2 * WORDS];
    let layout = Reservations::new(&ctx.defs, decoded, &mut entries)?.layout;
    let mut spec = Vec::with_capacity(5 + 4 * layout.output_words as usize);
    spec.extend([
        i32::from(ctx.defs.stage == VERTEX),
        0, // Vulkan vertex and instance indices
        layout.info,
        layout.vertex_buffer,
        layout.output_words,
    ]);
    let mut outputs = 0;
    for [storage, variable, location, component, offset] in entries {
        if storage == storage::OUTPUT {
            if variable == io::USER_DEFINED {
                outputs |= 1 << location;
            }
            spec.extend([variable, location, component, offset]);
        }
    }
    let mut rows = vec![[0; 7]; 6 + 3 * layout.output_words as usize];
    let count =
        shader_context::passthrough(&mut spec, &mut rows).context("Invalid passthrough plan")?;
    let mut ops = Vec::with_capacity(count + 1);
    let mut temps = vec![V::Undef; count];
    for (i, &[code, storage, tags, ref args @ ..]) in rows[..count].iter().enumerate() {
        let arity = (tags & 7) as usize;
        let mut src = Vec::with_capacity(arity);
        for (j, &n) in args[..arity].iter().enumerate() {
            src.push(if tags & (16 << j) == 0 {
                V::Const(n)
            } else {
                temps[n as usize]
            });
        }
        let dst = if tags & 8 == 0 {
            Vec::new()
        } else {
            temps[i] = ctx.local();
            vec![temps[i]]
        };
        let mut inst = Inst::new(code, dst, src);
        inst.storage = storage;
        ops.push(inst);
    }
    ops.push(Inst::new(op::RETURN, [], []));
    ctx.resources = resources::Resources::new(VERTEX, false, false);
    ctx.resources.reader(ctx.defs.stage);
    ctx.defs = Stage {
        stage: VERTEX,
        ..Stage::default()
    };
    ctx.features = 0;
    ctx.indexing = 0;
    ctx.explicit_inputs = 0;
    ctx.outputs = outputs;
    ctx.clip_distances = 0;
    ctx.functions = vec![Function {
        name: "main".into(),
        ops,
        ..Function::default()
    }];
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod differential;
