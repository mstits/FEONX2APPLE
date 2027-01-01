// SPDX-License-Identifier: MIT
//! Drive an offline Metal build in one process. An archive key identifies
//! the compiler input. Its published record additionally covers the index
//! format, so an index-only revision never discards reusable compiler pieces.
use crate::{
    files,
    pso_archive::{self, Rules, write_changed},
    pso_build::{self, Group},
    pso_compiler::Pipe,
    pso_export::{self, Request as Export, Summary, unlink},
    pso_identity, pso_pairs, pso_planner,
    pso_worker::{Cache, Failed, Sparse, publish},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{self, BufWriter},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Deserialize)]
struct Request {
    lib: PathBuf,
    name: String,
    image: PathBuf,
    folder: PathBuf,
    out: PathBuf,
    work: PathBuf,
    gpu: String,
    platform: String,
    script_only: bool,
    zero: bool,
    pairs: Vec<PathBuf>,
    maps: Vec<PathBuf>,
    manifests: Vec<PathBuf>,
    compute: bool,
    prewarm: bool,
    batch: usize,
    compute_size: usize,
    rules: Rules,
    index: String,
    tag: String,
}

#[derive(Deserialize)]
struct Plan {
    pairs: usize,
    rest: Vec<[String; 2]>,
    left: Vec<(String, usize)>,
    cleft: Vec<(String, usize)>,
    script: pso_planner::Request,
}

#[derive(Serialize)]
struct Identity<'a> {
    configuration: &'a RawValue,
    template: &'a RawValue,
    libraries: &'a str,
    archs: &'a [String],
    platform: &'a str,
    os_min: &'a str,
    toolchain: &'a str,
}

struct Output {
    files: Vec<PathBuf>,
    failed: Failed,
}

fn counts(rows: &[(String, usize)]) -> String {
    rows.iter()
        .map(|(k, v)| format!("{k} {v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn note(files: &[PathBuf]) -> Result<String> {
    let mut size = 0;
    for path in files {
        size += path.metadata()?.len();
    }
    let mut text = format!("{:.0} MB", size as f64 / 1048576.);
    if files.len() > 1 {
        text.push_str(&format!(" in {} files", files.len()));
    }
    Ok(text)
}

fn retain<T: AsRef<[String]>>(rows: &[T], failed: &[Vec<String>]) -> Vec<usize> {
    let omit: HashSet<_> = failed.iter().map(Vec::as_slice).collect();
    rows.iter()
        .enumerate()
        .filter_map(|(i, v)| (!omit.contains(v.as_ref())).then_some(i))
        .collect()
}

impl Plan {
    fn sizes(&self) -> [usize; 2] {
        [self.script.bases.len(), self.script.computes.len()]
    }
    fn index(
        &self,
        pipe: &mut Pipe<'_>,
        archive: &Path,
        chunk: Option<usize>,
        failed: &Failed,
        sparse: &Sparse,
    ) -> Result<()> {
        let retained =
            (chunk.is_none() && (!failed.0.is_empty() || !failed.1.is_empty())).then(|| {
                [
                    retain(&self.script.bases, &failed.0),
                    retain(&self.script.computes, &failed.1),
                ]
            });
        let path = archive.with_extension("keys");
        pipe.call::<()>(("index", &path, chunk, retained, sparse))?;
        ensure!(
            path.symlink_metadata()?.is_file(),
            "Missing Metal archive index"
        );
        Ok(())
    }
}

// Remove stale numbered outputs and the single-file variant together. Never
// consume or remove another architecture's prewarm files here.
fn clear(dir: &Path, arch: &str, partial: bool) -> Result<()> {
    let extension = if partial { ".mtl4a.partial" } else { ".mtl4a" };
    let single = format!("{arch}{extension}");
    let prefix = format!("{arch}-part-");
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name == single || (name.starts_with(&prefix) && name.ends_with(extension)) {
            unlink(&entry.path())?;
            if !partial {
                unlink(&entry.path().with_extension("keys"))?;
            }
        }
    }
    if !partial {
        unlink(&dir.join(format!("{arch}.keys")))?;
    }
    Ok(())
}

impl Request {
    fn gpus(&self) -> Result<Vec<String>> {
        let mut names = BTreeSet::new();
        for gpu in self.gpu.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let arch = if gpu.starts_with("applegpu_") {
                gpu.to_owned()
            } else {
                format!("applegpu_{gpu}")
            };
            pso_archive::validate_arch(&arch)?;
            names.insert(arch);
        }
        ensure!(
            !names.is_empty(),
            "[RED] pso_offline: no GPU architecture (--gpu)"
        );
        Ok(names.into_iter().collect())
    }

    fn piece_dir(&self, arch: &str, group: &Group) -> PathBuf {
        self.work.join(format!("batches.{arch}")).join(&group.name)
    }

    // A complete, untrimmed single group from an earlier build can seed the
    // piece cache. Publish its key last, just like a newly compiled group.
    fn seed(&self, arch: &str, group: &Group, key: &str) -> Result<()> {
        let Ok(files) = self
            .rules
            .without_trim()
            .published(&self.out, &self.work, arch, None)
        else {
            return Ok(());
        };
        let [file] = files.as_slice() else {
            return Ok(());
        };
        let dir = self.piece_dir(arch, group);
        fs::create_dir_all(&dir)?;
        let marker = dir.join(format!("key.{arch}"));
        unlink(&marker)?;
        let src = Cache::new(&self.work, arch);
        let dst = Cache::new(&dir, arch);
        dst.write_failed(&self.tag, &src.failed()?)?;
        dst.write_sparse(&src.sparse()?)?;
        publish(file, &dir.join(format!("{arch}.mtl4a")))?;
        write_changed(&marker, &format!("{key}\n"))
    }

    fn reuse(&self, pipe: &mut Pipe<'_>, arch: &str, plan: &Plan) -> Result<Option<Output>> {
        let total = plan.sizes().iter().sum::<usize>() as u64;
        let Ok(files) = self
            .rules
            .published(&self.out, &self.work, arch, Some(total))
        else {
            return Ok(None);
        };
        let cache = Cache::new(&self.work, arch);
        let failed = cache.failed()?;
        let sparse = cache.sparse()?;
        if let [file] = files.as_slice()
            && !file.with_extension("keys").is_file()
        {
            plan.index(pipe, file, None, &failed, &sparse)?;
        }
        if !files.iter().all(|f| f.with_extension("keys").is_file()) {
            return Ok(None);
        }
        if !self.work.join(format!("parts.{arch}")).is_file() {
            self.rules
                .commit(&self.work, arch, files.len() as u64, None)?;
        }
        pipe.say(format!("pso_offline: {arch}: reused ({})", note(&files)?))?;
        Ok(Some(Output { files, failed }))
    }

    fn compile(
        &self,
        pipe: &mut Pipe<'_>,
        arch: &str,
        key: &str,
        groups: &[Group],
        plan: &Plan,
    ) -> Result<Output> {
        let published = format!("{key}{}", self.index);
        if pso_build::current(&self.work, arch, &published, &self.tag, false) {
            if let Some(output) = self.reuse(pipe, arch, plan)? {
                return Ok(output);
            }
            if self.rules.trimming()
                && let [group] = groups
            {
                self.seed(arch, group, key)?;
            }
        }
        for kind in ["key", "parts"] {
            unlink(&self.work.join(format!("{kind}.{arch}")))?;
        }
        clear(&self.out, arch, false)?;
        clear(&self.work, arch, true)?;
        let start = Instant::now();
        let [bases, computes] = plan.sizes();
        pipe.say(format!("pso_offline: {arch}: metal-tt, {bases} bases, {computes} compute pipelines (minutes) ..."))?;
        let part = self.work.join(format!("{arch}.mtl4a.partial"));
        let grouped = groups.len() > 1;
        let (partials, failed, sparse) = match groups {
            [group] if self.platform == "macos" => {
                let dir = self.piece_dir(arch, group);
                let piece: PathBuf = pipe.call(("batch", arch, &dir))?;
                let cache = Cache::new(piece.parent().context("Missing batch directory")?, arch);
                ensure!(
                    piece.symlink_metadata()?.is_file(),
                    "Invalid Metal batch archive"
                );
                files::transfer(&piece, &part)?;
                (vec![part], cache.failed()?, cache.sparse()?)
            }
            [] | [_] => {
                let (file, failed, sparse): (PathBuf, Failed, Sparse) =
                    pipe.call(("single", arch))?;
                (vec![file], failed, sparse)
            }
            _ => {
                let (files, failed, sparse, n): (Vec<PathBuf>, Failed, Sparse, usize) =
                    pipe.call(("groups", arch, &part))?;
                ensure!(
                    !files.is_empty() && files.len() == n,
                    "Incomplete Metal part set"
                );
                (files, failed, sparse)
            }
        };
        let cache = Cache::new(&self.work, arch);
        cache.write_failed(&self.tag, &failed)?;
        cache.write_sparse(&sparse)?;
        let total = partials.len();
        let mut files = Vec::with_capacity(total);
        for (i, src) in partials.iter().enumerate() {
            let file = if total == 1 {
                format!("{arch}.mtl4a")
            } else {
                format!("{arch}-part-{:02}-of-{total:02}.mtl4a", i + 1)
            };
            let dst = self.out.join(file);
            if self.rules.trimming()
                && let Err(error) = self.rules.compact(src)
            {
                let name = src.file_name().unwrap_or_default().to_string_lossy();
                pipe.say(format!(
                    "pso_offline: {name} keeps its shader bitcode ({error})"
                ))?;
            }
            publish(src, &dst)?;
            plan.index(pipe, &dst, grouped.then_some(i), &failed, &sparse)?;
            files.push(dst);
        }
        self.rules
            .commit(&self.work, arch, total as u64, Some(&published))?;
        if groups.is_empty() || (groups.len() == 1 && self.platform != "macos") {
            pipe.call::<()>(("release",))?;
        }
        pipe.say(format!(
            "pso_offline: {arch}: {} in {:.0} s",
            note(&files)?,
            start.elapsed().as_secs_f64()
        ))?;
        Ok(Output { files, failed })
    }

    fn build(self, pipe: &mut Pipe<'_>) -> Result<()> {
        let chain = self.name.strip_prefix("b-").with_context(|| {
            format!(
                "[RED] pso_offline: {} is not a b-<chain version> folder",
                self.lib.display()
            )
        })?;
        let gpus = self.gpus()?;
        let fast = !self.script_only
            && self.work.join("run.key").is_file()
            && !self.folder.is_dir()
            && self.image.is_file();
        let ((bytes, hash, lengths, mut rows), shaders) = pso_pairs::inputs(
            &self.pairs,
            &self.maps,
            &self.manifests,
            self.compute,
            self.prewarm,
            fast,
        )?;
        ensure!(
            bytes != 0,
            "[RED] pso_offline: no pair list ({})",
            self.pairs
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let start = Instant::now();
        let (osmin, notes): (Option<String>, Option<Vec<String>>) = pipe.call((
            "probe",
            &gpus,
            (bytes, &hash, &lengths),
            &shaders.keys,
            shaders.recorded,
        ))?;
        if let Some(notes) = notes
            && !notes.is_empty()
        {
            pipe.say(notes.join("\n"))?;
            if let Some(prewarm) = pipe.call::<Option<String>>(("warm", &gpus, &shaders.rows))? {
                pso_export::process(Export::Refresh {
                    out: self.out,
                    prewarm,
                })?;
            }
            return pipe.call(("save", &gpus));
        }
        unlink(&self.work.join("run.key"))?;
        if fast {
            let (n, h, l, data) = pso_pairs::pair_inputs(&self.pairs, false)?;
            ensure!(
                n == bytes && h == hash && l == lengths,
                "[RED] pso_offline: pair lists changed while checking reuse"
            );
            rows = data;
        }
        pipe.send(("plan", chain, rows))?;
        let mut plan: Plan = pipe.read_document()?;
        ensure!(
            plan.script.computes.iter().all(|c| c.len() >= 2),
            "Invalid Metal compute pipeline"
        );
        fs::create_dir_all(&self.work)?;
        fs::create_dir_all(&self.out)?;
        plan.script.path = self.work.join("bases.mtl4-json");
        let depth = if self.zero { "near=0" } else { "near=-w" };
        let stamp = format!(
            "chain\t{chain}\ndepth\t{depth}\npairs\t{bytes}\t{}\n",
            &hash[..16]
        );
        let [bases, computes] = plan.sizes();
        let identity = if self.script_only {
            pso_planner::write_script(
                &plan.script,
                &mut pso_planner::Library::open(&plan.script.root)?,
            )?;
            None
        } else {
            Some(pso_planner::prepare(&plan.script)?)
        };
        pipe.say(format!("pso_offline: {} pairs: {bases} bases, {} left to the device (function constants), left out as the host leaves them: {} ({:.1} s)",plan.pairs,plan.rest.len(),counts(&plan.left),start.elapsed().as_secs_f64()))?;
        if !shaders.keys.is_empty() {
            pipe.say(format!(
                "pso_offline: {} compute shaders: {computes} compute pipelines, left out: {}",
                shaders.keys.len(),
                counts(&plan.cleft)
            ))?;
        }
        let Some((configuration, template)) = identity else {
            return write_changed(&self.out.join("prebuilt.tsv"), &stamp);
        };
        ensure!(
            plan.pairs == 0 || bases != 0 || !plan.rest.is_empty(),
            "[RED] pso_offline: no base to build"
        );
        if plan.pairs == 0 {
            let msg = if computes == 0 {
                "no prebuild pairs or compute shaders: nothing to build, no archive"
            } else {
                "no prebuild pairs (only padding covers or header); building compute pipelines only"
            };
            pipe.say(format!("pso_offline: {msg}"))?;
        }
        let osmin = osmin.context("Missing Metal target OS")?;
        let mut names = HashSet::new();
        let mut published = BTreeMap::new();
        let mut failed_bases = Vec::new();
        let mut failed_computes = HashSet::new();
        let mut toolchain = String::from("not used (function constants only)");
        if bases != 0 || computes != 0 {
            let (tv, libraries): (String, String) = pipe.call(("digests",))?;
            toolchain = tv;
            let input = Identity {
                configuration: &configuration,
                template: &template,
                libraries: &libraries,
                archs: &gpus,
                platform: &self.platform,
                os_min: &osmin,
                toolchain: &toolchain,
            };
            let keys = pso_identity::identities(&serde_json::to_vec(&input)?)?;
            drop(configuration);
            let groups = if self.batch == 0 {
                vec![]
            } else {
                pso_build::groups([bases, computes], [self.batch, self.compute_size])?
            };
            for (arch, key) in keys {
                let Output { files, failed } = self.compile(pipe, &arch, &key, &groups, &plan)?;
                published.insert(arch, files.len());
                for file in files {
                    names.insert(
                        file.file_name()
                            .and_then(|f| f.to_str())
                            .context("Invalid archive name")?
                            .to_owned(),
                    );
                }
                for base in failed.0 {
                    failed_bases.push(base.try_into().ok().context("Invalid failed Metal base")?);
                }
                failed_computes.extend(failed.1);
            }
        }
        let archs: Vec<_> = published.keys().cloned().collect();
        pso_export::process(Export::Clean {
            out: self.out.clone(),
            names,
            gpus: gpus.iter().cloned().collect(),
            stamp,
        })?;
        let prewarm = pipe.call(("warm", &gpus, shaders.rows))?;
        pso_export::process(Export::Summary(Box::new(Summary {
            out: self.out,
            archs: archs.clone(),
            platform: self.platform,
            osmin,
            toolchain,
            bases,
            computes,
            rest: plan.rest,
            failed_bases,
            failed_computes,
            published,
            prewarm,
        })))?;
        pipe.call(("save", archs))
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "pso-targets reads a JSON session on stdin");
    let mut input = io::stdin().lock();
    let mut output = BufWriter::new(io::stdout().lock());
    let mut pipe = Pipe::new(&mut input, &mut output);
    let request: Request = pipe.read()?;
    match request.build(&mut pipe) {
        Ok(()) => pipe.send(("done",)),
        Err(e) => pipe.send(("failed", e.to_string())),
    }
}
