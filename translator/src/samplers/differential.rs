// SPDX-License-Identifier: MIT
//! Compare the full CLI against a separately supplied reference translator.
//! Exercise indirect descriptors, pooled dimension queries and gathers whose
//! signed texel offsets come from uniforms.

use crate::resources::differential::{bindings, maxwell};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::Path,
    process::{Command, ExitCode},
};

fn jobs(directory: &Path) -> Result<Vec<Value>> {
    let mut jobs = Vec::with_capacity(7 * 256);
    for i in 0..256_u64 {
        let mask = 1 + (i * 7) % 15;
        let mut add = |name: &str, mut words: Vec<u64>, tex: Value| -> Result<()> {
            // STS keeps all selected return channels live.
            for n in 0..u64::from(mask.count_ones()) {
                words.push(0xef5c_0000_0007_ff00 | (8 + n) | (4 * (i + n)) << 20);
            }
            let key = format!("{name}_{i}");
            let file = directory.join(format!("{key}.bin"));
            fs::write(&file, maxwell(words))?;
            jobs.push(json!({
                "key": key, "code": file, "stage": "cs", "local": [i+1,1,1],
                "debug":i%2!=0, "shared":4096, "tex":tex,
            }));
            Ok(())
        };

        let word = |r: u64, bank: u64, index: u64| {
            0x4c98_0000_0007_0000u64 | (15u64 << 39) | (bank << 34) | (index << 20) | r
        };
        let uniform = |r: u64, component: u64| word(r, 3 + i % 14, i * 4 + component);
        let c2_indexed = |r: u64, offset: u64| 0xef94_0020_0007_0400u64 | (offset << 20) | r;
        let thread = |r: u64| 0xf0c8_0000_0217_0000u64 | r;
        let t = 8 + (i % 32) * 2;
        let s = 346 + (i * 61 % 128) * 2;
        let coords = [uniform(0, 0), uniform(1, 1)];
        let output = (mask << 31) | (1 << 29) | (6 << 20) | 8;
        let sample = 0xde80_0020_0007_0000 | output; // TEX.B.LZ
        let combine = 0x5c40_0200_00b7_0a06; // LOP.OR R6, R10, R11

        // TLD4.PTP. The static and LDC-indexed forms reserve different
        // operand slots for the handle and the two packed offset registers.
        let gather = 0xc800_0000_0007_0000 | (2 << 54) | (t << 36) | ((i % 4) << 56) | output;
        add(
            "gather",
            [coords.as_slice(), &[uniform(6, 2), uniform(7, 3), gather]].concat(),
            json!({}),
        )?;
        let indirect = 0xdec0_0000_0007_0000 | (2 << 36) | ((i % 4) << 38) | output;
        add(
            "gather_indexed",
            [
                coords.as_slice(),
                &[
                    thread(4),
                    c2_indexed(6, 0x20 + i * 8),
                    uniform(7, 2),
                    uniform(8, 3),
                    indirect,
                ],
            ]
            .concat(),
            json!({}),
        )?;

        // Indexed texture and fixed sampler, then both halves drawn from
        // the descriptor pool by a single runtime handle.
        add(
            "indexed",
            [
                coords.as_slice(),
                &[
                    thread(4),
                    c2_indexed(10, (i + 1) * 8),
                    word(11, 2, s),
                    combine,
                    sample,
                ],
            ]
            .concat(),
            json!({}),
        )?;
        add(
            "pool",
            [coords.as_slice(), &[thread(6), sample]].concat(),
            json!({}),
        )?;

        // TXQ.B dimensions and mip count. Metadata uses six words per
        // descriptor and a leading word containing the largest valid ID.
        let lod = 0x0100_0000_0007_f005 | ((i % 17) << 20);
        add(
            "query",
            vec![thread(4), lod, 0xdf50_0000_0047_0408 | (mask << 31)],
            json!({}),
        )?;

        // TLD.B, including an explicit 1D type that expands to a 2D
        // texture with a synthetic Y coordinate and explicit zero level.
        let ty = ["1d", "2d", "buffer"][i as usize % 3];
        add(
            "fetch",
            [
                coords.as_slice(),
                &[word(6, 2, t), 0xdd00_0000_0067_0008 | (mask << 31)],
            ]
            .concat(),
            json!({(i%32).to_string():ty}),
        )?;
        // Split fixed handles in reversed operand order.
        add(
            "reverse",
            [
                coords.as_slice(),
                &[
                    word(11, 2, 90 + (i * 17 % 128) * 2),
                    word(10, 2, s),
                    combine,
                    sample,
                ],
            ]
            .concat(),
            json!({}),
        )?;
    }
    Ok(jobs)
}

fn image_instructions(path: &Path) -> Result<Vec<u32>> {
    let data = fs::read(path)?;
    let (words, tail) = data.as_chunks::<4>();
    ensure!(tail.is_empty() && words.len() >= 5 && u32::from_le_bytes(words[0]) == 0x0723_0203);
    let mut body = &words[5..];
    let mut images = Vec::new();
    while let Some(&first) = body.first() {
        let tag = u32::from_le_bytes(first);
        let n = (tag >> 16) as usize;
        ensure!((1..=body.len()).contains(&n), "Invalid SPIR-V length");
        if let opcode @ 87..=107 = tag & 0xffff {
            images.push(opcode);
        }
        body = &body[n..];
    }
    Ok(images)
}

#[test]
#[ignore = "requires DMSH_XLATE_REFERENCE pointing to the pinned translator executable"]
fn texture_handles_gather_offsets_and_pool_queries_match_reference() -> Result<()> {
    let exe = env::var_os("DMSH_XLATE_REFERENCE").context("DMSH_XLATE_REFERENCE")?;
    let temp = tempfile::tempdir()?;
    let directory = temp.path();
    let jobs = jobs(directory)?;
    let batch = directory.join("jobs.json");
    fs::write(&batch, serde_json::to_vec(&jobs)?)?;
    let reference = directory.join("reference");
    let native = directory.join("native");
    let output = Command::new(exe).arg(&batch).arg(&reference).output()?;
    ensure!(
        output.status.success(),
        "Reference failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(crate::cli::batch(&batch, &native)? == ExitCode::SUCCESS);
    for job in &jobs {
        let key = job["key"].as_str().context("Missing job key")?;
        let json = |root: &Path| -> Result<Value> {
            Ok(serde_json::from_slice(&fs::read(
                root.join(format!("{key}.res.json")),
            )?)?)
        };
        assert_eq!(json(&reference)?, json(&native)?, "reflection for {key}");
        let old = reference.join(format!("{key}.spv"));
        let new = native.join(format!("{key}.spv"));
        assert_eq!(bindings(&old)?, bindings(&new)?, "bindings for {key}");
        let ops = image_instructions(&old)?;
        ensure!(
            !ops.is_empty() || key.starts_with("query_"),
            "No image work for {key}"
        );
        assert_eq!(ops, image_instructions(&new)?, "image operations for {key}");
    }
    Ok(())
}
