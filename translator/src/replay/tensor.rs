// SPDX-License-Identifier: MIT
//! Ampere tensor, warp reduction and tree traversal instruction replay.
//! Adapted from Ryujinx InstEmitAmpereTensor.cs and InstEmitAmpereTtu.cs.
//! Copyright (c) Ryujinx Team and Contributors and copyright (c) 2026 seedds.

use super::*;
use crate::amp_tensor_more::lane_program;
use V::Const;

const COMPUTE: i32 = 0;

pub(super) fn emit(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    match op.emitter {
        "EmitAmpereTtu" => traverse(ctx, op, plan),
        "ALdsm" => load_matrix(ctx, op, plan),
        "AMovm" => move_matrix(ctx, op, plan),
        "AHmma" | "EmitTensor" => {
            let Some((&kind, steps)) = plan.split_first() else {
                return Err(afail(op, "missing tensor plan"));
            };
            if kind < 0 {
                return Err(afail(op, tensor_error(op, kind)));
            }
            if kind == 1 && ctx.defs.stage == COMPUTE {
                multiply_matrix(ctx, op);
                Ok(())
            } else {
                arithmetic(ctx, steps)
            }
        }
        _ => Err(afail(op, "invalid tensor instruction")),
    }
}

fn tensor_error(op: &Op, kind: i32) -> String {
    let hi = op.hi;
    match kind {
        -1 => format!("REDUX operation {}", (hi >> 14) & 7),
        -2 => format!(
            "HMMA size {} source type {}",
            ((hi >> 11) & 1) | ((hi >> 13) & 2),
            (hi >> 18) & 3,
        ),
        -3 => format!(
            "IMMA size {} 4-bit sources {}",
            ((hi >> 11) & 1) | ((hi >> 20) & 6),
            (hi >> 19) & 3,
        ),
        _ => format!(
            "IMMA with fields 40..63 = 0x{:x}, 72..74 = {}, 77 = {}, 79..81 = {}, 87..91 = 0x{:x}",
            op.lo >> 40,
            (hi >> 8) & 7,
            (hi >> 13) & 1,
            (hi >> 15) & 7,
            (hi >> 23) & 31,
        ),
    }
}

// The planner uses compact source IDs for registers, small constants, mask
// bits and previous results. Register 255 and any later word of its tuple
// both read as zero.
fn source(values: &[V], id: u16) -> Result<V> {
    Ok(match id {
        0..=255 => gpr(i32::from(id)),
        256..=511 => Const(i32::from(id) - 256),
        512..=543 => Const(1 << (id - 512)),
        544 => Const(-1),
        545 => Const(i32::MAX),
        546 => Const(0xffff),
        547 => Const(!3),
        1024.. => *values
            .get(usize::from(id - 1024))
            .ok_or_else(|| anyhow!("invalid tensor result {id}"))?,
        _ => bail!("invalid tensor source {id}"),
    })
}

fn arithmetic(ctx: &mut Ctx, steps: &[i32]) -> Result<()> {
    let (records, tail) = steps.as_chunks::<2>();
    ensure!(tail.is_empty(), "truncated tensor plan");
    let mut values = Vec::with_capacity(records.len());
    ctx.ops.reserve(records.len());
    for &[a, b] in records {
        let code = a & 0xffff;
        let x = (a as u32 >> 16) as u16;
        let value = match code {
            0 => lane(ctx),
            0x500 => source(&values, x)?,
            0x200..=0x4ff => {
                let index = code & 255;
                let dst = match code >> 8 {
                    2 => gpr(index),
                    3 => reg(index, 3),
                    _ => pred(index),
                };
                ctx.copy(dst, source(&values, x)?);
                V::Undef
            }
            _ => {
                let x = source(&values, x)?;
                let y = b as u16;
                let z = (b as u32 >> 16) as u16;
                let args = match (y, z) {
                    (u16::MAX, u16::MAX) => vec![x],
                    (_, u16::MAX) => vec![x, source(&values, y)?],
                    _ => vec![x, source(&values, y)?, source(&values, z)?],
                };
                let mut opcode = code & 255;
                if opcode == op::FUSED_MULTIPLY_ADD {
                    opcode |= op::FP32;
                }
                let result = ctx.local();
                let mut inst = Inst::new(opcode, [result], args);
                inst.index = code >> 8;
                ctx.push(inst);
                result
            }
        };
        values.push(value);
    }
    Ok(())
}

fn lane(ctx: &mut Ctx) -> V {
    ctx.load(storage::INPUT, [Const(io::SUBGROUP_LANE_ID)])
}

// Leave packed HMMA.16816 visible to the tensor transform. It can keep
// accumulator chains in SIMD-group matrices and gather A directly from
// LDSM. Other shapes and stages use the arithmetic plan above.
fn multiply_matrix(ctx: &mut Ctx, op: &Op) {
    let [x, y, z] = ctx.defs.local;
    let threads = x.wrapping_mul(y).wrapping_mul(z);
    let subgroups = (threads.wrapping_add(31) / 32).max(1);
    let memory = ctx.resources.memory(2, subgroups);
    let block = matrix_lane(ctx, 3, V::Undef, V::Undef, V::Undef, 0, 0);
    let lane_id = lane(ctx);

    let rd = i32::from((op.lo >> 16) as u8);
    let ra = i32::from((op.lo >> 24) as u8);
    let rb = i32::from((op.lo >> 32) as u8);
    let rc = i32::from(op.hi as u8);
    let read = |r: i32| gpr(r.min(255));
    let dst = [ctx.local(), ctx.local()];
    ctx.write(
        op::MATRIX_MULTIPLY_ADD,
        dst,
        [
            Const(memory),
            lane_id,
            block,
            read(ra),
            read(ra + 1),
            read(ra + 2),
            read(ra + 3),
            read(rb),
            read(rb + 1),
            read(rc),
            read(rc + 1),
        ],
    );
    for (i, value) in dst.into_iter().enumerate() {
        let r = rd + i as i32;
        if r < 255 {
            ctx.copy(gpr(r), value);
        }
    }
}

// Lane programs are shared by graphics-stage replay and the deferred
// compute transform. Their operands use slots 1..3 for inputs, 4..31
// for intermediates and 128..255 for literals or dispatch dimensions.
pub(crate) fn matrix_lane(
    ctx: &mut Ctx,
    program: i32,
    g: V,
    t: V,
    src: V,
    id: i32,
    matrix: i32,
) -> V {
    let mut slots = [V::Undef; 32];
    slots[1..4].copy_from_slice(&[g, t, src]);
    let [x, y, _] = ctx.defs.local;
    let steps = lane_program(program as usize);
    for (i, word) in steps.iter().enumerate() {
        let get = |slot: u8| match slot {
            255 => Const(matrix * 8),
            254 => Const(x),
            253 => Const(x.wrapping_mul(y)),
            128.. => Const(i32::from(slot) - 128),
            _ => slots[usize::from(slot)],
        };
        let [opcode, a, b, c] = word.to_le_bytes();
        slots[i + 4] = match i32::from(opcode) {
            op::LOAD => ctx.load(storage::SHARED_MEMORY, [Const(id), get(a)]),
            240 => ctx.load(storage::INPUT, [Const(io::THREAD_ID), get(a)]),
            opcode if c == 0 => ctx.add(opcode, [get(a), get(b)]),
            opcode => ctx.add(opcode, [get(a), get(b), get(c)]),
        };
    }
    slots[steps.len() + 3]
}

fn load_matrix(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    if let &[n, mode] = plan {
        return Err(afail(op, format!("LDSM mode {mode} count {}", -n)));
    }
    let &[count, mode, rd, ra, ur, offset] = plan else {
        return Err(afail(op, "invalid LDSM plan"));
    };
    let base = mem::scaled_address(ctx, ra, 0, ur);
    let addr = ctx.add(op::ADD, [base, Const(offset)]);
    let id = ctx.resources.memory(1, ctx.defs.shared);
    let compute = ctx.defs.stage == COMPUTE;
    let (g, t) = if compute {
        (V::Undef, V::Undef)
    } else {
        let lane_id = lane(ctx);
        (
            ctx.add(op::SHIFT_RIGHT_U32, [lane_id, Const(2)]),
            ctx.add(op::BITWISE_AND, [lane_id, Const(3)]),
        )
    };

    // Both barriers are necessary even when all loads defer to TensorPass.
    ctx.write(op::SUBGROUP_BARRIER, [], []);
    for matrix in 0..count {
        let value = if compute {
            ctx.add(
                op::MATRIX_LOAD,
                [Const(id), Const(mode), addr, Const(matrix)],
            )
        } else {
            matrix_lane(ctx, mode, g, t, addr, id, matrix)
        };
        ctx.copy(gpr(rd + matrix), value);
    }
    ctx.write(op::SUBGROUP_BARRIER, [], []);
    Ok(())
}

fn move_matrix(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    let &[mode, ra, rd] = plan else {
        return Err(afail(op, "invalid MOVM plan"));
    };
    if mode != 0 {
        return Err(afail(op, format!("MOVM mode {mode}")));
    }
    let src = gpr(ra);
    let result = if ctx.defs.stage == COMPUTE {
        ctx.add(op::MATRIX_MOVE, [src])
    } else {
        let lane_id = lane(ctx);
        matrix_lane(ctx, 2, lane_id, V::Undef, src, 0, 0)
    };
    if rd >= 0 {
        ctx.copy(gpr(rd), result);
    }
    Ok(())
}

// One TTU instruction contributes up to 95 actions. The state table is
// shared across opens, stores, loads, and traversals in the same shader.
fn traverse(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    let memory = ctx.resources.memory(9, 0);
    let mut v = [V::Undef; 96];
    let (steps, tail) = plan.as_chunks::<2>();
    ensure!(tail.is_empty() && steps.len() < v.len(), "invalid TTU plan");
    for (i, &[action, arg]) in steps.iter().enumerate() {
        let slot = i + 1;
        let [a, b, c, _] = arg.to_le_bytes().map(usize::from);
        match action {
            -1 => v[slot] = Const(arg),
            -2 => v[slot] = gpr(arg),
            -3 => ctx.copy(gpr(a as i32), v[b]),
            -4 => v[slot] = ctx.load(storage::LOCAL_MEMORY, [Const(memory), Const(arg)]),
            -5 => ctx.store(
                storage::LOCAL_MEMORY,
                [Const(memory), Const(a as i32), v[b]],
            ),
            -6 => {
                // Position fetches load two float4 groups plus one scalar.
                // Preserve grouping for later raw-address vector lowering.
                let dst = ctx.local();
                let mut load = Inst::new(op::LOAD, [dst], [v[a], v[b]]);
                load.storage = storage::GLOBAL_MEMORY;
                if c != 0 {
                    if c == 1 {
                        ctx.global_vector_groups += 1;
                    }
                    load.group = ctx.global_vector_groups;
                    load.count = 4;
                    load.lane = c as i32 - 1;
                }
                ctx.push(load);
                v[slot] = dst;
            }
            -7 => {
                let binding = ctx.resources.constant(0);
                ctx.resources.used_constant(binding);
                v[slot] = Const(binding);
            }
            -8 => {
                v[slot] = ctx.label();
                ctx.write(op::BRANCH_IF_TRUE, [v[slot]], [v[a]]);
            }
            -9 => ctx.write(op::TTU_STEP, [], [Const(memory), v[a]]),
            -10 => ctx.write(op::MARK_LABEL, [v[a]], []),
            -11 => return Err(afail(op, format!("unsupported TTUST slot 0x{arg:x}"))),
            -12 => return Err(afail(op, format!("unsupported TTULD slot 0x{arg:x}"))),
            _ if c == 0 => v[slot] = ctx.add(action, [v[a], v[b]]),
            _ => v[slot] = ctx.add(action, [v[a], v[b], v[c]]),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(ctx: &mut Ctx, emitter: &'static str, lo: u64, hi: u64) -> Result<()> {
        let op = Op {
            emitter,
            lo,
            hi,
            ampere: true,
            ..Op::default()
        };
        let batch = crate::emit_batch::build(&[[u64::MAX, lo, hi]]).unwrap();
        emit(ctx, &op, &batch[2..])
    }

    #[test]
    fn ldsm_and_movm_keep_address_uniform_offsets_and_barriers() {
        for i in 0..256u64 {
            let rd = i as i32;
            let mode = i as i32 % 2;
            let shift = i as i32 % 3;
            let mut ctx = Ctx::default();
            ctx.defs.shared = 4096;
            let offset = 73 * rd - 8192;
            let lo = 0x83b | (i << 16) | (35 << 24) | (2 << 32) | ((offset as u64) << 40);
            let hi = (shift << 8) | (mode << 14) | (1 << 27);
            run(&mut ctx, "ALdsm", lo, hi as u64).unwrap();
            assert_eq!(ctx.ops[0].src, [gpr(35), reg(2, 3)]);
            assert_eq!(ctx.ops[1].src, [ctx.ops[0].dst[0], Const(offset)]);
            let addr = ctx.ops[1].dst[0];
            let count = (1 << shift).min(255 - rd);
            assert_eq!(ctx.ops.len(), 4 + 2 * count as usize);
            assert_eq!(ctx.ops[2].op, op::SUBGROUP_BARRIER);
            assert_eq!(ctx.ops.last().unwrap().op, op::SUBGROUP_BARRIER);
            for m in 0..count {
                let index = 3 + 2 * m as usize;
                let load = &ctx.ops[index];
                assert_eq!(load.op, op::MATRIX_LOAD);
                assert_eq!(load.src[1..], [Const(mode), addr, Const(m)]);
                assert_eq!(
                    ctx.ops[index + 1],
                    Inst::new(op::COPY, [gpr(rd + m)], [load.dst[0]])
                );
            }
            ctx.ops.clear();
            run(&mut ctx, "AMovm", 0x23a | (i << 16) | ((255 - i) << 24), 0).unwrap();
            assert_eq!(ctx.ops[0].op, op::MATRIX_MOVE);
            assert_eq!(ctx.ops[0].src, [gpr(255 - rd)]);
            if rd < 255 {
                assert_eq!(ctx.ops[1].dst, [gpr(rd)]);
            } else {
                assert_eq!(ctx.ops.len(), 1);
            }
        }
    }

    #[test]
    fn hmma_deferred_register_order_and_scalar_half_rounding() {
        for i in 0..256u64 {
            let mut ctx = Ctx::default();
            let rd = i as i32;
            let ra = 255 - rd;
            let rc = (3 * rd) & 255;
            let lo = 0x23c | (i << 16) | ((ra as u64) << 24) | (i << 32);
            let hi = (1 << 11) | rc as u64;
            ctx.defs.local = [1 + rd % 32, 1 + rd % 8, 2];
            run(&mut ctx, "AHmma", lo, hi).unwrap();
            let mma = ctx
                .ops
                .iter()
                .find(|o| o.op == op::MATRIX_MULTIPLY_ADD)
                .unwrap();
            assert_eq!(mma.dst.len(), 2);
            let tuple = [ra, ra + 1, ra + 2, ra + 3, rd, rd + 1, rc, rc + 1];
            assert_eq!(
                mma.src[3..],
                tuple.map(|r| if r < 255 { gpr(r) } else { Const(0) })
            );
            let writes: Vec<_> = ctx.ops.iter().filter(|o| o.op == op::COPY).collect();
            assert_eq!(writes.len(), (255 - rd).min(2) as usize);
            for (n, &inst) in writes.iter().enumerate() {
                assert_eq!(
                    *inst,
                    Inst::new(op::COPY, [gpr(rd + n as i32)], [mma.dst[n]])
                );
            }

            // Graphics stages emulate the same operation with explicit
            // rounding at the midpoint of each 16-element dot product.
            ctx.ops.clear();
            ctx.defs.stage = 5;
            run(&mut ctx, "AHmma", lo, hi).unwrap();
            let count = |opcode| ctx.ops.iter().filter(|inst| inst.op == opcode).count();
            assert_eq!(count(op::FP32 | op::FUSED_MULTIPLY_ADD), 64);
            assert_eq!(count(op::SHUFFLE), 32);
            assert_eq!(count(op::PACK_HALF2X16), 4 + (255 - rd).min(2) as usize);
            assert_eq!(
                ctx.ops
                    .iter()
                    .filter(|inst| inst.op == op::UNPACK_HALF2X16 && inst.index == 1)
                    .count(),
                34
            );
            assert_eq!(
                ctx.ops
                    .iter()
                    .filter(|inst| inst.op == op::BITWISE_AND && inst.src[1] == Const(65535))
                    .count(),
                4
            );
        }
    }

    // Interpret the scalar integer IR after replay to test reduction
    // arithmetic against a direct masked fold, including inactive lane 0.
    fn reduction(ctx: &Ctx, lanes: &[u32; 32], mask: u32, dst: V) -> u32 {
        let mut locals = vec![0; ctx.next_local as usize + 1];
        for inst in &ctx.ops {
            let get = |i: usize| match inst.src[i] {
                Const(bits) => bits as u32,
                V::Local(id) => locals[id as usize],
                _ => panic!("unexpected operand {:?}", inst.src[i]),
            };
            let result = match inst.op {
                op::BALLOT => {
                    assert_eq!(inst.src, [Const(-1)]);
                    mask
                }
                op::SHUFFLE => {
                    assert_eq!(inst.src[0], gpr(42));
                    lanes[get(1) as usize]
                }
                op::BITWISE_AND => get(0) & get(1),
                op::BITWISE_OR => get(0) | get(1),
                op::BITWISE_EXCLUSIVE_OR => get(0) ^ get(1),
                op::ADD => get(0).wrapping_add(get(1)),
                op::MINIMUM => (get(0) as i32).min(get(1) as i32) as u32,
                op::MAXIMUM => (get(0) as i32).max(get(1) as i32) as u32,
                op::MINIMUM_U32 => get(0).min(get(1)),
                op::MAXIMUM_U32 => get(0).max(get(1)),
                op::SHIFT_RIGHT_U32 => get(0) >> get(1),
                op::COMPARE_NOT_EQUAL => u32::from(get(0) != get(1)),
                op::CONDITIONAL_SELECT => {
                    if get(0) != 0 {
                        get(1)
                    } else {
                        get(2)
                    }
                }
                op::COPY => {
                    assert_eq!(inst.dst, [dst]);
                    return get(0);
                }
                _ => panic!("unexpected REDUX operation {inst:?}"),
            };
            let V::Local(id) = inst.dst[0] else {
                panic!("missing local")
            };
            locals[id as usize] = result;
        }
        panic!("missing REDUX result")
    }

    #[test]
    fn redux_signed_and_unsigned_inputs_with_inactive_lanes() {
        for i in 0..256u32 {
            let mut ctx = Ctx::default();
            let rd = i % 63;
            let operation = i % 6;
            let signed = (i / 6) & 1 != 0;
            let hi = operation << 14 | (u32::from(signed) << 9);
            run(
                &mut ctx,
                "EmitTensor",
                0x3c4 | u64::from(rd << 16) | (42 << 24),
                u64::from(hi),
            )
            .unwrap();
            let mask = i.wrapping_mul(0x94aa_79fd) | (1 << (i % 32));
            let lanes =
                std::array::from_fn(|n| (i + 1).wrapping_mul(0x056a_449f).rotate_left(n as u32));
            let expected = (0..32)
                .filter(|n| mask & (1 << n) != 0)
                .map(|n| lanes[n])
                .reduce(|a, b| match operation {
                    0 => a & b,
                    1 => a | b,
                    2 => a ^ b,
                    3 => a.wrapping_add(b),
                    4 if signed => (a as i32).min(b as i32) as u32,
                    4 => a.min(b),
                    _ if signed => (a as i32).max(b as i32) as u32,
                    _ => a.max(b),
                })
                .unwrap();
            assert_eq!(reduction(&ctx, &lanes, mask, reg(rd as i32, 3)), expected);
        }
    }

    #[test]
    fn imma_operand_signedness_and_match_results_follow_encoding() {
        for seed in 0..256u64 {
            let mut ctx = Ctx::default();
            let regs = (seed << 16) | (24 << 24) | (36 << 32);
            let size = [0, 4, 5][seed as usize % 3];
            let hi = 44
                | 0x400
                | ((size & 1) << 11)
                | ((size >> 1) << 21)
                | ((seed & 1) << 12)
                | ((seed & 2) << 13)
                | ((seed & 4) << 16);
            run(&mut ctx, "EmitTensor", 0x237 | regs, hi).unwrap();
            let rows = if size == 0 { 1 } else { 2 };
            let k = if size == 5 { 32 } else { 16 };
            let expected = if seed == 255 {
                0
            } else {
                (rows * (seed as usize & 1) + 2 * ((seed as usize >> 1) & 1)) * k
            };
            assert_eq!(
                ctx.ops
                    .iter()
                    .filter(|o| o.op == op::BITFIELD_EXTRACT_S32)
                    .count(),
                expected
            );
            let writes = ctx
                .ops
                .iter()
                .filter(|o| o.op == op::COPY)
                .map(|o| o.dst[0]);
            assert!(writes.eq((seed as i32..(seed as i32 + 2 * rows as i32).min(255)).map(gpr)));
            ctx.ops.clear();
            let pred_id = (seed >> 2) & 7;
            let hi = ((seed & 1) << 9) | ((seed & 2) << 14) | (pred_id << 17);
            run(&mut ctx, "EmitTensor", 0x3a1 | regs, hi).unwrap();
            let shuffles = ctx.ops.iter().filter(|o| o.op == op::SHUFFLE);
            let words = 1 + (seed as usize & 1);
            let mut count = 0;
            for (index, shuffle) in shuffles.enumerate() {
                assert_eq!(
                    shuffle.src,
                    [
                        gpr(24 + (index % words) as i32),
                        Const((index / words) as i32)
                    ]
                );
                count += 1;
            }
            assert_eq!(count, 32 * words);
            let predicate = ctx
                .ops
                .iter()
                .find(|o| matches!(o.dst.first(), Some(V::Reg(_, 2))));
            assert_eq!(
                predicate.map(|o| o.dst[0]),
                (seed & 2 == 0 && pred_id < 7).then(|| pred(pred_id as i32))
            );
        }
    }

    #[test]
    fn ttu_state_go_and_private_position_vector_groups() {
        for i in 0..256u64 {
            let mut ctx = Ctx {
                global_vector_groups: i as i32,
                ..Ctx::default()
            };
            let mut step = |lo, hi| run(&mut ctx, "EmitAmpereTtu", lo, hi).unwrap();
            step(0x3d0, 0);
            step(0x3d1 | (0x280 << 40), i);
            step(0x3d3, 0);
            step(0x3d2 | (0x360 << 40) | (i << 16), 255);
            let state = ctx.ops[0].src[0];
            assert_eq!(ctx.ops[0].src, [state, Const(22), Const(0)]);
            assert_eq!(ctx.ops[1].src, [state, Const(23), Const(0)]);
            assert_eq!(ctx.ops[2].src, [state, Const(20), gpr(i as i32)]);
            let vecs: Vec<_> = ctx
                .ops
                .iter()
                .filter(|o| o.storage == storage::GLOBAL_MEMORY)
                .collect();
            assert_eq!(vecs.len(), 9);
            for (lane, load) in vecs.iter().enumerate() {
                assert_eq!(load.op, op::LOAD);
                if lane < 8 {
                    assert_eq!(load.group, i as i32 + 1 + (lane as i32 / 4));
                    assert_eq!((load.count, load.lane), (4, lane as i32 % 4));
                } else {
                    assert_eq!(load.count, 0);
                }
                assert!(ctx.ops.iter().any(|o| o.op == op::STORE
                    && o.storage == storage::LOCAL_MEMORY
                    && o.src == [state, Const(36 + lane as i32), load.dst[0]]));
            }
            let at = ctx.ops.iter().position(|o| o.op == op::TTU_STEP).unwrap();
            assert_eq!(
                ctx.ops[at].src,
                [state, Const(ctx.resources.constant_binding(0).unwrap())]
            );
            assert_eq!(ctx.ops[at - 1].op, op::BRANCH_IF_TRUE);
            assert_eq!(ctx.ops[at + 1].op, op::MARK_LABEL);
            assert_eq!(ctx.ops[at - 1].dst, ctx.ops[at + 1].dst);
            assert_eq!(ctx.ops[at + 2].src, [state, Const(44)]);
            if i != 255 {
                assert_eq!(ctx.ops[at + 3].dst, [gpr(i as i32)]);
            }
        }
    }

    #[test]
    fn invalid_modes_preserve_instruction_diagnostics() {
        for (name, lo, hi, expected) in [
            ("ALdsm", 0x83b, 3 << 8, "LDSM mode 0 count 8"),
            ("AMovm", 0x23a, 3 << 14, "MOVM mode 3"),
            ("AHmma", 0x23c, 2 << 18, "HMMA size 0 source type 2"),
            ("EmitTensor", 0x237, 1 << 20, "IMMA size 0 4-bit sources 2"),
            ("EmitTensor", 0x3c4, 7 << 14, "REDUX operation 7"),
            (
                "EmitAmpereTtu",
                0x3d1 | (0xabcdef << 40),
                0,
                "unsupported TTUST slot 0xabcdef",
            ),
            (
                "EmitAmpereTtu",
                0x3d2 | (0x123456 << 40),
                0,
                "unsupported TTULD slot 0x123456",
            ),
        ] {
            let mut ctx = Ctx::default();
            let error = run(&mut ctx, name, lo, hi).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
            assert!(ctx.ops.is_empty());
        }
    }
}
