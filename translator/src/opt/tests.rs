// SPDX-License-Identifier: MIT
use super::*;
use V::{Arg, Const, Reg};

fn optimize_function(mut ctx: Context) -> Result<Context> {
    ctx.functions.push(Function {
        ops: std::mem::take(&mut ctx.ops),
        ..Function::default()
    });
    ssa(&mut ctx)?;
    prepare(&mut ctx)?;
    late(&mut ctx)?;
    finish(&mut ctx)?;
    ctx.ops = ctx.functions.pop().unwrap().ops;
    Ok(ctx)
}

// Independent integer interpreter for the output-producing graph before
// register promotion and after the final removal of phi operations.
fn outputs(code: &[Inst], args: &[i32]) -> Vec<i32> {
    let labels: HashMap<_, _> = code
        .iter()
        .enumerate()
        .filter(|(_, inst)| inst.op == op::MARK_LABEL)
        .map(|(i, inst)| (inst.dst[0], i))
        .collect();
    let mut local = HashMap::new();
    let mut values = Vec::new();
    let mut pc = 0;
    for _ in 0..4096 {
        if pc == code.len() {
            return values;
        }
        let inst = &code[pc];
        pc += 1;
        let src = |i: usize| -> i32 {
            match inst.src[i] {
                Const(n) => n,
                Arg(n) => args[n as usize],
                V::Undef => 0,
                key => local[&key],
            }
        };
        let result = match inst.op {
            op::MARK_LABEL => continue,
            op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE => {
                if inst.op == op::BRANCH || (src(0) != 0) == (inst.op == op::BRANCH_IF_TRUE) {
                    pc = labels[&inst.dst[0]];
                }
                continue;
            }
            op::STORE => {
                values.push(src(inst.src.len() - 1));
                continue;
            }
            op::RETURN => return values,
            op::COPY => src(0),
            op::ADD => src(0).wrapping_add(src(1)),
            op::SUBTRACT => src(0).wrapping_sub(src(1)),
            op::MULTIPLY => src(0).wrapping_mul(src(1)),
            op::BITWISE_AND => src(0) & src(1),
            op::BITWISE_EXCLUSIVE_OR => src(0) ^ src(1),
            op::COMPARE_LESS => -i32::from(src(0) < src(1)),
            op::SHIFT_LEFT => src(0).wrapping_shl(src(1) as u32),
            op::SHIFT_RIGHT_U32 => (src(0) as u32).wrapping_shr(src(1) as u32) as i32,
            _ => panic!("Unexpected test instruction {inst:?}"),
        };
        local.insert(inst.dst[0], result);
    }
    panic!("Non-terminating optimized test program");
}

fn compare(mut ctx: Context, args: &[i32]) -> Result<Context> {
    ctx.write(op::RETURN, [], []);
    let original = outputs(&ctx.ops, args);
    let ctx = optimize_function(ctx)?;
    assert!(ctx.ops.iter().all(|inst| {
        inst.op != PHI
            && inst
                .dst
                .iter()
                .chain(&inst.src)
                .all(|v| !matches!(v, Reg(..)))
    }));
    assert_eq!(original, outputs(&ctx.ops, args));
    Ok(ctx)
}

#[test]
fn conditional_joins_preserve_register_banks_and_edge_values() -> Result<()> {
    for i in 0i32..512 {
        let mut ctx = Context::default();
        let (else_block, join) = (ctx.label(), ctx.label());
        let src = Reg(i % 4, i % 6);
        let dst = Reg((i + 1) % 4, (i + 1) % 6);
        ctx.copy(src, Arg(1));
        ctx.copy(dst, Const(3));
        let gate = if i & 2 == 0 { Arg(0) } else { Const(i & 1) };
        let branch = if i & 4 == 0 {
            op::BRANCH_IF_TRUE
        } else {
            op::BRANCH_IF_FALSE
        };
        ctx.write(branch, [else_block], [gate]);
        ctx.write(op::ADD, [src], [src, Const(i)]);
        ctx.write(op::BRANCH, [join], []);
        ctx.write(op::MARK_LABEL, [else_block], []);
        ctx.write(op::MULTIPLY, [dst], [src, Const(i + 3)]);
        ctx.write(op::MARK_LABEL, [join], []);
        ctx.store(storage::OUTPUT, [src]);
        ctx.store(storage::OUTPUT, [dst]);
        let result = compare(ctx, &[i & 1, i.wrapping_mul(0x3012_0b2d)])?;
        if matches!(gate, Const(_)) {
            assert!(!result.ops.iter().any(|x| x.op == branch));
        }
    }
    Ok(())
}

#[test]
fn loop_back_edges_save_both_sides_of_a_swap() -> Result<()> {
    for i in 0i32..256 {
        let mut ctx = Context::default();
        let head = ctx.label();
        let [left, right, count, temp] = [0, 1, 2, 3].map(gpr);
        ctx.copy(left, Arg(0));
        ctx.copy(right, Arg(1));
        ctx.copy(count, Const(0));
        ctx.write(op::MARK_LABEL, [head], []);
        ctx.copy(temp, left);
        ctx.copy(left, right);
        ctx.copy(right, temp);
        ctx.write(op::ADD, [count], [count, Const(1)]);
        let repeat = ctx.add(op::COMPARE_LESS, [count, Const(i % 13 + 1)]);
        ctx.write(op::BRANCH_IF_TRUE, [head], [repeat]);
        ctx.store(storage::OUTPUT, [left]);
        ctx.store(storage::OUTPUT, [right]);
        compare(ctx, &[i.wrapping_mul(0x7217_4a03), i - 15])?;
    }
    Ok(())
}

#[test]
fn copied_immediates_fold_but_reassigned_locals_remain_snapshots() -> Result<()> {
    for i in 0i32..256 {
        let mut ctx = Context::default();
        let c = ctx.local();
        let seed = i.wrapping_mul(0x2c3d_01ef);
        ctx.copy(c, Const(seed));
        let next = ctx.add(op::MULTIPLY, [c, Const(5 * i + 1)]);
        let add = ctx.add(op::ADD, [next, Const(i)]);
        let shifted = ctx.add(op::SHIFT_RIGHT_U32, [add, Const(i)]);
        ctx.store(storage::OUTPUT, [shifted]);
        let value = ctx.local();
        ctx.copy(value, Arg(0));
        let saved = ctx.add(op::COPY, [value]);
        ctx.copy(value, Const(i));
        ctx.store(storage::OUTPUT, [saved]);
        ctx.store(storage::OUTPUT, [value]);
        // A dead constant fault cannot affect code generation.
        ctx.add(op::DIVIDE, [Const(i32::MIN), Const(-1)]);
        let expected =
            ((seed.wrapping_mul(5 * i + 1).wrapping_add(i) as u32).wrapping_shr(i as u32)) as i32;
        let ctx = optimize_function(ctx)?;
        assert_eq!(outputs(&ctx.ops, &[seed]), [expected, seed, i]);
        assert!(ctx.ops.iter().all(|inst| !matches!(
            inst.op,
            op::ADD | op::MULTIPLY | op::SHIFT_RIGHT_U32 | op::DIVIDE
        )));
    }
    Ok(())
}

#[test]
fn packs_and_quad_derivatives_rewrite_only_matching_users() -> Result<()> {
    for i in 0i32..256 {
        let mut ctx = Context::default();
        let lane = i % 2 + 1;
        let packed = ctx.add(op::PACK_HALF2X16, [Arg(0), Arg(1)]);
        let extracted = ctx.local();
        ctx.push(Inst {
            index: i % 2,
            ..Inst::new(op::UNPACK_HALF2X16, [extracted], [packed])
        });
        let value = V::Cbuf(i % 13 + 3, i * 2);
        let shuffled = ctx.add(op::SHUFFLE_XOR, [value, Const(lane), Const(0x1c03)]);
        let mask = if lane == 1 { 0x99 } else { 0xa5 };
        let ok = ctx.add(op::SWIZZLE_ADD, [shuffled, value, Const(mask)]);
        let no = ctx.add(op::SWIZZLE_ADD, [shuffled, value, Const(mask ^ 1)]);
        ctx.store(storage::OUTPUT, [extracted, ok, no]);
        let ctx = optimize_function(ctx)?;
        assert!(
            ctx.ops
                .iter()
                .any(|inst| inst.op == if lane == 1 { op::DDX } else { op::DDY })
        );
        assert_eq!(
            ctx.ops
                .iter()
                .filter(|inst| inst.op == op::SWIZZLE_ADD)
                .count(),
            1
        );
        assert_eq!(ctx.ops.last().unwrap().src[0], Arg(i % 2));
    }
    Ok(())
}

#[test]
fn multiply_low_plus_shifted_high_collapses_to_full_integer_product() -> Result<()> {
    for i in 0i32..256 {
        let mut ctx = Context::default();
        let rhs = Const((0x4141 * i + 127) & 0xffff);
        let low = ctx.add(op::BITWISE_AND, [Arg(0), Const(65535)]);
        let other = ctx.add(op::BITWISE_AND, [rhs, Const(65535)]);
        let y = ctx.add(op::MULTIPLY, [low, other]);
        let high = ctx.add(op::SHIFT_RIGHT_U32, [Arg(0), Const(16)]);
        let mul = ctx.add(op::MULTIPLY, [high, other]);
        let x = ctx.add(op::SHIFT_LEFT, [mul, Const(16)]);
        let result = ctx.add(op::ADD, [x, y]);
        ctx.store(storage::OUTPUT, [result]);
        let out = compare(ctx, &[i.wrapping_mul(0x7428_85ef)])?;
        assert_eq!(
            out.ops
                .iter()
                .filter(|inst| inst.op == op::MULTIPLY)
                .count(),
            1
        );
        assert!(!out.ops.iter().any(|inst| inst.op == op::ADD));
    }
    Ok(())
}

#[test]
fn preserve_effects_and_reject_missing_or_duplicate_labels() -> Result<()> {
    for i in 0i32..256 {
        let mut ctx = Context::default();
        let token = ctx.label();
        ctx.write(op::BRANCH, [token], []);
        assert!(Graph::new(&ctx.ops).is_err());
        ctx.write(op::MARK_LABEL, [token], []);
        ctx.write(op::MARK_LABEL, [token], []);
        assert!(Graph::new(&ctx.ops).is_err());
        ctx.ops.clear();
        let payload = ctx.add(op::ADD, [Arg(0), Const(i)]);
        ctx.add(op::ATOMIC_ADD, [Const(i), payload]);
        ctx.add(op::CALL, [Const(i), Arg(1)]);
        ctx.add(op::IMAGE_ATOMIC, [Const(i), Arg(2)]);
        ctx.add(op::SUBTRACT, [Const(i), Arg(2)]);
        let ctx = optimize_function(ctx)?;
        for keep in [op::CALL, op::ATOMIC_ADD, op::IMAGE_ATOMIC] {
            assert!(ctx.ops.iter().any(|inst| inst.op == keep));
        }
        assert!(ctx.ops.iter().all(|inst| inst.op != op::SUBTRACT));
    }
    Ok(())
}

#[test]
fn explicit_cbuf_addresses_fold_to_word_indices_or_oob_zero() -> Result<()> {
    for i in 0..256 {
        let mut ctx = Context::default();
        let slot = 3 + i % 13;
        let binding = ctx.resources.constant(slot);
        let vector = if i & 1 == 0 { i * 16 } else { 4096 + i };
        let value = ctx.load(
            storage::CONSTANT_BUFFER,
            [Const(binding), Const(0), Const(vector), Const(i % 4)],
        );
        ctx.store(storage::OUTPUT, [value]);
        let r = optimize_function(ctx)?;
        let expected = if vector >= 4096 {
            Const(0)
        } else {
            V::Cbuf(slot, 4 * vector + i % 4)
        };
        assert_eq!(r.ops.last().unwrap().src, [expected]);
    }
    Ok(())
}

#[test]
fn cancel_fragment_interpolation_only_for_matching_w() -> Result<()> {
    for i in 0..256 {
        let mut ctx = Context::default();
        ctx.defs.stage = 5;
        let attr = ctx.load(
            storage::INPUT,
            [Const(io::USER_DEFINED), Const(i % 32), Const(i % 4)],
        );
        let w = ctx.load(storage::INPUT, [Const(io::FRAGMENT_COORD), Const(3)]);
        let other = ctx.load(storage::INPUT, [Const(io::FRAGMENT_COORD), Const(i % 4)]);
        let weighted = ctx.add(op::MULTIPLY | op::FP32, [attr, w]);
        let reciprocal = ctx.add(op::DIVIDE | op::FP32, [Const(0x3f80_0000), other]);
        let mut pair = [weighted, reciprocal];
        if i & 4 != 0 {
            pair.reverse()
        }
        let result = ctx.add(op::MULTIPLY | op::FP32, pair);
        ctx.store(storage::OUTPUT, [result]);
        let r = optimize_function(ctx)?;
        assert_eq!(r.ops.last().unwrap().src == [attr], i % 4 == 3);
        assert_eq!(r.ops.iter().any(|op| op.base() == op::DIVIDE), i % 4 != 3);
    }
    Ok(())
}

#[test]
fn ordered_self_comparison_checks_nan_after_alias_propagation() -> Result<()> {
    for i in 0..256 {
        let mut ctx = Context::default();
        let source = V::Cbuf(i % 13 + 3, i * 5);
        ctx.copy(gpr(0), source);
        let op = [
            op::COMPARE_EQUAL,
            op::COMPARE_LESS,
            op::COMPARE_GREATER_OR_EQUAL,
            op::COMPARE_NOT_EQUAL,
        ][i as usize % 4];
        let test = ctx.add(op | op::FP32, [source, gpr(0)]);
        ctx.store(storage::OUTPUT, [test]);
        let r = optimize_function(ctx)?;
        assert_eq!(r.ops.iter().any(|op| op.base() == op::IS_NAN), i % 2 == 0);
        if i % 2 != 0 {
            assert_eq!(r.ops.last().unwrap().src, [Const(0)]);
        }
    }
    Ok(())
}

#[test]
fn sam_ram_regions_rewrite_only_proven_cube_gradients() -> Result<()> {
    for i in 0..256 {
        let mut ctx = Context::default();
        let sample = ctx.local();
        ctx.write(op::SAM, [], []);
        let cube = i & 1 == 0;
        let tex = Texture {
            ty: if cube { 5 | 1 << 10 } else { 3 },
            binding: i,
            ..Texture::default()
        };
        ctx.push(Inst {
            tex: Some(tex),
            ..Inst::new(
                op::TEXTURE_SAMPLE,
                [sample],
                [V::Cbuf(3, i), Const(i + 1), Const(2), Const(0)],
            )
        });
        ctx.write(op::RAM, [], []);
        ctx.store(storage::OUTPUT, [sample]);
        let r = optimize_function(ctx)?;
        assert_eq!(r.notes.is_empty(), cube);
        let tex = r
            .ops
            .iter()
            .find(|inst| inst.op == op::TEXTURE_SAMPLE)
            .unwrap();
        assert_eq!(tex.src.len(), 4 + usize::from(cube));
        assert_eq!(tex.tex.unwrap().flags & (1 << 5) != 0, cube);
        assert!(
            !r.ops
                .iter()
                .any(|inst| matches!(inst.op, op::SAM | op::RAM))
        );
    }
    Ok(())
}

#[test]
fn tessellation_control_uses_header_then_lifts_circular_writes() -> Result<()> {
    for i in 0..256 {
        let mut ctx = Context::default();
        ctx.defs.stage = 2;
        ctx.features = 1 << 14;
        ctx.defs.per_patch = i % 8;
        ctx.defs.output_words = (0..128).map(|n| 0x80 + 4 * n).collect();
        let header = ctx.load(storage::INPUT, [Const(io::ISBE_OUTPUT), Const(0x7e)]);
        ctx.store(storage::OUTPUT, [header]);
        let lo = ctx.load(storage::INPUT, [Const(io::DIRECT_CBE_ADDRESS_LOW)]);
        let hi = ctx.load(storage::INPUT, [Const(io::DIRECT_CBE_ADDRESS_HIGH)]);
        let lane = ctx.load(storage::INPUT, [Const(io::SUBGROUP_LANE_ID)]);
        let times = ctx.add(op::SHIFT_LEFT, [lane, Const(2)]);
        let base = ctx.add(op::ADD, [lo, times]);
        let addr = ctx.add(op::ADD, [base, Const((i % 128) << 15)]);
        ctx.store(storage::GLOBAL_MEMORY, [addr, hi, Arg(0)]);
        let r = optimize_function(ctx)?;
        let stores = r
            .ops
            .iter()
            .filter(|inst| inst.op == op::STORE)
            .collect::<Vec<_>>();
        assert_eq!(stores.len(), 2);
        assert_eq!(stores[0].src, [Const((i % 8).max(1))]);
        assert_eq!(stores[1].storage, storage::OUTPUT);
        assert_eq!(
            stores[1].src[..2],
            [Const(io::USER_DEFINED), Const(i % 128 / 4)]
        );
        assert_eq!(stores[1].src[3..], [Const(i % 4), Arg(0)]);
        assert!(r.notes[0].contains("1 stores became outputs"));
    }
    Ok(())
}

#[test]
fn sparse_helpers_and_live_ins_do_not_alias_compact_local_ids() {
    for i in 0..256 {
        let a = V::Local(i * 32);
        let b = V::Local(i * 32 + 1);
        let distant = V::Local(i32::MAX - i);
        let live_in = V::Local(i * 32 + 2);
        let code = [
            Inst::new(op::ADD, [a], [distant, Const(i)]),
            Inst::new(op::COPY, [distant], [a]),
            Inst::new(op::MULTIPLY, [b], [a, live_in]),
            Inst::new(op::COPY, [distant], [b]),
            Inst::new(op::COPY, [Arg(i)], [distant]),
        ];
        let defs = Defs::new(&code);
        assert!(defs.dense.len() <= code.len() * 2);
        assert_eq!(defs.index(a), Some(0));
        assert_eq!(defs.index(b), Some(2));
        assert_eq!(defs.uses(a), 2);
        assert_eq!(defs.index(distant), None);
        assert_eq!(defs.index(live_in), None);
        assert!(!defs.immutable(Arg(i)));
        assert!(defs.immutable(Arg(i + 1)));
        assert_eq!(defs.live(&code), [true; 5]);
    }
}
