//! Compare the complete serialized SPIR-V module and reflection for compute
//! programs with scalar, packed half, control flow and storage image operations.
#[path = "support/ryu.rs"]
mod ryu;
#[path = "../../translator/tests/support/spirv.rs"]
mod spirv;
mod support;

use anyhow::{Context, Result, ensure};
use ryu::{ampere, maxwell};
use serde_json::{Value, json};
use std::{collections::HashSet, fs, path::Path, process::Command};
use support::Harness;

// Full Ampere cross product of MUFU operation, signedness, shuffle mode
// and rounding mode. Also rotate the nine atomic and three half operations.
const ROUNDS: u32 = 8 * 2 * 4 * 4;

fn literals(i: u32) -> [u32; 3] {
    [
        0x3f65_4000 + i * 17,
        0x4055_0000 + i * 19,
        0x3e35_0000 + i * 23,
    ]
}

fn local_size(i: u32) -> [u32; 3] {
    [32, 1 + i % 8, 1 + i / 8 % 2]
}

fn sm50(i: u32) -> Vec<u8> {
    let [a, b, c] = literals(i).map(u64::from);
    let mufu = [0, 1, 2, 3, 4, 5, 8][i as usize % 7];
    let packed = [0x5d10_0000_0007_0405, 0x5d08_0000_0007_0405][i as usize % 2];
    let i = u64::from(i);
    let load = |r| 0x4c98_0000_0007_0000 | 15 << 39 | (3 + i % 10) << 34 | (i * 2 + r) << 20 | r;
    let mut code = Vec::new();
    maxwell(
        &mut code,
        &[
            // Load two adjacent uniform words. Keep all three FP32 literals live.
            load(0),
            load(1),
            0x0800_0000_0007_0002 | a << 20, // FADD32I
            0x1e00_0000_0007_0103 | b << 20, // FMUL32I
            0x0c00_0000_0007_0302 | c << 20, // FFMA32I
            0x5080_0000_0007_0204 | mufu << 20,
            packed | 3 << 20,                      // HADD2 or HMUL2
            0x5c08_0000_0007_0006 | 5 << 20,       // POPC
            0xef5c_0000_0007_ff04 | (4 * i) << 20, // STS
            0xef5c_0000_0007_ff06 | (4 * (i + 1)) << 20,
        ],
    );
    code
}

fn sm86(i: u32) -> Vec<u8> {
    let [a, b, c] = literals(i).map(u64::from);
    let mufu = [0, 1, 2, 3, 4, 5, 8, 9][i as usize % 8];
    let packed = [0x230, 0x232, 0x231][i as usize % 3];
    let i = u64::from(i);
    let signed = (i / 8) % 2;
    let shuffle_mode = (i / 16) % 4;
    let rounding = (i / 64) % 4;
    let mut code = Vec::new();
    let mut emit = |op: u64, dst: u64, ra: u64, rb: u64, hi: u64| {
        ampere(&mut code, op | dst << 16 | ra << 24 | rb << 32, hi);
    };
    // Read two local invocation coordinates, convert one signed and one
    // unsigned, then feed a scalar FADD, FMUL, FFMA and MUFU chain.
    emit(0x919, 0, 0, 0, 0x2100);
    emit(0x919, 1, 0, 0, 0x2200);
    emit(0x306, 2, 0, 0, 0x201000 | signed << 10);
    emit(0x306, 3, 0, 1, 0x201000 | (1 - signed) << 10);
    emit(0x821, 4, 2, a, 0);
    emit(0x820, 5, 3, b, 4 << 20);
    emit(0x223, 6, 2, 5, 4);
    emit(0x308, 7, 0, 6, mufu << 10);
    // Pack two half pairs, then HADD2, HMUL2 or HFMA2.
    emit(0x23e, 8, 4, 5, 0);
    emit(0x23e, 9, 6, 7, 0);
    emit(packed, 10, 8, 9, if packed == 0x231 { 8 } else { 0 });
    // Vary F2I rounding, then population count, bit reversal and SHFL mode.
    emit(0x305, 11, 0, 7, 0x201000 | signed << 8 | rounding << 14);
    emit(0x309, 12, 0, 11, 0);
    emit(0x301, 13, 0, 12, 0);
    let shuffle = 31 << 8 | (i % 31 + 1) << 21 | shuffle_mode << 26;
    emit(0xf89, 14, 13, shuffle, 7 << 17);
    // Predicate the branch on the ATOMS result after both barriers.
    emit(
        0x38c,
        15,
        255,
        14 | (2048 + 4 * i) << 8,
        (i % 9) << 23 | signed << 9,
    );
    emit(0x992, 0, 0, 0, 0);
    emit(0xb1d, 0, 0, 0, 0);
    let predicate = (i % 6 + 1) << 12 | 7 << 20 | 7 << 23 | signed << 9;
    emit(0x80c, 0, 15, i + 1, predicate);
    emit(0x947, 0, 0, 32, signed << 26);
    emit(0x224, 16, 0, 1, 14 | 7 << 17); // IMAD
    emit(0x947, 0, 0, 16, 7 << 23);
    emit(0x821, 16, 7, c, 0); // FADD
    // Store packed result and joined branch result in shared memory.
    emit(0x388, 0, 255, 10 | (4 * i) << 8, 0xc800);
    emit(0x388, 0, 255, 16 | (4 * (i + 1)) << 8, 0xc800);
    emit(0x94d, 0, 0, 0, 7 << 23);
    code
}

fn instructions(words: &[u32]) -> Result<Vec<(u32, &[u32])>> {
    ensure!(
        matches!(words, [0x0723_0203, 0x0001_0300, _, _, 0, ..]),
        "bad SPIR-V header"
    );
    let mut instructions = Vec::new();
    let mut body = &words[5..];
    while let Some(&head) = body.first() {
        let count = (head >> 16) as usize;
        ensure!(
            count > 0 && count <= body.len(),
            "invalid instruction length"
        );
        instructions.push((head & 0xffff, &body[1..count]));
        body = &body[count..];
    }
    Ok(instructions)
}

/// Check live operations independently of parity. Resolve the type and import
/// IDs in each module instead of assuming any particular ID allocation.
fn check_module(bytes: &[u8], i: u32, amp: bool) -> Result<()> {
    let (chunks, tail) = bytes.as_chunks::<4>();
    ensure!(tail.is_empty(), "incomplete word");
    let words: Vec<_> = chunks.iter().copied().map(u32::from_le_bytes).collect();
    let ops = instructions(&words)?;
    let id = |opcode: u32, operands: &[u32]| {
        ops.iter()
            .find_map(|&(op, args)| {
                let (&id, rest) = args.split_first()?;
                (op == opcode && rest == operands && (1..words[3]).contains(&id)).then_some(id)
            })
            .with_context(|| format!("missing definition {opcode} {operands:?}"))
    };
    let glsl = id(
        11,
        &[*b"GLSL", *b".std", *b".450", [0; 4]].map(u32::from_le_bytes),
    )?;
    let uint = id(21, &[32, 0])?;
    let int = id(21, &[32, 1])?;
    let full = id(22, &[32])?;
    let half = id(22, &[16])?;
    let pair = id(23, &[half, 2])?;
    // OpEntryPoint GLCompute "main" and its LocalSize execution mode.
    let [x, y, z] = local_size(i);
    let compute = ops.iter().any(|&(op, args)| match (op, args) {
        (15, [5, entry, name, 0, ..]) => {
            *name == u32::from_le_bytes(*b"main") && ops.contains(&(16, &[*entry, 17, x, y, z]))
        }
        _ => false,
    });
    ensure!(compute, "wrong compute entry or LocalSize");
    for bits in literals(i) {
        let found = ops.iter().any(|&(op, args)| {
            matches!((op, args), (43, [ty, _, value]) if *ty == full && *value == bits)
        });
        ensure!(found, "missing FP32 {bits:#x}");
    }
    // Count the inputs after result type and result ID. This also checks
    // variable-length argument lists for OpExtInst and atomic operations.
    let typed = |opcode, ty, inputs: usize| {
        ops.iter()
            .any(|&(op, args)| op == opcode && args.len() == 2 + inputs && args[0] == ty)
    };
    let ext = |ty, inst, inputs: usize| {
        ops.iter().any(|&(op, args)| {
            op == 12 && args.len() == 4 + inputs && args[0] == ty && args[2..4] == [glsl, inst]
        })
    };
    ensure!(
        typed(129, full, 2) && typed(133, full, 2) && ext(full, 50, 3),
        "scalar add, multiply and FMA"
    );
    let packed_op = if amp { i % 3 } else { i % 2 };
    let packed = match packed_op {
        0 => typed(129, pair, 2),
        1 => typed(133, pair, 2),
        _ => ext(pair, 50, 3),
    };
    ensure!(packed, "half2 arithmetic");
    // MUFU reciprocal uses OpFDiv. The others use GLSL.std.450 instructions.
    let mufu = if amp { i % 8 } else { i % 7 };
    let special = [14, 13, 29, 30, 0, 32, 31, 21][mufu as usize];
    ensure!(
        if special == 0 {
            typed(136, full, 2)
        } else {
            ext(full, special, 1)
        },
        "MUFU"
    );
    let has = |opcode| ops.iter().any(|&(op, _)| op == opcode);
    ensure!(
        has(62) && has(124) && typed(205, int, 1),
        "store, bitcast and population count"
    );
    if amp {
        let signed = (i / 8) % 2;
        let converted = if signed == 0 {
            typed(109, uint, 1)
        } else {
            typed(110, int, 1)
        };
        ensure!(
            converted && typed(111, full, 1) && typed(112, full, 1) && ext(uint, 58, 1),
            "signed, unsigned and packed conversions"
        );
        ensure!(
            typed(128, int, 2) && typed(132, int, 2) && typed(204, int, 1),
            "IMAD and bit reversal"
        );
        ensure!(
            ops.iter().filter(|(op, _)| *op == 55).count() == 4
                && typed(57, int, 5)
                && has(254)
                && typed(345, full, 3),
            "shuffle helper"
        );
        ensure!(
            has(224) && has(225) && ops.windows(2).any(|w| w[0].0 == 247 && w[1].0 == 250),
            "barriers and conditional"
        );
        // Increment/decrement lower to compare-exchange loops.
        let atomic = [
            234,
            237 - signed,
            239 - signed,
            230,
            230,
            240,
            241,
            242,
            229,
        ][i as usize % 9];
        ensure!(
            typed(atomic, uint, if atomic == 230 { 6 } else { 4 }) && has(246) == (atomic == 230),
            "atomic {atomic} and loop"
        );
    }
    Ok(())
}

fn translate(exe: &Path, root: &Path, out: &str, count: usize) -> Result<()> {
    let result = Command::new(exe)
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("CFFIXED_USER_HOME", root)
        .env("TMPDIR", root)
        .args(["jobs.json", out])
        .output()
        .with_context(|| format!("cannot run {}", exe.display()))?;
    ensure!(
        result.status.success()
            && result.stderr.is_empty()
            && result.stdout == format!("translated: {count} ok, 0 failed\n").as_bytes(),
        "{out} translator {}: {} {}",
        result.status,
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    ensure!(
        fs::read_dir(root.join(out))?.count() == 2 * count,
        "unexpected output count"
    );
    Ok(())
}

fn matching(root: &Path, file: &str) -> Result<Vec<u8>> {
    let read = |dir: &str| {
        fs::read(root.join(dir).join(file)).with_context(|| format!("cannot read {dir}/{file}"))
    };
    let expected = read("reference")?;
    let actual = read("installed")?;
    if file.ends_with(".spv") {
        spirv::compare(&expected, &actual).with_context(|| file.to_owned())?;
    } else if expected != actual {
        let offset = expected
            .iter()
            .zip(&actual)
            .take_while(|(a, b)| a == b)
            .count();
        anyhow::bail!(
            "{file} differs at byte {offset}, lengths {} and {}",
            expected.len(),
            actual.len()
        );
    }
    Ok(actual)
}

fn compare(reference: &Path, installed: &Path) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let mut jobs = Vec::new();
    let mut cases = Vec::new();
    let mut inputs = HashSet::new();
    for i in 0..ROUNDS {
        for (arch, code) in [("sm50", sm50(i)), ("sm86", sm86(i))] {
            let key = format!("{arch}_{i}");
            let file = format!("{key}.bin");
            fs::write(root.join(&file), &code)?;
            ensure!(inputs.insert(code), "duplicate input {key}");
            let mut job = json!({
                "key": key, "code": file, "stage": "cs", "local": local_size(i),
                "shared": 4096, "tex": {}, "img": {}, "debug": i % 2 != 0, "reduced": i % 3 != 0
            });
            if arch == "sm86" {
                job["arch"] = json!(arch);
            }
            jobs.push(job);
            cases.push((key, i, arch == "sm86"));
        }
    }
    fs::write(root.join("jobs.json"), serde_json::to_vec(&jobs)?)?;
    translate(reference, root, "reference", jobs.len())?;
    translate(installed, root, "installed", jobs.len())?;
    let mut distinct = HashSet::new();
    for (key, i, amp) in cases {
        let spv = matching(root, &format!("{key}.spv"))?;
        check_module(&spv, i, amp).with_context(|| key.clone())?;
        ensure!(distinct.insert(spv), "duplicate {key}");
        let meta: Value = serde_json::from_slice(&matching(root, &format!("{key}.res.json"))?)?;
        let uniforms = if amp {
            json!([])
        } else {
            json!([{"binding": 1, "slot": 3 + i % 10, "fixed": 8 * (i + 1)}])
        };
        ensure!(
            meta["key"] == key
                && meta["stage"] == "cs"
                && meta["notes"] == json!([])
                && meta["cbufs"] == uniforms,
            "{key} metadata"
        );
    }
    Ok(())
}

// Storage image encodings from the pinned InstTable. The returning
// atomic's result feeds another atomic so the merge cannot be optimized
// away. The wide operation deliberately emits the Metal rewrite marker.
fn surface(i: u32, case: usize) -> (Vec<u8>, &'static str) {
    let dim = match case {
        0 => 1,
        3 => 3 + i % 3,
        _ => i % 6,
    };
    let shape = ["1d", "buffer", "1darray", "2d", "2darray", "3d"][dim as usize];
    let address = (0x48 << 36) | (u64::from(dim) << 33) | (7 << 16);
    let mov = |r: u64, value: u32| 0x0100_0000_0007_f000 | (u64::from(value) << 20) | r;
    let mut body = vec![mov(0, i.wrapping_sub(64)), mov(1, i + 1)];
    if case == 0 {
        let word = address | 4 << 20 | 4;
        body.extend([0xeb18_0000_0000_0000 | word, 0xeb38_0000_0000_0100 | word]);
    } else {
        body.extend([mov(2, i / 3), mov(3, i + 17), mov(4, i + 29)]);
        let atomic = 0xea00_0000_0000_0000 | address;
        let operation = atomic | (3 << 20);
        if case == 3 {
            let mode = u64::from(1 + i % 2);
            body.push(operation | (mode << 29) | (2 << 51) | 255);
        } else {
            // SUATOM.MAX or SUATOM.CAS, followed by SUATOM.ADD.
            let mode = if case == 1 { 2 << 29 } else { 3 << 54 };
            body.push(operation | mode | 4);
            body.extend([mov(0, 0), mov(1, 0), mov(2, 0), atomic | (4 << 20) | 255]);
        }
    }
    let mut code = Vec::new();
    maxwell(&mut code, &body);
    (code, shape)
}

fn compare_images(reference: &Path, installed: &Path) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let mut jobs = Vec::new();
    let mut unique = HashSet::new();
    for i in 0..256 {
        for case in 0..4 {
            let (code, shape) = surface(i, case);
            let key = format!("surface_{case}_{i}");
            let file = format!("{key}.bin");
            fs::write(root.join(&file), &code)?;
            ensure!(unique.insert(code), "repeated image input {key}");
            jobs.push(json!({
                "key":key, "code":file, "stage":"cs", "local":local_size(i),
                "img":{"0":{"type":shape,"fmt":"R32Uint"}}, "debug":i%2 == 0
            }));
        }
    }
    fs::write(root.join("jobs.json"), serde_json::to_vec(&jobs)?)?;
    for (exe, dir) in [(reference, "reference"), (installed, "installed")] {
        translate(exe, root, dir, jobs.len())?;
    }
    for (n, job) in jobs.iter().enumerate() {
        let key = job["key"].as_str().unwrap();
        let bytes = matching(root, &format!("{key}.spv"))?;
        let (chunks, tail) = bytes.as_chunks::<4>();
        ensure!(tail.is_empty(), "{key} incomplete SPIR-V word");
        let words: Vec<_> = chunks.iter().copied().map(u32::from_le_bytes).collect();
        let ops = instructions(&words)?;
        let count = |opcode| ops.iter().filter(|(op, _)| *op == opcode).count();
        let meta: Value = serde_json::from_slice(&matching(root, &format!("{key}.res.json"))?)?;
        ensure!(
            meta["key"] == key
                && meta["images"]
                    .as_array()
                    .is_some_and(|images| !images.is_empty()),
            "{key} missing image"
        );
        match n % 4 {
            0 => ensure!(
                count(98) == 1 && count(99) == 1 && meta["images"][0]["tbx"] == 0,
                "{key} image bias"
            ),
            1 | 2 => {
                let first = if n % 4 == 1 { 239 } else { 230 };
                ensure!(
                    count(first) == 1 && count(234) == 1 && count(245) == 1 && count(250) >= 2,
                    "{key} guarded return"
                );
            }
            _ => {
                let marker = if (n / 4) % 2 == 0 { 237 } else { 239 };
                ensure!(
                    count(marker) == 2 && count(60) == 1 && count(245) == 0,
                    "{key} wide atomic marker"
                );
            }
        }
    }
    println!(
        "1,024 distinct buffer image, atomic return, compare-exchange and wide atomic programs matched"
    );
    Ok(())
}

#[test]
#[ignore = "requires setup and the pinned translator"]
fn compare_spv_generator() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-ryu", "dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"),
        (".feo-ryu-lock", "dm/gfx/tools/dmsh_chain.lock"),
    ])?;
    let reference = harness.translator(false);
    let installed = harness.translator(true);
    compare(&reference, &installed)?;
    compare_images(&reference, &installed)
}
