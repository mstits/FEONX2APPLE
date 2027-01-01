// SPDX-License-Identifier: MIT
//! Replay Maxwell and Ampere attributes, interpolation and geometry output.
//! Adapted from Ryujinx.Graphics.Shader/Instructions/{AttributeMap,
//! InstEmitAttribute,InstEmitMemory,InstEmitAmpereMem}.cs.
//! Copyright (c) Ryujinx Team and Contributors, Copyright (c) 2026 seedds.

use super::*;
use crate::attributes::{self, Entry, lookup};
use V::Const;

const USER_BASE: i32 = 0x80;
const DIRECT_CBE: i32 = 1 << 14;
const INVOCATION: u8 = 1;
const PRIMITIVE_VERTEX: u8 = 8;

// The offline translator handles one stage per job, without an adjacent
// stage's input mask. Layer and viewport attributes are native in this host.
fn mapped(ctx: &mut Ctx, offset: i32, slot: i32, output: bool) -> i32 {
    if slot < 0 {
        return offset;
    }
    let location = if output {
        slot
    } else {
        attributes::slots(ctx.explicit_inputs, true)[slot.min(31) as usize] as i32
    };
    if (0..16).contains(&location) {
        USER_BASE + 16 * location + (offset & 15)
    } else {
        ctx.note(format!(
            "No enough user attributes for fixed attribute offset 0x{offset:X}."
        ));
        offset
    }
}

fn stage_name(stage: i32) -> String {
    match stage {
        0 => "Compute",
        1 => "Vertex",
        2 => "TessellationControl",
        3 => "TessellationEvaluation",
        4 => "Geometry",
        5 => "Fragment",
        _ => return stage.to_string(),
    }
    .to_owned()
}

// Each entry's high shape bits count its fixed operands. An indexed array
// replaces the location with an array subscript after the vertex index.
fn sources(entry: Entry, indexing: i32, vertex: V, store: Option<V>) -> Vec<V> {
    let output = matches!(
        entry.storage as i32,
        storage::OUTPUT | storage::OUTPUT_PER_PATCH
    );
    let count = ((entry.shape >> 1) & 3) as usize;
    let indexed = indexing & if output { 2 } else { 1 } != 0;
    let capacity = count + usize::from(vertex != V::Undef) + usize::from(store.is_some());
    let mut args = Vec::with_capacity(capacity);
    args.push(Const(entry.variable as i32));
    if count == 3 && !indexed {
        args.push(Const(entry.location as i32));
    }
    if vertex != V::Undef {
        args.push(vertex);
    }
    if count == 3 && indexed {
        args.push(Const(entry.location as i32));
    }
    if count >= 2 {
        args.push(Const(entry.index as i32));
    }
    if let Some(value) = store {
        args.push(value);
    }
    args
}

/// Direct circular buffer writes are replaced in place by the optimizer.
/// They use the same invocation/location ordering as normal AST stores.
pub(crate) fn output_store(
    ctx: &Ctx,
    offset: i32,
    invocation: V,
    value: V,
) -> Result<Inst, String> {
    let entry = lookup(ctx.defs.stage, offset, true, false);
    if entry.variable == 0 {
        return Err(format!("attribute offset 0x{offset:X} is not valid"));
    }
    if entry.storage == 0 {
        return Err(format!(
            "attribute offset 0x{offset:X} ({}) is not an output of stage {} here",
            io::name(entry.variable as i32),
            stage_name(ctx.defs.stage)
        ));
    }
    let vertex = if entry.shape & INVOCATION != 0 {
        invocation
    } else {
        V::Undef
    };
    let src = sources(entry, ctx.indexing, vertex, Some(value));
    Ok(Inst {
        storage: storage::OUTPUT,
        ..Inst::new(op::STORE, [], src)
    })
}

fn access(
    ctx: &mut Ctx,
    offset: i32,
    output: bool,
    patch: bool,
    mut vertex: V,
    store: Option<V>,
) -> V {
    let stage = ctx.defs.stage;
    let entry = lookup(stage, offset, output, patch);
    if entry.storage == 0 {
        if entry.variable == 0 {
            ctx.note(format!("Attribute offset 0x{offset:X} is not valid."));
        } else {
            ctx.note(format!(
                "Attribute offset 0x{offset:X} ({}) is not valid for stage {}.",
                io::name(entry.variable as i32),
                stage_name(stage)
            ));
        }
        return if store.is_some() { V::Undef } else { Const(0) };
    }
    if entry.shape & INVOCATION != 0 {
        vertex = ctx.load(storage::INPUT, [Const(io::INVOCATION_ID)]);
    }
    let args = sources(entry, ctx.indexing, vertex, store);
    if store.is_some() {
        ctx.store(entry.storage as i32, args);
        V::Undef
    } else {
        ctx.load(entry.storage as i32, args)
    }
}

fn read(ctx: &mut Ctx, vertex: V, flags: i32, slot: i32, original: i32) -> V {
    let offset = mapped(ctx, original, slot, flags & 64 != 0);
    // Vulkan instance indices include the draw's base instance.
    if flags & 8 != 0 {
        let instance = ctx.load(storage::INPUT, [Const(io::INSTANCE_INDEX)]);
        let base = ctx.load(storage::INPUT, [Const(io::BASE_INSTANCE)]);
        return ctx.add(op::SUBTRACT, [instance, base]);
    }
    if flags & 16 != 0 {
        return ctx.load(storage::INPUT, [Const(io::VERTEX_INDEX)]);
    }
    // The job format uses float/sint/uint attributes and unmodified primitive IDs.
    access(ctx, offset, flags & 1 != 0, flags & 32 != 0, vertex, None)
}

fn interpolate(ctx: &mut Ctx, value: V, adjustment: i32, index: i32) -> V {
    // Perspective barycentrics and indexed IPA always need 1/w. The
    // first used component selects the mode for a direct user varying.
    // This host has an upper-left origin and native front-facing values.
    if adjustment == 1 || (adjustment == 2 && ctx.defs.imap[index as usize][1] == 2) {
        let reciprocal_w = ctx.load(storage::INPUT, [Const(io::FRAGMENT_COORD), Const(3)]);
        ctx.add(op::MULTIPLY | op::FP32, [value, reciprocal_w])
    } else {
        value
    }
}

pub(super) fn step(
    ctx: &mut Ctx,
    tag: i32,
    [x, y, z]: [V; 3],
    b: i32,
    c: i32,
    i: &mut usize,
    plan: &[i32],
) -> Result<V> {
    let mut extra = || {
        *i += 1;
        plan.get(*i)
            .copied()
            .ok_or_else(|| anyhow!("Missing attribute offset"))
    };
    let result = match tag {
        180 if ctx.features & DIRECT_CBE != 0 => {
            ctx.load(storage::INPUT, [Const(io::ISBE_OUTPUT), x])
        }
        180 => x,
        181 => {
            let entry = lookup(ctx.defs.stage, USER_BASE, b != 0, false);
            if entry.shape & PRIMITIVE_VERTEX != 0 {
                ctx.add(op::COPY, [x])
            } else {
                V::Undef
            }
        }
        182 | 183 => {
            let storage = if tag == 182 {
                storage::INPUT
            } else {
                storage::OUTPUT
            };
            if x == V::Undef {
                ctx.load(storage, [Const(io::USER_DEFINED), y, z])
            } else {
                ctx.load(storage, [Const(io::USER_DEFINED), x, y, z])
            }
        }
        184 => {
            let entry = lookup(ctx.defs.stage, USER_BASE, true, false);
            if entry.shape & INVOCATION != 0 {
                let invocation = ctx.load(storage::INPUT, [Const(io::INVOCATION_ID)]);
                ctx.store(
                    storage::OUTPUT,
                    [Const(io::USER_DEFINED), invocation, x, y, z],
                );
            } else {
                ctx.store(storage::OUTPUT, [Const(io::USER_DEFINED), x, y, z]);
            }
            V::Undef
        }
        185 => read(ctx, x, b, c as i8 as i32, extra()?),
        186 => {
            // With one stage per job, the next stage cannot prune a store.
            let offset = mapped(ctx, extra()?, c as i8 as i32, true);
            access(ctx, offset, true, b != 0, V::Undef, Some(x))
        }
        187 => {
            let offset = mapped(ctx, extra()?, b - 1, false);
            access(ctx, offset, false, false, V::Undef, None)
        }
        188 => {
            // Only direct user varyings consult the shader header. Compute
            // shaders have no interpolation map, so this form is invalid.
            if b == 2 {
                ensure!(
                    ctx.defs.stage != 0,
                    "IPA interpolation requires a graphics shader header"
                );
                ensure!(
                    (c as usize) < ctx.defs.imap.len(),
                    "Invalid IPA location {c}"
                );
            }
            interpolate(ctx, x, b, c)
        }
        _ => bail!("Invalid attribute step {tag}"),
    };
    Ok(result)
}

pub(super) fn emit(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    let [emit, cut, tail @ ..] = plan else {
        bail!("Missing OUT controls");
    };
    let ampere = op.emitter == "AOut";
    ensure!(tail.len() == if ampere { 2 } else { 0 }, "Invalid OUT plan");
    // Depth and viewport transformation are deferred to the Metal entry
    // point. No position components need saving across EmitVertex.
    if *emit != 0 {
        crate::stage::emit_vertex(ctx);
    }
    if *cut != 0 {
        crate::stage::end_primitive(ctx);
    }
    if ampere {
        if tail[0] < 255 {
            ctx.copy(gpr(tail[0]), gpr(tail[1]));
        }
    } else if *emit == 0 && *cut == 0 {
        ctx.note("Invalid OUT encoding.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(ctx: &mut Ctx, row: u32, lo: u64, hi: u64) -> Result<()> {
        let mut plan = vec![];
        let emitter = if row == 0 {
            crate::emit_amp_mem::plan(0, lo, hi, &mut plan);
            if lo & 0xfff == 0x326 {
                "AIpa"
            } else {
                "AReplayMemory"
            }
        } else {
            crate::emit_memory::plan(row, lo, hi, &mut plan);
            match row {
                2 => "Ald",
                3 => "Ast",
                147 => "Ipa",
                _ => unreachable!(),
            }
        };
        let instruction = Op {
            lo,
            hi,
            emitter,
            ampere: row == 0,
            ..Default::default()
        };
        mem::emit(ctx, &instruction, &plan)
    }

    #[test]
    fn both_instruction_sets_replay_component_load_store_and_interpolation() -> Result<()> {
        let mut ctx = Ctx::default();
        for ampere in [false, true] {
            for lane in 0..128u64 {
                let attr = 0x80 + 4 * lane;
                let reg = lane + 1;
                ctx.defs.stage = 1;
                ctx.ops.clear();
                if ampere {
                    memory(
                        &mut ctx,
                        0,
                        0x321 | (reg << 16) | (255 << 24) | (255 << 32) | (attr << 40),
                        0,
                    )?;
                    memory(
                        &mut ctx,
                        0,
                        0x322 | (255 << 24) | (reg << 32) | (attr << 40),
                        0,
                    )?;
                } else {
                    memory(
                        &mut ctx,
                        2,
                        reg | (255 << 8) | (attr << 20) | (255 << 39),
                        0,
                    )?;
                    memory(&mut ctx, 3, reg | (255 << 8) | (attr << 20), 0)?;
                }
                let index = (lane / 4) as usize;
                let location = Const(index as i32);
                let component = Const((lane % 4) as i32);
                let input = [Const(io::USER_DEFINED), location, component];
                let dest = gpr(reg as i32);
                assert_eq!(ctx.ops.len(), 3);
                assert_eq!(ctx.ops[0].storage, storage::INPUT);
                assert_eq!(ctx.ops[0].src, input);
                assert_eq!(ctx.ops[1].src, ctx.ops[0].dst);
                assert_eq!(ctx.ops[1].dst, [dest]);
                assert_eq!(ctx.ops[2].storage, storage::OUTPUT);
                assert_eq!(ctx.ops[2].src, [input[0], location, component, dest]);

                ctx.defs.stage = 5;
                ctx.defs.imap[index][1] = (lane % 3 + 1) as i32;
                ctx.ops.clear();
                if ampere {
                    memory(&mut ctx, 0, 0x326 | (reg << 16) | (255 << 24), attr / 4)?;
                } else {
                    memory(&mut ctx, 147, 0xe000_0000_0ff7_ff00 | reg | (attr << 28), 0)?;
                }
                assert_eq!(ctx.ops[0].src, input);
                let copied = ctx.ops.last().unwrap();
                assert_eq!(copied.dst, [dest]);
                if lane % 3 == 1 {
                    assert_eq!(ctx.ops[1].src, [Const(io::FRAGMENT_COORD), Const(3)]);
                    assert_eq!(ctx.ops[2].op, op::MULTIPLY | op::FP32);
                    assert_eq!(copied.src, ctx.ops[2].dst);
                } else {
                    assert_eq!(copied.src, ctx.ops[0].dst);
                }
            }
        }
        assert!(ctx.notes.is_empty());
        Ok(())
    }

    #[test]
    fn direct_ipa_requires_the_graphics_interpolation_map() {
        let mut ctx = Ctx::default();
        for lane in 0..128u64 {
            let attr = 0x80 + 4 * lane;
            for ampere in [false, true] {
                let result = if ampere {
                    memory(&mut ctx, 0, 0x326 | (255 << 24), attr / 4)
                } else {
                    memory(&mut ctx, 147, 0xe000_0000_0ff7_ff00 | (attr << 28), 0)
                };
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "IPA interpolation requires a graphics shader header"
                );
            }
        }
    }

    #[test]
    fn vertex_indices_and_patch_locations_are_distinct() {
        let mut ctx = Ctx::default();
        for lane in 0..128 {
            let offset = USER_BASE + lane * 4;
            let location = Const(lane / 4);
            let component = Const(lane % 4);
            let user = Const(io::USER_DEFINED);
            for indexed in [0, 3] {
                ctx.indexing = indexed;
                ctx.defs.stage = 4; // geometry
                let vertex = gpr(lane);
                ctx.ops.clear();
                let loaded = read(&mut ctx, vertex, 0, -1, offset);
                let load = &ctx.ops[0];
                assert_eq!(load.op, op::LOAD);
                assert_eq!(load.storage, storage::INPUT);
                assert_eq!(load.dst, [loaded]);
                assert_eq!(
                    load.src,
                    if indexed == 0 {
                        [user, location, vertex, component]
                    } else {
                        [user, vertex, location, component]
                    }
                );

                ctx.ops.clear();
                ctx.defs.stage = 2; // tessellation control
                access(&mut ctx, offset, true, false, V::Undef, Some(loaded));
                assert_eq!(ctx.ops.len(), 2);
                assert_eq!(ctx.ops[0].src, [Const(io::INVOCATION_ID)]);
                let invocation = ctx.ops[0].dst[0];
                let store = &ctx.ops[1];
                assert_eq!(store.op, op::STORE);
                assert_eq!(store.storage, storage::OUTPUT);
                assert_eq!(
                    store.src,
                    if indexed == 0 {
                        [user, location, invocation, component, loaded]
                    } else {
                        [user, invocation, location, component, loaded]
                    }
                );

                let direct = output_store(&ctx, offset, invocation, loaded).unwrap();
                assert_eq!(&direct, store);

                ctx.ops.clear();
                access(&mut ctx, 4 * lane, true, true, V::Undef, Some(loaded));
                assert_eq!(ctx.ops.len(), 1);
                assert_eq!(ctx.ops[0].storage, storage::OUTPUT_PER_PATCH);
                let mut expected = match lane {
                    0..=3 => vec![Const(io::TESSELLATION_LEVEL_OUTER), Const(lane)],
                    4..=5 => vec![Const(io::TESSELLATION_LEVEL_INNER), Const(lane - 4)],
                    _ => vec![user, Const((lane - 6) / 4), Const((lane - 6) % 4)],
                };
                expected.push(loaded);
                assert_eq!(ctx.ops[0].src, expected);
            }
        }
        assert!(ctx.notes.is_empty());
    }

    #[test]
    fn perspective_replay_uses_first_nonzero_component() {
        let mut header = [0u8; crate::header::SIZE];
        let mut ctx = Ctx::default();
        ctx.defs.stage = 5;
        for bits in 0u8..=255 {
            let index = (bits % 32) as usize;
            header[0x18 + index] = bits;
            ctx.defs.imap[index] = *crate::header::ShaderHeader(&header)
                .interpolation()
                .nth(index)
                .unwrap();
            let perspective = (0..4).map(|i| bits >> (2 * i) & 3).find(|&x| x != 0) == Some(2);
            let source = gpr(bits.into());
            for adjustment in 0..=5 {
                ctx.ops.clear();
                let value = interpolate(&mut ctx, source, adjustment, index as i32);
                if adjustment == 1 || (adjustment == 2 && perspective) {
                    assert_eq!(ctx.ops.len(), 2);
                    let w = &ctx.ops[0];
                    assert_eq!(w.storage, storage::INPUT);
                    assert_eq!(w.src, [Const(io::FRAGMENT_COORD), Const(3)]);
                    assert_eq!(ctx.ops[1].op, op::MULTIPLY | op::FP32);
                    assert_eq!(ctx.ops[1].src, [source, w.dst[0]]);
                    assert_eq!(ctx.ops[1].dst, [value]);
                } else {
                    assert_eq!(value, source);
                    assert!(ctx.ops.is_empty());
                }
            }
        }
    }

    #[test]
    fn out_preserves_ampere_handle_after_emit_and_cut() -> Result<()> {
        let mut ctx = Ctx::default();
        ctx.defs.stage = 4;
        for emitter in ["OutR", "OutI", "OutC", "AOut"] {
            let instruction = Op {
                emitter,
                ..Default::default()
            };
            for dest in 0..256 {
                ctx.ops.clear();
                ctx.notes.clear();
                let src = 255 - dest;
                let emit_vertex = dest & 1;
                let end_primitive = (dest >> 1) & 1;
                let plan = [emit_vertex, end_primitive, dest, src];
                let ampere = emitter == "AOut";
                emit(
                    &mut ctx,
                    &instruction,
                    if ampere { &plan } else { &plan[..2] },
                )?;
                let mut ops = ctx.ops.iter();
                if emit_vertex != 0 {
                    assert_eq!(ops.next().unwrap().op, op::EMIT_VERTEX);
                }
                if end_primitive != 0 {
                    assert_eq!(ops.next().unwrap().op, op::END_PRIMITIVE);
                }
                if ampere && dest != 255 {
                    let copy = ops.next().unwrap();
                    assert_eq!(copy.op, op::COPY);
                    assert_eq!(copy.src, [gpr(src)]);
                    assert_eq!(copy.dst, [gpr(dest)]);
                }
                assert!(ops.next().is_none());
                assert_eq!(!ctx.notes.is_empty(), !ampere && dest & 3 == 0);
            }
        }
        Ok(())
    }

    #[test]
    fn fixed_attributes_take_the_nth_unused_input_slot() {
        let mut ctx = Ctx::default();
        for used in 0..512u32 {
            ctx.explicit_inputs = used;
            let free: Vec<_> = (0..32).filter(|i| used & (1 << i) == 0).collect();
            for slot in 0..15 {
                let attr = 0x300 + (used as i32 & 12);
                let loc = free[slot as usize];
                let expected = if loc < 16 {
                    USER_BASE + loc * 16 + (attr & 15)
                } else {
                    attr
                };
                ctx.notes.clear();
                assert_eq!(mapped(&mut ctx, attr, slot, false), expected);
                assert_eq!(!ctx.notes.is_empty(), loc >= 16);
                assert_eq!(
                    mapped(&mut ctx, attr, slot, true),
                    USER_BASE + slot * 16 + (attr & 15)
                );
            }
        }
    }

    #[test]
    fn malformed_offsets_keep_original_diagnostics() {
        let mut ctx = Ctx::default();
        ctx.defs.stage = 1;
        for offset in 0..0x400 {
            if offset & 3 == 0 {
                continue;
            }
            ctx.notes.clear();
            assert_eq!(read(&mut ctx, V::Undef, 0, -1, offset), Const(0));
            assert_eq!(
                ctx.notes,
                [format!(
                    "translator: Attribute offset 0x{offset:X} is not valid."
                )]
            );
        }
        ctx.notes.clear();
        assert_eq!(read(&mut ctx, V::Undef, 0, -1, 0x70), Const(0));
        assert_eq!(
            ctx.notes,
            ["translator: Attribute offset 0x70 (Position) is not valid for stage Vertex."]
        );
        assert!(ctx.ops.is_empty());
    }
}
