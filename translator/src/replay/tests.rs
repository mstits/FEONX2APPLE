// SPDX-License-Identifier: MIT
//! Regression traces from the staged pre-migration translator. Exercise the
//! entire path from a compiler registration through a batch plan to its IR.
use super::*;
use crate::decode_native::{Block, Function};
use crate::{amp_table, decode_table, dispatch_roots, emit_batch, resources::Resources};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

/// Canonicalize local and label numbers in order of first appearance, since
/// the reference represents them by object identity. Keep both sides of
/// every operation, including multiple destinations, in the original order.
fn trace(ctx: &Context) -> String {
    let mut ids = HashMap::new();
    let mut result = String::new();
    for (index, inst) in ctx.ops.iter().enumerate() {
        if index != 0 {
            result.push(';');
        }
        write!(
            result,
            "{},{},{},{},{},{},{},{},{}",
            inst.op,
            inst.index,
            inst.storage,
            i32::from(inst.force_precise),
            inst.fmul_rz_flags,
            inst.count,
            inst.group,
            inst.lane,
            i32::from(inst.coherent)
        )
        .unwrap();
        if let Some(t) = &inst.tex {
            write!(
                result,
                "T{}.{}.{}.{}.{}",
                t.ty, t.format, t.flags, t.set, t.binding
            )
            .unwrap();
        }
        for (separator, operands) in [(',', &inst.dst), (':', &inst.src)] {
            result.push(separator);
            for (i, &operand) in operands.iter().enumerate() {
                if i != 0 {
                    result.push(',');
                }
                let next = ids.len();
                match operand {
                    V::Const(c) => write!(result, "C{c}"),
                    V::Reg(r, k) => write!(result, "R{k}.{r}"),
                    V::Cbuf(bank, word) => write!(result, "B{bank}.{word}"),
                    V::Local(_) => write!(result, "L{}", ids.entry(operand).or_insert(next)),
                    V::Label(_) => write!(result, "J{}", ids.entry(operand).or_insert(next)),
                    V::Undef => write!(result, "U"),
                    V::Arg(i) => write!(result, "A{i}"),
                }
                .unwrap();
            }
        }
    }
    result.push('|');
    result.push_str(&ctx.notes.join("|"));
    result
}

fn replay_one(op: Op) -> Result<Context> {
    let mut ctx = Context {
        ampere: op.ampere,
        job: serde_json::json!({"local": [32, 1, 1], "shared": 4096}),
        resources: Resources::new(0, false, false),
        ..Default::default()
    };
    ctx.defs.local = [32, 1, 1];
    ctx.defs.shared = 4096;
    ctx.defs.lmem = 4096;
    ctx.resources.memory(0, 4096);
    ctx.resources.memory(1, 4096);
    let decoded = Decoded {
        functions: vec![Function {
            blocks: vec![Block {
                ops: vec![op],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let plan = emit_batch::build(&[op.plan_input()]).unwrap();
    prepare(&mut ctx, &decoded)?;
    emit(&mut ctx, &op, &plan[2..])?;
    Ok(ctx)
}

/// Every non-flow dispatch row gets a zero payload and 15 variations of
/// register, immediate, rounding, descriptor and other encoded fields.
/// The expected digests are SHA-256 over one normalized trace per line,
/// captured by calling the pinned emitter directly before optimization.
/// Invalid encodings contribute ERR, keeping the comparison independent
/// of the runtime's exception formatting.
fn verify_trace(ampere: bool, expected: (usize, usize, usize), digest: &str) {
    let mut rows = BTreeMap::<u16, Vec<u64>>::new();
    let (slots, metadata, callbacks): (&[u16], &[u32], &[u8]) = if ampere {
        (
            &amp_table::DISPATCH.slots,
            &amp_table::DISPATCH.metadata,
            &dispatch_roots::AMPERE,
        )
    } else {
        (
            &decode_table::TABLE.slots,
            &decode_table::TABLE.metadata,
            &dispatch_roots::MAXWELL,
        )
    };
    for (prefix, &slot) in slots.iter().enumerate() {
        let row = if ampere { slot & 255 } else { slot };
        rows.entry(row).or_default().push(prefix as u64);
    }
    let mut hash = Sha256::new();
    let (mut valid, mut invalid, mut ops) = (0, 0, 0);
    for (row, prefixes) in rows {
        let callback = callbacks[row as usize];
        if matches!(callback, 0 | 8 | 10..=14 | 16 | 18 | 24 | 29 | 35 | 39 | 52..=56) {
            continue;
        }
        let mut state = 0xd1b5_4a32_d192_ed03 ^ u64::from(row);
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for k in 0..16 {
            let prefix = prefixes[k % prefixes.len()];
            let payload = if k == 0 { 0 } else { next() };
            let lo = if ampere {
                payload & !4095 | prefix
            } else {
                prefix << 50 | payload & ((1 << 50) - 1)
            };
            let hi = if ampere && k != 0 { next() } else { 0 };
            let meta = metadata[row as usize];
            let op = Op {
                lo,
                hi,
                row,
                ampere,
                name: meta as u8,
                props: (meta >> 8) as u16,
                emitter: dispatch_roots::CALLBACKS[callback as usize].0,
                ..Default::default()
            };
            match replay_one(op) {
                Ok(ctx) => {
                    valid += 1;
                    ops += ctx.ops.len();
                    hash.update(trace(&ctx));
                }
                Err(_) => {
                    invalid += 1;
                    hash.update(b"ERR");
                }
            }
            hash.update(b"\n");
        }
    }
    assert_eq!((valid, invalid, ops), expected);
    let mut actual = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(actual, "{byte:02x}").unwrap();
    }
    assert_eq!(actual, digest);
}

#[test]
fn maxwell_registration_operand_and_resource_parity() {
    verify_trace(
        false,
        (4280, 152, 32787),
        "0d34fa07e4b5ff9d0c5c41d91888f797ff5cf53c006bc84105f9d63e82d97f50",
    );
}

#[test]
fn ampere_registration_operand_and_resource_parity() {
    verify_trace(
        true,
        (1819, 1141, 24408),
        "f5b9382004ec0fdb1f95f66d4441486cd02d3d811e90806a072a4a65dca7a8b5",
    );
}

#[test]
fn unsupported_forms_and_nested_query_diagnostics_keep_their_category() {
    for i in 0..256_u64 {
        let pc = i * 16;
        let lo = i << 24;
        let hi = !lo;
        let op = Op {
            pc,
            lo,
            hi,
            emitter: "AUnsupported",
            ampere: true,
            ..Default::default()
        };
        let unsupported = replay_one(op).unwrap_err();
        assert_eq!(
            unsupported.to_string(),
            format!(
                "NotSupportedException: Ampere instruction 000 at 0x{pc:x} ({hi:016x}{lo:016x}) is not implemented"
            )
        );
        let original = format!("InvalidOperationException: image format for slot {i}");
        let nested = diagnostic(&op, afail(&op, &original));
        assert_eq!(nested.to_string(), original);
        let mut ctx = Context::default();
        let warn = Op {
            row: 61 + (i % 3) as u16,
            lo,
            pc,
            emitter: "UnsupportedMaxwell",
            ..Default::default()
        };
        emit(&mut ctx, &warn, &[]).unwrap();
        let form = ["FchkR", "FchkI", "FchkC"][i as usize % 3];
        assert_eq!(
            ctx.notes,
            [format!(
                "translator: Shader instruction {form} is not implemented."
            )]
        );
        assert!(ctx.ops.is_empty());
    }
}
