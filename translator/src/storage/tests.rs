// SPDX-License-Identifier: MIT
//! Synthetic register IR. No guest code or runtime resources are required.

use super::*;
use V::{Arg, Cbuf, Const};

fn run(ctx: &mut Context) {
    ctx.write(op::RETURN, [], []);
    ctx.functions.push(Function {
        name: "main".into(),
        ops: std::mem::take(&mut ctx.ops),
        ..Default::default()
    });
    lower(ctx).unwrap();
    assert!(ctx.functions[0].ops.iter().all(|op| !is_global(op)));
    for f in &ctx.functions {
        let labels: HashSet<_> = f
            .ops
            .iter()
            .filter(|i| i.op == op::MARK_LABEL)
            .map(|i| i.dst[0])
            .collect();
        for inst in &f.ops {
            match inst.op {
                op::CALL => {
                    let id = inst.src[0].constant().unwrap();
                    let callee = ctx.functions.iter().find(|f| f.id == id).unwrap();
                    assert_eq!(inst.src.len(), 1 + callee.args as usize, "{}", callee.name);
                    assert_eq!(
                        inst.dst.len(),
                        usize::from(callee.returns),
                        "{}",
                        callee.name
                    );
                }
                op::RETURN => assert_eq!(inst.src.len(), usize::from(f.returns), "{}", f.name),
                op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE => {
                    assert!(labels.contains(&inst.dst[0]));
                }
                _ => {}
            }
            if f.id != 0 {
                assert!(!inst.src.contains(&V::Undef));
                for &v in &inst.src {
                    if let Arg(n) = v {
                        assert!((0..f.args).contains(&n));
                    }
                }
            }
        }
    }
}

fn descriptor(ctx: &Context, slot: usize) -> (i32, i32) {
    ctx.resources
        .storage_descriptor(ctx.resources.storage_buffers[slot].binding)
        .unwrap()
}

#[test]
fn aligned_typed_accesses_reuse_bindings_and_observe_coherence() {
    for seed in 0..256 {
        let mut ctx = Context::default();
        let bank = [0, 24, 1, 3, 7][seed % 5];
        let word = 2 * seed as i32;
        let kind = GLOBAL + (seed / 5 % 5) as i32;
        let base = ctx.add(op::ADD, [Arg(0), Cbuf(bank, word)]);
        let address = ctx.add(op::ADD, [Const(seed as i32 * 7), base]);
        let hi = Cbuf(bank, word + 1);
        let value = ctx.load(kind, [address, hi]);
        ctx.store(kind, [address, hi, value]);
        ctx.ops.last_mut().unwrap().coherent = true;
        ctx.store(kind, [address, hi, Const(0)]);
        run(&mut ctx);
        assert_eq!(descriptor(&ctx, 0), (bank, word));
        assert_eq!(ctx.resources.storage_buffers.len(), 1);
        let buffer = &ctx.resources.storage_buffers[0];
        assert!(buffer.coherent);
        assert_eq!(buffer.sparse, bank == 0);
        assert_eq!(buffer.bounded, 0);
        if kind == GLOBAL {
            assert_eq!(ctx.functions.len(), 1);
            assert_eq!(
                ctx.functions[0]
                    .ops
                    .iter()
                    .filter(|i| i.storage == kind::STORAGE_BUFFER)
                    .count(),
                3
            );
        } else {
            assert_eq!(ctx.functions.len(), 3);
            assert!(
                ctx.functions[2]
                    .ops
                    .iter()
                    .any(|i| i.op == op::ATOMIC_COMPARE_AND_SWAP)
            );
        }
    }
}

#[test]
fn raw_load_store_vectors_obey_the_private_memory_abi() {
    for seed in 0..256 {
        let mut ctx = Context::default();
        let lanes = 1 + seed % 4;
        let load = seed & 4 == 0;
        let narrow = seed & 8 != 0 && lanes == 1;
        let kind = if narrow { 12 + seed / 16 % 4 } else { GLOBAL };
        let base = Const(4096 + seed * 16);
        for lane in 0..lanes {
            let address = ctx.add(op::ADD, [base, Const(lane * 4)]);
            if load {
                ctx.load(kind, [address, Const(0)]);
            } else {
                ctx.store(kind, [address, Const(0), Const(lane + 32)]);
            }
            let op = ctx.ops.last_mut().unwrap();
            op.count = if lanes > 1 { lanes } else { 0 };
            op.group = seed;
            op.lane = lane;
        }
        run(&mut ctx);
        assert_eq!(ctx.notes.len(), 1);
        assert!(ctx.resources.physical_pointers);
        assert_eq!(descriptor(&ctx, 0), (255, 0));
        assert_eq!(ctx.resources.storage_buffers[0].bounded, -1);
        assert_eq!(ctx.functions.len(), 3);
        assert_eq!(ctx.functions[1].name, "dmsh_raw_find");
        let main = &ctx.functions[0].ops;
        assert_eq!(
            main.iter()
                .filter(|i| i.storage == kind::STORAGE_BUFFER)
                .count(),
            10
        );
        let call = main.iter().find(|i| i.op == op::CALL).unwrap();
        if load {
            assert_eq!(
                main.iter()
                    .filter(|i| i.storage == kind::LOCAL_MEMORY)
                    .count(),
                lanes as usize - 1
            );
            assert_eq!(ctx.resources.storage_buffers.len(), 1);
            if lanes > 1 {
                assert!(
                    ctx.functions[2]
                        .ops
                        .iter()
                        .any(|i| i.storage == kind::GLOBAL_MEMORY_VECTOR)
                );
            }
        } else {
            assert_eq!(descriptor(&ctx, 1), (255, 1));
            assert!(ctx.functions[2].ops.iter().any(|i| i.op == op::ATOMIC_OR));
            for lane in 0..lanes {
                assert_eq!(call.src[3 + lane as usize], Const(lane + 32));
            }
        }
    }
}

#[test]
fn atomics_preserve_arity_for_direct_and_raw_targets() {
    for seed in 0..256 {
        let mut ctx = Context::default();
        let opcode = op::ATOMIC_ADD + seed % 10;
        let bank = if seed % 2 == 0 { 24 } else { 0 };
        let word = seed * 2;
        let raw = seed % 4 < 2;
        let mut src = vec![
            if raw { Arg(0) } else { Cbuf(bank, word) },
            Arg(1),
            Const(seed),
        ];
        if opcode == op::ATOMIC_COMPARE_AND_SWAP {
            src.push(Const(seed + 1));
        }
        let mut dst = Vec::new();
        if seed % 8 < 4 {
            dst.push(ctx.local());
        }
        ctx.push(Inst {
            storage: GLOBAL,
            ..Inst::new(opcode, dst, src)
        });
        run(&mut ctx);
        if raw {
            assert_eq!(descriptor(&ctx, 1), (255, 1));
            assert!(
                ctx.functions[2]
                    .ops
                    .iter()
                    .any(|i| i.storage == GLOBAL && i.op == opcode)
            );
        } else {
            assert_eq!(descriptor(&ctx, 0), (bank, word));
            let inst = ctx.functions[0]
                .ops
                .iter()
                .find(|i| i.storage == kind::STORAGE_BUFFER)
                .unwrap();
            assert_eq!(inst.op, opcode);
            assert_eq!(inst.src[3], Const(seed));
            if opcode == op::ATOMIC_COMPARE_AND_SWAP {
                assert_eq!(inst.src[4], Const(seed + 1));
            }
        }
    }
}

#[test]
fn pointer_site_comes_from_the_previous_lowered_loads() {
    for seed in 0..256 {
        let mut ctx = Context::default();
        let word = seed * 2;
        let offset = seed * 8;
        let hi = Cbuf(0, word + 1);
        let left = ctx.add(op::ADD, [Cbuf(0, word), Const(offset)]);
        let right = ctx.add(op::ADD, [Cbuf(0, word), Const(offset + 4)]);
        let lo = ctx.load(GLOBAL, [left, hi]);
        let hi = ctx.load(GLOBAL, [right, hi]);
        ctx.load(GLOBAL, [lo, hi]);
        ctx.load(GLOBAL, [lo, hi]);
        run(&mut ctx);
        assert_eq!(ctx.resources.pointer_sites, [(0, word, offset)]);
        let load = "translator: Global memory operation \"Load\" traced to no storage buffer: it goes through the memory pool table.";
        assert_eq!(
            ctx.notes,
            [
                load,
                &format!("translator: gptr site 0: c0[{word}] +{offset}"),
                load
            ]
        );
    }
}

#[test]
fn bindless_handles_need_both_words_and_the_high_mask() {
    for seed in 0..256 {
        let mut ctx = Context {
            ampere: true,
            ..Default::default()
        };
        let slot = 2 + seed % 16;
        let word = 2 * seed;
        let lo = ctx.add(op::SHIFT_LEFT, [Cbuf(slot, word), Const(4)]);
        let upper = ctx.add(op::SHIFT_LEFT, [Cbuf(slot, word + 1), Const(4)]);
        let carry = ctx.add(op::SHIFT_RIGHT_U32, [Cbuf(slot, word), Const(28)]);
        let hi = ctx.add(op::BITWISE_OR, [upper, carry]);
        let mask = if seed % 2 == 0 { 0x1ffff } else { 0x3ffff };
        let hi = ctx.add(op::BITWISE_AND, [Const(mask), hi]);
        let hi = ctx.add(op::ADD, [hi, Arg(1)]);
        let lo = ctx.add(op::ADD, [lo, Const(4 * seed)]);
        ctx.load(GLOBAL, [lo, hi]);
        run(&mut ctx);
        assert_eq!(
            descriptor(&ctx, 0),
            if seed % 2 == 0 {
                (slot, word)
            } else {
                (255, 0)
            }
        );
    }
}

#[test]
fn shared_and_local_pointer_spills() {
    for seed in 0..256 {
        let mut ctx = Context::default();
        let bank = seed % 17;
        let index = seed * 2;
        let memory = if seed % 2 == 0 {
            kind::LOCAL_MEMORY
        } else {
            kind::SHARED_MEMORY
        };
        let key = |ctx: &mut Context| {
            if memory == kind::LOCAL_MEMORY {
                return Const(seed);
            }
            let base = V::Local(10000 + seed);
            let add = ctx.add(op::ADD, [Const(4 * seed), base]);
            ctx.add(op::SHIFT_RIGHT_U32, [add, Const(2)])
        };
        let store_key = key(&mut ctx);
        ctx.store(memory, [Const(0), store_key, Cbuf(bank, index)]);
        let load_key = key(&mut ctx);
        let lo = ctx.load(memory, [Const(0), load_key]);
        let address = ctx.add(op::ADD, [lo, Const(seed)]);
        ctx.load(GLOBAL, [address, Arg(1)]);
        run(&mut ctx);
        assert_eq!(descriptor(&ctx, 0), (bank, index));
    }
}

#[test]
fn mixed_phi_keeps_negative_raw_fallback_function_ids() {
    for seed in 0..256 {
        let mut ctx = Context::default();
        let labels = std::array::from_fn::<_, 4, _>(|_| ctx.label());
        let [entry, left, right, merge] = labels;
        ctx.write(op::MARK_LABEL, [entry], []);
        ctx.write(op::BRANCH_IF_TRUE, [right], [Arg(0)]);
        ctx.write(op::MARK_LABEL, [left], []);
        ctx.write(op::BRANCH, [merge], []);
        ctx.write(op::MARK_LABEL, [right], []);
        ctx.write(op::MARK_LABEL, [merge], []);
        let mixed = seed % 2 == 0;
        let a = Cbuf(0, 2 * seed);
        let b = if mixed {
            Arg(1)
        } else {
            Cbuf(24, 2 * seed + 4)
        };
        let joined = ctx.local();
        ctx.push(Inst {
            phi: vec![left, right],
            ..Inst::new(PHI, [joined], [a, b])
        });
        ctx.load(GLOBAL + seed % 5, [joined, Arg(2)]);
        run(&mut ctx);
        let helper = ctx.functions.last().unwrap();
        assert_eq!(helper.name.ends_with("_raw"), mixed);
        assert_eq!(ctx.resources.physical_pointers, mixed);
        if mixed {
            assert_eq!(descriptor(&ctx, 0), (255, 0));
            assert_eq!(descriptor(&ctx, 1), (0, 2 * seed));
            assert!(
                helper
                    .ops
                    .iter()
                    .any(|i| i.op == op::CALL && i.src[0] == Const(ctx.functions[2].id))
            );
        } else {
            assert_eq!(descriptor(&ctx, 0), (0, 2 * seed));
            assert_eq!(descriptor(&ctx, 1), (24, 2 * seed + 4));
        }
    }
}

#[test]
fn raw_windows_keep_guarded_and_mesh_paths_distinct() {
    for seed in 0..256 {
        let mut ctx = Context::default();
        let mesh = seed % 5 == 0;
        let members = if seed % 16 == 0 { 65 } else { 2 + seed % 7 };
        if mesh {
            ctx.job = serde_json::json!({"stage_memory":[32,64]});
        }
        let base = ctx.load(kind::SHARED_MEMORY, [Const(0), Const(seed)]);
        for i in 0..members {
            let lo = ctx.add(op::ADD, [base, Const(i * 8)]);
            let carry = ctx.add(op::COMPARE_LESS_U32, [lo, base]);
            let hi = ctx.add(op::CONDITIONAL_SELECT, [carry, Const(1), Const(0)]);
            ctx.load(GLOBAL + seed % 5, [lo, hi]);
        }
        run(&mut ctx);
        assert_eq!(ctx.notes.len(), members as usize);
        assert_eq!(
            ctx.functions.iter().any(|f| f.name == "dmsh_raw_base"),
            !mesh
        );
        if !mesh {
            let leaf = ctx
                .functions
                .iter()
                .find(|f| f.name.starts_with("LoadRawOff"))
                .unwrap();
            assert_eq!(leaf.name.ends_with("_g"), members > 64);
            assert_eq!(
                ctx.functions[0]
                    .ops
                    .iter()
                    .filter(|i| i.op == op::CALL)
                    .count(),
                members as usize + 1
            );
        }
    }
}
