// SPDX-License-Identifier: MIT
//! Integer and data-movement replay, adapted from Ryujinx.Graphics.Shader/
//! Instructions/{InstEmitIntegerArithmetic,InstEmitMove,InstEmitMultifunction,
//! Lop3Expression}.cs. Copyright (c) Ryujinx Team and Contributors and
//! Copyright (c) 2026 nxnative contributors.

use super::*;

// The offline accessor reports the Apple GPU SIMD group width.
const HOST_SUBGROUP_SIZE: i32 = 32;

pub(super) fn emit(ctx: &mut Ctx, op: &Op, plan: &[i32]) -> Result<()> {
    match op.emitter {
        "EmitInteger" => integer(ctx, plan)?,
        // Keep the 80-slot frame off the common MOV and shift paths.
        "EmitMove" => moves(ctx, op, plan, &mut [V::Undef; 16], HOST_SUBGROUP_SIZE)?,
        "EmitLongMove" => moves(ctx, op, plan, &mut [V::Undef; 80], HOST_SUBGROUP_SIZE)?,
        "Shfl" => shuffle(ctx, plan),
        "Fswzadd" => {
            let dst = gpr(plan[0]);
            let sum = ctx.add(
                op::SWIZZLE_ADD,
                [gpr(plan[1]), gpr(plan[2]), V::Const(plan[3])],
            );
            ctx.copy(dst, sum);
            if plan[4] != 0 {
                fp::set_fp_zn_flags(ctx, dst, op::FP32);
            }
        }
        "Mufu" => mufu(ctx, plan),
        "RroR" | "RroI" | "RroC" => {
            let src = match op.emitter {
                "RroR" => gpr(plan[1]),
                "RroI" => V::Const(plan[1]),
                _ => V::Cbuf(plan[2], plan[1]),
            };
            let value = fp::abs_neg(ctx, src, plan[3] != 0, plan[4] != 0, op::FP32);
            ctx.copy(gpr(plan[0]), value);
        }
        _ => bail!("Invalid integer emitter {}", op.emitter),
    }
    Ok(())
}

/// The first 256 plans are for LOP3.LUT, the next 256 for Ampere's PLOP3.
/// Follow the planner's expression order, including repeated inversions.
pub(super) fn lop3(ctx: &mut Ctx, index: i32, a: V, b: V, c: V) -> V {
    let words = crate::lop3::plans();
    let mut pc = words[index as usize] as usize;
    let mut slots = [V::Undef; 8];
    slots[..3].copy_from_slice(&[a, b, c]);
    loop {
        let word = words[pc];
        pc += 1;
        let dst = (word >> 8 & 7) as usize;
        let x = slots[(word >> 4 & 7) as usize];
        let y = slots[(word & 7) as usize];
        slots[dst] = match word >> 12 {
            0 => return slots[dst],
            1 => V::Const(0),
            2 => V::Const(-1),
            3 => ctx.add(op::BITWISE_NOT, [x]),
            4 => ctx.add(op::BITWISE_AND, [x, y]),
            5 => ctx.add(op::BITWISE_OR, [x, y]),
            6 => ctx.add(op::BITWISE_EXCLUSIVE_OR, [x, y]),
            7 => ctx.add(op::COMPARE_EQUAL, [x, V::Const(0)]),
            8 => ctx.add(op::COMPARE_NOT_EQUAL, [x, V::Const(0)]),
            _ => unreachable!("invalid compiled logic plan"),
        };
    }
}

// Integer slots are numbered by result. Literal payloads,
// diagnostics and register writes don't consume a slot. XMAD uses up to 48.
fn integer(ctx: &mut Ctx, plan: &[i32]) -> Result<()> {
    ensure!(!plan.is_empty(), "Missing Maxwell integer plan");
    let mut values = [V::Undef; 49];
    let mut next = 1;
    let mut words = plan.iter().copied();
    while let Some(word) = words.next() {
        let [inst, x, y, z] = word.to_le_bytes().map(usize::from);
        let value = match inst {
            240 => reg(x as i32, y as i32),
            241 => V::Const(word >> 8),
            242 => V::Const(
                words
                    .next()
                    .ok_or_else(|| anyhow!("Missing integer literal"))?,
            ),
            243 => V::Cbuf((word as u32 >> 22) as i32, word >> 8 & 0x3fff),
            244 => {
                ctx.copy(reg(y as i32, z as i32), values[x]);
                continue;
            }
            245 => lop3(ctx, x as i32, values[1], values[2], values[3]),
            246 => {
                ctx.note(format!("Iadd3 has invalid component selection {x}."));
                continue;
            }
            247 => {
                ctx.note(format!("Invalid XMAD mode \"{x}\"."));
                continue;
            }
            _ if z != 0 => ctx.add(inst as i32, [values[x], values[y], values[z]]),
            _ if y != 0 => ctx.add(inst as i32, [values[x], values[y]]),
            _ => ctx.add(inst as i32, [values[x]]),
        };
        values[next] = value;
        next += 1;
    }
    Ok(())
}

fn shuffle(ctx: &mut Ctx, plan: &[i32]) {
    let arg = |x: i32| if x < 0 { V::Const(!x) } else { gpr(x) };
    let result = ctx.local();
    let valid = ctx.local();
    ctx.write(
        plan[4],
        [result, valid],
        [gpr(plan[1]), arg(plan[2]), arg(plan[3])],
    );
    ctx.copy(gpr(plan[0]), result);
    ctx.copy(pred(plan[5]), valid);
}

fn mufu(ctx: &mut Ctx, plan: &[i32]) {
    let x = fp::abs_neg(ctx, gpr(plan[1]), plan[2] != 0, plan[3] != 0, op::FP32);
    let mut result = match plan[4] {
        0 => ctx.add(op::FP32 | op::COSINE, [x]),
        1 => ctx.add(op::FP32 | op::SINE, [x]),
        2 => ctx.add(op::FP32 | op::EXPONENT_B2, [x]),
        3 => ctx.add(op::FP32 | op::LOGARITHM_B2, [x]),
        4 => ctx.add(op::FP32 | op::DIVIDE, [V::Const(1f32.to_bits() as i32), x]),
        5 => ctx.add(op::FP32 | op::RECIPROCAL_SQUARE_ROOT, [x]),
        6 | 7 => {
            // RCP64H and RSQ64H take and return only the high half.
            let wide = ctx.add(op::PACK_DOUBLE2X32, [V::Const(0), x]);
            let value = if plan[4] == 6 {
                let one = ctx.add(op::PACK_DOUBLE2X32, [V::Const(0), V::Const(0x3ff0_0000)]);
                ctx.add(op::FP64 | op::DIVIDE, [one, wide])
            } else {
                ctx.add(op::FP64 | op::RECIPROCAL_SQUARE_ROOT, [wide])
            };
            fp::indexed(ctx, op::UNPACK_DOUBLE2X32, 1, [value])
        }
        8 => ctx.add(op::FP32 | op::SQUARE_ROOT, [x]),
        invalid => {
            ctx.note(format!("Invalid MUFU operation \"{invalid}\"."));
            x
        }
    };
    if plan[5] != 0 {
        result = fp::saturate(ctx, result, op::FP32);
    }
    ctx.copy(gpr(plan[0]), result);
}

fn move_enabled(ctx: &Ctx, condition: usize, width: i32) -> Result<bool> {
    let stage = ctx.defs.stage;
    Ok(match condition {
        1 => width <= 32,
        2 => width == 64,
        3 => width > 32 && width != 64,
        4 => width > 32,
        5 => stage == 5,
        6 => ctx.features & (1 << 14) != 0, // DirectCbe
        7 => matches!(stage, 2 | 3),
        8 => !matches!(stage, 0 | 2 | 3 | 5),
        9 => ctx.rt.is_some(),
        _ => bail!("Bad move condition"),
    })
}

fn pixld(ctx: &mut Ctx, mode: usize, load: usize, dest: usize) {
    if load != 0 && ctx.defs.stage == 5 {
        let value = if load == 2 {
            ctx.load(storage::INPUT, [V::Const(io::SAMPLE_ID)])
        } else {
            ctx.load(storage::INPUT, [V::Const(io::SAMPLE_MASK_IN), V::Const(0)])
        };
        ctx.copy(gpr(dest as i32), value);
    } else {
        let name = [
            "0",
            "Covmask",
            "Covered",
            "Offset",
            "CentroidOffset",
            "MyIndex",
            "6",
            "7",
        ][mode];
        ctx.note(format!(
            "Shader instruction Pixld ({name}) is not implemented."
        ));
    }
}

fn read(values: &[V], id: usize) -> V {
    match id {
        255 => V::Const(255),
        128.. => V::Const(id as i32 - 128),
        _ => values[id],
    }
}

// Move results live at one-based word offsets,
// including skipped branches and extra literal / bitfield payload words.
fn moves(ctx: &mut Ctx, op: &Op, plan: &[i32], values: &mut [V], width: i32) -> Result<()> {
    let mut pc = 0;
    let mut subgroup = 0;
    while pc < plan.len() {
        let word = plan[pc];
        pc += 1;
        let dst = pc;
        let data = word >> 8;
        let [inst, a, b, c] = word.to_le_bytes().map(usize::from);
        match inst as i32 {
            0 => values[dst] = V::Const(data),
            230 => {
                if !move_enabled(ctx, a, subgroup)? {
                    pc += b;
                }
            }
            231 => values[a] = values[b],
            232 => subgroup = width,
            233 => {
                let [x, y, _] = ctx.defs.local;
                values[dst] = V::Const(match a {
                    0 => ctx.defs.input_vertices() << 16,
                    1 => x,
                    _ => x.wrapping_mul(y),
                });
            }
            234 => values[dst] = reg(a as i32, 4),
            235 => ctx.copy(reg(a as i32, 3), values[b]),
            236 => {
                let sources = amp::prmt_sources(ctx, op, a != 0, plan[pc])?;
                values[77..80].copy_from_slice(&sources);
                pc += 1;
            }
            237 => ctx.note(format!("Invalid vote operation: {a}.")),
            238 => values[c] = ctx.add(op::CONDITIONAL_SELECT, [values[a], values[b], values[c]]),
            240 => values[dst] = gpr(data),
            241 => values[dst] = V::Cbuf(data >> 14, data & 0x3fff),
            242 => values[dst] = pred(data),
            243 => values[dst] = reg(data, 0),
            244 => {
                let lane = ctx.load(storage::INPUT, [V::Const(io::SUBGROUP_LANE_ID)]);
                values[dst] = if width > 32 {
                    ctx.add(op::BITWISE_AND, [lane, V::Const(31)])
                } else {
                    lane
                };
            }
            245 => pixld(ctx, a, b, c),
            246 => bail!("Maxwell PRMT mode {data} is not supported."),
            247 => fp::set_zn_flags(ctx, values[a], false),
            248 => {
                values[dst] = V::Const(plan[pc]);
                pc += 1;
            }
            249 => ctx.copy(gpr(a as i32), values[b]),
            op::BALLOT => values[dst] = fp::indexed(ctx, op::BALLOT, b as i32, [values[a]]),
            op::LOAD => {
                let io = V::Const(a as i32);
                values[dst] = if b == 0 {
                    ctx.load(storage::INPUT, [io])
                } else {
                    ctx.load(storage::INPUT, [io, V::Const(b as i32 - 1)])
                };
            }
            op::COPY => ctx.copy(values[a], values[b]),
            op::BITFIELD_INSERT => {
                values[dst] = ctx.add(
                    op::BITFIELD_INSERT,
                    [values[a], values[b], values[c], values[plan[pc] as usize]],
                );
                pc += 1;
            }
            inst => {
                let x = read(values, a);
                values[dst] = if c != 0 {
                    ctx.add(inst, [x, read(values, b), read(values, c)])
                } else if b != 0 {
                    ctx.add(inst, [x, read(values, b)])
                } else {
                    ctx.add(inst, [x])
                };
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch_roots::{CALLBACKS, MAXWELL};

    fn replay(row: u16, lo: u64) -> Result<Ctx> {
        let op = Op {
            emitter: CALLBACKS[MAXWELL[row as usize] as usize].0,
            lo,
            row,
            ..Op::default()
        };
        let batch = crate::emit_batch::build(&[op.plan_input()]).unwrap();
        let mut ctx = Ctx::default();
        emit(&mut ctx, &op, &batch[2..])?;
        Ok(ctx)
    }

    // The three bit patterns enumerate all eight input triples in parallel.
    // Read the actual IR, not the lowering table, to check operand identity.
    #[test]
    fn logical_tables_and_predicate_luts_preserve_each_bit() {
        let [a, b, c] = [0xf0, 0xcc, 0xaa].map(|x| V::Const(i32::from_le_bytes([x; 4])));
        for index in 0..512 {
            let mut ctx = Ctx::default();
            let result = lop3(&mut ctx, index, a, b, c);
            let mut locals = std::collections::BTreeMap::new();
            for op in &ctx.ops {
                let input = |n: usize| op.src[n].constant().unwrap_or_else(|| locals[&op.src[n]]);
                let value = match op.op {
                    op::BITWISE_NOT => !input(0),
                    op::BITWISE_AND => input(0) & input(1),
                    op::BITWISE_OR => input(0) | input(1),
                    op::BITWISE_EXCLUSIVE_OR => input(0) ^ input(1),
                    _ => panic!("non-boolean operation {op:?}"),
                };
                assert!(locals.insert(op.dst[0], value).is_none());
            }
            let bits = result.constant().unwrap_or_else(|| locals[&result]);
            assert_eq!(bits.to_le_bytes(), [index as u8; 4]);
        }
    }

    #[test]
    fn immediate_payloads_and_field_insert_keep_their_slots() {
        for n in 0..256_u64 {
            let value = (n as u32).wrapping_mul(0x9e37_79b9);
            let raw = u64::from(value) << 20 | n << 8 | 12;
            let mov = replay(186, raw).unwrap();
            let value = V::Const(value as i32);
            assert_eq!(mov.ops, [Inst::new(op::COPY, [gpr(12)], [value])]);
            let add = replay(120, raw).unwrap();
            assert_eq!(add.ops.len(), 2);
            assert_eq!(add.ops[0].op, op::ADD);
            assert_eq!(add.ops[0].src, [gpr(n as i32), value]);
            assert_eq!(add.ops[1].dst, [gpr(12)]);
            assert_eq!(add.ops[1].src, add.ops[0].dst);
            let bfi = replay(13, n << 39 | 1 << 20 | 2 << 8 | 3).unwrap();
            let ops = bfi.ops;
            assert_eq!(ops[0].src, [gpr(1), V::Const(255)]);
            assert_eq!(ops[1].src, [gpr(1), V::Const(8), V::Const(8)]);
            assert_eq!(ops[2].op, op::BITFIELD_INSERT);
            assert_eq!(
                ops[2].src,
                [gpr(n as i32), gpr(2), ops[0].dst[0], ops[1].dst[0]]
            );
            assert_eq!(ops[3].src, ops[2].dst);
            assert_eq!(ops[3].dst, [gpr(3)]);
        }
    }

    #[test]
    fn system_registers_and_shuffle_sources_agree_across_architectures() {
        for n in 0..256_u64 {
            let maxwell = replay(221, n << 20 | 9).unwrap();
            let mut amp = Ctx::default();
            let op = Op {
                lo: 0x919 | 9 << 16,
                hi: n << 8,
                ampere: true,
                emitter: "EmitLongMove",
                ..Op::default()
            };
            let batch = crate::emit_batch::build(&[op.plan_input()]).unwrap();
            emit(&mut amp, &op, &batch[2..]).unwrap();
            assert_eq!(maxwell.ops, amp.ops, "system register {n}");
            if (33..=35).contains(&n) {
                assert_eq!(
                    amp.ops[0].src,
                    [V::Const(io::THREAD_ID), V::Const(n as i32 - 33)]
                );
                assert_eq!(amp.ops[0].storage, storage::INPUT);
            }

            let raw = (n & 3) << 30 | 3 << 28 | (n & 31) << 20 | n << 34 | 5 << 8 | 7;
            let maxwell = replay(232, raw).unwrap();
            let op = Op {
                lo: 0xf89 | 7 << 16 | 5 << 24 | n << 40 | (n & 31) << 53 | (n & 3) << 58,
                ampere: true,
                emitter: "Shfl",
                ..Op::default()
            };
            let mut amp = Ctx::default();
            let batch = crate::emit_batch::build(&[op.plan_input()]).unwrap();
            emit(&mut amp, &op, &batch[2..]).unwrap();
            assert_eq!(maxwell.ops, amp.ops, "shuffle {n}");
            assert_eq!(
                amp.ops[0].src,
                [gpr(5), V::Const(n as i32 & 31), V::Const(n as i32)]
            );
            assert_eq!(amp.ops[1].dst, [gpr(7)]);
            assert_eq!(amp.ops[2].dst, [pred(0)]);
        }
    }

    #[test]
    fn swizzle_mufu_and_range_reduction_preserve_float_forms() {
        for n in 0..256_u64 {
            let swizzle = replay(89, n << 28 | 1 << 8 | 2 << 20).unwrap();
            assert_eq!(swizzle.ops[0].op, op::SWIZZLE_ADD);
            assert_eq!(swizzle.ops[0].src, [gpr(1), gpr(2), V::Const(n as i32)]);
            let kind = n & 15;
            let raw =
                kind << 20 | (n >> 4 & 1) << 46 | (n >> 5 & 1) << 48 | (n >> 6 & 1) << 50 | 8 << 8;
            let mufu = replay(187, raw).unwrap();
            assert_eq!(mufu.notes.len(), usize::from(kind > 8));
            assert_eq!(mufu.ops.last().unwrap().dst, [gpr(0)]);
            if matches!(kind, 6 | 7) {
                let high = mufu
                    .ops
                    .iter()
                    .find(|i| i.op == op::UNPACK_DOUBLE2X32)
                    .unwrap();
                assert_eq!(high.index, 1);
                assert!(mufu.ops.iter().any(|i| i.op & op::FP64 != 0));
            }
            assert_eq!(
                mufu.ops.iter().any(|i| i.op == op::FP32 | op::CLAMP),
                n & 64 != 0
            );
            for (row, src) in [
                (217, gpr(n as i32)),
                (218, V::Const((n as i32) << 12 | i32::MIN)),
                (219, V::Cbuf(4, n as i32)),
            ] {
                let bank = if row == 219 { 4 } else { 0 };
                let rro = replay(row, n << 20 | bank << 34 | 1 << 56).unwrap();
                assert_eq!(rro.ops, [Inst::new(op::COPY, [gpr(0)], [src])]);
            }
        }
    }

    #[test]
    fn ampere_permutation_replays_the_same_byte_selections_as_maxwell() {
        for n in 0..256_u64 {
            let selector = (n * 0x9e37) & 0xffff;
            for mode in 0..=7 {
                let raw = mode << 48 | n << 39 | selector << 20 | 11 << 8 | 3;
                let maxwell = replay(205, raw);
                let op = Op {
                    lo: 0x816 | 3 << 16 | 11 << 24 | selector << 32,
                    hi: n | mode << 8,
                    ampere: true,
                    emitter: "EmitLongMove",
                    ..Op::default()
                };
                let mut amp = Ctx::default();
                let batch = crate::emit_batch::build(&[op.plan_input()]).unwrap();
                let status = emit(&mut amp, &op, &batch[2..]);
                if mode == 7 {
                    assert!(maxwell.unwrap_err().to_string().contains("PRMT mode 7"));
                    assert!(status.unwrap_err().to_string().contains("PRMT mode 7"));
                } else {
                    status.unwrap();
                    assert_eq!(
                        maxwell.unwrap().ops,
                        amp.ops,
                        "mode {mode}, selector {selector}"
                    );
                    assert_eq!(amp.ops.last().unwrap().dst, [gpr(3)]);
                }
            }
        }
    }

    #[test]
    fn pixel_and_circular_buffer_reads_depend_on_stage_features() {
        for n in 0..256_u64 {
            let mut ctx = Ctx::default();
            let mut words = Vec::new();
            let mode = if n & 1 == 0 { 1 } else { 5 };
            let encoded = n | 255 << 8 | mode << 31 | 7 << 45;
            crate::emit_move::plan(198, encoded, 0, &mut words);
            let op = Op {
                emitter: "EmitMove",
                ..Op::default()
            };
            emit(&mut ctx, &op, &words).unwrap();
            assert!(ctx.ops.is_empty());
            assert_eq!(ctx.notes.len(), 1);
            ctx.defs.stage = 5;
            emit(&mut ctx, &op, &words).unwrap();
            if mode == 1 {
                assert_eq!(ctx.ops[0].src, [V::Const(io::SAMPLE_MASK_IN), V::Const(0)]);
            } else {
                assert_eq!(ctx.ops[0].src, [V::Const(io::SAMPLE_ID)]);
            }
            assert_eq!(ctx.ops.len(), if n == 255 { 1 } else { 2 });

            ctx.ops.clear();
            ctx.defs.stage = 2;
            let op = Op {
                emitter: "EmitLongMove",
                ..Op::default()
            };
            words.clear();
            crate::emit_special::plan(221, n | (21 + (n & 1)) << 20, 0, &mut words);
            emit(&mut ctx, &op, &words).unwrap();
            if n == 255 {
                assert!(ctx.ops.is_empty());
            } else {
                assert_eq!(ctx.ops[0].src, [V::Const(0)]);
            }
            ctx.ops.clear();
            ctx.features |= 1 << 14;
            emit(&mut ctx, &op, &words).unwrap();
            assert_eq!(
                ctx.ops[0].src,
                [V::Const(io::DIRECT_CBE_ADDRESS_LOW + (n as i32 & 1))]
            );
        }
    }

    #[test]
    fn wide_ballots_select_the_right_word_of_the_host_subgroup() {
        for n in 0..256_u64 {
            let raw = (n & 15) << 39 | (n >> 4 & 3) << 48 | (n >> 6) << 45 | 8;
            let mut words = Vec::new();
            crate::emit_special::plan(285, raw, 0, &mut words);
            for width in [16, 32, 64, 128] {
                let mut ctx = Ctx::default();
                moves(&mut ctx, &Op::default(), &words, &mut [V::Undef; 80], width).unwrap();
                let components: Vec<_> = ctx
                    .ops
                    .iter()
                    .filter(|i| i.op == op::BALLOT)
                    .map(|i| i.index)
                    .collect();
                let parts = (width / 32).max(1);
                let masks = if width <= 32 {
                    1
                } else if n & 16 == 0 {
                    3
                } else {
                    2
                };
                assert_eq!(
                    components,
                    (0..parts)
                        .cycle()
                        .take((masks * parts) as usize)
                        .collect::<Vec<_>>()
                );
                assert_eq!(ctx.ops.last().unwrap().dst, [gpr(8)]);
                assert_eq!(ctx.notes.len(), usize::from(n & 48 == 48));
            }
        }
    }
}
