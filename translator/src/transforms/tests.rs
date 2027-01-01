// SPDX-License-Identifier: MIT
//! Exercise the native graph adapters, rather than just planner words.

use super::*;
use crate::ir::{Function, V::*};
use serde_json::json;

fn memory(op: i32, store: i32, dest: impl Into<Vec<V>>, src: impl Into<Vec<V>>) -> Inst {
    Inst {
        storage: store,
        ..Inst::new(op, dest, src)
    }
}

fn kernel(features: i32, code: Vec<Inst>) -> Context {
    Context {
        features,
        next_local: 100,
        next_label: 100,
        functions: vec![Function {
            name: "main".into(),
            ops: code,
            ..Function::default()
        }],
        ..Context::default()
    }
}

#[test]
fn draw_slots_and_reduced_precision_are_exact() {
    for i in 0..512 {
        let bank = i & 1;
        let slot = 0x18c + i / 2 % 10;
        let mut ctx = kernel(0, vec![Inst::new(op::COPY, [Local(1)], [Cbuf(bank, slot)])]);
        ctx.defs.stage = VERTEX;
        early(&mut ctx).unwrap();
        assert_eq!(
            ctx.features & DRAW_PARAMETERS != 0,
            bank == 0 && (0x190..=0x192).contains(&slot)
        );
        assert_eq!(ctx.functions[0].ops[0].src, [Cbuf(bank, slot)]);

        let constant = i & 2 == 0;
        let reciprocal = i & 4 == 0;
        let reduced = i & 8 == 0;
        let float = i & 16 == 0;
        let bias = if constant { Const(i) } else { Local(4) };
        let first = Const(1f32.to_bits() as i32 + i32::from(!reciprocal));
        let mut ctx = kernel(
            0,
            vec![
                Inst::new(
                    op::ADD | if float { op::FP32 } else { 0 },
                    [Local(1)],
                    [Local(2), bias],
                ),
                Inst::new(op::DIVIDE | op::FP32, [Local(3)], [first, Local(1)]),
            ],
        );
        ctx.defs.stage = FRAGMENT;
        ctx.job = json!({"reduced":reduced});
        early(&mut ctx).unwrap();
        assert_eq!(
            ctx.functions[0].ops[0].force_precise,
            constant && reciprocal && reduced && float
        );
    }
}

#[test]
fn small_shared_stores_and_fence_before_the_first_read() {
    for i in 0..512 {
        let size = if i % 2 == 0 { 8 } else { 16 };
        let storage = if size == 8 {
            storage::SHARED_MEMORY8
        } else {
            storage::SHARED_MEMORY16
        };
        let id = i / 2;
        let offset = 2 * i;
        let mut code = vec![memory(
            op::STORE,
            storage,
            [],
            [Const(id), Const(offset), Arg(0)],
        )];
        let barrier = [
            None,
            Some(op::SUBGROUP_BARRIER),
            None,
            Some(op::BARRIER),
            Some(op::MEMORY_BARRIER),
            None,
            Some(op::GROUP_MEMORY_BARRIER),
            None,
        ][i as usize % 8];
        if let Some(b) = barrier {
            code.push(Inst::new(b, [], []));
        }
        for j in 0..2 {
            code.push(memory(
                op::LOAD,
                storage::SHARED_MEMORY,
                [Local(j + 1)],
                [Const(id), Arg(1)],
            ));
        }
        let mut ctx = kernel(SHARED_MEMORY, code);
        late(&mut ctx).unwrap();
        fence(&mut ctx, 1).unwrap();
        let main = &ctx.functions[0].ops;
        let shared = &ctx.functions[1];
        assert_eq!(shared.name, format!("dmsh_shared_store{size}_{id}"));
        assert_eq!(
            main[0],
            Inst::new(op::CALL, [], [Const(shared.id), Const(offset), Arg(0)])
        );
        assert_eq!((shared.args, shared.outputs, shared.returns), (2, 0, false));
        let cas = shared
            .ops
            .iter()
            .find(|x| x.op == op::ATOMIC_COMPARE_AND_SWAP)
            .unwrap();
        assert_eq!(cas.src[0], Const(id));
        let merge = shared
            .ops
            .iter()
            .find(|x| x.op == op::BITFIELD_INSERT)
            .unwrap();
        assert_eq!(merge.src.last(), Some(&Const(size)));
        assert_eq!(main.len(), 4);
        if let Some(b) = barrier {
            assert_eq!(main[1].op, b);
            assert_eq!(ctx.functions.len(), 2);
        } else {
            let fence = &ctx.functions[2];
            assert_eq!(fence.name, "dmsh_tg_fence");
            assert_eq!(main[1], Inst::new(op::CALL, [], [Const(fence.id)]));
            assert_eq!(fence.ops[0].op, op::GROUP_MEMORY_BARRIER);
        }
    }
}

#[test]
fn pending_store_survives_loop_edges_and_indirect_effects() {
    for i in 0..256 {
        let callee = 777 + i;
        let mut code = vec![
            Inst::new(op::MARK_LABEL, [Label(1)], []),
            Inst::new(op::CALL, [], [Const(callee)]),
            memory(
                op::STORE,
                storage::SHARED_MEMORY,
                [],
                [Const(0), Const(i), Arg(1)],
            ),
        ];
        if i & 1 != 0 {
            code.push(Inst::new(op::SUBGROUP_BARRIER, [], []));
        }
        code.push(Inst::new(op::BRANCH_IF_TRUE, [Label(1)], [Arg(0)]));
        let mut ctx = kernel(SHARED_MEMORY, code);
        ctx.functions.push(Function {
            name: format!("fun{callee}"),
            id: callee,
            ops: vec![memory(
                op::LOAD,
                storage::SHARED_MEMORY,
                [Local(1)],
                [Const(0), Const(i)],
            )],
            ..Function::default()
        });
        fence(&mut ctx, 2).unwrap();
        let main = &ctx.functions[0].ops;
        if i & 1 == 0 {
            assert_eq!(ctx.functions.len(), 3);
            assert_eq!(main[1].src, [Const(ctx.functions[2].id)]);
            assert_eq!(main[2].src, [Const(callee)]);
        } else {
            assert_eq!(ctx.functions.len(), 2);
            assert_eq!(main[1].src, [Const(callee)]);
        }
    }
}

#[test]
fn shuffle_lowering_preserves_predicates_and_mesh_stage_restrictions() {
    for i in 0..1024 {
        let opcode = op::SHUFFLE + i % 4;
        let index = (i >> 2) % 8;
        let mask = if i & 32 == 0 {
            0x1c03 | ((i >> 6) & 7) << 2
        } else {
            31
        };
        let active = i & 64 == 0;
        let reads_valid = i & 128 == 0;
        let op = Inst::new(
            opcode,
            [Local(1), Local(2)],
            [Arg(0), Const(index), Const(mask)],
        );
        let mut code = vec![op.clone()];
        if reads_valid {
            code.push(Inst::new(op::COPY, [Local(3)], [Local(2)]));
        }
        let mut ctx = kernel(SHUFFLE, code);
        ctx.defs.stage = [COMPUTE, FRAGMENT, VERTEX, COMPUTE][i as usize >> 8];
        if !active {
            ctx.job = json!({"stage_memory":[0,4,8]});
        }
        late(&mut ctx).unwrap();
        let main = &ctx.functions[0].ops;
        let quad = active
            && ctx.defs.stage != VERTEX
            && mask != 31
            && ((opcode == op::SHUFFLE && index <= 3)
                || (opcode == op::SHUFFLE_XOR && (1..=3).contains(&index)));
        if quad {
            assert_eq!(ctx.functions.len(), 1);
            let (opcode, value) = if opcode == op::SHUFFLE {
                (op::QUAD_BROADCAST, index)
            } else {
                (op::QUAD_SWAP, index - 1)
            };
            assert_eq!(
                main[0],
                Inst::new(opcode, [Local(1)], [Arg(0), Const(value)])
            );
            if reads_valid {
                assert_eq!(main[1], Inst::new(op::COPY, [Local(2)], [Const(-1)]));
            } else {
                assert_eq!(main.len(), 1);
            }
        } else {
            let helper = &ctx.functions[1];
            assert_eq!((helper.args, helper.returns, helper.outputs), (3, true, 1));
            assert_eq!(
                helper.name,
                ["Shuffle", "ShuffleDown", "ShuffleUp", "ShuffleXor"][i as usize % 4]
            );
            assert_eq!(main[0].op, op::CALL);
            assert_eq!(main[0].src[0], Const(helper.id));
            assert_eq!(main[0].src[1..], op.src);
            assert_eq!(main[0].dst, op.dst);
            assert!(helper.ops.iter().any(|x| x.dst == [Arg(3)]));
            assert!(
                helper
                    .ops
                    .iter()
                    .any(|x| x.op == op::SHUFFLE && x.src.len() == 2)
            );
        }
    }
}

fn mma(d: i32, a: [V; 4], b: [V; 2], c: [V; 2]) -> Inst {
    let mut src = vec![Const(7), Local(1), Const(0)];
    src.extend(a);
    src.extend(b);
    src.extend(c);
    Inst::new(op::MATRIX_MULTIPLY_ADD, [Local(d), Local(d + 1)], src)
}

#[test]
fn hmma_recognizes_strided_and_gathered_loads_and_defers_lane_expansion() {
    for i in 0..256 {
        let stride = (1 + i / 4) * 16;
        let mode = i % 2;
        let gather = i & 2 != 0;
        let mut code = vec![
            memory(
                op::LOAD,
                storage::INPUT,
                [Local(1)],
                [Const(io::SUBGROUP_LANE_ID)],
            ),
            Inst::new(
                op::MULTIPLY,
                [Local(2)],
                [Local(1), Const(if gather { stride - 1 } else { stride })],
            ),
        ];
        let order = [0, 1, 2, 3].map(|k| (k + i) % 4);
        for m in order {
            code.push(Inst::new(
                op::MATRIX_LOAD,
                [Local(3 + m)],
                [Const(0), Const(mode), Local(2), Const(m)],
            ));
        }
        for k in 0..2 {
            code.push(Inst::new(op::MATRIX_MOVE, [Local(7 + k)], [Arg(k)]));
        }
        let a = order.map(|m| Local(3 + m));
        let b = [Local(7), Local(8)];
        code.push(mma(9, a, b, [Const(0); 2]));
        code.push(mma(11, a, b, [Local(9), Local(10)]));
        let mut ctx = kernel(SHARED_MEMORY, code);
        ctx.defs.local = [32, 1, 1];
        early(&mut ctx).unwrap();
        let ops = &ctx.functions[0].ops;
        let expected = 1 << 28 | mode << 5 | if gather { 64 } else { 16 };
        assert_eq!(ops[8].src[11], Const(expected | 8 | 4));
        assert_eq!(ops[9].src[11], Const(expected | 1 | 2));
        assert_eq!(ops[8].src[12], Local(2));
        assert_eq!(
            ops[8].src[13..17],
            order.map(|m| Const(if gather { m } else { m * 8 * stride }))
        );
        assert_eq!(
            ops[8].src[17],
            Const(if gather { stride - 1 } else { stride })
        );
        assert_eq!(ops[8].src[18..], [Arg(0), Arg(1)]);

        late(&mut ctx).unwrap();
        let ops = &ctx.functions[0].ops;
        assert!(!ops.iter().any(|i| matches!(
            i.op,
            op::MATRIX_LOAD | op::MATRIX_MOVE | op::MATRIX_MULTIPLY_ADD
        )));
        assert_eq!(
            ops.iter()
                .filter(|i| i.storage == storage::SHARED_MEMORY)
                .count(),
            4 * (mode + 1) as usize
        );
        let helper = &ctx.functions[1];
        assert_eq!(helper.name, "dmsh_hmma16816_f16");
        assert_eq!((helper.args, helper.returns, helper.outputs), (19, true, 1));
        assert_eq!(
            helper
                .ops
                .iter()
                .filter(|i| i.base() == op::FUSED_MULTIPLY_ADD)
                .count(),
            64
        );
        assert_eq!(
            helper
                .ops
                .iter()
                .filter(|i| i.op == op::SUBGROUP_BARRIER)
                .count(),
            2
        );
        assert!(helper.ops.iter().any(|i| i.dst == [Arg(19)]));
        let calls: Vec<_> = ops.iter().filter(|i| i.op == op::CALL).collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].src.len(), 20);
        assert_eq!(calls[0].src[0], Const(helper.id));
        assert_eq!(calls[0].dst, [Local(9), Local(10)]);
    }
}

#[test]
fn helper_labels_and_argument_slots_are_per_function() {
    for i in 0..256 {
        let mut ctx = Context::default();
        ctx.defs.stage = i % 6;
        for kind in 1..=14 {
            let id = if (9..=12).contains(&kind) { 32 } else { i };
            let helper_id = helper(&mut ctx, kind, id).unwrap();
            assert_eq!(helper(&mut ctx, kind, id).unwrap(), helper_id);
            let f = ctx.functions.last().unwrap();
            assert_eq!(f.id, helper_id);
            let marked: HashSet<_> = f
                .ops
                .iter()
                .filter(|x| x.op == op::MARK_LABEL)
                .map(|x| x.dst[0])
                .collect();
            for inst in &f.ops {
                if matches!(inst.op, op::BRANCH_IF_FALSE | op::BRANCH_IF_TRUE) {
                    assert!(marked.contains(&inst.dst[0]));
                }
                for operand in inst.src.iter().chain(&inst.dst) {
                    if let Arg(index) = *operand {
                        assert!((0..f.args + f.outputs).contains(&index));
                    }
                    assert_ne!(*operand, Undef);
                }
            }
        }
        assert_eq!(ctx.functions.len(), 14);
    }
}
