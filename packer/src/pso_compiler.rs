// SPDX-License-Identifier: MIT
//! Build the Metal script once per compiler attempt, retaining the library
//! metadata across retries. Compiler execution and scratch leases belong to
//! the caller, so aborting a callback also tears down the entire session.
use crate::{
    pso_archive,
    pso_batch::{self, Batch, Driver},
    pso_planner::{self, Library},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{self, BufRead, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(super) struct Pipe<'a> {
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
}

impl<'a> Pipe<'a> {
    pub(super) fn new(input: &'a mut dyn BufRead, output: &'a mut dyn Write) -> Self {
        Self { input, output }
    }
    pub(super) fn read<T: DeserializeOwned>(&mut self) -> Result<T> {
        Self::message(&mut self.input.take(64 << 20))
    }
    // A full plan or manifest can exceed the small control-message limit.
    // These frames come from the local driver and must still end at a line.
    pub(super) fn read_document<T: DeserializeOwned>(&mut self) -> Result<T> {
        Self::message(self.input)
    }
    fn message<T: DeserializeOwned>(input: &mut dyn BufRead) -> Result<T> {
        let mut line = Vec::new();
        input.read_until(b'\n', &mut line)?;
        ensure!(
            line.last() == Some(&b'\n'),
            "Incomplete or excessive Metal compiler message"
        );
        Ok(serde_json::from_slice(&line)?)
    }
    pub(super) fn send(&mut self, value: impl Serialize) -> Result<()> {
        serde_json::to_writer(&mut self.output, &value)?;
        self.output.write_all(b"\n")?;
        self.output.flush()?;
        Ok(())
    }
    pub(super) fn call<T: DeserializeOwned>(&mut self, value: impl Serialize) -> Result<T> {
        self.send(value)?;
        self.read()
    }
    pub(super) fn say(&mut self, text: String) -> Result<()> {
        self.call(("say", text))
    }
}

type Function = [String; 2];

#[derive(Deserialize)]
struct Compile {
    arch: String,
    script: pso_planner::Request,
    known: HashSet<Function>,
    clean: Option<HashSet<Function>>,
    sparse: HashSet<Function>,
    can_recover: bool,
    limits: [i64; 2],
}

#[derive(Deserialize)]
struct Merge {
    arch: String,
    sdk: String,
    work: PathBuf,
    part: PathBuf,
    chunks: Vec<Vec<PathBuf>>,
    objects: u64,
    bytes: u64,
    pipelines: u64,
    maximum: u64,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Compile(Box<Compile>),
    Merge(Merge),
}

pub(super) fn compiler_line(why: &str) -> String {
    let normalized = why.replace("\r\n", "\n");
    let mut selected = "";
    for line in normalized.split_terminator([
        '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
        '\u{2029}',
    ]) {
        selected = line;
        if line.contains("ERROR") || line.contains("error") {
            break;
        }
    }
    selected
        .split_once("): ")
        .map_or(selected, |(_, s)| s)
        .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .chars()
        .take(200)
        .collect()
}

#[derive(PartialEq, Eq, Hash)]
enum Item {
    Base([String; 4]),
    Compute(Vec<String>),
}

fn pair_key(s: &str) -> &str {
    s.rsplit_once('_').map_or(s, |(key, _)| key)
}

impl Item {
    fn functions(&self) -> impl Iterator<Item = Function> + '_ {
        let fields = match self {
            Self::Base(b) => b.as_slice(),
            Self::Compute(c) => &c[..2],
        };
        fields.as_chunks::<2>().0.iter().cloned()
    }
    fn describe(&self) -> String {
        match self {
            Self::Base([v, ve, f, fe]) => format!(
                "the base of {} + {} ({v}.{ve}, {f}.{fe})",
                pair_key(v),
                pair_key(f)
            ),
            Self::Compute(c) => format!(
                "the compute pipeline of {}.{}{}",
                c[0],
                c[1],
                if c.len() > 2 {
                    " (dm_pool_mark_off=true)"
                } else {
                    ""
                }
            ),
        }
    }
}

struct Compiler<'a, 'b> {
    pipe: &'a mut Pipe<'b>,
    plan: Compile,
    library: Library<'a>,
    items: Vec<Item>,
    names: Vec<Function>,
    failed: Vec<usize>,
    saved: usize,
}

impl Compiler<'_, '_> {
    fn sparse(&self, i: usize) -> bool {
        match &self.items[i] {
            Item::Base(b) => self.plan.script.sparse_bases.contains(b),
            Item::Compute(c) => self.plan.script.sparse_computes.contains(c),
        }
    }
    fn toggle(&mut self, i: usize, enabled: bool) {
        let script = &mut self.plan.script;
        match &self.items[i] {
            Item::Base(b) => {
                if enabled {
                    script.sparse_bases.insert(b.clone());
                } else {
                    script.sparse_bases.remove(b);
                }
            }
            Item::Compute(c) => {
                if enabled {
                    script.sparse_computes.insert(c.clone());
                } else {
                    script.sparse_computes.remove(c);
                }
            }
        }
    }
    fn run(&mut self) -> Result<()> {
        let mut ids = HashMap::new();
        let mut batch = Batch {
            functions: Vec::with_capacity(self.items.len()),
            known: HashSet::new(),
            clean: HashSet::new(),
            limits: self.plan.limits,
            first: None,
            recover: self.plan.can_recover,
            save: true,
            merge: true,
        };
        for i in 0..self.items.len() {
            let item = &self.items[i];
            // Only render functions participate in bisection history. Compute
            // pipelines can still recover a sparse specialization.
            let mut indices = Vec::new();
            if matches!(item, Item::Base(_)) {
                for name in item.functions() {
                    let idx = *ids.entry(name.clone()).or_insert_with(|| {
                        let idx = self.names.len();
                        if self.plan.known.contains(&name) {
                            batch.known.insert(idx);
                        }
                        if self.plan.clean.as_ref().is_some_and(|c| c.contains(&name)) {
                            batch.clean.insert(idx);
                        }
                        self.names.push(name);
                        idx
                    });
                    indices.push(idx);
                }
            }
            batch.functions.push(indices);
            if self.plan.can_recover
                && !self.plan.sparse.is_empty()
                && item.functions().any(|n| self.plan.sparse.contains(&n))
                && item
                    .functions()
                    .any(|[lib, entry]| self.library.declares_sparse(&lib, &entry))
            {
                self.toggle(i, true);
            }
        }
        pso_batch::isolate(batch, self)?;
        // Duplicate input rows share the same specialization. A failed row
        // may never enter the sparse key set, even if it was preselected.
        let failed: HashSet<_> = self.failed.iter().map(|&i| &self.items[i]).collect();
        let fallback: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| (self.sparse(i) && !failed.contains(item)).then_some(i))
            .collect();
        self.pipe.send(("done", &self.failed, fallback))
    }
}

impl Driver for Compiler<'_, '_> {
    fn trial(&mut self, indices: &[usize]) -> Result<Option<String>> {
        let script = &mut self.plan.script;
        script.bases.clear();
        script.computes.clear();
        for &i in indices {
            match &self.items[i] {
                Item::Base(b) => script.bases.push(b.clone()),
                Item::Compute(c) => script.computes.push(c.clone()),
            }
        }
        pso_planner::write_script(script, &mut self.library)?;
        self.pipe.trial(("trial", indices.len()))
    }

    fn recover(&mut self, i: usize, why: &str) -> Result<bool> {
        if self.sparse(i) {
            return Ok(false);
        }
        let mut names: Vec<_> = self.items[i]
            .functions()
            .filter(|[lib, entry]| self.library.declares_sparse(lib, entry))
            .collect();
        if names.is_empty() {
            return Ok(false);
        }
        self.toggle(i, true);
        if self.trial(&[i])?.is_some() {
            self.toggle(i, false);
            return Ok(false);
        }
        if let Some(clean) = &self.plan.clean {
            names.retain(|n| !clean.contains(n));
        }
        self.pipe.call::<()>(("sparse", names))?;
        self.pipe.say(format!(
            "pso_offline: {}: compiled {} with dm_sparse_off=false after compiler failure ({})",
            self.plan.arch,
            self.items[i].describe(),
            compiler_line(why)
        ))?;
        Ok(true)
    }

    fn clean(&mut self, changes: &[usize]) -> Result<()> {
        let names: Vec<_> = changes.iter().map(|&i| &self.names[i]).collect();
        if let Some(clean) = &mut self.plan.clean {
            clean.extend(names.iter().copied().cloned());
        }
        self.pipe.call(("clean", names))
    }

    fn bad(&mut self, i: usize, why: &str, changes: &[usize]) -> Result<()> {
        self.failed.push(i);
        self.pipe.say(format!("[RED] pso_offline: {}: metal-tt cannot compile {} ({}): left out of the archive, the device builds it",
                              self.plan.arch, self.items[i].describe(), compiler_line(why)))?;
        let added: Vec<_> = changes.iter().map(|&j| &self.names[j]).collect();
        self.pipe.call(("bad", added))
    }

    fn start(&mut self, n: usize) -> Result<()> {
        self.pipe.say(format!(
            "pso_offline: {}: metal-tt failed on {n} pipelines, isolating ...",
            self.plan.arch
        ))
    }

    fn save(&mut self) -> Result<()> {
        self.pipe
            .call::<()>(("save", format!("{:05}.mtl4a", self.saved)))?;
        self.saved += 1;
        Ok(())
    }

    fn merge(&mut self) -> Result<()> {
        self.pipe.pieces(("merge",))
    }
}

fn compile(pipe: &mut Pipe<'_>, mut plan: Compile) -> Result<()> {
    pso_archive::validate_arch(&plan.arch)?;
    ensure!(
        plan.script.computes.iter().all(|c| c.len() >= 2),
        "Malformed compute pipeline"
    );
    let items = std::mem::take(&mut plan.script.bases)
        .into_iter()
        .map(Item::Base)
        .chain(
            std::mem::take(&mut plan.script.computes)
                .into_iter()
                .map(Item::Compute),
        )
        .collect();
    let root = plan.script.root.clone();
    Compiler {
        pipe,
        plan,
        library: Library::open(&root)?,
        items,
        names: vec![],
        failed: vec![],
        saved: 0,
    }
    .run()
}

const GIB: u64 = 1 << 30;

fn total_bytes<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Result<u64> {
    let mut sum = 0_u64;
    for path in paths {
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file(), "Invalid Metal archive piece");
        sum = sum
            .checked_add(meta.len())
            .context("Metal archive size overflow")?;
    }
    Ok(sum)
}

fn copy_new(from: &Path, to: &Path) -> Result<()> {
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(from)?;
    ensure!(
        source.metadata()?.is_file(),
        "Expected a Metal archive file"
    );
    let mut out = OpenOptions::new().write(true).create_new(true).open(to)?;
    io::copy(&mut source, &mut out)?;
    Ok(())
}

pub(super) fn log_tail(path: &Path) -> Result<String> {
    let log = fs::read_to_string(path)?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let start = log.char_indices().rev().nth(1999).map_or(0, |(at, _)| at);
    Ok(log[start..].to_owned())
}

impl Merge {
    fn merge_part(&self, pipe: &mut Pipe<'_>, n: usize, dst: &Path, log: &Path) -> Result<()> {
        let chunk = &self.chunks[n];
        let bytes = total_bytes(chunk.iter())?;
        let need = bytes
            .checked_add(bytes.max(2 * GIB))
            .context("Metal scratch size overflow")?;
        let lease: Option<PathBuf> =
            pipe.call(("scratch", format!("merge-{}-{n:02}", self.arch), need))?;
        let tmp = lease.as_ref().unwrap_or(&self.work);
        let out = if lease.is_some() {
            tmp.join(dst.file_name().context("Missing Metal archive name")?)
        } else {
            dst.to_owned()
        };
        let log_file = tmp.join(log.file_name().context("Missing Metal log name")?);
        let mut command: Vec<PathBuf> =
            ["xcrun", "-sdk", &self.sdk, "metal-pack", "-nthreads", "1"]
                .into_iter()
                .map(PathBuf::from)
                .collect();
        let staged = tmp.join("in");
        if lease.is_some() {
            fs::create_dir(&staged)?;
            for (i, path) in chunk.iter().enumerate() {
                let copy = staged.join(format!("{i:05}.mtl4a"));
                copy_new(path, &copy)?;
                command.push(copy);
            }
        } else {
            command.extend(chunk.iter().cloned());
        }
        command.extend([PathBuf::from("-o"), out.clone()]);
        let status: i32 = pipe.call(("pack", command, &log_file, tmp))?;
        if lease.is_some() && log_file.is_file() {
            let mut target = OpenOptions::new()
                .append(true)
                .create(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(log)?;
            io::copy(&mut fs::File::open(&log_file)?, &mut target)?;
        }
        if status != 0
            || !out
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            bail!(
                "[RED] pso_offline: metal-pack failed for {} (exit {status}): {}",
                self.arch,
                log_tail(log)?
            );
        }
        if lease.is_some() {
            // Release scratch inputs before copying out a potentially large
            // result. The driver also releases the lease on callback failure.
            fs::remove_dir_all(staged)?;
            copy_new(&out, dst)?;
            pipe.call::<()>(("release",))?;
        }
        Ok(())
    }

    fn run(&self, pipe: &mut Pipe<'_>) -> Result<()> {
        let arch = &self.arch;
        pso_archive::validate_arch(arch)?;
        let count = self.chunks.len();
        let outs: Vec<_> = (1..=count)
            .map(|n| {
                if count == 1 {
                    self.part.clone()
                } else {
                    self.part
                        .with_file_name(format!("{arch}-part-{n:02}-of-{count:02}.mtl4a.partial"))
                }
            })
            .collect();
        pipe.call::<()>(("begin", &outs))?;
        let need = total_bytes(self.chunks.iter().flatten())?.max(2 * GIB);
        let free: u64 = pipe.call(("free",))?;
        if free < need {
            bail!(
                "[RED] pso_offline: {:.1} GB free before merging; need at least {:.1} GB",
                free as f64 / GIB as f64,
                need as f64 / GIB as f64
            );
        }
        let batches = self.chunks.iter().map(Vec::len).sum::<usize>();
        let mut note = format!("pso_offline: {arch}: merging {batches} batches");
        if count > 1 {
            note.push_str(&format!(" into {count} files, at most {} GiB code/data, {} GiB total, and {} pipelines each",
                self.objects as f64/GIB as f64, self.bytes as f64/GIB as f64, self.pipelines));
        }
        pipe.say(note)?;
        let log = self.work.join(format!("metal-pack.{arch}.log"));
        if let Err(e) = fs::remove_file(&log)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        for (i, dst) in outs.iter().enumerate() {
            self.merge_part(pipe, i, dst, &log)?;
        }
        for dst in &outs {
            if !pso_archive::inspect(dst, self.maximum)?.valid {
                let size = dst.metadata()?.len() as f64 / GIB as f64;
                bail!(
                    "[RED] pso_offline: metal-pack output for {arch} exceeded 32-bit archive offset limits ({size:.2} GiB)"
                );
            }
        }
        pipe.send(("done",))
    }
}

fn session(pipe: &mut Pipe<'_>) -> Result<()> {
    let result = match pipe.read()? {
        Request::Compile(plan) => compile(pipe, *plan),
        Request::Merge(plan) => plan.run(pipe),
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) => pipe.send(("failed", error.to_string())),
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Usage: feo-pack pso-compiler");
    session(&mut Pipe {
        input: &mut io::stdin().lock(),
        output: &mut io::stdout().lock(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compiler_diagnostics_preserve_unicode_and_select_the_first_error() {
        let why = format!(
            "lead\r\nexit (1): ERROR  {} \r\nerror ignored",
            "🚀".repeat(300)
        );
        assert_eq!(compiler_line(&why), format!("ERROR  {}", "🚀".repeat(193)));
        assert_eq!(compiler_line("lead\nlast\r\n"), "last");
        assert_eq!(compiler_line(""), "");
    }

    #[test]
    fn a_truncated_merge_reply_never_yields_completed_outputs() -> Result<()> {
        let mut input = b"{\"op\":\"merge\",\"arch\":\"applegpu_test\",\"sdk\":\"macosx\",\"work\":\".\",\"part\":\"p\",\"chunks\":[],\"objects\":1,\"bytes\":1,\"pipelines\":1,\"maximum\":1}\nnull\n999".as_slice();
        let mut output = Vec::new();
        session(&mut Pipe {
            input: &mut input,
            output: &mut output,
        })?;
        let log = String::from_utf8(output)?;
        assert!(log.contains("\"failed\""));
        assert!(!log.contains("\"done\""));
        Ok(())
    }
}
