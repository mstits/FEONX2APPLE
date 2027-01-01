// SPDX-License-Identifier: MIT
use super::*;
use crate::ir::V::Const;
use std::collections::HashMap;

/// Construct a sparse output map without using the production packing code.
fn fixture(i: i32, stage: i32) -> (Context, Decoded, Vec<Vec<i32>>) {
    let vertices = 1 + i % 97;
    let defs = Stage {
        stage,
        input_topology: i % 5,
        max_output_vertices: vertices,
        threads: 1 + i % 32,
        index_stride: vertices * 2,
        gp_passthrough: stage == GEOMETRY && i % 19 == 0,
        geometry: true,
        ..Stage::default()
    };
    let outputs = (i as u32).wrapping_mul(0x9e37_79b9).rotate_right(7);
    let decoded = Decoded {
        features: (i & 1) << 5 | (i & 6) << 6,
        clip_distances: (i as u8).rotate_left(3),
        inputs: vec![i % 128],
        outputs: (0..32).filter(|bit| outputs & (1 << bit) != 0).collect(),
        usage_indexing: if i % 17 == 0 { 2 } else { 0 },
        ..Decoded::default()
    };
    let mut fields: Vec<_> = (0..4).map(|lane| vec![io::POSITION, lane]).collect();
    fields.push(vec![io::POINT_SIZE]);
    for bit in 0..8 {
        if decoded.clip_distances & (1 << bit) != 0 {
            fields.push(vec![io::CLIP_DISTANCE, bit]);
        }
    }
    for (flag, var) in [
        (1, io::LAYER),
        (2, io::VIEWPORT_INDEX),
        (4, io::VIEWPORT_MASK),
    ] {
        if i & flag != 0 {
            fields.push(vec![var]);
        }
    }
    for location in 0..32 {
        if defs.gp_passthrough || (i % 17 == 0 && location < 16) || outputs & (1 << location) != 0 {
            for component in 0..4 {
                fields.push(vec![io::USER_DEFINED, location, component]);
            }
        }
    }
    let ctx = Context {
        resources: resources::Resources::new(stage, false, true),
        defs,
        ..Context::default()
    };
    (ctx, decoded, fields)
}

#[test]
fn reserved_words_and_reader_addresses() -> Result<()> {
    for i in 0..512 {
        let stage = if i < 256 { GEOMETRY } else { VERTEX };
        let (mut ctx, decoded, fields) = fixture(i, stage);
        prepare(&mut ctx, &decoded)?;
        let stride = fields.len() as i32;
        let r = &ctx.geometry;
        assert_eq!(ctx.geometry_stride, stride);
        assert_eq!(r.layout.output_words, stride);
        assert_eq!(r.layout.input_words, 144);
        assert_eq!(r.layout.index_stride, 2 * (1 + i % 97) * (1 + i % 32));
        assert_eq!(r.offset(storage::INPUT, io::VIEWPORT_MASK, 0, 0), None);
        assert_eq!(r.offset(storage::INPUT, io::LAYER, 0, 0), Some(13));
        for word in 0..128 {
            assert_eq!(
                r.offset(storage::INPUT, io::USER_DEFINED, word / 4, word % 4),
                Some(16 + word)
            );
        }
        for (word, field) in fields.iter().enumerate() {
            let (loc, component) = match field.as_slice() {
                [_, loc, c] => (*loc, *c),
                [_, c] => (0, *c),
                _ => (0, 0),
            };
            assert_eq!(
                r.offset(storage::OUTPUT, field[0], loc, component),
                Some(word as i32)
            );
        }

        // Replay reader instructions with the address itself as storage data.
        // Only a vertex capture uses the instance and vertex-count fields.
        let (vertex, instance, count) = (i % 29, i % 7, 29 + i);
        let index = vertex + if stage == VERTEX { instance * count } else { 0 };
        reader(&mut ctx, &decoded)?;
        assert_eq!(ctx.defs.stage, VERTEX);
        assert_eq!(ctx.resources.storage_buffers[0].name, "vb_input");
        let mut values = HashMap::new();
        let mut outputs = Vec::new();
        for inst in &ctx.functions[0].ops {
            let src: Vec<_> = inst
                .src
                .iter()
                .map(|v| v.constant().unwrap_or_else(|| values[v]))
                .collect();
            let value = match (inst.op, inst.storage, src.as_slice()) {
                (op::LOAD, storage::INPUT, [io::VERTEX_INDEX]) => vertex,
                (op::LOAD, storage::INPUT, [io::INSTANCE_INDEX]) => instance,
                (op::LOAD, storage::CONSTANT_BUFFER, [1, 0, 0]) => count,
                (op::MULTIPLY, _, [a, b]) => a * b,
                (op::ADD, _, [a, b]) => a + b,
                (op::LOAD, storage::STORAGE_BUFFER, [0, 0, offset]) => *offset,
                (op::STORE, storage::OUTPUT, [field @ .., value]) => {
                    assert_eq!(*value, index * stride + outputs.len() as i32);
                    outputs.push(field.to_vec());
                    continue;
                }
                (op::RETURN, _, []) => break,
                _ => panic!("Unexpected reader instruction {inst:?}"),
            };
            assert!(values.insert(inst.dst[0], value).is_none());
        }
        assert_eq!(outputs, fields);
    }
    Ok(())
}

#[test]
fn capture_uses_topology_remap_and_distinct_dispatch_axes() -> Result<()> {
    for i in 0..256 {
        let (mut ctx, mut decoded, _) = fixture(i, GEOMETRY);
        let location = i % 32;
        let component = (i / 32) % 4;
        decoded.outputs.push(location);
        prepare(&mut ctx, &decoded)?;
        let l = ctx.geometry.layout;
        let vertex = i % ctx.defs.input_vertices();
        let loc = Const(location);
        let c = Const(component);
        let user = Const(io::USER_DEFINED);
        let captured = ctx.load(storage::INPUT, [user, loc, Const(vertex), c]);
        let primitive = ctx.load(storage::INPUT, [Const(io::PRIMITIVE_ID)]);
        let invocation = ctx.load(storage::INPUT, [Const(io::INVOCATION_ID)]);
        ctx.store(storage::OUTPUT, [user, loc, c, captured]);
        ctx.store(storage::OUTPUT, [Const(io::POSITION), Const(0), primitive]);
        ctx.store(storage::OUTPUT, [Const(io::POSITION), Const(1), invocation]);
        ctx.write(op::EMIT_VERTEX, [], []);
        ctx.write(op::END_PRIMITIVE, [], []);
        ctx.functions.push(Function {
            ops: mem::take(&mut ctx.ops),
            ..Function::default()
        });
        lower(&mut ctx)?;
        assert_eq!(ctx.defs.local, [32, 1, 1]);
        assert_eq!(ctx.defs.stage, 0);
        assert!(ctx.notes.is_empty());

        let mut values = HashMap::new();
        let [x, y, z] = [i % 17, i % 5, (i / 2) % l.threads];
        let mut vertex_data = vec![0; l.output_words as usize];
        let mut counters = [0, 0];
        let mut indices = Vec::new();
        let mut stores = Vec::new();
        for inst in &ctx.functions[0].ops {
            let src: Vec<_> = inst
                .src
                .iter()
                .map(|v| v.constant().unwrap_or_else(|| values[v]))
                .collect();
            let value = match (inst.op, inst.storage, src.as_slice()) {
                (op::LOAD, storage::INPUT, [io::GLOBAL_ID, axis]) => [x, y, z][*axis as usize],
                (op::LOAD, storage::CONSTANT_BUFFER, [1, 0, 0]) => 57,
                (op::LOAD, storage::CONSTANT_BUFFER, [1, 1, 0]) => 17,
                (op::LOAD, storage::CONSTANT_BUFFER, [1, 1, 1]) => 500,
                (op::LOAD, storage::LOCAL_MEMORY, [mem, slot]) if *mem == l.remap => 16 + slot * 3,
                (op::LOAD, storage::LOCAL_MEMORY, [mem, slot]) if *mem == l.vertex_data => {
                    vertex_data[*slot as usize]
                }
                (op::LOAD, storage::LOCAL_MEMORY, [mem]) => {
                    counters[usize::from(*mem == l.index_count)]
                }
                (op::LOAD, storage::STORAGE_BUFFER, [0, 0, index]) => *index,
                (op::MULTIPLY, _, [a, b]) => a * b,
                (op::ADD, _, [a, b]) => a + b,
                (op::STORE, storage::LOCAL_MEMORY, [mem, slot, value]) => {
                    assert_eq!(*mem, l.vertex_data);
                    vertex_data[*slot as usize] = *value;
                    continue;
                }
                (op::STORE, storage::LOCAL_MEMORY, [mem, value]) => {
                    counters[usize::from(*mem == l.index_count)] = *value;
                    continue;
                }
                (op::STORE, storage::STORAGE_BUFFER, [binding, 0, index, value]) => {
                    match binding {
                        1 => stores.push((*index, *value)),
                        2 => indices.push((*index, *value)),
                        _ => panic!("Unexpected buffer {binding}"),
                    }
                    continue;
                }
                _ => panic!("Unexpected capture instruction {inst:?}"),
            };
            assert!(values.insert(inst.dst[0], value).is_none());
        }
        let group = (y * 17 + x) * l.threads + z;
        let start = group * l.max_vertices;
        assert_eq!(indices, [(2 * start, start), (2 * start + 1, -1)]);
        assert_eq!(counters, [1, 2]);
        assert_eq!(stores.len(), l.output_words as usize);
        let user_word = ctx
            .geometry
            .offset(storage::OUTPUT, io::USER_DEFINED, location, component)
            .unwrap();
        for (i, (address, value)) in stores.into_iter().enumerate() {
            let word = i as i32;
            assert_eq!(address, start * l.output_words + word);
            let expected = match word {
                0 => x + 500,
                1 => z,
                _ if word == user_word => {
                    (y * 57 + 16 + 3 * vertex) * 144 + 16 + 4 * location + component
                }
                _ => 0,
            };
            assert_eq!(value, expected);
        }
    }
    Ok(())
}

#[test]
fn vertex_fetch_and_preserved_compute_inputs() -> Result<()> {
    for i in 0..512 {
        let (mut ctx, decoded, _) = fixture(i, VERTEX);
        let location = (i / 4) % 32;
        let component = i % 4;
        let ty = [0, 64, 192, 193][i as usize / 128];
        ctx.defs.attr[location as usize] = ty;
        prepare(&mut ctx, &decoded)?;
        let fetched = ctx.load(
            storage::INPUT,
            [Const(io::USER_DEFINED), Const(location), Const(component)],
        );
        let input = if i % 2 == 0 {
            io::GLOBAL_ID
        } else {
            io::SUBGROUP_LANE_ID
        };
        ctx.load(storage::INPUT, [Const(input)]);
        let passthrough = ctx.ops.last().unwrap().clone();
        ctx.functions.push(Function {
            ops: mem::take(&mut ctx.ops),
            ..Function::default()
        });
        lower(&mut ctx)?;
        let ops = &ctx.functions[0].ops;
        let sample = ops
            .iter()
            .find(|inst| inst.op == op::TEXTURE_SAMPLE)
            .unwrap();
        let tex = sample.tex.unwrap();
        assert_eq!(
            (tex.set, tex.binding, tex.ty, tex.flags),
            (2, location + 2, 2, 8)
        );
        assert_eq!(sample.index, if ty == 0 { 1 } else { 1 << component });
        assert_eq!(ops[ops.len() - 2].dst, [fetched]);
        assert_eq!(ops.last(), Some(&passthrough));
        assert!(ctx.notes.is_empty());
    }
    Ok(())
}
