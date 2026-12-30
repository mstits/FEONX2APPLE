//! Compare two release packers on identical, uncached synthetic folder trees.
//! Timings include command startup and durable publication, not test data setup.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const WORKLOADS: &[(usize, usize)] = &[
    (128, 256),
    (256, 4096),
    (512, 8192),
    (1050, 128),
    (1536, 512),
    (2048, 1024),
    (512, 16384),
    (512, 1),
    (2, 8 << 20),
    (32, 1 << 19),
];

fn prepare(root: &Path, files: usize, mean: usize) -> Result<()> {
    let own = root.join("own");
    let under = root.join("under");
    fs::create_dir(&own)?;
    fs::create_dir(&under)?;
    let mut seed = 12_u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize
    };
    let data: Vec<u8> = (0..2 * mean).map(|_| next() as u8).collect();
    for i in 0..files {
        let name = format!("file-{:06}", i + 1);
        fs::write(own.join(&name), &data[..next() % data.len()])?;
        if i % 3 == 0 {
            fs::write(under.join(name), b"hidden")?;
        } else if i % 10 == 0 {
            fs::write(under.join(format!("lower-{i:04}")), b"extra")?;
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires FEO_REFERENCE_PACKER pointing to a trusted earlier release of feo-pack"]
fn compare_folder_images() -> Result<()> {
    let reference =
        PathBuf::from(env::var_os("FEO_REFERENCE_PACKER").context("Missing FEO_REFERENCE_PACKER")?)
            .canonicalize()?;
    let current = env::var_os("FEO_CANDIDATE_PACKER")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_feo-pack")))
        .canonicalize()?;
    ensure!(reference != current, "Expected different packers");
    let tools = [reference, current];
    let mut total = [Duration::ZERO; 2];
    let mut ratios = Vec::new();
    for &(files, mean) in WORKLOADS {
        let tree = tempfile::tempdir()?;
        prepare(tree.path(), files, mean)?;
        let mut elapsed = [Duration::ZERO; 2];
        for round in 0..20 {
            let temp = tempfile::tempdir_in(tree.path())?;
            let mut pair = [Duration::ZERO; 2];
            let mut reports = Vec::new();
            for i in [round % 2, 1 - round % 2] {
                let mut cmd = Command::new(&tools[i]);
                cmd.current_dir(tree.path())
                    .args(["dump-image", "own"])
                    .arg(temp.path().join(format!("{i}.img")));
                if round % 4 >= 2 {
                    cmd.arg("under");
                }
                let start = Instant::now();
                let out = cmd.output()?;
                pair[i] = start.elapsed();
                ensure!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stderr)
                );
                ensure!(
                    serde_json::from_slice::<Value>(&out.stdout)?["reused"] == false,
                    "Unexpected cache hit"
                );
                let stamp: Value = serde_json::from_slice(&fs::read(
                    temp.path().join(format!("{i}.img.inputs.json")),
                )?)?;
                reports.push((
                    out.stdout,
                    stamp.get("source").context("Missing digest")?.to_owned(),
                ));
                elapsed[i] += pair[i];
                total[i] += pair[i];
            }
            ensure!(reports[0] == reports[1], "Report or source digest mismatch");
            ensure!(
                fs::read(temp.path().join("0.img"))? == fs::read(temp.path().join("1.img"))?,
                "Image mismatch for {files} files in round {round}"
            );
            ratios.push(pair[1].as_secs_f64() / pair[0].as_secs_f64());
        }
        println!("{files} files at ~{mean} bytes each, reference and current {elapsed:?}");
    }
    ratios.sort_by(f64::total_cmp);
    let mid = ratios.len() / 2;
    println!(
        "{} pairs, reference and current {total:?}, median change {:+.2}%",
        ratios.len(),
        (ratios[mid - 1] + ratios[mid] - 2.) * 50.
    );
    Ok(())
}
