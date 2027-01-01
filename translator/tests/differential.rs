// SPDX-License-Identifier: MIT
//! Run independent CLI processes over a synthetic compute preamble. Only the
//! first global invocation resets the counter. Changing the guard or launch
//! shape must leave the reset in the shader.
#[path = "support/spirv.rs"]
mod spirv;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{env, fs, path::Path, process::Command};

const COUNT: usize = 256;

fn shader(index: usize, guard: u64) -> Vec<u8> {
    let shift = (index % 6 + 1) as u64;
    let slot = (index % 16) as u64;
    let word = (index + 13) as u64;
    let value = (index as u32).wrapping_mul(0x3141_5927);
    let base = 196 + slot * 4;
    let code = [
        0xf0c8_0000_0007_0000 | (0x21 << 20), // S2R TID.X
        0xf0c8_0000_0007_0001 | (0x25 << 20), // S2R CTAID.X
        0x3848_0000_0007_0101 | (shift << 20),
        0x5c10_0000_0007_0101,
        0x5b60_0000_0007_0107 | (255 << 20) | (guard << 49) | (7 << 39), // ISETP
        0x4c10_0000_0007_ff02 | (1 << 47) | (base << 20),
        0x4c10_0000_0007_ff03 | (1 << 43) | ((base + 1) << 20),
        0x0100_0000_0007_f004 | (u64::from(value) << 20),
        0xeedc_2000_0000_0204 | (word << 22), // @P0 STG.E
        0xe300_0000_0007_000f,
    ];
    let mut result = Vec::new();
    for part in code.chunks(3) {
        result.extend(0x001f_8000_fc00_07e0_u64.to_le_bytes());
        for i in 0..3 {
            result.extend(
                part.get(i)
                    .copied()
                    .unwrap_or(0x50b0_0000_0007_0f00)
                    .to_le_bytes(),
            );
        }
    }
    result
}

fn jobs(root: &Path) -> Result<Vec<Value>> {
    let mut jobs = Vec::new();
    for i in 0..COUNT {
        for case in 0..3 {
            let key = format!("reset_{case}_{i}");
            let code = format!("{key}.bin");
            let size = 1 << (i % 6 + 1);
            fs::write(root.join(&code), shader(i, if case == 1 { 5 } else { 2 }))?;
            jobs.push(json!({"key":key,"code":code,"stage":"cs","debug":i%2==0,
                "local":[size,if case==2 {2} else {1},1],"shared":4096}));
        }
    }
    fs::write(root.join("jobs.json"), serde_json::to_vec(&jobs)?)?;
    Ok(jobs)
}

fn run(exe: &Path, dir: &Path, name: &str) -> Result<()> {
    let result = Command::new(exe)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .args(["jobs.json", name])
        .output()?;
    ensure!(
        result.status.success() && result.stderr.is_empty(),
        "translation: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    ensure!(result.stdout == format!("translated: {} ok, 0 failed\n", COUNT * 3).as_bytes());
    ensure!(fs::read_dir(dir.join(name))?.count() == COUNT * 6);
    Ok(())
}

#[test]
fn reset_requires_the_complete_invocation_guard() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let jobs = jobs(root)?;
    let exe = Path::new(env!("CARGO_BIN_EXE_dmsh_xlate"));
    run(exe, root, "a")?;
    run(exe, root, "b")?;
    for (idx, job) in jobs.iter().enumerate() {
        let key = job["key"].as_str().unwrap();
        let i = idx / 3;
        for suffix in ["spv", "res.json"] {
            let path = format!("{key}.{suffix}");
            ensure!(
                fs::read(root.join("a").join(&path))? == fs::read(root.join("b").join(&path))?,
                "nondeterministic {path}"
            );
        }
        let res: Value =
            serde_json::from_slice(&fs::read(root.join("a").join(format!("{key}.res.json")))?)?;
        if idx.is_multiple_of(3) {
            let expected =
                json!([{"reg":i%16,"word":i+13,"value":(i as u32).wrapping_mul(0x3141_5927)}]);
            ensure!(res["first_store"] == expected, "wrong reset {key}: {res}");
        } else {
            ensure!(res.get("first_store").is_none(), "unguarded reset {key}");
        }
    }
    Ok(())
}

#[test]
#[ignore = "set DMSH_XLATE_REFERENCE to the pinned executable"]
fn resets_match_previous_translator() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let jobs = jobs(root)?;
    let reference = env::var_os("DMSH_XLATE_REFERENCE").context("Missing DMSH_XLATE_REFERENCE")?;
    run(&Path::new(&reference).canonicalize()?, root, "old")?;
    run(Path::new(env!("CARGO_BIN_EXE_dmsh_xlate")), root, "new")?;
    for job in &jobs {
        let key = job["key"].as_str().unwrap();
        let read = |dir: &str, ext: &str| fs::read(root.join(dir).join(format!("{key}.{ext}")));
        ensure!(
            read("old", "res.json")? == read("new", "res.json")?,
            "different reflection for {key}"
        );
        spirv::compare(&read("old", "spv")?, &read("new", "spv")?)
            .with_context(|| key.to_owned())?;
    }
    Ok(())
}
