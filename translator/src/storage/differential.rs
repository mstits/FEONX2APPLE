// SPDX-License-Identifier: MIT
//! Exercise the production decoder, SSA graph, resource binding, global-memory
//! lowering and SPIR-V backend using generated Maxwell and Ampere programs.

use crate::resources::differential::{bindings, maxwell};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    path::Path,
    process::{Command, ExitCode},
};

fn ampere(ptr: u64, off: u64, size: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    // ULDC.64 UR4, c[0][ptr], then LDG.E and STG.E through that same pair.
    for (lo, hi) in [
        (0x40ab9 | ptr << 40, 0xa00),
        (
            0x981 | 4 << 16 | 255 << 24 | 4 << 32 | off << 40,
            0x0800_0000 | size << 9,
        ),
        (
            0x986 | 255 << 24 | 4 << 32 | (off + 16) << 40,
            0x0800_0004 | size << 9,
        ),
        (0x94d, 7 << 23),
    ] {
        bytes.extend((lo | 7 << 12).to_le_bytes());
        bytes.extend((hi | 0x000f_ea00_0000_0000).to_le_bytes());
    }
    bytes
}

fn fixtures(dir: &Path) -> Result<Vec<Value>> {
    let mut jobs = Vec::new();
    for seed in 0..256_u64 {
        let mut add = |kind: &str, bytes: Vec<u8>, amp: bool| -> Result<()> {
            let key = format!("{kind}_{seed}");
            let path = dir.join(format!("{key}.bin"));
            fs::write(&path, bytes)?;
            jobs.push(json!({
                "key": key, "code":path, "stage":"cs", "arch": if amp {"sm86"} else {"sm50"},
                "local":[1+seed*59%128,1,1], "shared":4096, "debug":seed%2 == 0,
            }));
            Ok(())
        };
        let bank = [0, 3, 4, 7, 24][seed as usize % 5];
        let descriptor = 196 + 4 * (seed % 16);
        let raw = 576 + 2 * (seed % 32); // c0 acceleration structure addresses, outside the descriptor region
        let offset = 16 * seed;
        let size = seed % 7;
        let lanes = [1, 1, 1, 1, 1, 2, 4][size as usize];
        let cb = |r: u64, slot: u64, word: u64| {
            0x4c98_0000_0007_0000 | 15 << 39 | slot << 34 | word << 20 | r
        };
        let sts = |r: u64, off: u64| 0xef5c_0000_0007_ff00 | off << 20 | r;
        let ldg = |r: u64, base: u64, off: u64, sz: u64| {
            0xeed0_2000_0007_0000 | sz << 48 | off << 20 | base << 8 | r
        };
        let drain = |mut ops: Vec<u64>| {
            for k in 0..lanes {
                ops.push(sts(4 + k, k * 4));
            }
            maxwell(ops)
        };
        add(
            "direct",
            drain(vec![
                cb(0, bank, descriptor),
                cb(1, bank, descriptor + 1),
                ldg(4, 0, offset, size),
            ]),
            false,
        )?;
        add("amp_typed", ampere(descriptor, offset, size), true)?;
        add("amp_raw", ampere(raw, offset, size), true)?;

        // One conditional branch selects a different low/high pointer pair.
        // Vary the second branch between a second descriptor and an untraced
        // raw pointer, forcing a helper with a physical-address miss path.
        for (name, other) in [("phi", descriptor + 4), ("mixed", raw)] {
            let mut code = vec![
                0xf0c8_0000_0007_0008 | 0x21 << 20,
                0x3660_0000_0007_0807 | 7 << 39 | 5 << 49,
                0xe240_0000_0000_000f | 40 << 20,
                cb(0, 0, descriptor),
                cb(1, 0, descriptor + 1),
                0xe240_0000_0007_000f | 24 << 20,
                cb(0, 0, other),
                cb(1, 0, other + 1),
            ];
            code.push(ldg(4, 0, offset, size));
            add(name, drain(code), false)?;
        }

        // A 64-bit pointer loaded through a typed buffer subsequently drives
        // three raw loads. Repeated addresses can share one page lookup.
        let stride = if seed % 2 == 0 { 0 } else { 4 + seed * 4 };
        add(
            "pointer",
            maxwell(vec![
                cb(0, 0, descriptor),
                cb(1, 0, descriptor + 1),
                ldg(2, 0, offset, 5),
                ldg(4, 2, 0, 4),
                ldg(5, 2, stride, 4),
                ldg(6, 2, stride * 2, 4),
                sts(4, 0),
                sts(5, 4),
                sts(6, 8),
            ]),
            false,
        )?;

        // Preserve the first word's value through a local-memory spill.
        add(
            "spill",
            maxwell(vec![
                cb(0, 0, descriptor),
                cb(1, 0, descriptor + 1),
                0xef54_0000_0007_ff00 | (4 * seed) << 20,
                0xef44_0000_0007_ff02 | (4 * seed) << 20,
                ldg(4, 2, offset, 4),
                sts(4, 0),
            ]),
            false,
        )?;

        for (name, base) in [("atomic", descriptor), ("raw_atomic", raw)] {
            let atom = if seed % 2 == 0 {
                0xed01_0000_0007_0000
            } else {
                0xeef1_0000_0007_0000
            };
            add(
                name,
                maxwell(vec![
                    cb(0, 0, base),
                    cb(1, 0, base + 1),
                    0x0100_0000_0007_f004 | seed << 20,
                    0x0100_0000_0007_f005 | (seed + 1) << 20,
                    atom | offset << 28 | 4 << 20 | 8,
                    sts(8, seed * 4),
                ]),
                false,
            )?;
        }
    }
    Ok(jobs)
}

// Ignore unreachable helper declarations. The reference can instantiate a
// scalar variant before discovering all lanes of a vector access. Compare the
// reachable call sites, physical pointer conversions, and each atomic opcode.
fn operations(path: &Path) -> Result<BTreeMap<u32, usize>> {
    let bytes = fs::read(path)?;
    let (words, tail) = bytes.as_chunks::<4>();
    ensure!(tail.is_empty() && words.len() >= 5 && u32::from_le_bytes(words[0]) == 0x0723_0203);
    let mut body = &words[5..];
    let mut functions = BTreeMap::new();
    let mut entry = None;
    let mut current = 0;
    while let Some(&word) = body.first() {
        let tag = u32::from_le_bytes(word);
        let count = (tag >> 16) as usize;
        ensure!((1..=body.len()).contains(&count));
        let (inst, rest) = body.split_at(count);
        body = rest;
        let op = tag & 0xffff;
        match op {
            15 if count >= 4 => entry = Some(u32::from_le_bytes(inst[2])),
            54 if count == 5 => {
                current = u32::from_le_bytes(inst[2]);
                ensure!(functions.insert(current, Vec::new()).is_none());
            }
            56 => current = 0,
            57 | 120 | 227..=242 => {
                let destination = if op == 57 {
                    Some(u32::from_le_bytes(*inst.get(3).context("Truncated call")?))
                } else {
                    None
                };
                functions
                    .get_mut(&current)
                    .context("Instruction outside function")?
                    .push((op, destination));
            }
            _ => {}
        }
    }
    let mut result = BTreeMap::new();
    let mut pending = vec![entry.context("Missing entry point")?];
    let mut visited = HashSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        for &(op, target) in functions.get(&id).context("Undefined function")? {
            *result.entry(op).or_default() += 1;
            pending.extend(target);
        }
    }
    Ok(result)
}

#[test]
#[ignore = "requires DMSH_XLATE_REFERENCE pointing to the pinned translator executable"]
fn global_accesses_match_reference() -> Result<()> {
    let exe = env::var_os("DMSH_XLATE_REFERENCE").context("DMSH_XLATE_REFERENCE")?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let jobs = fixtures(dir)?;
    let batch = dir.join("jobs.json");
    fs::write(&batch, serde_json::to_vec(&jobs)?)?;
    let reference = dir.join("reference");
    let native = dir.join("native");
    let command = Command::new(exe).arg(&batch).arg(&reference).output()?;
    ensure!(
        command.status.success(),
        "Reference failed: {}",
        String::from_utf8_lossy(&command.stderr)
    );
    ensure!(crate::cli::batch(&batch, &native)? == ExitCode::SUCCESS);
    for job in &jobs {
        let key = job["key"].as_str().unwrap();
        let metadata = format!("{key}.res.json");
        let read = |dir: &Path| -> Result<Value> {
            Ok(serde_json::from_slice(&fs::read(dir.join(&metadata))?)?)
        };
        assert_eq!(read(&native)?, read(&reference)?, "{key}");
        let file = format!("{key}.spv");
        let (actual, expected) = (native.join(&file), reference.join(&file));
        assert_eq!(bindings(&actual)?, bindings(&expected)?, "{key}");
        assert_eq!(operations(&actual)?, operations(&expected)?, "{key}");
    }
    Ok(())
}
