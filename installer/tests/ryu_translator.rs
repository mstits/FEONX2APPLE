//! Translate synthetic Maxwell and Ampere programs with both executables.
//! The expected metadata and execution models are independent of the baseline.
#[path = "support/ryu.rs"]
mod ryu;
#[path = "../../translator/tests/support/spirv.rs"]
mod spirv;
mod support;
use ryu::{ampere, maxwell};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::Path,
    process::{Command, Output},
};
use support::Harness;

const LANES: usize = 64;
// Architecture, stage and presence of live double arithmetic.
const CASES: [(&str, &str, bool); 6] = [
    ("sm50", "cs", false),
    ("sm50", "cs", true),
    ("sm86", "cs", false),
    ("sm50", "vs", false),
    ("sm50", "ps", false),
    ("sm86", "ps", false),
];

fn outputs(i: usize, sm86: bool) -> u32 {
    // Each of the eight render targets, with one to four components enabled.
    let target = i / 16 + if sm86 { 4 } else { 0 };
    ((1u32 << (1 + i % 4)) - 1) << (4 * target)
}

fn fixture(stage: &str, sm86: bool, fp64: bool, i: usize) -> Vec<u8> {
    let index = i as u64;
    let mut code = Vec::new();
    let bank = 3 + index % 11;
    // MOV R0, c[bank][index * 4].
    let load = 0x4c98_0000_0007_0000 | (15 << 39) | (bank << 34) | (index << 20);
    match (stage, sm86) {
        ("cs", false) if fp64 => {
            // DADD R4:R5, R0:R1, R2:R3 on distinct uniform pairs. Store
            // the high word to force the second translation pass on Metal.
            let mov = |r: u64| {
                0x4c98_0000_0007_0000 | (15 << 39) | (bank << 34) | ((index * 4 + r) << 20) | r
            };
            let add = 0x5c70_0000_0007_0004 | (2 << 20);
            let store = 0xef5c_0000_0007_ff05 | ((4 * index) << 20);
            maxwell(&mut code, &[mov(0), mov(1), mov(2), mov(3), add, store]);
        }
        ("cs", false) => {
            // A shared store keeps the constant-buffer load live.
            maxwell(
                &mut code,
                &[load, 0xef5c_0000_0007_ff00 | ((4 * index) << 20)],
            );
        }
        ("cs", true) => {
            // S2R R6, SR_TID.X followed by STS [RZ + offset], R6.
            ampere(&mut code, 0x919 | (6 << 16), 0x2100);
            ampere(
                &mut code,
                0x388 | (255 << 24) | (6 << 32) | ((4 * index) << 40),
                0xc800,
            );
        }
        ("vs", false) => {
            code.resize(80, 0);
            code[..4].copy_from_slice(&((1u32 << 10) | (3 << 5) | 3).to_le_bytes());
            // Export position.x and one component of a user varying.
            let store = |address: u64| 0xeff0_0000_0007_ff00 | address << 20;
            maxwell(&mut code, &[load, store(0x70), store(0x80 + 4 * index)]);
        }
        ("ps", _) => {
            code.resize(if sm86 { 128 } else { 80 }, 0);
            let version = if sm86 { 4 } else { 3 };
            code[..4].copy_from_slice(&((5u32 << 10) | (version << 5) | 2).to_le_bytes());
            code[24 + i % 16] = (1 + (i % 3) as u8) * 0x55;
            code[72..76].copy_from_slice(&outputs(i, sm86).to_le_bytes());
            // Four IPA reads sharing one interpolation qualifier.
            let first = 32 + 4 * (index % 16);
            if sm86 {
                for r in 0..4 {
                    ampere(&mut code, 0x326 | (r << 16) | (255 << 24), first + r);
                }
            } else {
                let reads: [u64; 4] = std::array::from_fn(|r| {
                    let r = r as u64;
                    0xe000_0000_0ff7_ff00 | r | ((first + r) << 30)
                });
                maxwell(&mut code, &reads);
            }
        }
        _ => unreachable!(),
    }
    if sm86 {
        ampere(&mut code, 0x94d, 7 << 23);
    }
    code
}

fn translate(exe: &Path, dir: &Path, batch: &str, output: &str) -> Result<Output> {
    Command::new(exe)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .current_dir(dir)
        .arg(batch)
        .arg(output)
        .output()
        .with_context(|| format!("Cannot run {}", exe.display()))
}

// Return the number of conditional branches that survived optimization.
fn check_spirv(spv: &[u8], stage: &str, index: usize) -> Result<usize> {
    ensure!(
        spv.len() >= 20 && spv.len().is_multiple_of(4),
        "Bad SPIR-V length"
    );
    let words = spv
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect::<Vec<_>>();
    ensure!(
        words[0] == 0x0723_0203 && words[3] > 0 && words[4] == 0,
        "Bad SPIR-V header"
    );
    let expected = match stage {
        "cs" => 5,
        "vs" => 0,
        "ps" => 4,
        _ => unreachable!(),
    };
    let mut entry = None;
    let mut local = false;
    let mut stores = 0;
    let mut branches = 0;
    let mut body = &words[5..];
    while let Some(&header) = body.first() {
        let n = (header >> 16) as usize;
        ensure!(n > 0 && n <= body.len(), "Bad SPIR-V instruction length");
        let op = &body[..n];
        match header & 0xffff {
            15 => {
                // OpEntryPoint
                ensure!(
                    n >= 4 && op[1] == expected && entry.is_none(),
                    "Wrong execution model"
                );
                entry = Some(op[2]);
            }
            16 if n >= 3 && op[2] == 17 => {
                // OpExecutionMode LocalSize
                ensure!(
                    entry == Some(op[1]) && op[3..] == [index as u32 + 1, 1, 1],
                    "Wrong threadgroup"
                );
                local = true;
            }
            22 if n == 3 => ensure!(op[2] != 64, "Unlowered OpTypeFloat 64"),
            62 => stores += 1,    // OpStore
            250 => branches += 1, // OpBranchConditional
            _ => {}
        }
        body = &body[n..];
    }
    ensure!(
        entry.is_some() && stores > 0 && local == (stage == "cs"),
        "Missing shader work"
    );
    Ok(branches)
}

fn translator_harness() -> Result<Harness> {
    Harness::load(&[
        (".feo-ryu", "dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"),
        (".feo-ryu-lock", "dm/gfx/tools/dmsh_chain.lock"),
    ])
}

fn compare_batch(harness: &Harness, root: &Path, jobs: &[Value]) -> Result<()> {
    fs::write(root.join("jobs.json"), serde_json::to_vec(jobs)?)?;
    let mut reference = None;
    for (installed, out) in [(false, "old"), (true, "new")] {
        let result = translate(&harness.translator(installed), root, "jobs.json", out)?;
        ensure!(
            result.status.success() && result.stderr.is_empty(),
            "{out} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        ensure!(
            String::from_utf8_lossy(&result.stdout).trim()
                == format!("translated: {} ok, 0 failed", jobs.len()),
            "Bad {out} count"
        );
        ensure!(
            fs::read_dir(root.join(out))?.count() == jobs.len() * 2,
            "Unexpected {out} outputs"
        );
        if let Some(previous) = &reference {
            ensure!(previous == &result.stdout, "Translator output changed");
        }
        reference = Some(result.stdout);
    }
    // Re-run in a fresh process. Both the serialized module and metadata
    // must be byte-stable, even with different worker scheduling.
    let repeat = translate(&harness.translator(true), root, "jobs.json", "repeat")?;
    ensure!(
        repeat.status.success() && repeat.stderr.is_empty() && Some(repeat.stdout) == reference,
        "Repeat translation failed"
    );
    ensure!(fs::read_dir(root.join("repeat"))?.count() == 2 * jobs.len());
    for entry in fs::read_dir(root.join("new"))? {
        let entry = entry?;
        ensure!(
            fs::read(entry.path())? == fs::read(root.join("repeat").join(entry.file_name()))?,
            "Non-deterministic translation of {:?}",
            entry.file_name()
        );
    }
    Ok(())
}

fn matching_output(root: &Path, key: &str, suffix: &str) -> Result<Vec<u8>> {
    let file = format!("{key}.{suffix}");
    let bytes = fs::read(root.join("new").join(&file))?;
    let expected = fs::read(root.join("old").join(&file))?;
    if suffix == "spv" {
        spirv::compare(&expected, &bytes).with_context(|| file.clone())?;
    } else {
        ensure!(bytes == expected, "Translated {file} changed");
    }
    Ok(bytes)
}

fn synthetic_jobs(root: &Path) -> Result<Vec<Value>> {
    let mut jobs = Vec::new();
    let mut inputs = HashSet::new();
    for (arch, stage, fp64) in CASES {
        for i in 0..LANES {
            let tag = if fp64 { "_fp64" } else { "" };
            let key = format!("{arch}_{stage}{tag}_{i}");
            let path = format!("{key}.bin");
            let bytes = fixture(stage, arch == "sm86", fp64, i);
            fs::write(root.join(&path), &bytes)?;
            ensure!(inputs.insert(bytes), "Duplicated synthetic shader {key}");
            let mut job = json!({"key": key, "code":path, "stage":stage,
                "attr":{}, "fout":{}, "tex":{}, "img":{},
                "debug":i%2!=0, "reduced":i%3==2, "local":[i+1,1,1], "shared":4096});
            if arch == "sm86" {
                job["arch"] = json!(arch);
            }
            if stage == "ps" {
                job["early_fragment_tests"] = json!(i % 5 == 0);
            }
            jobs.push(job);
        }
    }
    Ok(jobs)
}

// Include process startup and file output. Rotate programs from every
// case and alternate which translator runs first to reduce ordering bias.
#[test]
#[ignore = "requires setup and the pinned translator, run on an idle Mac for timing"]
fn measure_translator_batches() -> Result<()> {
    const PAIRS: usize = 200;
    const WARMUP: usize = 2;
    let harness = translator_harness()?;
    harness.check_revision()?;
    // A previous installation is an optional local benchmark baseline.
    // All correctness tests above and below still compare with the engine pin.
    let width = std::env::var_os("FEO_BENCH_PER_CLASS")
        .map(|n| n.to_string_lossy().parse::<usize>())
        .transpose()?
        .unwrap_or(2);
    ensure!(
        (1..=LANES).contains(&width),
        "Expected 1..={LANES} programs per class"
    );
    let (baseline, label) = if let Some(saved) = std::env::var_os("FEO_BENCH_RUNTIME") {
        use sha2::{Digest, Sha256};
        use std::fmt::Write;
        let saved = Path::new(&saved).canonicalize()?;
        let path = saved.join("dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate");
        ensure!(
            path.symlink_metadata()?.is_file(),
            "Invalid previous translator"
        );
        ensure!(path != harness.translator(true), "Identical runtime paths");
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(fs::read(&path)?) {
            write!(digest, "{byte:02x}")?;
        }
        ensure!(
            fs::read_to_string(saved.join(".feo-ryu"))?.trim() == digest,
            "Previous translator digest mismatch"
        );
        (path, "previous")
    } else {
        (harness.translator(false), "pinned")
    };
    let executables = [baseline, harness.translator(true)];
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let jobs = synthetic_jobs(root)?;
    let mut times = [Vec::with_capacity(PAIRS), Vec::with_capacity(PAIRS)];
    for trial in 0..PAIRS + WARMUP {
        let mut batch = Vec::with_capacity(CASES.len() * width);
        for group in 0..CASES.len() {
            let first = trial * (5 + 2 * group) + group * (trial / LANES + 7);
            for offset in 0..width {
                batch.push(&jobs[group * LANES + (first + offset) % LANES]);
            }
        }
        fs::write(root.join("batch.json"), serde_json::to_vec(&batch)?)?;
        let expected = format!("translated: {} ok, 0 failed\n", batch.len());
        for i in [trial % 2, 1 - trial % 2] {
            let output = ["old", "new"][i];
            let start = std::time::Instant::now();
            let result = translate(&executables[i], root, "batch.json", output)?;
            let elapsed = start.elapsed().as_secs_f64();
            ensure!(
                result.status.success()
                    && result.stderr.is_empty()
                    && result.stdout == expected.as_bytes(),
                "Failed {output} translation on trial {trial}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            ensure!(fs::read_dir(root.join(output))?.count() == 2 * batch.len());
            if trial >= WARMUP {
                times[i].push(elapsed);
            }
        }
        for job in batch {
            let key = job["key"]
                .as_str()
                .context("Missing synthetic shader key")?;
            matching_output(root, key, "spv")?;
            matching_output(root, key, "res.json")?;
        }
        for output in ["old", "new"] {
            fs::remove_dir_all(root.join(output))?;
        }
    }
    for (label, mut samples) in [label, "installed"].into_iter().zip(times) {
        samples.sort_unstable_by(f64::total_cmp);
        let median = (samples[PAIRS / 2 - 1] + samples[PAIRS / 2]) * 500.;
        let total: f64 = samples.iter().sum();
        println!(
            "{label} {PAIRS} pairs, {} shaders each, median {median:.3} ms, total {total:.3} s",
            CASES.len() * width
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires setup and the pinned translator"]
fn compare_translators() -> Result<()> {
    let harness = translator_harness()?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let jobs = synthetic_jobs(root)?;
    compare_batch(&harness, root, &jobs)?;
    let mut generated = HashSet::new();
    for (n, job) in jobs.iter().enumerate() {
        let (arch, stage, fp64) = CASES[n / LANES];
        let i = n % LANES;
        let key = job["key"].as_str().unwrap();
        let spv = matching_output(root, key, "spv")?;
        check_spirv(&spv, stage, i).with_context(|| key.to_string())?;
        ensure!(generated.insert(spv), "Duplicate SPIR-V for {key}");
        let res: Value = serde_json::from_slice(&matching_output(root, key, "res.json")?)?;
        let notes = if fp64 {
            json!(["FP64 lowered to FP32 (DoubleToFloat)"])
        } else {
            json!([])
        };
        ensure!(
            res["key"] == key && res["stage"] == stage && res["notes"] == notes,
            "Bad resource header for {key}"
        );
        let mask = if stage == "ps" {
            outputs(i, arch == "sm86") as i32
        } else {
            0
        };
        ensure!(
            res["frag_out_map"] == mask,
            "Bad render target mask for {key}"
        );
        if arch == "sm50" && stage != "ps" {
            let bytes = if fp64 { 16 } else { 4 };
            ensure!(
                res["cbufs"] == json!([{"binding":1,"slot":3+i%11,"fixed":bytes*(i+1)}]),
                "Bad constant binding for {key}"
            );
        }
    }

    // Failures within a batch must be reported once, leave no outputs for
    // the failed jobs, and allow the next valid job to complete.
    fs::write(root.join("short.bin"), [0u8; 32])?;
    let mut short = jobs.last().unwrap().clone();
    short["key"] = json!("short");
    short["code"] = json!("short.bin");
    let mut missing = jobs[0].clone();
    missing["key"] = json!("missing");
    missing["code"] = json!("absent.bin");
    let mut invalid = jobs[0].clone();
    invalid["key"] = json!("invalid");
    invalid["debug"] = json!("not a boolean");
    let batch = [short, missing, invalid, jobs[0].clone()];
    fs::write(root.join("mixed.json"), serde_json::to_vec(&batch)?)?;
    let mut errors = None;
    for (installed, out) in [(false, "old_errors"), (true, "new_errors")] {
        let result = translate(&harness.translator(installed), root, "mixed.json", out)?;
        ensure!(
            result.status.code() == Some(1) && result.stdout == b"translated: 1 ok, 3 failed\n",
            "Unexpected mixed batch status"
        );
        let stderr = String::from_utf8(result.stderr)?;
        ensure!(
            stderr.lines().count() == 3
                && stderr
                    .lines()
                    .zip(["short", "missing", "invalid"])
                    .all(|(s, k)| s.starts_with(&format!("[RED] {k}: "))),
            "Unexpected errors {stderr}"
        );
        if let Some(prev) = &errors {
            ensure!(
                prev == &stderr,
                "Diagnostics changed from {prev} to {stderr}"
            );
        }
        errors = Some(stderr);
        let dir = root.join(out);
        ensure!(
            fs::read_dir(&dir)?.count() == 2,
            "Invalid shader left a partial result"
        );
        for suffix in ["spv", "res.json"] {
            let file = format!("sm50_cs_0.{suffix}");
            ensure!(
                fs::read(dir.join(&file))?
                    == fs::read(root.join(if installed { "new" } else { "old" }).join(&file))?,
                "Recovery failed for {file}"
            );
        }
    }
    println!(
        "{} distinct Maxwell and Ampere programs matched, including SPIR-V, resources and mixed batch diagnostics",
        jobs.len()
    );
    Ok(())
}

// Split handles use one texture word and different sampler words. TXQ.B
// cannot learn the shape from its own binding. A matching TEX.B supplies
// the shape, while no sample or conflicting shapes require metadata.
fn query_fixture(i: usize, typed: bool, dim: u64) -> Vec<u8> {
    let texture = 0x168 + 8 * (i as u64 % 128);
    let mov = |r: u64| 0x0100_0000_0007_f000 | r;
    let store = |r: u64| 0xef5c_0000_0007_ff00 | r | ((4 * r) << 20);
    let handle = |rd: u64, sampler: u64| {
        let offset = 0x568 + 8 * ((i as u64 + sampler) % 128);
        [
            0xef94_0020_0007_ff0a | (texture << 20), // LDC R10, c[2][texture]
            0xef94_0020_0007_ff0b | (offset << 20),  // LDC R11, c[2][sampler]
            0x5c40_0200_00b7_0a00 | rd,              // LOP.OR Rd, R10, R11
        ]
    };
    let mut body = vec![mov(0), mov(1), mov(2), mov(5)];
    let query = |body: &mut Vec<u64>| {
        body.extend(handle(4, 0));
        body.extend([0xdf50_0000_8047_0408, store(8)]); // TXQ.B width
    };
    let sample = |body: &mut Vec<u64>, dim: u64, sampler| {
        body.extend(handle(6, sampler));
        body.extend([0xde80_0020_8067_0009 | (dim << 28), store(9)]); // TEX.B.LZ
    };
    if i < 128 {
        query(&mut body);
    }
    if typed || i >= 128 {
        sample(&mut body, dim, 1);
    }
    if !typed && i >= 128 {
        sample(&mut body, if dim == 6 { 4 } else { 6 }, 2);
    }
    if i >= 128 {
        query(&mut body);
    }
    let mut code = Vec::new();
    maxwell(&mut code, &body);
    code
}

#[test]
#[ignore = "requires setup and the pinned translator"]
fn compare_texture_queries() -> Result<()> {
    let harness = translator_harness()?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let mut jobs = Vec::new();
    let mut inputs = HashSet::new();
    // Maxwell TexDim -> SamplerType for 2D array, 3D and cube textures.
    let shapes = [(3, 259), (4, 4), (6, 5)];
    for i in 0..256 {
        for typed in [false, true] {
            let key = format!("txq_{i}_{typed}");
            let path = format!("{key}.bin");
            let bytes = query_fixture(i, typed, shapes[i % 3].0);
            fs::write(root.join(&path), &bytes)?;
            ensure!(inputs.insert(bytes), "Duplicated query shader {key}");
            jobs.push(
                json!({"key":key, "code":path, "stage":"cs", "tex":{}, "img":{},
                "local":[i+1,1,1], "shared":4096, "debug":i%2!=0}),
            );
        }
    }
    compare_batch(&harness, root, &jobs)?;
    for (n, job) in jobs.iter().enumerate() {
        let i = n / 2;
        let slot = 128 + i % 128;
        let key = job["key"].as_str().unwrap();
        let spv = matching_output(root, key, "spv")?;
        check_spirv(&spv, "cs", i).with_context(|| key.to_string())?;
        let res: Value = serde_json::from_slice(&matching_output(root, key, "res.json")?)?;
        let notes = res["notes"].as_array().context("Missing query notes")?;
        let textures = res["textures"]
            .as_array()
            .context("Missing query bindings")?;
        let marker = format!("nvn_texq_{slot}");
        let meta = spv.windows(marker.len()).any(|w| w == marker.as_bytes());
        ensure!(notes.len() == 1, "Unexpected notes for {key}: {notes:?}");
        let note = notes[0].as_str().context("Missing query note")?;
        if n % 2 == 1 {
            let expected = shapes[i % 3].1;
            ensure!(
                !meta
                    && note.contains(&format!("texture slot {slot}:"))
                    && note.ends_with("from the shader's other instructions")
                    && textures.len() == 2
                    && textures.iter().all(|t| t["type"] == expected),
                "Typed query failed for {key}: {res}"
            );
        } else {
            ensure!(
                meta && note.ends_with(&format!("per-slot descriptor metadata ({marker})"))
                    && textures.len() == if i < 128 { 0 } else { 2 },
                "Metadata query failed for {key}: {res}"
            );
        }
    }
    println!(
        "256 paired texture and metadata queries matched, including conflicting sampler shapes"
    );
    Ok(())
}

// Force the managed bridge to pin a heap array and consume many returned
// rows. Direct TXQ depth reads cover combined, image and separate slots.
#[test]
#[ignore = "requires setup and the pinned translator"]
fn compare_wide_query_batch() -> Result<()> {
    let harness = translator_harness()?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let slots = (0..40).chain(128..153);
    let mut body = vec![0x0100_0000_0007_f005]; // MOV32I R5, 0
    for slot in slots.clone().rev() {
        let offset = if slot < 40 {
            0x20 + 8 * slot
        } else {
            0x168 + 8 * (slot - 128)
        };
        body.push(0xdf48_0002_0047_0508 | ((offset / 4) << 36));
        body.push(0xef5c_0000_0007_ff08 | ((4 * slot) << 20));
    }
    let mut code = Vec::new();
    maxwell(&mut code, &body);
    fs::write(root.join("wide.bin"), code)?;
    let job = json!({"key":"wide","code":"wide.bin","stage":"cs","local":[1,1,1],
                     "shared":4096,"tex":{},"img":{},"debug":true});
    compare_batch(&harness, root, &[job])?;
    let spv = matching_output(root, "wide", "spv")?;
    check_spirv(&spv, "cs", 0)?;
    let res: Value = serde_json::from_slice(&matching_output(root, "wide", "res.json")?)?;
    let notes = res["notes"].as_array().context("Missing query notes")?;
    ensure!(
        res["textures"] == json!([]) && notes.len() == 65,
        "Invalid wide query results: {res}"
    );
    for slot in slots {
        let marker = format!("nvn_texq_{slot}");
        let name = format!("{marker}\0");
        ensure!(
            spv.windows(name.len()).any(|w| w == name.as_bytes())
                && notes
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|n| n.ends_with(&format!("({marker})"))),
            "Missing metadata for slot {slot}"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogicCase {
    Maxwell,
    Ampere,
    Conditional,
    Constant,
}

fn logic_fixture(case: LogicCase, lut: u64) -> Vec<u8> {
    // Evaluate LOP3.LUT(x, y, z) on the three thread coordinates.
    let mut code = Vec::new();
    let offset = 4 * lut;
    if case == LogicCase::Maxwell {
        let s2r = |r: u64| 0xf0c8_0000_0007_0000 | ((0x21 + r) << 20) | r;
        maxwell(
            &mut code,
            &[
                s2r(0),
                s2r(1),
                s2r(2),
                0x5be7_0000_0007_0003 | 1 << 20 | lut << 28 | 2 << 39,
                0xef5c_0000_0007_ff03 | offset << 20,
            ],
        );
        return code;
    }

    for r in 0..3 {
        ampere(&mut code, 0x919 | r << 16, (0x21 + r) << 8);
    }
    // P0 = (R3 != 0) AND PT for a data-dependent condition, OR PT
    // for a known true condition. Disable the predicate for a direct store.
    let predicate = match case {
        LogicCase::Ampere => 7 << 17,
        LogicCase::Conditional => 1 << 16,
        LogicCase::Constant => 0,
        LogicCase::Maxwell => unreachable!(),
    };
    ampere(
        &mut code,
        0x212 | 3 << 16 | 1 << 32,
        2 | lut << 8 | predicate | 7 << 23,
    );
    let source = if case == LogicCase::Ampere {
        3
    } else {
        // Alternate P0 and !P0. Both paths define R4 before the store.
        ampere(&mut code, 0x947 | 32 << 32, (lut & 1) << 26);
        ampere(&mut code, 0x802 | 4 << 16 | (0x3456 + lut) << 32, 0xf00);
        ampere(&mut code, 0x947 | 16 << 32, 7 << 23);
        ampere(&mut code, 0x802 | 4 << 16 | (0x1234 + lut) << 32, 0xf00);
        4
    };
    ampere(
        &mut code,
        0x388 | 255 << 24 | source << 32 | offset << 40,
        0xc800,
    );
    ampere(&mut code, 0x94d, 7 << 23);
    code
}

#[test]
#[ignore = "requires setup and the pinned translator"]
fn compare_logic_and_branches() -> Result<()> {
    let harness = translator_harness()?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let mut jobs = Vec::new();
    let mut inputs = HashSet::new();
    let cases = [
        LogicCase::Maxwell,
        LogicCase::Ampere,
        LogicCase::Conditional,
        LogicCase::Constant,
    ];
    for case in cases {
        for lut in 0..256 {
            let key = format!("lut_{case:?}_{lut}");
            let path = format!("{key}.bin");
            let code = logic_fixture(case, lut);
            fs::write(root.join(&path), &code)?;
            ensure!(inputs.insert(code), "Duplicate logic shader {key}");
            let mut job = json!({
                "key": key, "code": path, "stage": "cs", "local": [lut + 1, 1, 1],
                "shared": 4096, "tex": {}, "img": {}, "debug": lut % 3 == 1
            });
            if case != LogicCase::Maxwell {
                job["arch"] = json!("sm86");
            }
            jobs.push(job);
        }
    }
    compare_batch(&harness, root, &jobs)?;
    for (n, job) in jobs.iter().enumerate() {
        let key = job["key"].as_str().unwrap();
        let spv = matching_output(root, key, "spv")?;
        let lut = n % 256;
        let branches = check_spirv(&spv, "cs", lut).with_context(|| key.to_string())?;
        // Zero and 0xff are constant truth tables even with the AND PT form.
        let conditional = cases[n / 256] == LogicCase::Conditional && !matches!(lut, 0 | 255);
        ensure!(
            branches == usize::from(conditional),
            "Unexpected branch count {branches} for {key}"
        );
        let res: Value = serde_json::from_slice(&matching_output(root, key, "res.json")?)?;
        ensure!(
            res["key"] == key && res["stage"] == "cs" && res["notes"] == json!([]),
            "Unexpected logic resources {res}"
        );
    }
    println!("All 512 Maxwell and Ampere LOP3 tables and 512 Ampere branch programs matched");
    Ok(())
}
