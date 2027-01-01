// SPDX-License-Identifier: MIT
//! Host texture ABI checks. All programs here are synthetic.
use super::*;
use serde_json::json;

fn sample(ty: i32, flags: i32, src: Vec<V>) -> Inst {
    Inst {
        index: 1,
        tex: Some(Texture {
            ty,
            flags,
            ..Texture::default()
        }),
        ..Inst::new(op::TEXTURE_SAMPLE, [V::Local(0)], src)
    }
}

fn program(ops: Vec<Inst>) -> Context {
    Context {
        functions: vec![Function {
            ops,
            ..Function::default()
        }],
        next_local: 100,
        ..Context::default()
    }
}

#[test]
fn split_sampling_and_texture_indices_are_independent() -> Result<()> {
    for i in 0..256 {
        let t = 90 + 2 * ((i * 29) & 127);
        let s = 346 + 2 * ((i * 47) & 127);
        let mut args = [V::Cbuf(2, t), V::Cbuf(2, s)];
        if i >= 128 {
            args.reverse();
        }
        let mut ctx = program(vec![
            Inst::new(op::BITWISE_OR, [V::Local(1)], args),
            sample(3, BINDLESS, vec![V::Local(1), V::Const(i), V::Const(-i)]),
        ]);
        bind(&mut ctx)?;
        let inst = &ctx.functions[0].ops[1];
        let tex = inst.tex.unwrap();
        assert_eq!(inst.src, [V::Const(i), V::Const(-i)]);
        assert_eq!(tex.flags, 0);
        assert_eq!(tex.cbuf_slot, 2 | 3 << 16);
        assert_eq!(tex.handle, t | s << 14 | 1 << 28);
        assert_eq!(ctx.resources.textures[0].handle, tex.handle);
    }
    Ok(())
}

fn local(op: i32, dst: impl Into<Vec<V>>, src: impl Into<Vec<V>>) -> Inst {
    Inst {
        storage: storage::LOCAL_MEMORY,
        ..Inst::new(op, dst, src)
    }
}

fn label(id: i32) -> Inst {
    Inst::new(op::MARK_LABEL, [V::Label(id)], [])
}

#[test]
fn spilled_buffers_survive_agreeing_diamonds_but_not_overwrites() -> Result<()> {
    for i in 0..512 {
        let word = V::Const(0x30 + 2 * i);
        let bank = V::Const(i & 1);
        let handle = V::Cbuf(2, 8 + 2 * (i % 32));
        let other = if i & 2 != 0 { V::Cbuf(3, i) } else { handle };
        let mut ctx = program(vec![
            label(0),
            Inst::new(op::BRANCH_IF_TRUE, [V::Label(2)], [V::Arg(0)]),
            label(1),
            local(op::STORE, [], [bank, word, handle]),
            Inst::new(op::BRANCH, [V::Label(3)], []),
            label(2),
            local(op::STORE, [], [bank, word, other]),
            label(3),
            local(op::LOAD, [V::Local(1)], [bank, word]),
            local(op::STORE, [], [bank, V::Const(i), V::Local(1)]),
            local(op::LOAD, [V::Local(2)], [bank, V::Const(i)]),
            sample(BUFFER, BINDLESS | 8, vec![V::Local(2), V::Const(i)]),
        ]);
        spills(&mut ctx)?;
        let read = ctx.functions[0].ops.last().unwrap();
        assert_eq!(
            read.src[0],
            if handle == other { handle } else { V::Local(2) }
        );
    }
    Ok(())
}

#[test]
fn phi_guards_preserve_predecessor_identity_and_negation() -> Result<()> {
    for i in 0..256 {
        let yes = V::Cbuf(2, 8 + 2 * (i % 32));
        let no = V::Cbuf(2, 90 + 2 * (i % 128));
        let inverse = i & 1 != 0;
        let test = if inverse {
            op::BRANCH_IF_FALSE
        } else {
            op::BRANCH_IF_TRUE
        };
        let mut ops = vec![
            label(0),
            Inst::new(op::BRANCH_IF_TRUE, [V::Label(2)], [V::Arg(0)]),
            label(1),
            Inst::new(op::BRANCH, [V::Label(3)], []),
            label(2),
            Inst::new(op::BRANCH, [V::Label(3)], []),
            label(3),
            Inst {
                phi: vec![V::Label(2), V::Label(1)],
                ..Inst::new(PHI, [V::Local(1)], [yes, no])
            },
            Inst::new(
                if inverse { op::LOGICAL_NOT } else { op::COPY },
                [V::Local(2)],
                [V::Arg(0)],
            ),
            Inst::new(test, [V::Label(5)], [V::Local(2)]),
            label(4),
            Inst::new(op::RETURN, [], []),
            label(5),
            Inst::new(op::RETURN, [], []),
        ];
        if i & 2 != 0 {
            ops[7].src.reverse();
            ops[7].phi.reverse();
        }
        let graph = Graph::new(&ops)?;
        let defs = Definitions::new(&ops, &graph);
        assert_eq!(defs.find(V::Local(1), 5, true)?, yes);
        assert_eq!(defs.find(V::Local(1), 4, true)?, no);
        assert_eq!(defs.find(V::Local(1), 3, true)?, V::Local(1));
    }
    Ok(())
}

#[test]
fn delayed_phi_reads_respect_texture_shapes_and_original_destination() -> Result<()> {
    for i in 0..256 {
        let bank = 3 + i % 14;
        let pair = |local, base| {
            Inst::new(
                op::BITWISE_OR,
                [V::Local(local)],
                [V::Cbuf(bank, base), V::Cbuf(bank, base + 1)],
            )
        };
        let mut ctx = program(vec![
            label(0),
            Inst::new(op::BRANCH_IF_TRUE, [V::Label(2)], [V::Arg(0)]),
            label(1),
            pair(1, i * 4),
            Inst::new(op::BRANCH, [V::Label(3)], []),
            label(2),
            pair(2, i * 4 + 2),
            label(3),
            Inst {
                phi: vec![V::Label(1), V::Label(2)],
                ..Inst::new(PHI, [V::Local(3)], [V::Local(1), V::Local(2)])
            },
            sample(3, BINDLESS, vec![V::Local(3), V::Const(0), V::Const(0)]),
        ]);
        if i & 1 != 0 {
            ctx.resources
                .texture(op::TEXTURE_SAMPLE, 4, 0, 0, bank, i * 4, 1, false);
        }
        bind(&mut ctx)?;
        let ops = &ctx.functions[0].ops;
        let reads: Vec<_> = ops
            .iter()
            .filter(|op| op.op == op::TEXTURE_SAMPLE)
            .collect();
        assert_eq!(reads.len(), if i & 1 == 0 { 2 } else { 1 });
        assert!(reads.iter().all(|inst| !bindless(inst)));
        let last = ops.last().unwrap();
        assert_eq!(last.dst, [V::Local(0)]);
        if reads.len() == 2 {
            assert_eq!(last.op, op::CONDITIONAL_SELECT);
            assert_eq!(last.src[1], reads[0].dst[0]);
            assert_eq!(last.src[2], reads[1].dst[0]);
        }
        assert_eq!(ctx.notes.len(), 1);
    }
    Ok(())
}

#[test]
fn metal_image_atomic_signedness_and_rejection() -> Result<()> {
    for i in 0..256 {
        let slot = i % 8;
        let handle = 72 + slot * 2;
        let (name, fmt) = [
            ("R32Uint", 11),
            ("R32Sint", 12),
            ("R8G8B8A8Unorm", 25),
            ("R16Float", 5),
        ][(i / 8 % 4) as usize];
        let mut ctx = Context {
            job: json!({"img": {slot.to_string():{"fmt":name}}}),
            ..Context::default()
        };
        let strict = format(
            &mut ctx,
            handle,
            2,
            op::IMAGE_ATOMIC,
            ATOMIC_METAL | ((i / 32) << 16),
        );
        if fmt == 11 || fmt == 12 {
            assert_eq!(strict?, fmt);
        } else {
            assert!(strict.unwrap_err().to_string().contains(name));
        }
        assert!(ctx.notes.is_empty());
        assert_eq!(format(&mut ctx, handle, 2, op::IMAGE_LOAD, 0)?, 0);
        let fallback = format(&mut ctx, handle, 2, op::IMAGE_ATOMIC, 0)?;
        assert_eq!(fallback, if fmt == 11 { 11 } else { 12 });
        assert_eq!(ctx.notes.len(), usize::from(fmt != 11 && fmt != 12));
    }
    Ok(())
}

// Interpret only the integer operations used by the cached query programs.
// Compare the generated SSA against direct descriptor access, not the planner.
fn evaluate(ops: &[Inst], row: &[u32], handle: u32) -> u32 {
    let mut locals = [0u32; 128];
    for inst in ops {
        let arg = |i: usize| match inst.src[i] {
            V::Const(bits) => bits as u32,
            V::Local(index) => locals[index as usize],
            V::Arg(0) => handle,
            _ => panic!("bad metadata query input"),
        };
        let value = match inst.op {
            op::COPY => arg(0),
            op::LOAD => {
                assert_eq!(inst.storage, storage::STORAGE_BUFFER);
                assert_eq!(arg(1), 0);
                row[arg(2) as usize]
            }
            op::ADD => arg(0).wrapping_add(arg(1)),
            op::MULTIPLY => arg(0) * arg(1),
            op::COMPARE_NOT_EQUAL => u32::from(arg(0) != arg(1)),
            op::COMPARE_LESS_U32 => u32::from(arg(0) < arg(1)),
            op::BITWISE_AND => arg(0) & arg(1),
            op::SHIFT_LEFT => arg(0) << arg(1),
            op::SHIFT_RIGHT_U32 => arg(0) >> arg(1),
            op::MINIMUM_U32 => arg(0).min(arg(1)),
            op::MAXIMUM_U32 => arg(0).max(arg(1)),
            op::CONDITIONAL_SELECT => {
                if arg(0) != 0 {
                    arg(1)
                } else {
                    arg(2)
                }
            }
            _ => panic!("unexpected metadata operation"),
        };
        let V::Local(index) = inst.dst[0] else {
            panic!("bad result");
        };
        locals[index as usize] = value;
    }
    locals[0]
}

#[test]
fn static_and_pooled_metadata_match_the_six_word_descriptor() -> Result<()> {
    for i in 0..512u32 {
        let axis = i % 5;
        let lod = (i * 17 / 5) % 35;
        let mask = (i * 7 / 17) % 8;
        let id = (i * 1301) % 10;
        let handle = (i << 20) | id;
        let slot = i % 32;
        let descriptor = [i + 1, 1024 - i, i + 50, 1 + i % 18, 1 << (i % 4), mask];
        let expected = if axis >= 3 {
            descriptor[axis as usize]
        } else if lod >= descriptor[3] {
            0
        } else {
            (descriptor[axis as usize] >> if mask & (1 << axis) != 0 { lod } else { 0 }).max(1)
        };
        for pooled in [false, true] {
            let mut src = Vec::new();
            let mut table = Vec::new();
            if pooled {
                src.push(V::Arg(0));
                table.push(6);
                table.resize(1 + 6 * id.min(6) as usize, 0);
            }
            table.extend(descriptor);
            src.push(V::Const(lod as i32));
            let mut read = sample(3, i32::from(pooled), src);
            read.op = if axis == 4 {
                op::TEXTURE_QUERY_SAMPLES
            } else {
                op::TEXTURE_QUERY_SIZE
            };
            read.index = axis as i32;
            if !pooled {
                let tex = read.tex.as_mut().unwrap();
                tex.set = SLOT_QUERY_SET;
                tex.binding = slot as i32;
            }
            let mut ctx = program(vec![read]);
            bind(&mut ctx)?;
            assert!(ctx.resources.textures.is_empty());
            let metadata = &ctx.resources.storage_buffers[0];
            assert_eq!(
                metadata.name,
                if pooled {
                    "nvn_texture_query".into()
                } else {
                    format!("nvn_texq_{slot}")
                }
            );
            assert_eq!(evaluate(&ctx.functions[0].ops, &table, handle), expected);
        }
    }
    Ok(())
}

#[test]
fn nvn2_combined_and_separate_ranges_use_canonical_c2_indices() -> Result<()> {
    for i in 0..512 {
        let (n, s, combined, push, extra) = (i % 5, i % 7, 1 + i % 31, i % 83, i % 17);
        let align = |x: i32| (x + 15) & !15;
        let base = 16 + align(push) + align(extra) + 16 * (n + s);
        let split = base + 8 * combined;
        let address = base + 8 * (i % 244);
        let vector = address / 16;
        let component = (address % 16) / 4 + (i & 1);
        let mut ctx = program(vec![]);
        ctx.job = json!({"nvn2_cs":[n,s,combined,0,push,0,0,extra]});
        let binding = ctx.resources.constant(0);
        ctx.functions[0].ops = vec![
            Inst::new(op::COPY, [V::Local(1)], [V::Const(vector)]),
            Inst::new(op::COPY, [V::Local(2)], [V::Const(component)]),
            Inst {
                storage: storage::CONSTANT_BUFFER,
                ..Inst::new(
                    op::LOAD,
                    [V::Local(3)],
                    [V::Const(binding), V::Const(0), V::Local(1), V::Local(2)],
                )
            },
            sample(3, BINDLESS, vec![V::Local(3), V::Const(i), V::Const(-i)]),
        ];
        bind(&mut ctx)?;
        let ops = &ctx.functions[0].ops;
        let mut index = ops
            .iter()
            .filter(|inst| inst.op != op::LOAD && inst.tex.is_none())
            .cloned()
            .collect::<Vec<_>>();
        let sample = ops.last().unwrap();
        index.push(Inst::new(op::COPY, [V::Local(0)], [sample.src[0]]));
        let canonical = if address < split {
            0x20 + address - base
        } else {
            0x168 + address - split
        };
        assert_eq!(evaluate(&index, &[], 0), ((canonical / 8) as u32).min(300));
        let t = &ctx.resources.textures[0];
        assert_eq!((t.slot, t.handle, t.array), (2, 0, 301));
        assert_eq!(sample.src[1..], [V::Const(i), V::Const(-i)]);
    }
    Ok(())
}

#[test]
fn gather_offset_lanes_follow_sparse_masks_with_nan_coordinates() -> Result<()> {
    for seed in 1..=512 {
        let mask = 1 + seed % 15;
        let mut expected = (0..4).filter(|c| mask & (1 << c) != 0).collect::<Vec<_>>();
        let coord = [
            if seed % 19 == 0 {
                f32::NAN
            } else {
                seed as f32 / 1024.0
            },
            0.25,
        ];
        let sizes = [31 + seed, 23 + 2 * seed];
        let deltas = |i: i32| (seed * 3 + 11 * i) % 64 - 32;
        let mut src = coord.map(|x| V::Const(x.to_bits() as i32)).to_vec();
        src.extend((0..8).map(V::Arg));
        src.push(V::Const(seed % 4));
        let mut inst = sample(3, 2 | 128, src);
        inst.index = mask;
        inst.dst = (0..expected.len()).map(|i| V::Local(i as i32)).collect();
        let mut ctx = program(vec![inst]);
        lower(&mut ctx)?;
        let mut locals = [0u32; 200];
        for op in &ctx.functions[0].ops {
            let bits = |i: usize| match op.src[i] {
                V::Const(n) => n as u32,
                V::Local(n) => locals[n as usize],
                V::Arg(n) => deltas(n) as u32,
                _ => panic!("unexpected coordinate source"),
            };
            let float = |i| f32::from_bits(bits(i));
            let result = match op.base() {
                op::IS_NAN => u32::from(float(0).is_nan()),
                op::CONDITIONAL_SELECT => {
                    if bits(0) != 0 {
                        bits(1)
                    } else {
                        bits(2)
                    }
                }
                op::TEXTURE_QUERY_SIZE => sizes[op.index as usize] as u32,
                op::CONVERT_S32_TO_FP32 => (bits(0) as i32 as f32).to_bits(),
                op::DIVIDE => (float(0) / float(1)).to_bits(),
                op::ADD => (float(0) + float(1)).to_bits(),
                op::TEXTURE_SAMPLE => {
                    let component = expected.pop().unwrap();
                    assert_eq!(op.dst, [V::Local(expected.len() as i32)]);
                    assert_eq!(op.index, 8);
                    assert_eq!(op.tex.unwrap().flags, 2);
                    assert_eq!(bits(2), (seed % 4) as u32);
                    for axis in 0..2 {
                        let c = if coord[axis].is_nan() {
                            0.0
                        } else {
                            coord[axis]
                        };
                        let offset = deltas(2 * component + axis as i32);
                        assert_eq!(float(axis), c + offset as f32 / sizes[axis] as f32);
                    }
                    continue;
                }
                _ => panic!("unexpected coordinate expression"),
            };
            let V::Local(dst) = op.dst[0] else {
                panic!("bad destination");
            };
            locals[dst as usize] = result;
        }
        assert!(expected.is_empty());
    }
    Ok(())
}
