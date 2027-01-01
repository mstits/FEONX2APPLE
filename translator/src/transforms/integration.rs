// SPDX-License-Identifier: MIT
//! End-to-end Ampere cases checked against the pinned offline translator.
//! Check the helper ABI and subgroup operations without relying on SPIR-V
//! result IDs or the ordering of unrelated type declarations.

use super::*;
use serde_json::json;

#[derive(Clone, Copy, Debug)]
enum Kernel {
    Shuffle,
    Store,
    Tensor { strided: bool },
}

fn program(kernel: Kernel, i: u64) -> Vec<u8> {
    let mut code = Vec::new();
    let mut emit = |op: u64, dst: u64, a: u64, b: u64, hi: u64| {
        code.extend((op | 7 << 12 | dst << 16 | a << 24 | b << 32).to_le_bytes());
        code.extend((hi | 0x000f_ea00_0000_0000).to_le_bytes());
    };
    let dst = 80 + i % 128;
    emit(0x919, 0, 0, 0, 0x2100); // S2R threadIdx.x
    emit(0x919, 1, 0, 0, 0x2200); // S2R threadIdx.y
    match kernel {
        Kernel::Shuffle => {
            // Include every shuffle mode, ordinary and quad segments.
            let (lane, mask) = if i < 128 {
                ((i / 4) % 4, 0x1c03 | (i / 16) << 2)
            } else {
                ((i / 4) % 32, 31)
            };
            let shuffle = mask << 8 | lane << 21 | (i % 4) << 26;
            emit(0xf89, dst, 0, shuffle, 7 << 17);
        }
        Kernel::Store => {
            // STS.8 / STS.16, optional BAR.SYNC, then LDS.32.
            let size = 2 * (i % 2);
            emit(0x388, 0, 255, (i * 2) << 8, 0xc000 | size << 9);
            if i & 2 != 0 {
                emit(0xb1d, 0, 0, 0, 0);
            }
            emit(0x984, dst, 255, (i / 2 * 4) << 8, 0xc800);
        }
        Kernel::Tensor { strided } => {
            // A from LDSM.x4, B from MOVM. The HMMA chain starts at zero
            // and continues through the previous result zero to two times.
            let base = if strided {
                emit(0x824, 2, 0, 16 * (1 + i % 8), 255 | 7 << 17); // IMAD
                2
            } else {
                0
            };
            emit(0x83b, 4, base, (i * 16) << 8, 2 << 8 | (i % 2) << 14);
            if strided && i & 64 != 0 {
                // An intervening shared write invalidates direct reuse.
                emit(0x388, 0, 255, 1 | ((4 * i + 1000) << 8), 0xc800);
            }
            emit(0x23a, 8, 0, 0, 0);
            emit(0x23a, 9, 1, 0, 0);
            emit(0x23c, dst, 4, 8, (1 << 11) | 255);
            for _ in 0..(i & 6).count_ones() {
                emit(0x23c, dst, 4, 8, (1 << 11) | dst);
            }
        }
    }
    emit(0x388, 0, 255, dst | ((4 * i + 4096) << 8), 0xc800);
    emit(0x94d, 0, 0, 0, 7 << 23);
    code
}

fn count_ops(module: &[u32]) -> HashMap<u32, usize> {
    assert_eq!(module[0], 0x0723_0203);
    let mut counts = HashMap::new();
    let mut body = &module[5..];
    while let Some(&tag) = body.first() {
        let count = (tag >> 16) as usize;
        assert!(count != 0 && count <= body.len());
        *counts.entry(tag & 0xffff).or_default() += 1;
        body = &body[count..];
    }
    counts
}

#[test]
fn sm86_shuffle_shared_and_matrix_operations_survive_translation() {
    for kernel in [
        Kernel::Shuffle,
        Kernel::Store,
        Kernel::Tensor { strided: false },
        Kernel::Tensor { strided: true },
    ] {
        for i in 0..256u64 {
            let job = json!({"stage":"cs", "arch":"sm86", "debug":i&8!=0,
                "local":[32*(1+i%8),1,1], "shared":8192});
            let (ctx, module) =
                crate::translate(&job, &program(kernel, i), Default::default(), false)
                    .unwrap_or_else(|e| panic!("{kernel:?} {i}: {e:?}"));
            let counts = count_ops(&module);
            let count = |op| counts.get(&op).copied().unwrap_or(0);
            let named = |name: &str| ctx.functions.iter().any(|f| f.name == name);
            assert!(ctx.notes.is_empty(), "{kernel:?} {i}: {:?}", ctx.notes);
            match kernel {
                Kernel::Shuffle => {
                    let quad = i < 128 && (i % 4 == 0 || (i % 4 == 3 && (i / 4) % 4 != 0));
                    assert_eq!(count(365), usize::from(quad && i % 4 == 0)); // QuadBroadcast
                    assert_eq!(count(366), usize::from(quad && i % 4 == 3)); // QuadSwap
                    assert_eq!(count(345), usize::from(!quad)); // Subgroup Shuffle
                }
                Kernel::Store => {
                    let bits = if i % 2 == 0 { 8 } else { 16 };
                    assert!(named(&format!("dmsh_shared_store{bits}_0")));
                    assert_eq!(count(230), 1); // AtomicCompareExchange
                    assert_eq!(count(224), usize::from(i & 2 != 0)); // ControlBarrier
                    assert_eq!(count(225), usize::from(i & 2 == 0)); // MemoryBarrier
                    assert_eq!(named("dmsh_tg_fence"), i & 2 == 0);
                }
                Kernel::Tensor { strided } => {
                    let n = 1 + (i & 6).count_ones() as usize;
                    let clobbered = strided && i & 64 != 0;
                    assert_eq!(count(57), n + usize::from(clobbered)); // FunctionCall
                    assert_eq!(named("dmsh_tg_fence"), clobbered);
                    assert_eq!(count(345), 8 + 4 * (i as usize % 2));
                    assert!(named("dmsh_hmma16816_f16"));
                    let calls = ctx.functions[0]
                        .ops
                        .iter()
                        .filter(|inst| inst.op == op::CALL && inst.src.len() > 1);
                    for (j, call) in calls.enumerate() {
                        assert_eq!((call.src.len(), call.dst.len()), (20, 2));
                        // Direct/gathered A, pre-MOVM B, slot liveness.
                        let mut flags = 1 << 28;
                        if !clobbered {
                            flags |= if strided { 16 } else { 64 };
                            flags |= (i as i32 & 1) << 5;
                        }
                        flags |= if j == 0 { 8 } else { 3 };
                        if j + 1 < n {
                            flags |= 4;
                        }
                        assert_eq!(call.src[11], V::Const(flags));
                        let args = if clobbered {
                            [0; 5]
                        } else if strided {
                            let stride = 16 * (1 + i as i32 % 8);
                            [0, 8 * stride, 16 * stride, 24 * stride, stride]
                        } else {
                            [0, 1, 2, 3, 1]
                        };
                        assert_eq!(call.src[13..18], args.map(V::Const));
                    }
                }
            }
        }
    }
}
