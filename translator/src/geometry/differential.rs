// SPDX-License-Identifier: MIT
//! Compare generated compute and reader modules at their interface, independent
//! of SPIR-V ID assignment. Shader fixtures consist only of synthetic ISA.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
    process::{Command, ExitCode},
};

fn fixture(i: u64, dir: &Path) -> Result<Value> {
    let ampere = i & 1 != 0;
    let vertex = matches!(i % 8, 2 | 3);
    let passthrough = matches!(i % 16, 6 | 7);
    let stage = if vertex { 1 } else { 4 };
    let version = if ampere { 4 } else { 3 };
    let threads = 1 + (i / 2) % 8;
    let vertices = 1 + (i / 6) % 16;
    let topology = [1, 6, 7][(i / 4 % 3) as usize];
    let src = 0x80 + 4 * ((i * 5) % 128);
    let dst = 0x80 + 4 * ((i * 13) % 128);
    // Position components, layer, viewport index/mask and clip distances.
    let extra = [
        0x70,
        0x74,
        0x78,
        0x7c,
        0x64,
        0x68,
        0x3a0,
        0x2c0 + 4 * ((i / 16) % 8),
    ][(i / 2 % 8) as usize];
    let mut code = vec![0; if ampere { 128 } else { 80 }];
    let header = [
        3 | (version << 5) | (stage << 10) | (u32::from(passthrough) << 24),
        0,
        (threads as u32) << 24,
        topology << 24,
        vertices as u32,
    ];
    for (word, n) in code.as_chunks_mut::<4>().0.iter_mut().zip(header) {
        word.copy_from_slice(&n.to_le_bytes());
    }
    // ALD R0 from a generic input, AST to generic and system outputs,
    // optionally emit/cut a geometry primitive, then EXIT.
    if ampere {
        let mut emit = |lo: u64, hi: u64| {
            code.extend((lo | (7 << 12)).to_le_bytes());
            code.extend((hi | 0x000f_ea00_0000_0000).to_le_bytes());
        };
        emit(0x321 | (255 << 24) | (255 << 32) | (src << 40), 0);
        emit(0x322 | (255 << 24) | (dst << 40), 0);
        emit(0x322 | (255 << 24) | (extra << 40), 0);
        if !vertex && !passthrough {
            emit(0x124 | (255 << 16) | (255 << 24), 3 << 14);
        }
        emit(0x94d, 7 << 23);
    } else {
        let mut instructions = vec![
            0xefd8_0000_0007_ff00 | (255 << 39) | (src << 20),
            0xeff0_0000_0007_ff00 | (dst << 20),
            0xeff0_0000_0007_ff00 | (extra << 20),
        ];
        if !vertex && !passthrough {
            instructions.push(0xfbe0_0000_0007_ffff | (3 << 39));
        }
        instructions.push(0xe300_0000_0007_000f);
        instructions.resize(6, 0x50b0_0000_0007_0f00);
        for group in instructions.as_chunks::<3>().0 {
            code.extend(0x001f_8000_fc00_07e0_u64.to_le_bytes());
            for word in group {
                code.extend(word.to_le_bytes());
            }
        }
    }
    let key = format!("geometry{i}");
    let path = dir.join(format!("{key}.bin"));
    fs::write(&path, code)?;
    Ok(json!({
        "stage": if vertex { "vs" } else { "gs" },
        "arch": if ampere { "sm86" } else { "sm50" },
        "code": path, "key": key, "geometry_topology": (i / 2) % 5, "debug": i & 16 != 0,
    }))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Interface {
    stage: Option<u32>,
    workgroup: Option<[u32; 3]>,
    buffers: BTreeSet<(String, u32, u32)>,
    locations: BTreeSet<u32>,
    globals: BTreeSet<u32>,
    fetches: usize,
}

fn interface(path: &Path) -> Result<Interface> {
    let data = fs::read(path)?;
    ensure!(data.len().is_multiple_of(4));
    let words: Vec<_> = data
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    ensure!(words.len() >= 5 && words[0] == 0x0723_0203);
    let mut ops = &words[5..];
    let mut result = Interface::default();
    let mut names = BTreeMap::new();
    let mut sets = BTreeMap::new();
    let mut bindings = BTreeMap::new();
    let mut stored = false;
    while !ops.is_empty() {
        let n = (ops[0] >> 16) as usize;
        ensure!(n > 0 && n <= ops.len());
        let (op, tail) = ops.split_at(n);
        ops = tail;
        match (op[0] & 0xffff, &op[1..]) {
            (5, [id, rest @ ..]) => {
                let bytes = rest
                    .iter()
                    .flat_map(|word| word.to_le_bytes())
                    .take_while(|&b| b != 0)
                    .collect();
                names.insert(*id, String::from_utf8(bytes)?);
            }
            (15, [model, ..]) => ensure!(result.stage.replace(*model).is_none()),
            (16, [_, 17, x, y, z]) => result.workgroup = Some([*x, *y, *z]),
            (62, _) => stored = true,
            (71, [id, 33, value]) => {
                bindings.insert(*id, *value);
            }
            (71, [id, 34, value]) => {
                sets.insert(*id, *value);
            }
            (71, [_, 30, value]) => {
                result.locations.insert(*value);
            }
            (71, [_, 11, value]) => {
                result.globals.insert(*value);
            }
            (95, _) => result.fetches += 1,
            _ => {}
        }
    }
    ensure!(stored && result.stage.is_some());
    for (id, binding) in bindings {
        let set = *sets.get(&id).context("Missing descriptor set")?;
        let name = names.remove(&id).context("Missing resource name")?;
        result.buffers.insert((name, set, binding));
    }
    Ok(result)
}

#[test]
#[ignore = "requires DMSH_XLATE_REFERENCE pointing to the pinned translator executable"]
fn compute_and_reader_interfaces_match_reference() -> Result<()> {
    let exe = env::var_os("DMSH_XLATE_REFERENCE").context("DMSH_XLATE_REFERENCE")?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let jobs = (0..256)
        .map(|i| fixture(i, dir))
        .collect::<Result<Vec<_>>>()?;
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
        let read = |root: &Path| -> Result<Value> {
            Ok(serde_json::from_slice(&fs::read(
                root.join(format!("{key}.res.json")),
            )?)?)
        };
        assert_eq!(read(&native)?, read(&reference)?, "{key}");
        for suffix in [".spv", ".reader.spv"] {
            let file = format!("{key}{suffix}");
            let expected = interface(&reference.join(&file))?;
            let actual = interface(&native.join(&file))?;
            assert_eq!(actual, expected, "{file}");
        }
    }
    Ok(())
}
