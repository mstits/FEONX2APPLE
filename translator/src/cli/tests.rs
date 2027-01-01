// SPDX-License-Identifier: MIT
use super::*;

fn query_and_add(index: u64, handle: u64) -> Vec<u8> {
    let bank = 3 + index % 11;
    let mov =
        |r: u64| 0x4c98_0000_0007_0000 | (15 << 39) | (bank << 34) | ((index * 4 + r) << 20) | r;
    // Keep a DADD live through a shared store and independently perform a
    // TXQ depth query with no explicit type answer. Each needs its own pass.
    let ops = [
        mov(0),
        mov(1),
        mov(2),
        mov(3),
        0x5c70_0000_0007_0004 | (2 << 20),
        0xef5c_0000_0007_ff05 | ((4 * index) << 20),
        0x0100_0000_0007_f005,
        0xdf48_0002_0047_0508 | (handle << 36),
        0xef5c_0000_0007_ff08 | ((4 * (index + 256)) << 20),
        0xe300_0000_0007_000f,
        0x50b0_0000_0007_0f00,
        0x50b0_0000_0007_0f00,
    ];
    let mut code = Vec::with_capacity(128);
    for group in ops.as_chunks::<3>().0 {
        code.extend(0x001f_8000_fc00_07e0u64.to_le_bytes());
        for &op in group {
            code.extend(op.to_le_bytes());
        }
    }
    code
}

fn combined(index: u64) -> (u64, u64, Value, Vec<u8>) {
    let slot = if index < 128 { index % 40 } else { index };
    let handle = if slot < 40 {
        8 + 2 * slot
    } else {
        90 + 2 * (slot - 128)
    };
    let code = query_and_add(index, handle);
    let job = json!({"stage":"cs","shared":4096,"local":[index+1,1,1],
                             "tex":{},"img":{},"debug":!index.is_multiple_of(2)});
    (slot, handle, job, code)
}

#[test]
fn fp64_retry_retains_the_query_pass_and_discards_provisional_resources() {
    for index in 0..256u64 {
        let (slot, handle, mut job, code) = combined(index);
        let Translation { ctx, words, reader } = compile(&mut job, &code).unwrap();
        assert!(reader.is_none() && !uses_double(&ctx, &words).unwrap());
        let res = ctx.reflection("both");
        assert_eq!(
            res["notes"],
            json!([
                format!(
                    "texture handle {handle:X} is slot {slot}: query lowered to per-slot descriptor metadata (nvn_texq_{slot})"
                ),
                "FP64 lowered to FP32 (DoubleToFloat)"
            ])
        );
        assert_eq!(
            res["cbufs"],
            json!([{"slot":3+index%11,"fixed":(index+1)*16,"binding":2}])
        );
        assert_eq!(res["textures"], json!([]));
        let name = format!("nvn_texq_{slot}\0");
        assert!(
            output::bytes(&words)
                .windows(name.len())
                .any(|w| w == name.as_bytes())
        );
    }
}

#[test]
fn shard_scan_and_unsigned_first_store_reflection() {
    for i in 0..256u32 {
        let module = |width| {
            vec![
                0x0723_0203,
                0x10300,
                0,
                i + 2,
                0,
                3 << 16 | 22,
                i + 1,
                width,
            ]
        };
        let key = format!("rt{i}");
        let mut ctx = Context {
            job: json!({"stage":"cs"}),
            ..Context::default()
        };
        ctx.shards.push(Shard {
            name: "driver".to_owned(),
            functions: vec!["main".to_owned()],
            code: module(32),
        });
        ctx.shards.push(Shard {
            name: "hit".to_owned(),
            functions: vec![format!("hit{i}")],
            code: module(if i.is_multiple_of(2) { 64 } else { 32 }),
        });
        ctx.first_stores.push((1, i as i32, !(i as i32)));
        assert_eq!(uses_double(&ctx, &[]).unwrap(), i.is_multiple_of(2));
        let res = ctx.reflection(&key);
        assert_eq!(res["first_store"], json!([{"reg":1,"word":i,"value":!i}]));
        assert_eq!(
            res["rt_shards"],
            json!([
                {"name":"driver","file":format!("{key}.driver.spv"),"funcs":["main"]},
                {"name":"hit","file":format!("{key}.hit.spv"),"funcs":[format!("hit{i}")]}
            ])
        );
    }
}

/// Compare the public batch contract, including failure isolation, exact
/// diagnostics, metadata order and escaping, against the pinned executable.
#[test]
#[ignore = "requires DMSH_XLATE_REFERENCE pointing to the pinned translator executable"]
fn mixed_batch_matches_reference() -> Result<()> {
    use anyhow::{Context as _, ensure};
    use std::process::Command;

    let executable = env::var_os("DMSH_XLATE_REFERENCE").context("DMSH_XLATE_REFERENCE")?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let batch = root.join("batch.json");
    let reference = root.join("reference");
    let native = root.join("native");
    let mut jobs = Vec::new();
    for index in 0..256 {
        let (_, _, mut job, code) = combined(index);
        let path = root.join(format!("{index}.bin"));
        fs::write(&path, code)?;
        job["code"] = json!(path);
        job["key"] = json!(format!("query+{index}"));
        let mut invalid = job.clone();
        invalid["key"] = json!(format!("bad{index}"));
        match index % 4 {
            0 => invalid["debug"] = json!("false"),
            1 => invalid["c1"] = json!("DEADF"),
            2 => invalid["stage_memory"] = json!([null]),
            _ => invalid["code"] = json!(root.join(format!("missing{index}.bin"))),
        }
        jobs.push(invalid);
        jobs.push(job);
    }
    fs::write(&batch, serde_json::to_vec(&jobs)?)?;
    let output = Command::new(executable)
        .env_remove("DMSH_STACK")
        .arg(&batch)
        .arg(&reference)
        .output()?;
    ensure!(
        output.status.code() == Some(1) && output.stdout == b"translated: 256 ok, 256 failed\n",
        "Unexpected reference status: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let mut diagnostics = Vec::new();
    assert_eq!(
        execute(&batch, &native, false, &mut diagnostics)?,
        (256, 256)
    );
    ensure!(diagnostics == output.stderr, "Batch diagnostic mismatch");
    for dir in [&native, &reference] {
        ensure!(
            fs::read_dir(dir)?.count() == 512,
            "Unexpected batch output count"
        );
    }
    for index in 0..256 {
        let name = format!("query+{index}.res.json");
        ensure!(
            fs::read(native.join(&name))? == fs::read(reference.join(&name))?,
            "Metadata mismatch for {name}"
        );
        ensure!(
            native.join(format!("query+{index}.spv")).is_file(),
            "Missing binary for {name}"
        );
    }
    Ok(())
}
