//! Exercise packed half min/max through decoding, optimization and SPIR-V
//! emission. The paired generators must agree on the complete modules and
//! reflection, including the signed-zero fixup and optional NaN selection.
#[allow(dead_code)]
#[path = "support/ryu.rs"]
mod ryu;
#[path = "../../translator/tests/support/spirv.rs"]
mod spirv;
mod support;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{collections::HashSet, fs, path::Path, process::Command};
use support::Harness;

const CASES: u64 = 256;

fn compute(i: u64) -> Vec<u8> {
    let mut code = Vec::new();
    let mut emit = |opcode: u64, dst: u64, a: u64, b: u64, hi: u64| {
        ryu::ampere(&mut code, opcode | dst << 16 | a << 24 | b << 32, hi);
    };
    // Use two independent thread coordinates and predicate P0 from
    // ISETP. The min/max selector cycles through PT, !PT, P0 and !P0.
    emit(0x919, 0, 0, 0, 0x2100);
    emit(0x919, 1, 0, 0, 0x2200);
    emit(0x80c, 0, 0, i % 32, 7 << 20 | 7 << 23 | 2 << 12);
    let swizzle = |value: u64| [0u64, 2, 3][(value % 3) as usize];
    let pred = if i & 2 == 0 { 7 } else { 0 };
    let modifiers = pred << 23
        | (i & 1) << 26
        | ((i >> 2) & 1) << 17
        | swizzle(i / 8) << 10
        | ((i >> 5) & 3) << 8;
    let b = 1 | swizzle(i / 24) << 28 | ((i >> 6) & 3) << 30;
    emit(0x240, 2, 0, b, modifiers); // HMNMX2, including .NAN and lane modifiers
    emit(0x388, 255, 255, 2 | (i * 4) << 8, 0xc800); // STS
    emit(0x94d, 0, 0, 0, 0); // EXIT
    code
}

fn check_module(bytes: &[u8], i: u64) -> Result<()> {
    let (words, tail) = bytes.as_chunks::<4>();
    let words: Vec<_> = words.iter().copied().map(u32::from_le_bytes).collect();
    ensure!(
        tail.is_empty() && matches!(&words[..], [0x0723_0203, _, _, _, _, ..]),
        "invalid module"
    );
    let mut code = &words[5..];
    let (mut half, mut vector) = (None, None);
    let (mut min, mut max) = (false, false);
    let (mut shift, mut equal, mut nan) = (false, false, 0);
    while let Some(&head) = code.first() {
        let count = (head >> 16) as usize;
        ensure!((1..=code.len()).contains(&count), "invalid instruction");
        match (head & 0xffff, &code[1..count]) {
            (22, [id, 16]) => half = Some(*id),
            (23, [id, component, 2]) if Some(*component) == half => vector = Some(*id),
            (12, [ty, _, _, inst, _, _]) if Some(*ty) == vector => {
                min |= *inst == 79; // GLSL.std.450 NMin
                max |= *inst == 80; // GLSL.std.450 NMax
            }
            (196, _) => shift = true,
            (170, _) => equal = true,
            (156, _) => nan += 1,
            _ => {}
        }
        code = &code[count..];
    }
    let expected = match i % 4 {
        0 => (true, false),
        1 => (false, true),
        _ => (true, true),
    };
    ensure!((min, max) == expected, "wrong half2 predicate");
    ensure!(shift && equal, "missing signed-zero test");
    ensure!(nan == if i & 4 != 0 { 2 } else { 0 }, "wrong NaN handling");
    Ok(())
}

fn compare(pin: &Path, staged: &Path) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let mut jobs = Vec::new();
    for i in 0..CASES {
        let key = format!("half{i}");
        let file = format!("{key}.bin");
        fs::write(root.join(&file), compute(i))?;
        jobs.push(json!({
            "key": key, "code": file, "stage": "cs", "arch": "sm86",
            "local": [32, 1 + i % 8, 1 + i / 8 % 2], "shared": 4096,
            "tex": {}, "img": {}, "reduced": !i.is_multiple_of(3)
        }));
    }
    fs::write(root.join("jobs.json"), serde_json::to_vec(&jobs)?)?;
    for (exe, dir) in [(pin, "pin"), (staged, "staged")] {
        let output = Command::new(exe)
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("CFFIXED_USER_HOME", root)
            .env("TMPDIR", root)
            .args(["jobs.json", dir])
            .output()?;
        ensure!(
            output.status.success()
                && output.stderr.is_empty()
                && output.stdout == format!("translated: {CASES} ok, 0 failed\n").as_bytes(),
            "{dir} translator failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        ensure!(
            fs::read_dir(root.join(dir))?.count() == jobs.len() * 2,
            "unexpected outputs"
        );
    }
    let mut distinct = HashSet::new();
    for i in 0..CASES {
        for suffix in ["spv", "res.json"] {
            let file = format!("half{i}.{suffix}");
            let actual = fs::read(root.join("staged").join(&file))?;
            let old = fs::read(root.join("pin").join(&file))?;
            if suffix == "spv" {
                spirv::compare(&old, &actual).with_context(|| file.clone())?;
                check_module(&actual, i).with_context(|| file.clone())?;
                ensure!(distinct.insert(actual), "duplicate {file}");
            } else {
                ensure!(old == actual, "{file} differs");
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires setup and the pinned translator"]
fn compare_half2_minmax() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-ryu", "dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"),
        (".feo-ryu-lock", "dm/gfx/tools/dmsh_chain.lock"),
    ])?;
    compare(&harness.translator(false), &harness.translator(true))
}
