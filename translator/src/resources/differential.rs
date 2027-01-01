// SPDX-License-Identifier: MIT
//! Compare resource reflection against a separately supplied translator.
//! Synthetic Maxwell and Ampere programs vary the bank, descriptor word, image handle
//! and texture dimension. Mixed cases also vary first-use binding order.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    path::Path,
    process::{Command, ExitCode},
};

pub(crate) fn maxwell(mut ops: Vec<u64>) -> Vec<u8> {
    ops.push(0xe300_0000_0007_000f); // EXIT
    ops.resize(ops.len().next_multiple_of(3), 0x50b0_0000_0007_0f00); // NOP
    let mut result = Vec::new();
    for group in ops.as_chunks::<3>().0 {
        result.extend(0x001f_8000_fc00_07e0_u64.to_le_bytes());
        for word in group {
            result.extend(word.to_le_bytes());
        }
    }
    result
}

// Ampere's handles use explicit bank and offset fields. The final STS
// keeps each fetch or image read live independently of optimizer settings.
fn ampere(
    i: u64,
    shape: &str,
    mut emit: impl FnMut(&str, Vec<u8>, Value) -> Result<()>,
) -> Result<()> {
    let lane = (0x919, 0x2100);
    let store = (0x388 | (255 << 24) | (8 << 32) | ((4 * i) << 40), 0xc800);
    let mask = 1 + i % 15;
    let mut add = |kind: &str, body: &[(u64, u64)], mut spec: Value| -> Result<()> {
        let mut code = Vec::new();
        for &(lo, hi) in body.iter().chain(&[(0x94d, 7 << 23)]) {
            code.extend((lo | (7 << 12)).to_le_bytes());
            code.extend((hi | 0x000f_ea00_0000_0000).to_le_bytes());
        }
        spec["arch"] = json!("sm86");
        emit(kind, code, spec)
    };
    let slot = i % 32;
    let handle = 8 + 2 * slot;
    let fetch = (
        0xb66 | (8 << 16) | (handle << 40) | (2 << 54),
        255 | (mask << 8) | (7 << 17) | (1 << 23),
    );
    let kind = if i & 32 != 0 { "buffer" } else { "2d" };
    add(
        "amp_fetch",
        &[lane, fetch, store],
        json!({"tex":{slot.to_string():kind}}),
    )?;

    let slot = 128 + i % 128;
    let handle = 90 + 2 * (slot - 128);
    let query = (
        0xb6f | (8 << 16) | (handle << 40) | (2 << 54),
        255 | (mask << 8),
    );
    add(
        "amp_query",
        &[lane, query, store],
        json!({"tex":{slot.to_string():shape}}),
    )?;
    let image = (
        0xb99 | (8 << 16) | ((72 + 2 * (i % 8)) << 40) | (2 << 54) | ((i % 6) << 61),
        (i % 8) << 9,
    );
    add("amp_image", &[lane, image, store], json!({}))?;

    // ULDC.64 reads a mapped push block, STG.E consumes its address.
    add(
        "amp_storage",
        &[
            lane,
            (0x819 | (1 << 16) | (2 << 32), 0xeff),
            (0x819 | (3 << 16) | ((i % 7) << 32), 0xeff),
            (0x802 | (2 << 16) | ((0x1020304 + i * 12345) << 32), 0xf00),
            (0x210 | (4 << 16) | (3 << 24) | (2 << 32), 0x7e00ff),
            (0x0000_0400_0004_0ab9, 0xa00),
            (
                0x986 | (1 << 24) | (4 << 32) | ((4 * (i % 64)) << 40),
                0x08000804,
            ),
        ],
        json!({"nvn2_cs":[1,0,0,64,0,0,0,16]}),
    )
}

fn fixtures(dir: &Path) -> Result<Vec<Value>> {
    let shapes = [
        "1d",
        "buffer",
        "1darray",
        "2d",
        "2darray",
        "3d",
        "cube",
        "cubearray",
    ];
    let mut jobs = Vec::new();
    for i in 0..256_u64 {
        let mut emit = |kind: &str, code: Vec<u8>, mut spec: Value| -> Result<()> {
            let key = format!("{kind}_{i}");
            let file = dir.join(format!("{key}.bin"));
            fs::write(&file, code)?;
            spec["key"] = json!(key);
            spec["code"] = json!(file);
            spec["stage"] = json!("cs");
            spec["local"] = json!([i + 1, 1, 1]);
            spec["shared"] = json!(4096);
            spec["debug"] = json!(i % 2 == 0);
            jobs.push(spec);
            Ok(())
        };
        let mut parts = Vec::new();
        let mut mixed = json!({});
        let mut add = |kind: &str, ops: Vec<u64>, spec: Value| -> Result<()> {
            // Use one view per image slot. Every mixed program reads
            // a constant at both a fixed and an indexed offset.
            let omitted = if i % 2 == 0 { "image" } else { "atomic" };
            if kind != omitted {
                parts.push(ops.clone());
                for (key, value) in spec.as_object().unwrap() {
                    mixed[key] = value.clone();
                }
            }
            emit(kind, maxwell(ops), spec)
        };
        let store = |r: u64| 0xef5c_0000_0007_ff00 | r | ((4 * i) << 20);
        let mov = |r: u64, x: u64| 0x0100_0000_0007_f000 | ((x & 0xffff_ffff) << 20) | r;
        let lane = 0xf0c8_0000_0007_0000 | (0x21 << 20);
        let bank = 3 + i % 14;
        // MOV from a constant word versus LDC indexed by lane ID.
        let load = 0x4c98_0000_0007_0000 | (15 << 39) | (bank << 34) | (((149 * i) % 8192) << 20);
        add("direct", vec![load, store(0)], json!({}))?;
        let indexed = 0xef94_0000_0007_0001 | (bank << 36) | ((4 * i) << 20);
        add("indexed", vec![lane, indexed, store(1)], json!({}))?;

        // IADD.CC/IADD.X compute a storage-buffer address from c[0].
        let base = 0x310 / 4 + (i % 16) * 4;
        add(
            "storage",
            vec![
                lane,
                0x3848_0000_0007_0001 | (2 << 20),
                0x4c10_0000_0007_0102 | (1 << 47) | (base << 20),
                0x4c10_0000_0007_ff03 | (1 << 43) | ((base + 1) << 20),
                0x3848_0000_0007_0004 | ((i % 7) << 20),
                0x1c00_0000_0007_0404 | ((i * 17 + 1) << 20),
                0xeedc_2000_0007_0204 | ((4 * i) << 20),
            ],
            json!({}),
        )?;

        // Surface load/store shares one bias. A pair of atomic accesses
        // checks the format-specific declaration and read/write flags.
        let slot = i % 8;
        let descriptor = |shape| {
            json!({
                "img":{slot.to_string():{"type":shape,"fmt":"R32Uint"}}
            })
        };
        let address = ((0x48 + 2 * slot) << 36) | (7 << 16);
        let image = address | (1 << 33) | (4 << 20) | 4;
        add(
            "image",
            vec![
                mov(0, i.wrapping_sub(64)),
                mov(1, i + 1),
                0xeb18_0000_0000_0000 | image,
                0xeb38_0000_0000_0100 | image,
            ],
            descriptor("buffer"),
        )?;
        let dim = i % 6;
        let atomic = 0xea00_0000_0000_0000 | address | (dim << 33);
        add(
            "atomic",
            vec![
                mov(0, i.wrapping_sub(64)),
                mov(1, i + 1),
                mov(2, i / 3),
                mov(3, i + 17),
                mov(4, i + 29),
                atomic | (3 << 20) | (2 << 29) | 4,
                mov(0, 0),
                mov(1, 0),
                mov(2, 0),
                atomic | (4 << 20) | 255,
            ],
            descriptor(shapes[dim as usize]),
        )?;

        let handle = 8 + 2 * (i % 32);
        add(
            "query",
            vec![mov(5, 0), 0xdf48_0002_0047_0508 | (handle << 36), store(8)],
            json!({"tex":{(i%32).to_string():shapes[i as usize%8]}}),
        )?;

        // LDC two independent c[2] handles, OR them and issue TEX.B.LZ.
        let texture = 0x168 + 8 * (i % 128);
        let sampler = 0x568 + 8 * ((17 * i) % 128);
        let dimension = [3_u64, 4, 6][i as usize % 3];
        add(
            "pair",
            vec![
                mov(0, 0),
                mov(1, 0),
                mov(2, 0),
                mov(5, 0),
                0xef94_0020_0007_ff0a | (texture << 20),
                0xef94_0020_0007_ff0b | (sampler << 20),
                0x5c40_0200_00b7_0a06,
                0xde80_0020_8067_0009 | (dimension << 28),
                store(9),
            ],
            json!({}),
        )?;
        let rotation = i as usize % parts.len();
        parts.rotate_left(rotation);
        if i % 4 >= 2 {
            parts.reverse();
        }
        emit("mixed", maxwell(parts.concat()), mixed)?;
        ampere(i, shapes[i as usize % 8], emit)?;
    }
    Ok(jobs)
}

// Compare the decorations that SPIRV-Cross consumes. Numeric IDs local to
// a particular SPIR-V module have no meaning in the host binding table.
pub(crate) fn bindings(file: &Path) -> Result<BTreeMap<(u32, u32), String>> {
    let bytes = fs::read(file)?;
    let (words, tail) = bytes.as_chunks::<4>();
    ensure!(tail.is_empty() && words.len() >= 5 && u32::from_le_bytes(words[0]) == 0x0723_0203);
    let mut names = BTreeMap::new();
    let mut sets = BTreeMap::new();
    let mut bindings = BTreeMap::new();
    let mut body = &words[5..];
    while let Some(&word) = body.first() {
        let tag = u32::from_le_bytes(word);
        let count = (tag >> 16) as usize;
        ensure!((1..=body.len()).contains(&count));
        let (inst, tail) = body.split_at(count);
        body = tail;
        match tag & 0xffff {
            5 if count >= 3 => {
                let text = inst[2..].as_flattened().split(|&b| b == 0).next().unwrap();
                names.insert(inst[1], std::str::from_utf8(text)?.to_owned());
            }
            71 if count == 4 => {
                let value = u32::from_le_bytes(inst[3]);
                match u32::from_le_bytes(inst[2]) {
                    33 => {
                        bindings.insert(inst[1], value);
                    }
                    34 => {
                        sets.insert(inst[1], value);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let mut result = BTreeMap::new();
    for (id, binding) in bindings {
        let set = *sets.get(&id).context("Missing descriptor set")?;
        let name = names.remove(&id).context("Missing descriptor name")?;
        ensure!(
            result.insert((set, binding), name).is_none(),
            "Aliased resource binding"
        );
    }
    ensure!(!result.is_empty());
    Ok(result)
}

#[test]
#[ignore = "requires DMSH_XLATE_REFERENCE pointing to the pinned translator executable"]
fn descriptor_slots_names_and_usage_match_reference() -> Result<()> {
    let exe = env::var_os("DMSH_XLATE_REFERENCE").context("DMSH_XLATE_REFERENCE")?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let jobs = fixtures(dir)?;
    let batch = dir.join("jobs.json");
    fs::write(&batch, serde_json::to_vec(&jobs)?)?;
    let reference = dir.join("reference");
    let native = dir.join("native");
    let output = Command::new(exe).arg(&batch).arg(&reference).output()?;
    ensure!(
        output.status.success(),
        "Reference translation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(crate::cli::batch(&batch, &native)? == ExitCode::SUCCESS);
    for job in jobs {
        let key = job["key"].as_str().unwrap();
        let metadata = format!("{key}.res.json");
        let expected: Value = serde_json::from_slice(&fs::read(reference.join(&metadata))?)?;
        let actual: Value = serde_json::from_slice(&fs::read(native.join(&metadata))?)?;
        assert_eq!(actual, expected, "{metadata}");
        let module = format!("{key}.spv");
        assert_eq!(
            bindings(&native.join(&module))?,
            bindings(&reference.join(&module))?,
            "{module}"
        );
    }
    Ok(())
}
