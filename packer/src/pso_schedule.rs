// SPDX-License-Identifier: MIT
//! Run the entire prewarm schedule inside the records worker. Keep the Metal
//! compiler callbacks outside so they can use the same scratch leases as
//! ordinary batches. Only a successful architecture publishes any files.
use crate::{
    pso_archive::{compact, validate_arch},
    pso_compiler::Pipe,
    pso_export::{self, Sources, unlink},
    pso_records::{self as records, Omitted, Row, Sparse},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

// The planner writes a schedule directly to this worker. Only cache misses
// need to cross back to Python, as indices into the untouched export arrays.
#[derive(Serialize, Deserialize)]
pub(super) struct Projection {
    pub(super) rows: Vec<usize>,
    pub(super) libraries: Vec<usize>,
    pub(super) functions: Vec<usize>,
    pub(super) specialized: Vec<usize>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Job {
    pub(super) rows: Vec<Row>,
    pub(super) subset: bool,
    pub(super) compile: Option<Projection>,
    pub(super) keys: Vec<String>,
    pub(super) members: Option<String>,
}

impl Projection {
    // Preserve first appearance of each descriptor kind and per-kind row
    // order. Reconstruct the groups only on misses, without transferring a
    // second copy of all indices between the planner and records worker.
    fn groups<'a>(&self, rows: &'a [Row]) -> Result<Vec<(&'a str, Vec<usize>)>> {
        ensure!(
            self.rows.len() == rows.len(),
            "Invalid prewarm row projection"
        );
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for (&i, (kind, _, _)) in self.rows.iter().zip(rows) {
            if let Some((_, indices)) = groups.iter_mut().find(|(k, _)| *k == kind) {
                indices.push(i);
            } else {
                groups.push((kind, vec![i]));
            }
        }
        Ok(groups)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Plan {
    pub(super) out: PathBuf,
    pub(super) export: PathBuf,
    pub(super) pw: PathBuf,
    pub(super) archs: Vec<String>,
    pub(super) platform: String,
    pub(super) trim: String,
    pub(super) maximum: u64,
    pub(super) jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Outcome {
    omitted: Omitted,
    sparse: Sparse,
    error: Option<String>,
}

fn outcome(pipe: &mut Pipe) -> Result<Outcome> {
    // A callback may call public record helpers, such as prewarm_positions.
    // Service them on the same worker before resuming the batch.
    loop {
        let mut value: Value = pipe.read()?;
        if value["op"] == "compiled" {
            return Ok(serde_json::from_value(value["outcome"].take())?);
        }
        pipe.send(records::process(serde_json::from_value(value)?, None)?)?;
    }
}

fn clear(cache: &Path) -> Result<()> {
    for ext in ["key", "mtl4a", "failed", "sparse"] {
        unlink(&cache.with_extension(ext))?;
    }
    Ok(())
}

type Failure = (String, String, String, String);

#[derive(Default)]
struct Published {
    sources: Sources,
    files: Vec<(String, Vec<PathBuf>)>,
    failed: Vec<Failure>,
    messages: Vec<String>,
}

impl Plan {
    fn device(&self, ai: usize, pipe: &mut Pipe, ready: &mut Published) -> Result<()> {
        let arch = &self.archs[ai];
        let dir = self.pw.join(arch);
        fs::create_dir_all(&dir)?;
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "Invalid prewarm architecture cache"
        );
        let mut used = HashSet::new();
        let mut files = Vec::new();
        let mut failed = Vec::new();
        let mut publish = Sources::new();
        let mut pending = Vec::new();
        for (n, job) in self.jobs.iter().enumerate() {
            let key = job.keys.get(ai).context("Missing Metal prewarm key")?;
            ensure!(
                key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid Metal prewarm key"
            );
            let stem = &key[..24];
            let cache = dir.join(format!("{stem}.mtl4a"));
            let msg = format!(
                "pso_offline: prewarm: {arch}: batch {}/{}",
                n + 1,
                self.jobs.len()
            );
            let cached = if job.subset {
                Some((Omitted::new(), Sparse::new()))
            } else {
                records::reuse(&cache, key)?
            };
            let (omitted, sparse) = if let Some(hit) = cached {
                ready.messages.push(format!("{msg}: ready (reused)"));
                hit
            } else {
                clear(&cache)?;
                ready.messages.push(format!(
                    "{msg}: {} pipelines, compiling ...",
                    job.rows.len()
                ));
                let messages = std::mem::take(&mut ready.messages);
                if let Some(projection) = &job.compile {
                    pipe.send((
                        "compile",
                        messages,
                        arch,
                        &cache,
                        cache.with_extension("work"),
                        format!("prewarm-{arch}-{stem}"),
                        projection,
                        projection.groups(&job.rows)?,
                    ))?;
                } else {
                    // Standalone callers that constructed their own job table
                    // already hold the descriptors indexed by batch number.
                    pipe.send(("compile", messages, arch, n, &cache))?;
                }
                let start = Instant::now();
                let Outcome {
                    omitted,
                    sparse,
                    error,
                } = outcome(pipe)?;
                if let Some(error) = error {
                    clear(&cache)?;
                    if self.platform != "macos" || self.archs.len() == 1 {
                        anyhow::bail!("{error}");
                    }
                    ready.messages.push(format!("[RED] {msg} failed ({error}); that GPU builds those pipelines on its first start"));
                    return Ok(());
                }
                let size = cache.metadata()?.len() as f64 / 1048576.;
                let mut line = format!(
                    "{msg}: ready (compiled, {size:.0} MB in {:.0} s",
                    start.elapsed().as_secs_f64()
                );
                if !omitted.is_empty() {
                    line.push_str(&format!(", {} left out", omitted.len()));
                }
                if !sparse.is_empty() {
                    line.push_str(&format!(", {} dm_sparse_off=false", sparse.len()));
                }
                ready.messages.push(line + ")");
                records::save(&cache, key, &omitted, &sparse)?;
                (omitted, sparse)
            };
            let keys = records::publish(
                &dir,
                n,
                &job.rows,
                &omitted,
                &sparse,
                job.members.as_deref(),
            )?;
            used.insert(stem.to_owned());
            used.insert(format!("batch-{n:02}"));
            used.insert(keys.trim_end_matches(".keys").to_owned());
            let name = format!("{arch}-prewarm-{n:02}");
            let ckeys = dir.join(keys);
            if ckeys.is_file() {
                publish.insert(format!("{name}.keys"), ckeys);
            }
            files.push(self.out.join(format!("{name}.mtl4a")));
            for (_, kind, why) in omitted {
                failed.push((arch.clone(), format!("prewarm-{n:02}"), kind, why));
            }
            pending.push((name, cache));
        }
        for (name, cache) in pending {
            let mut chosen = cache;
            if !self.trim.is_empty() {
                let cut = chosen.with_extension(&self.trim);
                match compact(&chosen, &cut, self.maximum) {
                    Ok(()) => chosen = cut,
                    Err(why) => ready.messages.push(format!(
                        "pso_offline: {} keeps its shader bitcode ({why})",
                        chosen.file_name().unwrap().to_string_lossy()
                    )),
                }
            }
            publish.insert(format!("{name}.mtl4a"), chosen);
        }
        let chosen: HashSet<_> = publish.values().collect();
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if !path.is_file() {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let trim = path
                .extension()
                .is_some_and(|e| e.as_encoded_bytes().starts_with(b"trim"));
            if !used.contains(stem) || (trim && !chosen.contains(&path)) {
                unlink(&path)?;
            }
        }
        ready.files.push((arch.clone(), files));
        ready.failed.extend(failed);
        ready.sources.extend(publish);
        Ok(())
    }

    fn run(&self, pipe: &mut Pipe, ready: &mut Published) -> Result<()> {
        ensure!(
            self.trim.is_empty()
                || self.trim.starts_with("trim-") && !self.trim.contains(['/', '\\', '.']),
            "Invalid prewarm trim tag"
        );
        for arch in &self.archs {
            validate_arch(arch)?;
            ensure!(arch != "." && arch != "..", "Invalid prewarm architecture");
        }
        fs::create_dir_all(&self.pw)?;
        ensure!(
            self.pw.symlink_metadata()?.is_dir(),
            "Invalid Metal prewarm cache"
        );
        for ai in 0..self.archs.len() {
            self.device(ai, pipe, ready)?;
        }
        ensure!(
            !ready.files.is_empty(),
            "no prewarm archives compiled for any requested GPU"
        );
        for entry in fs::read_dir(&self.pw)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Some(arch) = entry.file_name().to_str()
                && arch.starts_with("applegpu_")
                && !self.archs.iter().any(|a| a == arch)
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        let marker = self.export.join("prewarm.tsv");
        if marker.is_file() {
            let path = self.export.join("prewarm.published.tsv");
            pso_export::replace_row(&marker, &path, "files\t", &self.jobs.len().to_string())?;
            ready.sources.insert("prewarm.tsv".into(), path);
        }
        pso_export::publish(&self.out, std::mem::take(&mut ready.sources))
    }

    pub(super) fn schedule(&self, pipe: &mut Pipe) -> Value {
        let mut ready = Published::default();
        match self.run(pipe, &mut ready) {
            Ok(()) => json!(["done", ready.messages, ready.files, ready.failed]),
            Err(e) => json!(["error", ready.messages, e.to_string()]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_or_interrupted_work_leaves_previous_publication_intact() -> Result<()> {
        let root = tempfile::tempdir()?;
        let output = root.path().join("bundle");
        fs::create_dir(&output)?;
        let previous = output.join("applegpu_demo-prewarm-00.mtl4a");
        fs::write(&previous, b"previous")?;
        let mut plan = Plan {
            out: output,
            export: root.path().join("export"),
            pw: root.path().join("warm"),
            archs: vec!["..".into()],
            platform: "macos".into(),
            trim: String::new(),
            maximum: 1 << 32,
            jobs: vec![Job {
                rows: vec![("mesh".into(), Some("a".into()), None)],
                subset: false,
                compile: Some(Projection {
                    rows: vec![0],
                    libraries: vec![],
                    functions: vec![],
                    specialized: vec![],
                }),
                keys: vec!["a".repeat(64)],
                members: None,
            }],
        };
        let mut input = b"".as_slice();
        let mut output = Vec::new();
        assert_eq!(
            plan.schedule(&mut Pipe::new(&mut input, &mut output))[0],
            "error"
        );
        assert!(output.is_empty());
        plan.archs[0] = "applegpu_demo".into();
        assert_eq!(
            plan.schedule(&mut Pipe::new(&mut input, &mut output))[0],
            "error"
        );
        assert!(!output.is_empty());
        assert_eq!(fs::read(&previous)?, b"previous");
        Ok(())
    }
}
