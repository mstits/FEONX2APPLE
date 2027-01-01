// SPDX-License-Identifier: MIT
//! Synthetic scheduler, stack, and dispatch programs. The reference digests
//! cover ordered operations, operands, labels and diagnostics from the pinned
//! Translator.EmitShader before optimization. Relabel local and jump IDs by
//! first appearance to compare independent allocator implementations.

const EXIT: u64 = 0xe300_0000_0007_000f;
const RET: u64 = 0xe320_0000_0007_000f;
const NOP: u64 = 0x50b0_0000_0007_0f00;

fn maxwell(index: u64, case: usize) -> Vec<u8> {
    let test = index & 31;
    let guard = (index >> 5) << 16;
    let alt_guard = (index & 15) << 16;
    let source = ((index * 107) & 255) << 39;
    let cc = test << 8;
    let cset = 0x5098_0000_0000_0000 | source | guard | cc | (index & 255);
    let csetp = 0x50a0_0000_0000_0000 | source | alt_guard | cc | (index & 63);
    let branch = 0xe240_0000_0000_0000 | guard | test;
    let barrier = 0xf0a8_0000_0000_0000 | guard | ((index & 7) << 32);
    let memory = 0xef98_0000_0000_0000 | alt_guard | ((index & 3) << 8);
    let terminal = 0xe300_0000_0000_0000 | alt_guard | test;
    let stack = index % 3;
    let push = [0xe290, 0xe2a0, 0xe2b0][stack as usize] << 48;
    let pop = ([0xf0f8, 0xe340, 0xe350][stack as usize] << 48) | test | guard;
    // One scheduling word before every three Maxwell operations.
    let words = match case {
        // CSET/CSETP, a predicated branch and two kinds of EXIT.
        0 => [
            0,
            cset,
            csetp,
            branch | 16 << 20,
            0,
            terminal,
            barrier,
            memory,
            0,
            EXIT,
            NOP,
            NOP,
        ],
        // SSY/PBK/PCNT, single-target pop, function call and predicated RET.
        1 => [
            0,
            push | 32 << 20,
            pop,
            0xe260_0000_0280_0040,
            0,
            memory,
            EXIT,
            NOP,
            0,
            barrier,
            0xe320_0000_0000_000f | alt_guard,
            RET,
        ],
        // Two alternative producers of a shared pop. Each edge needs its
        // own selector. The last branch target doubles as a fallthrough.
        2 => [
            0,
            0xe240_0000_0180_000f | alt_guard,
            push | 48 << 20,
            0xe240_0000_0187_000f,
            0,
            push | 32 << 20,
            csetp,
            pop,
            0,
            EXIT,
            EXIT,
            NOP,
        ],
        _ => unreachable!(),
    };
    words.into_iter().flat_map(u64::to_le_bytes).collect()
}

fn ampere(index: u64, case: usize) -> Vec<u8> {
    let guard = (index & 15) << 12;
    let second = (index >> 4) << 23;
    let alt_guard = ((index >> 4) & 15) << 12;
    let high = 7 << 46;
    let exit = [0x794d, high | 7 << 23];
    let ret = [0x7950, high | 7 << 23];
    let branch = [0x947 | guard | (32 << 32), high | second];
    let call = [0x944 | guard | (32 << 32), high | 7 << 23];
    let kill = [0x95b | alt_guard, high | ((index & 15) << 23)];
    let conditional_exit = [0x94d | guard, high | second];
    let dst = ((index * 41) % 253) << 16;
    let first = [0x919 | dst | guard, 0x2100 | ((index % 6) << 46)];
    let next = [
        0x919 | dst | alt_guard,
        0x2200 | ((index / 7 % 6) << 46) | ((index & 63) << 52),
    ];
    let wait = [0x7918, high | ((index >> 3) << 52)];
    let depbar = [0x791a, high];
    let words = match case {
        // Combined instruction guard and uniform or regular branch predicate.
        0 => [branch, kill, conditional_exit, exit, exit],
        // CALL is a jump when its callee lacks a reachable RET.
        1 if index & 1 != 0 => [call, exit, exit, [0x950 | alt_guard, high | 7 << 23], ret],
        1 => [call, exit, exit, conditional_exit, exit],
        // Guarded and superseding deferred writes and partial wait masks.
        2 => [first, next, wait, depbar, exit],
        // A terminal transfer flushes all six outstanding barriers.
        3 => [first, next, conditional_exit, kill, exit],
        _ => unreachable!(),
    };
    words
        .into_iter()
        .flatten()
        .flat_map(u64::to_le_bytes)
        .collect()
}

// Offset and predicate combinations exercise both directions of BRX:
// a forward target chain or a descending sequence of comparisons. The
// first target is also the fallthrough when the instruction is guarded.
fn indirect(index: u64, ampere: bool) -> (Vec<u8>, Vec<u8>) {
    let base = ((index * 17) % 57) * 4;
    let delta = (index as i32 / 16 - if ampere { 16 } else { 32 }) * 16;
    let guard = if index.is_multiple_of(4) {
        7
    } else {
        (index % 7) | ((index >> 2) & 8)
    };
    let mut offsets = if ampere { [0, 16, 32] } else { [0, 16, 24] };
    offsets.rotate_left(index as usize % 3);
    let mut c1 = vec![0; base as usize];
    c1.extend(offsets.into_iter().flat_map(|x| (x - delta).to_le_bytes()));
    let code = if ampere {
        let (load, branch) = if index & 1 == 0 {
            (0xb82, 0x949)
        } else {
            (0xabb, 0x958)
        };
        let reg = 1 + index % 61;
        let high = (7 << 46) | (7 << 23);
        let displacement = ((i128::from(delta) & ((1 << 50) - 1)) as u128) << 32;
        let exit = [0x794d, high];
        [
            [load | 7 << 12 | reg << 16 | base << 38 | 1 << 54, high],
            [
                branch | guard << 12 | reg << 24 | displacement as u64,
                high | (displacement >> 64) as u64,
            ],
            exit,
            exit,
            exit,
        ]
        .into_iter()
        .flatten()
        .flat_map(u64::to_le_bytes)
        .collect()
    } else {
        // IMNMX, SHL, LDC c[1], BRX.
        [
            0,
            0x0100_0000_0027_f004,
            0x3820_0380_0027_0405,
            0x3848_0000_0027_0506,
            0,
            0xef94_0010_0007_0607 | base << 20,
            0xe250_0000_0000_070f | guard << 16 | (delta as u64 & 0xffffff) << 20,
            EXIT,
            0,
            EXIT,
            EXIT,
            EXIT,
        ]
        .into_iter()
        .flat_map(u64::to_le_bytes)
        .collect()
    };
    (code, c1)
}

fn fixture(index: u64, case: usize) -> (bool, Vec<u8>, Vec<u8>) {
    let amp = matches!(case, 3..=6 | 8);
    let (code, c1) = match case {
        0..=2 => (maxwell(index, case), vec![]),
        3..=6 => (ampere(index, case - 3), vec![]),
        _ => indirect(index, amp),
    };
    (amp, code, c1)
}

use super::*;
use crate::decode_native;
use sha2::{Digest, Sha256};
use std::fmt::Write;

fn translate(code: &[u8], ampere: bool, c1: Vec<u8>) -> Result<Context> {
    let mut ctx = Context {
        ampere,
        c1,
        job: serde_json::json!({"stage":"cs", "local":[32,1,1], "shared":4096, "debug":false}),
        ..Default::default()
    };
    ctx.defs = stage::parse(&ctx.job, code)?;
    let decoded = decode_native::decode(code, 0, &ctx.c1, 0, &[], ampere, None)?;
    replay::prepare(&mut ctx, &decoded)?;
    emit(&mut ctx, &decoded)?;
    Ok(ctx)
}

fn normalized(ctx: &Context) -> String {
    let mut locals = HashMap::new();
    let mut values = Vec::new();
    for f in &ctx.functions {
        values.push(f.ops.len() as i32);
        for inst in &f.ops {
            values.extend([
                inst.op,
                inst.storage,
                inst.index,
                inst.dst.len() as i32,
                inst.src.len() as i32,
            ]);
            for &operand in inst.dst.iter().chain(&inst.src) {
                let next = locals.len() as i32;
                values.extend(match operand {
                    V::Local(_) => [0, *locals.entry(operand).or_insert(next)],
                    V::Label(_) => [1, *locals.entry(operand).or_insert(next)],
                    V::Const(c) => [2, c],
                    V::Reg(index, kind) => [3, (kind << 24) | index],
                    V::Cbuf(slot, offset) => [4, (slot << 27) | offset],
                    other => panic!("Unexpected control operand {other:?}"),
                });
            }
        }
    }
    let values: Vec<_> = values.into_iter().map(|i| i.to_string()).collect();
    format!("{}|{}\n", values.join(","), ctx.notes.join("|"))
}

#[test]
fn pinned_maxwell_and_ampere_function_ir() {
    let references = [
        "54a7d36a27d7afc4f5db27c4e832a3de0e5911a11893cf7c2a2c109dbadb1b74",
        "62cd7a59e93fe9427d4163bb674971c0ba6d95f81d5a10d6c85715afc2eb2176",
        "4d5ba555ea8fdb5a58b93db9ed0b24657546a106d1a3e4faf71aa544e4cbf5a7",
        "e082269cfd57d0a5802cf5a54052cc45ce42021c77eb5c0e970c1a8e489ff5e7",
        "15eb22685a306bbbbcbc9430d67896c0e59d27f5ee6b4f24b49e3e543334ba64",
        "6200102386e009884c776d6182e4589f8307818e325d2932c3929c562507a625",
        "2a0df3455bd9a8833f02d9ec233270c8812fea8b786fed5d89957f88509128af",
        "7df69b17d716506508ba911ddabc9bb8a0f4668692fdc830d998ec97ac6eea5e",
        "000da80fe663ff877e65f6dd2b2dad12c3e9100a5ea9332086acb2d7c99027e0",
    ];
    for (case, expected) in references.iter().enumerate() {
        let mut digest = Sha256::new();
        for index in 0..512 {
            let (amp, code, c1) = fixture(index, case);
            let ctx = translate(&code, amp, c1).unwrap();
            for function in &ctx.functions {
                let labels: Vec<_> = function
                    .ops
                    .iter()
                    .filter(|i| i.op == op::MARK_LABEL)
                    .map(|i| i.dst[0])
                    .collect();
                for inst in &function.ops {
                    if matches!(
                        inst.op,
                        op::BRANCH | op::BRANCH_IF_TRUE | op::BRANCH_IF_FALSE
                    ) {
                        assert!(labels.contains(&inst.dst[0]));
                    }
                    if inst.op == op::CALL {
                        assert_eq!(inst.src, [V::Const(1)]);
                        assert_eq!(ctx.functions[1].id, 1);
                    }
                }
            }
            digest.update(normalized(&ctx));
        }
        let mut hex = String::with_capacity(64);
        for byte in digest.finalize() {
            write!(hex, "{byte:02x}").unwrap();
        }
        assert_eq!(hex, *expected, "case {case}");
    }
}

/// main loads R1 = threadIdx.x, calls a wrapper and stores R2 to shared
/// memory. The wrapper itself only calls the leaf, which computes R2=R1+k.
/// Neither register occurs in the wrapper until callee effects are known.
#[test]
fn nested_calls_keep_input_and_output_through_spirv_generation() {
    const HIGH: u64 = 0x000f_ea00_0380_0000;
    for k in 1..=256_u64 {
        for amp in [false, true] {
            let code: Vec<u8> = if amp {
                [
                    0x17919,
                    0x000f_ea00_0000_2100,
                    0x20_0000_7944,
                    HIGH,
                    0x2_ff00_7388,
                    0x000f_ea00_0000_c800,
                    0x794d,
                    HIGH,
                    0x10_0000_7944,
                    HIGH,
                    0x7950,
                    HIGH,
                    0x0102_7810 | k << 32,
                    0x000f_ea00_03fe_00ff,
                    0x7950,
                    HIGH,
                ]
                .into_iter()
                .flat_map(u64::to_le_bytes)
                .collect()
            } else {
                [
                    0,
                    0xf0c8_0000_0217_0001,
                    0xe260_0000_0180_0040,
                    0xef5c_0000_0007_ff02,
                    0,
                    EXIT,
                    0xe260_0000_0100_0040,
                    RET,
                    0,
                    0x1c00_0000_0007_0102 | k << 20,
                    RET,
                ]
                .into_iter()
                .flat_map(u64::to_le_bytes)
                .collect()
            };
            let job = serde_json::json!({
                "stage":"cs", "local":[32,1,1], "shared":4096, "debug":k & 1 == 0,
                "arch":if amp {"sm86"} else {"sm50"}
            });
            let (ctx, words) = crate::translate(&job, &code, Default::default(), false).unwrap();
            assert_eq!(ctx.functions.len(), 3);
            for function in &ctx.functions[1..] {
                assert_eq!((function.args, function.outputs), (1, 1));
            }
            // The old register pass incorrectly removed the thread index
            // and emitted a parameterless call followed by a literal zero.
            for lane in [0, 1, 17, 31] {
                let writes = crate::opt::execute_test(&words, [lane, 0, 0]).unwrap();
                assert_eq!(writes, [(0, lane + k as u32)], "amp={amp}, k={k}");
            }
        }
    }
}
