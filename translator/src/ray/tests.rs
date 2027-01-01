// SPDX-License-Identifier: MIT
//! Synthetic Ampere modules. No shader binaries are needed for the unit tests.

use super::*;
use crate::{decode_native, ir::gpr, opt, resources::Resources};
use std::collections::BTreeSet;

fn instructions(out: &mut Vec<u8>, lo: u64, hi: u64) {
    out.extend_from_slice(&(lo | 0x7000).to_le_bytes());
    out.extend_from_slice(&hi.to_le_bytes());
}

fn fixture(i: usize) -> (Value, Vec<u8>) {
    let mut entries = Vec::new();
    let mut modules = Vec::new();
    let mut moves = Vec::new();
    let mut rodata = Vec::new();
    let mut code = Vec::new();
    let count = if i % 32 == 31 { 17 + i / 64 } else { 1 + i % 6 };
    let frame = (i * 29) % 288;
    for j in 0..count {
        let kind = [0, 0, 8, 7, 5, 8][j.min(5)];
        let start = code.len();
        if j == 0 {
            match i % 7 {
                3 | 5 => {
                    let template = 0x157802;
                    if i % 7 == 3 {
                        moves.push(json!({"address":start,"template":template,"id":1}));
                    } else {
                        rodata.push(
                            json!({"address":start,"template":template,"target":0,"high":!i.is_multiple_of(2)}),
                        );
                    }
                    instructions(&mut code, template, 15 << 8);
                }
                1 | 6 => instructions(&mut code, 0x944, 30 << 21), // CALL.REL.NOINC
                2 | 4 => instructions(&mut code, 0x947, 28 << 21), // BRA
                _ => (),
            }
        }
        let rpc = if kind == ANY_HIT { 6 } else { 4 };
        instructions(&mut code, (rpc << 24) | 0x950, 31 << 21);
        let owner = if j == 1 { 1 } else { j + 1 };
        let size = if j <= 1 { frame } else { (frame + j) % 200 };
        entries.push(json!({"address":start,"id":j+1,"owner":owner,"kind":kind,"frame":size}));
        modules.push(json!({"address":start,"length":code.len()-start}));
    }
    if i % 2 == 1 {
        modules.reverse();
    }
    if i % 3 == 1 {
        entries.reverse();
    }
    let job = json!({
        "key":format!("ray{i}"), "stage":"cs","arch":"sm86","debug":i.is_multiple_of(2),
        "local":[1+i%8,1+i%5,1],
        "rt":{
            "entries":entries,"modules":modules,"moves":moves,
            "rodata_targets":vec![json!({});1+i%12],"rodata_moves":rodata,
            "native_stack_bytes":i*13,"core_offset":0,"descriptor_offset":320+(i%31)*16,
        }
    });
    (job, code)
}

fn context(job: &Value, code: &[u8]) -> Result<(Context, Decoded)> {
    let rt = Program::parse(job)?.unwrap();
    let decoded = decode_native::decode(code, 0, &[], 0, &[], true, Some(&rt.addresses))?;
    let mut ctx = Context {
        resources: Resources::new(0, true, false),
        rt: Some(rt),
        ampere: true,
        job: job.clone(),
        ..Default::default()
    };
    validate(&mut ctx, &decoded)?;
    Ok((ctx, decoded))
}

#[test]
fn layout_and_scheduler_cover_both_dispatches() -> Result<()> {
    for i in 0..256 {
        let (mut job, code) = fixture(i);
        let (mut ctx, _) = context(&job, &code)?;
        let rt = ctx.rt.as_ref().unwrap();
        assert_eq!(rt.native_stack_bytes, ((i as i32 * 13 + 31) & !31));
        assert_eq!(rt.parameter_words % 4, 0);
        let meta = rt.metadata(&job);
        assert_eq!(
            meta["as_slots_by_module"].as_object().unwrap().len(),
            rt.modules.len()
        );
        assert_eq!(meta["vft_dispatch"], rt.entries.len() > 16);
        let any = rt.entries.iter().any(|e| e.stage == ANY_HIT);
        let driver = scheduler::driver(&mut ctx)?;
        let labels = driver
            .ops
            .iter()
            .filter(|x| x.op == op::MARK_LABEL)
            .map(|x| x.dst[0])
            .collect::<BTreeSet<_>>();
        assert!(
            driver
                .ops
                .iter()
                .filter(|x| matches!(x.op, op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE))
                .all(|x| labels.contains(&x.dst[0]))
        );
        assert!(driver.ops.iter().any(|x| x.op == op::CALL));
        assert!(
            driver
                .ops
                .iter()
                .any(|x| x.op == op::ATOMIC_COMPARE_AND_SWAP)
        );
        assert!(driver.ops.iter().any(|x| x.op
            == if any {
                op::RAY_QUERY_INIT
            } else {
                op::RAY_QUERY_TRACE
            }));
        let mut invalid = code;
        invalid[3] = 6;
        if i.is_multiple_of(7) {
            assert!(context(&job, &invalid).is_err());
        }
        job["rt"]["entries"][0]["id"] = json!(0);
        assert!(Program::parse(&job).is_err());
    }
    Ok(())
}

#[test]
fn parameter_relocations_and_typed_surface_fault_paths() -> Result<()> {
    for i in 0..256 {
        let (mut job, code) = fixture(i);
        let high = !i.is_multiple_of(2);
        let target = i % 12;
        job["rt"]["moves"] = json!([]);
        job["rt"]["rodata_moves"] =
            json!([{"address":0,"template":0x7802,"target":target,"high":high}]);
        let (mut ctx, _) = context(&job, &code)?;
        let rt = ctx.rt.as_ref().unwrap();
        let word = rt.rodata_base + target as i32 * 2 + i32::from(high);
        let handle = (rt.descriptor_offset + 0x550 + 8 * (i % 8) as i32) / 4;
        let fault = rt.bank()?.fault;
        let instruction = Op {
            lo: 0x7802,
            ..Default::default()
        };
        assert!(relocate(&mut ctx, &Op::default()).is_err());
        let source = relocate(&mut ctx, &instruction)?;
        assert_eq!(source, Some(ctx.ops[0].dst[0]));
        assert_eq!(
            ctx.ops[0].src,
            [
                V::Const(PARAMETERS),
                V::Const(0),
                V::Const(word / 4),
                V::Const(word % 4)
            ]
        );
        let mut formats = Vec::new();
        formatted_store(&mut ctx, handle, 3, |ctx, format| {
            formats.push(format);
            ctx.write(op::IMAGE_STORE, [], [V::Const(format)]);
            Ok(())
        })?;
        assert_eq!(formats, [34, 36, 35]);
        assert!(ctx.ops.windows(2).any(|pair| pair[0].op == op::STORE
            && pair[0].src == [V::Const(fault), V::Const(0), V::Const(1)]
            && pair[1].op == op::RETURN));
        assert!(formatted_store(&mut ctx, handle + 1, 3, |_, _| unreachable!()).is_err());
        assert!(formatted_store(&mut ctx, handle, 2, |_, _| unreachable!()).is_err());
    }
    Ok(())
}

fn wide_add(ctx: &mut Context, [a, b]: [V; 2], [x, y]: [V; 2]) -> [V; 2] {
    let lo = ctx.add(op::ADD, [a, x]);
    let pred = ctx.add(op::COMPARE_LESS_U32, [lo, a]);
    let carry = ctx.add(op::CONDITIONAL_SELECT, [pred, V::Const(1), V::Const(0)]);
    let high = ctx.add(op::ADD, [b, y]);
    [lo, ctx.add(op::ADD, [high, carry])]
}

#[test]
fn closest_hit_rewrites_only_proven_loads_and_never_commits_partial_edits() -> Result<()> {
    let (job, code) = fixture(3);
    let (base, decoded) = context(&job, &code)?;
    for offset in 0x160..0x1e0 {
        for reverse in [false, true] {
            let mut ctx = base.clone();
            let [lo, high] = [gpr(18), gpr(19)];
            for id in 1..=4 {
                if id == 4 {
                    let pair = if reverse {
                        [V::Const(64), gpr(40)]
                    } else {
                        [gpr(40), V::Const(64)]
                    };
                    let low = ctx.add(op::MULTIPLY, pair);
                    let upper = ctx.add(op::MULTIPLY_HIGH_S32, pair);
                    let base = wide_add(&mut ctx, [lo, high], [low, upper]);
                    let address = wide_add(&mut ctx, base, [V::Const(offset), V::Const(0)]);
                    let value = ctx.load(storage::GLOBAL_MEMORY, address);
                    ctx.store(
                        storage::STORAGE_BUFFER,
                        [V::Const(3), V::Const(0), V::Const(1), value],
                    );
                }
                ctx.write(op::RETURN, [], []);
                ctx.functions.push(Function {
                    id,
                    ops: std::mem::take(&mut ctx.ops),
                    ..Default::default()
                });
            }
            lower(&mut ctx, &decoded)?;
            opt::ssa(&mut ctx)?;
            let before = ctx.functions[4].ops.clone();
            let expected = match offset {
                0x188 => Some(5),
                0x190..=0x1bc if offset % 4 == 0 => Some(22 + (offset - 0x190) / 4),
                _ => None,
            };
            let status = hit(&mut ctx);
            if let Some(word) = expected {
                status?;
                let bank = ctx.rt.as_ref().unwrap().bank()?;
                assert!(ctx.functions[4].ops.iter().any(|inst| inst.op == op::LOAD
                    && inst.storage == storage::LOCAL_MEMORY
                    && inst.src == [V::Const(bank.hit), V::Const(word)]));
                assert!(
                    !ctx.functions[4]
                        .ops
                        .iter()
                        .any(|inst| inst.storage == storage::GLOBAL_MEMORY)
                );
            } else {
                assert!(status.is_err());
                assert_eq!(before, ctx.functions[4].ops);
            }
        }
    }
    Ok(())
}

#[test]
fn constant_index_expressions_report_acceleration_slots_by_module() -> Result<()> {
    for i in 0..256 {
        let (job, code) = fixture(i);
        let (mut ctx, _) = context(&job, &code)?;
        let rt = ctx.rt.as_ref().unwrap();
        let slot = (i as i32 * 17) % 32;
        let word = (rt.descriptor_offset + 0x430 + 0x668) / 4 + slot * 2;
        let addr = *rt.addresses.iter().max().unwrap();
        let binding = ctx.resources.constant(3);
        let index = ctx.add(op::ADD, [V::Const(word / 4 - i as i32), V::Const(i as i32)]);
        ctx.load(
            storage::CONSTANT_BUFFER,
            [V::Const(binding), V::Const(0), index, V::Const(word % 4)],
        );
        if i % 2 == 1 {
            ctx.copy(gpr(0), V::Cbuf(3, word + 1));
        }
        record_inputs(&mut ctx, addr)?;
        let slots = &ctx.rt.as_ref().unwrap().metadata(&job)["as_slots_by_module"];
        assert_eq!(slots[addr.to_string()], json!([slot]));
        ctx.load(
            storage::CONSTANT_BUFFER,
            [V::Const(binding), V::Const(0), gpr(1), V::Const(0)],
        );
        assert!(record_inputs(&mut ctx, addr).is_err());
    }
    Ok(())
}

/// The scheduler contains many SSA temporaries. Ignore their numbering,
/// but compare the ordered traversal, synchronization and dispatch effects,
/// as well as each binding, mode and the calls' actual parameter counts.
fn effects(module: &[u32]) -> Vec<Vec<u32>> {
    assert_eq!(module[0], 0x0723_0203);
    assert!(module[3] > 0);
    let mut signatures = Vec::new();
    let mut rest = &module[5..];
    while let Some(&head) = rest.first() {
        let n = (head >> 16) as usize;
        assert!(n > 0 && n <= rest.len());
        let (inst, tail) = rest.split_at(n);
        rest = tail;
        let op = head & 0xffff;
        match op {
            15 => signatures.push(vec![op, inst[1]]),
            16 => signatures.push(inst[2..].to_vec()),
            71 if inst[2] == 33 => signatures.push(vec![op, inst[3]]),
            57 | 224..=242 | 4445..=4499 | 6000..=6050 => signatures.push(vec![head]),
            _ => (),
        }
    }
    signatures
}

fn local_fixture(i: usize) -> (Value, Vec<u8>) {
    let mut code = Vec::new();
    let descriptor = 320 + (i as u64 % 23) * 16;
    let slot = (i as u64 * 17) % 32;
    let reg = 10 + i as u64 % 24;
    let offset = (i as u64 % 12) * 4;
    // Read both descriptor words and the local-memory cursor or window.
    for (r, bank, address) in [
        (reg, 3u64, descriptor + 0x430 + 0x668 + 8 * slot),
        (reg + 1, 3, descriptor + 0x430 + 0x668 + 8 * slot + 4),
        (2, 0, if i.is_multiple_of(2) { 0x20 } else { 0x28 }),
    ] {
        instructions(
            &mut code,
            0xa02 | (r << 16) | (bank << 54) | (address << 38),
            0xf00,
        );
    }
    instructions(
        &mut code,
        0x387 | (2 << 24) | (reg << 32) | (offset << 40),
        4 << 9,
    );
    instructions(
        &mut code,
        0x983 | (35 << 16) | (2 << 24) | (offset << 40),
        4 << 9,
    );
    if i.is_multiple_of(3) {
        let base = 0x10000 + (i as u64 % 8) * 4;
        instructions(&mut code, 0x802 | (38 << 16) | (base << 32), 0xf00);
        instructions(&mut code, 0x387 | (38 << 24) | (35 << 32), 4 << 9);
    }
    instructions(&mut code, 0x950 | (4 << 24), 31 << 21);
    let job = json!({
        "key":format!("mem{i}"), "stage":"cs", "arch":"sm86", "debug":i.is_multiple_of(2),
        "local":[1+i%16,1+i%7,1],
        "rt":{
            "entries":[{"address":0,"id":i+1,"owner":i+1,"kind":0,"frame":32+(i%5)*32}],
            "modules":[{"address":0,"length":code.len()}], "moves":[],
            "native_stack_bytes":128+i,"core_offset":0,"descriptor_offset":descriptor,
        }
    });
    (job, code)
}

#[test]
fn sparse_state_preserves_fault_and_normal_exits() -> Result<()> {
    for i in 0..256 {
        let (job, code) = local_fixture(i);
        let (mut ctx, decoded) = context(&job, &code)?;
        crate::replay::prepare(&mut ctx, &decoded)?;
        crate::control::emit(&mut ctx, &decoded)?;
        lower(&mut ctx, &decoded)?;
        let rt = ctx.rt.as_ref().unwrap();
        let bank = rt.bank()?;
        let ops = &ctx.functions[1].ops;
        let imports = ops
            .iter()
            .take_while(|inst| {
                inst.op == op::LOAD
                    && inst.storage == storage::LOCAL_MEMORY
                    && inst.src[0] == V::Const(bank.state)
            })
            .count();
        assert_eq!(imports, 4 + usize::from(i.is_multiple_of(3)));
        let fault_stores = ops
            .iter()
            .filter(|inst| {
                inst.op == op::STORE
                    && inst.storage == storage::LOCAL_MEMORY
                    && inst.src == [V::Const(bank.fault), V::Const(0), V::Const(1)]
            })
            .count();
        assert_eq!(fault_stores, 2 + usize::from(i.is_multiple_of(3)));
        assert_eq!(
            ops.iter().filter(|x| x.op == op::RETURN).count(),
            fault_stores + 1
        );
        assert_eq!(
            rt.metadata(&job)["as_slots_by_module"]["0"],
            json!([(17 * i) % 32])
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires DMSH_XLATE_REFERENCE pointing to the pinned translator"]
fn compare_256_native_ray_programs() -> Result<()> {
    compare(fixture)
}

#[test]
#[ignore = "requires DMSH_XLATE_REFERENCE pointing to the pinned translator"]
fn compare_256_native_local_arenas() -> Result<()> {
    compare(local_fixture)
}

fn compare(fixture: fn(usize) -> (Value, Vec<u8>)) -> Result<()> {
    use std::{fs, process::Command};
    let reference = std::env::var_os("DMSH_XLATE_REFERENCE").context("DMSH_XLATE_REFERENCE")?;
    let root = tempfile::tempdir()?;
    let out = root.path().join("reference");
    let list = root.path().join("jobs.json");
    let mut jobs = Vec::new();
    for i in 0..256 {
        let (mut job, code) = fixture(i);
        let binary = root.path().join(format!("{i}.bin"));
        fs::write(&binary, code)?;
        job["code"] = json!(binary);
        jobs.push(job);
    }
    fs::write(&list, serde_json::to_vec(&jobs)?)?;
    let result = Command::new(reference).arg(&list).arg(&out).output()?;
    ensure!(
        result.status.success(),
        "RT reference failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    for job in jobs {
        let key = job["key"].as_str().unwrap();
        let code = fs::read(job["code"].as_str().unwrap())?;
        let (ctx, binary) = crate::translate(&job, &code, Default::default(), false)?;
        let expected: Value =
            serde_json::from_slice(&fs::read(out.join(format!("{key}.res.json")))?)?;
        let mut reflection = json!({});
        ctx.resources.reflect(&mut reflection);
        for field in ["cbufs", "sbufs", "textures", "images"] {
            assert_eq!(reflection[field], expected[field], "{key}: {field}");
        }
        assert_eq!(
            ctx.rt.as_ref().unwrap().metadata(&job),
            expected["rt"],
            "{key}"
        );
        assert_eq!(json!(ctx.notes), expected["notes"], "{key}");
        let compare = |name: &str, words: &[u32]| -> Result<()> {
            let bytes = fs::read(out.join(name))?;
            let expected: Vec<_> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&b| u32::from_le_bytes(b))
                .collect();
            assert_eq!(effects(words), effects(&expected), "{name}");
            Ok(())
        };
        if let Some(shards) = expected["rt_shards"].as_array() {
            assert_eq!(shards.len(), ctx.shards.len());
            for (expected, actual) in shards.iter().zip(&ctx.shards) {
                assert_eq!(expected["name"], actual.name);
                assert_eq!(expected["funcs"], json!(actual.functions));
                compare(expected["file"].as_str().unwrap(), &actual.code)?;
            }
        } else {
            assert!(ctx.shards.is_empty());
            compare(&format!("{key}.spv"), &binary)?;
        }
    }
    Ok(())
}
