// SPDX-License-Identifier: MIT
//! End-to-end checks for the function ABI, storage classes and value types.

use super::*;
use crate::ir::V::{Arg, Const};
use crate::transforms::helper;

fn instructions(module: &[u32]) -> impl Iterator<Item = (u32, &[u32])> {
    assert_eq!(&module[..3], &[0x0723_0203, 0x0001_0300, 0]);
    let mut body = &module[5..];
    std::iter::from_fn(move || {
        let &header = body.first()?;
        let (op, rest) = body.split_at((header >> 16) as usize);
        body = rest;
        Some((header & 65535, &op[1..]))
    })
}

fn entry(ctx: &mut Context) {
    ctx.write(op::RETURN, [], []);
    let ops = std::mem::take(&mut ctx.ops);
    ctx.functions.insert(
        0,
        Function {
            ops,
            ..Default::default()
        },
    );
}

#[test]
fn helper_signatures_keep_reference_arguments_and_metal_names() {
    for i in 0..256 {
        let mut ctx = Context::default();
        ctx.defs.local = [i % 32 + 1, 1, 1];
        let kind = 1 + i % 12;
        let memory = ctx.resources.memory(1, 16_384);
        let id = helper(&mut ctx, kind, if kind >= 9 { 32 } else { memory }).unwrap();
        let function = &ctx.functions[0];
        let argument_count = (function.args + function.outputs) as usize;
        let dest_count = function.outputs + i32::from(function.returns);
        let mut src = vec![Const(id)];
        src.extend((0..function.args).map(|arg| Const((i * 4 + arg) & 63)));
        ctx.write(op::CALL, (0..dest_count).map(gpr).collect::<Vec<_>>(), src);
        for n in 0..dest_count {
            ctx.store(storage::SHARED_MEMORY, [Const(memory), Const(n), gpr(n)]);
        }
        entry(&mut ctx);

        let words = emit(&ctx).unwrap();
        let target = &ctx.functions[1];
        let mut pointers = Vec::new();
        let mut signature = None;
        let mut call = None;
        let mut param_count = 0;
        let mut names = HashMap::new();
        for (op, args) in instructions(&words) {
            match op {
                5 => {
                    let bytes: Vec<_> = args[1..].iter().flat_map(|w| w.to_le_bytes()).collect();
                    names.insert(args[0], String::from_utf8(bytes).unwrap());
                }
                32 if args[1] == 7 => {
                    pointers.push(args[0]);
                }
                54 => signature = Some(args[1]),
                55 => {
                    assert!(pointers.contains(&args[0]));
                    param_count += 1;
                }
                57 => {
                    let mut param_ids = args[3..].to_vec();
                    param_ids.sort_unstable();
                    param_ids.dedup();
                    assert_eq!(param_ids.len(), argument_count);
                    assert!(call.replace(args[2]).is_none());
                }
                _ => {}
            }
        }
        assert_eq!(param_count, argument_count);
        assert_eq!(Some(call.unwrap()), signature);
        if target.name.starts_with("dmsh_") {
            assert_eq!(names[&call.unwrap()].trim_end_matches('\0'), target.name);
        }
    }
}

#[test]
fn aliased_inputs_are_read_before_outputs_and_registers_cross_calls() {
    for seed in 0_i32..256 {
        let mut ctx = Context::default();
        ctx.defs.local = [seed % 64 + 1, 1, 1];
        let shared = gpr(seed % 127);
        let output = gpr(128 + seed % 127);
        let id = if seed & 1 == 0 { 1 + seed } else { -2 - seed };
        let value = seed.wrapping_mul(0x4a37_9e05);
        ctx.functions.push(Function {
            id,
            args: 1,
            outputs: 1,
            returns: true,
            ops: vec![
                Inst::new(op::COPY, [Arg(1)], [shared]),
                Inst::new(op::ADD, [shared], [Arg(0), Const(seed)]),
                Inst::new(op::RETURN, [], [Arg(0)]),
            ],
            ..Default::default()
        });
        ctx.copy(shared, Const(!value));
        ctx.copy(output, Const(value));
        ctx.write(op::CALL, [output, shared], [Const(id), output]);
        entry(&mut ctx);
        let words = emit(&ctx).unwrap();
        // IDs are assigned in traversal order, independent of map seeding.
        assert_eq!(words, emit(&ctx).unwrap());
        let mut globals = Vec::new();
        let mut stores = Vec::new();
        let mut loads = Vec::new();
        let mut params = Vec::new();
        let mut args = None;
        for (opcode, operands) in instructions(&words) {
            match opcode {
                59 if operands[2] == 6 => globals.push(operands[1]),
                55 => params.push(operands[1]),
                57 => args = Some(&operands[3..]),
                61 => loads.push((operands[1], operands[2])),
                62 => stores.push((operands[0], operands[1])),
                _ => {}
            }
        }
        let args = args.unwrap();
        assert_eq!((globals.len(), args.len(), params.len()), (1, 2, 2));
        let register = globals[0];
        assert_eq!(stores[0].0, register);
        assert_eq!(stores[1].0, args[0]);
        assert_eq!(loads[0].1, args[1]);
        assert_eq!(stores[2], (register, loads[0].0));
        assert_eq!(loads[1].1, register);
        assert_eq!(stores[3], (params[1], loads[1].0));
        assert_eq!(stores[4].0, register);
        assert_eq!(loads[2].1, params[0]);
        assert_eq!(loads[3].1, params[0]);
    }
}

#[test]
fn malformed_calls_and_signatures_are_rejected() {
    for i in 0..256 {
        let mut ctx = Context::default();
        ctx.defs.local = [1, 1, 1];
        let id = i + 1;
        ctx.functions.push(Function {
            id,
            args: if i % 3 == 0 { -id } else { 1 },
            outputs: if i % 3 == 1 { i32::MAX } else { 0 },
            ..Default::default()
        });
        ctx.write(op::CALL, [], [Const(id)]);
        entry(&mut ctx);
        assert!(emit(&ctx).is_err());
    }
}

#[test]
fn debug_retains_typed_temporaries_without_spilling_in_release() {
    for i in 0_i32..256 {
        let mut ctx = Context::default();
        ctx.defs.local = [1 + i % 32, 1, 1];
        let word = ctx.add(op::ADD, [Const(i), Const(i.wrapping_mul(0x9876543))]);
        let boolean = ctx.add(op::COMPARE_GREATER, [word, Const(0)]);
        let value = ctx.add(op::CONDITIONAL_SELECT, [boolean, word, Const(0)]);
        let memory = ctx.resources.memory(1, 1024);
        ctx.store(storage::SHARED_MEMORY, [Const(memory), Const(i), value]);
        entry(&mut ctx);
        for debug in [true, false] {
            ctx.job = serde_json::json!({"debug": debug});
            let words = emit(&ctx).unwrap();
            let ops = instructions(&words).collect::<Vec<_>>();
            let locals = ops
                .iter()
                .filter(|(op, args)| *op == 59 && args[2] == 7)
                .count();
            assert_eq!(locals, if debug { 3 } else { 0 });
            assert_eq!(ops.iter().filter(|(op, _)| *op == 62).count(), 1 + locals);
        }
    }
}

#[test]
fn reused_loads_are_snapshots_even_when_arithmetic_is_inlined() {
    for word in 0..256 {
        let mut ctx = Context::default();
        ctx.job["debug"] = false.into();
        ctx.defs.local = [1, 1, 1];
        let shared = Const(ctx.resources.memory(1, 1024));
        let old = ctx.load(storage::SHARED_MEMORY, [shared, Const(word)]);
        ctx.store(storage::SHARED_MEMORY, [shared, Const(word), Const(7)]);
        let value = ctx.add(op::ADD, [old, old]);
        ctx.store(storage::SHARED_MEMORY, [shared, Const(word), value]);
        entry(&mut ctx);
        let words = emit(&ctx).unwrap();
        let mut local = 0;
        let mut stores = Vec::new();
        let mut reads = Vec::new();
        for (code, args) in instructions(&words) {
            match code {
                59 if args[2] == 7 => local = args[1],
                61 => reads.push(args[2]),
                62 => stores.push(args[0]),
                _ => {}
            }
        }
        assert_ne!(local, 0);
        assert_eq!(stores[0], local);
        assert_ne!(reads[0], local);
        assert_eq!(&reads[1..], &[local, local]);
    }
}

#[test]
fn logical_spills_only_when_every_definition_is_a_predicate() {
    for i in 0..256 {
        let mut ctx = Context::default();
        ctx.defs.local = [1, 1, 1];
        let test = ctx.add(op::COMPARE_EQUAL, [Const(i), Const(i & 7)]);
        let key = ctx.label();
        ctx.write(op::BRANCH_IF_TRUE, [key], [test]);
        if i % 2 == 0 {
            ctx.copy(test, Const(i + 2));
        } else {
            ctx.write(op::COMPARE_GREATER, [test], [Const(0), Const(i)]);
        }
        ctx.write(op::MARK_LABEL, [key], []);
        let memory = ctx.resources.memory(1, 1024);
        ctx.store(storage::SHARED_MEMORY, [Const(memory), Const(i), test]);
        entry(&mut ctx);
        let words = emit(&ctx).unwrap();
        let mut types = HashMap::new();
        let mut locals = vec![];
        for (op, args) in instructions(&words) {
            match op {
                20 | 21 => {
                    types.insert(args[0], op);
                }
                32 if args[1] == 7 => {
                    types.insert(args[0], types[&args[2]]);
                }
                59 if args[2] == 7 => locals.push(types[&args[0]]),
                _ => {}
            }
        }
        assert_eq!(locals, [if i % 2 == 0 { 21 } else { 20 }]);
    }
}
