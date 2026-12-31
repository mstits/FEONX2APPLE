//! Allocate a per-module CPU budget and validate every required output
//! before the build coordinator reuses or publishes a rewritten directory.
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub(crate) struct Job {
    pub(crate) folder: PathBuf,
    pub(crate) names: Vec<String>,
    pub(crate) arm32: bool,
    pub(crate) manifest: bool,
    cores: usize,
    workers: Option<usize>,
}

fn files(job: &Job) -> Result<Vec<String>> {
    let extensions: &[&str] = if job.arm32 {
        &["bin", "tr.bin", "tr.idx", "fixups.tsv"]
    } else {
        &["patched.bin", "fixups.tsv", "gates.tsv", "changed.tsv"]
    };
    let valid_dir = job.folder.symlink_metadata().is_ok_and(|f| f.is_dir());
    let present = |name: &str| {
        valid_dir
            && job
                .folder
                .join(name)
                .symlink_metadata()
                .is_ok_and(|f| f.is_file())
    };
    let mut missing = Vec::new();
    for name in &job.names {
        ensure!(
            Path::new(name)
                .file_name()
                .is_some_and(|n| n == name.as_str()),
            "Invalid executable module name"
        );
        for ext in extensions {
            let file = format!("{name}.{ext}");
            if !present(&file) {
                missing.push(file);
            }
        }
    }
    if job.manifest {
        if !present("nro.tsv") {
            missing.push("nro.tsv".into());
        }
    } else if valid_dir && job.folder.join("nro.tsv").symlink_metadata().is_ok() {
        missing.push("unexpected nro.tsv".into());
    }
    Ok(missing)
}

pub(crate) fn plan(job: &Job) -> Result<(usize, usize, Vec<String>)> {
    ensure!(
        job.workers != Some(0),
        "DM_REWRITE_J must be a positive integer"
    );
    let cores = job.cores.max(2);
    let concurrency = job.names.len().clamp(1, cores);
    // Only the largest passes need internal threads. Bound the aggregate
    // default even when a build discovers hundreds of dynamic libraries.
    let workers = job
        .workers
        .unwrap_or_else(|| (cores.saturating_mul(2) / job.names.len().max(1)).clamp(1, cores));
    Ok((concurrency, workers, files(job)?))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "rewrite-plan takes a JSON request on stdin"
    );
    let job: Job = serde_json::from_reader(io::stdin().lock())?;
    serde_json::to_writer(io::stdout().lock(), &plan(&job)?)?;
    Ok(())
}
