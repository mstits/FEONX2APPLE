// SPDX-License-Identifier: MIT
//! Coordinate offline Metal builds. A single session schedules the render
//! groups, waits for them to finish, then schedules the cheaper compute jobs.
//! Only the compiler callbacks and temporary Metal files live in the driver.
use crate::{
    pso_compiler::Pipe,
    pso_worker::{Cache, Report},
    shader_keys::{digest, hex},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json, ser::Formatter};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Key(Box<Run>),
    Current {
        work: PathBuf,
        arch: String,
        key: String,
        tag: String,
        piece: bool,
    },
    Groups {
        counts: [usize; 2],
        sizes: [usize; 2],
    },
    Workers {
        cpus: u64,
        memory: u64,
    },
}

#[derive(Deserialize)]
struct Run {
    image: PathBuf,
    root: PathBuf,
    code: BTreeSet<String>,
    pairs: (String, Vec<u64>),
    computes: Option<(Vec<String>, BTreeSet<String>)>,
    depth: String,
    archs: Vec<String>,
    platform: String,
    os_min: Option<String>,
    toolchain: String,
    batch: u64,
    parts: [u64; 3],
}

// Version 2 keys use json.dumps(sort_keys=True), including its default
// separators and ASCII escapes. This differs from the compact archive keys.
pub(crate) struct KeyFormat;
impl Formatter for KeyFormat {
    fn begin_array_value<W: Write + ?Sized>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }

    fn begin_object_key<W: Write + ?Sized>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.begin_array_value(w, first)
    }

    fn begin_object_value<W: Write + ?Sized>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }

    fn write_string_fragment<W: Write + ?Sized>(&mut self, w: &mut W, s: &str) -> io::Result<()> {
        if s.bytes().all(|c| c < 127) {
            return w.write_all(s.as_bytes());
        }
        for unit in s.encode_utf16() {
            if unit < 127 {
                w.write_all(&[unit as u8])?;
            } else {
                write!(w, "\\u{unit:04x}")?;
            }
        }
        Ok(())
    }
}

fn run_key(run: Run) -> Result<Value> {
    let st = fs::metadata(&run.image)?;
    ensure!(st.is_file(), "Expected Metal library image");
    let ns = |s: i64, n: i64| {
        s.checked_mul(1_000_000_000)
            .and_then(|t| t.checked_add(n))
            .context("Invalid Metal image timestamp")
    };
    let modified = ns(st.mtime(), st.mtime_nsec())?;
    let changed = ns(st.ctime(), st.ctime_nsec())?;
    let mut code = Vec::with_capacity(run.code.len());
    let mut buf = vec![0u8; 64 * 1024];
    for source in run.code {
        let path = Path::new(&source);
        let relative = path
            .strip_prefix(&run.root)
            .context("Metal input outside runtime")?;
        code.push((relative.to_owned(), hex(&digest(path, &mut buf)?)));
    }
    let (computes, manifest) = run.computes.unzip();
    let mut inputs = json!({
        "format": 2,
        // A rewrite that preserves mtime and size must miss the quick cache.
        "image": [run.image, st.ino(), st.len(), modified, changed],
        "pairs": run.pairs, "computes": computes, "manifest_computes": manifest,
        "depth": run.depth, "archs": run.archs, "platform": run.platform,
        "os_min": run.os_min, "toolchain": run.toolchain, "batch": run.batch,
        "parts": run.parts, "code": code,
    });
    inputs.sort_all_objects();
    let mut data = Vec::new();
    inputs.serialize(&mut serde_json::Serializer::with_formatter(
        &mut data, KeyFormat,
    ))?;
    Ok(Value::String(hex(&Sha256::digest(&data))))
}

pub(super) fn current(work: &Path, arch: &str, key: &str, tag: &str, piece: bool) -> bool {
    if piece
        && !work
            .join(format!("{arch}.mtl4a"))
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
    {
        return false;
    }
    let path = work.join(format!("key.{arch}"));
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 4096)
        || !fs::read_to_string(path).is_ok_and(|s| s.trim() == key)
    {
        return false;
    }
    // Only the first line matters. A nonempty unversioned failure list
    // means this batch predates sparse specialization retries.
    let path = work.join(format!("failed.{arch}.tsv"));
    match path.symlink_metadata() {
        Err(e) => e.kind() == io::ErrorKind::NotFound,
        Ok(m) if m.is_file() => {
            let Ok(f) = fs::File::open(path) else {
                return false;
            };
            let mut prefix = Vec::new();
            if f.take(tag.len() as u64 + 1)
                .read_to_end(&mut prefix)
                .is_err()
            {
                return false;
            }
            prefix.is_empty()
                || prefix
                    .strip_prefix(tag.as_bytes())
                    .is_some_and(|suffix| matches!(suffix, b"" | b"\r" | b"\n"))
        }
        _ => false,
    }
}

#[derive(Serialize)]
pub(super) struct Group {
    pub(super) name: String,
    render: bool,
    first: usize,
    end: usize,
    number: usize,
    total: usize,
}

pub(super) fn groups(counts: [usize; 2], sizes: [usize; 2]) -> Result<Vec<Group>> {
    let mut groups = Vec::new();
    for (kind, (count, width)) in counts.into_iter().zip(sizes).enumerate() {
        let width = if width == 0 { count.max(1) } else { width };
        let total = count.div_ceil(width);
        groups.try_reserve(total)?;
        let prefix = if kind == 0 { "" } else { "c" };
        for (index, first) in (0..count).step_by(width).enumerate() {
            let number = index + 1;
            groups.push(Group {
                name: format!("{prefix}{number:05}"),
                render: kind == 0,
                first,
                end: count.min(first.saturating_add(width)),
                number,
                total,
            });
        }
    }
    Ok(groups)
}

type Base = [String; 4];
type Compute = Vec<String>;
type Function = [String; 2];

#[derive(Deserialize)]
struct Build {
    bases: Vec<Base>,
    computes: Vec<Compute>,
    sizes: [usize; 2],
    workers: [i64; 2],
    cache: Option<Cache>,
}

#[derive(Default)]
struct History {
    bad: HashSet<Function>,
    clean: HashSet<Function>,
    sparse: HashSet<Function>,
}

fn functions(base: &Base) -> [Function; 2] {
    let [v, ve, f, fe] = base;
    [[v.clone(), ve.clone()], [f.clone(), fe.clone()]]
}

impl History {
    // Never send the accumulated history of a large build to every worker.
    // Only functions in this batch can affect its compiler retries.
    fn snapshot(&self, batch: &[Base]) -> [Vec<Function>; 3] {
        let mut result = [vec![], vec![], vec![]];
        for f in batch.iter().flat_map(functions).collect::<BTreeSet<_>>() {
            for (dest, set) in result
                .iter_mut()
                .zip([&self.bad, &self.clean, &self.sparse])
            {
                if set.contains(&f) {
                    dest.push(f.clone());
                }
            }
        }
        result
    }

    fn observe(&mut self, batch: &[Base], report: &Report) {
        let mut skipped: HashSet<_> = report.failed.iter().map(Base::as_slice).collect();
        skipped.extend(
            report
                .sparse
                .iter()
                .filter(|(k, _)| k == "b")
                .map(|(_, b)| b.as_slice()),
        );
        for f in batch
            .iter()
            .filter(|b| !skipped.contains(b.as_slice()))
            .flat_map(functions)
        {
            self.bad.remove(&f);
            self.sparse.remove(&f);
            self.clean.insert(f);
        }
        // A function once seen clean stays clean even when a concurrent
        // worker, started from an older snapshot, reports a failure later.
        self.bad.extend(
            report
                .failed
                .iter()
                .flat_map(functions)
                .filter(|f| !self.clean.contains(f)),
        );
        self.sparse.extend(
            report
                .recovered
                .iter()
                .filter(|f| !self.clean.contains(*f))
                .cloned(),
        );
    }
}

fn read<T: DeserializeOwned>(input: &mut dyn BufRead) -> Result<T> {
    let mut line = String::new();
    ensure!(
        input.read_line(&mut line)? != 0,
        "Incomplete Metal build session"
    );
    Ok(serde_json::from_str(&line)?)
}

fn send(output: &mut dyn Write, value: impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *output, &value)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

fn schedule(input: &mut dyn BufRead, output: &mut dyn Write) -> Result<()> {
    let build: Build = read(input)?;
    let groups = groups([build.bases.len(), build.computes.len()], build.sizes)?;
    if let Some(cache) = &build.cache {
        cache.prepare(groups.iter().map(|g| g.name.as_str()))?;
    }
    let split = groups.partition_point(|g| g.render);
    let mut workers = build.workers.map(|v| v.max(1) as usize);
    workers[0] = workers[0].min(split);
    workers[1] = workers[1].min(groups.len() - split);
    send(output, ("plan", workers[0].max(workers[1]).max(1), &groups))?;
    let mut history = History::default();
    let mut reports: Vec<Option<Report>> = (0..groups.len()).map(|_| None).collect();
    for (mut next, end, width) in [(0, split, workers[0]), (split, groups.len(), workers[1])] {
        let mut running = HashSet::new();
        while next < end || !running.is_empty() {
            let mut jobs = Vec::new();
            while next < end && running.len() < width {
                let g = &groups[next];
                let state = g
                    .render
                    .then(|| history.snapshot(&build.bases[g.first..g.end]));
                jobs.push((next, state));
                running.insert(next);
                next += 1;
            }
            send(output, ("jobs", jobs))?;
            let finished: Vec<Report> = if let Some(cache) = &build.cache {
                let mut pipe = Pipe::new(input, output);
                let completed: Vec<(usize, bool, Vec<Function>)> = pipe.read()?;
                let mut results = Vec::with_capacity(completed.len());
                for item in completed {
                    ensure!(running.contains(&item.0), "Unexpected Metal worker result");
                    let group = &groups[item.0];
                    results.push(cache.finish(&mut pipe, &group.name, group.render, item)?);
                }
                results
            } else {
                read(input)?
            };
            ensure!(!finished.is_empty(), "Missing Metal worker result");
            for report in finished {
                let i = report.index;
                ensure!(running.remove(&i), "Unexpected Metal worker result");
                let g = &groups[i];
                if g.render {
                    history.observe(&build.bases[g.first..g.end], &report);
                }
                reports[i] = Some(report);
            }
        }
    }

    // Completion order only affects scheduling. Reassemble failures and
    // pipeline indices in the same order as metal-pack consumes the pieces.
    let mut failed = Vec::new();
    let mut kernels = Vec::new();
    let mut sparse = BTreeSet::new();
    for report in reports {
        let report = report.context("Missing Metal batch")?;
        failed.extend(report.failed);
        kernels.extend(report.kernels);
        sparse.extend(report.sparse);
    }
    let counts: Vec<_> = groups.iter().map(|g| g.end - g.first).collect();
    send(output, ("merge", counts, &failed, &kernels, sparse))?;
    let lengths: Vec<usize> = read(input)?;
    let failed: HashSet<_> = failed.into_iter().collect();
    let kernels: HashSet<_> = kernels.into_iter().collect();
    let mut chunks = Vec::new();
    let mut rest = groups.as_slice();
    for n in lengths {
        ensure!(n != 0 && n <= rest.len(), "Invalid Metal part length");
        let (part, remaining) = rest.split_at(n);
        rest = remaining;
        let (mut render, mut compute) = (Vec::new(), Vec::new());
        for g in part {
            let range = g.first..g.end;
            if g.render {
                render.extend(range.filter(|i| !failed.contains(&build.bases[*i])));
            } else {
                compute.extend(range.filter(|i| !kernels.contains(&build.computes[*i])));
            }
        }
        chunks.push((render, compute));
    }
    ensure!(rest.is_empty(), "Missing Metal archive parts");
    send(output, ("done", chunks))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    if let [mode] = args
        && mode == Path::new("schedule")
    {
        return schedule(&mut input, &mut output);
    }
    ensure!(args.is_empty(), "Usage: feo-pack pso-build [schedule]");
    let result = match serde_json::from_reader(input)? {
        Request::Key(k) => run_key(*k)?,
        Request::Current {
            work,
            arch,
            key,
            tag,
            piece,
        } => Value::Bool(current(&work, &arch, &key, &tag, piece)),
        Request::Groups { counts, sizes } => serde_json::to_value(groups(counts, sizes)?)?,
        Request::Workers { cpus, memory } => json!(crate::pso_config::base_jobs(cpus, memory)),
    };
    send(&mut output, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(index: usize) -> Value {
        json!({"index":index,"failed":[],"kernels":[],"sparse":[],"recovered":[]})
    }

    fn simulate(lines: &[Value]) -> Result<Vec<Value>> {
        let mut data = Vec::new();
        for line in lines {
            send(&mut data, line)?;
        }
        let mut out = Vec::new();
        schedule(&mut data.as_slice(), &mut out)?;
        Ok(serde_json::Deserializer::from_slice(&out)
            .into_iter()
            .collect::<serde_json::Result<_>>()?)
    }

    #[test]
    fn completion_order_cannot_reorder_failures_or_advance_compute() -> Result<()> {
        let build = json!({
            "bases":[["a","v","b","f"],["c","v","d","f"],["c","v","e","f"]],
            "computes":[["k","entry"]],
            "sizes":[1,1],"workers":[2,3],
        });
        let mut a = report(0);
        let mut b = report(1);
        a["failed"] = json!([build["bases"][0]]);
        b["failed"] = json!([build["bases"][1]]);
        let result = simulate(&[
            build,
            json!([b]),
            json!([report(2)]),
            json!([a]),
            json!([report(3)]),
            json!([2, 2]),
        ])?;
        assert_eq!(result[0][1], 2);
        assert_eq!(result[1][1].as_array().unwrap().len(), 2);
        assert_eq!(result[2], json!(["jobs", [[2, [[["c", "v"]], [], []]]]]));
        assert_eq!(result[3], json!(["jobs", []]));
        assert_eq!(result[4], json!(["jobs", [[3, null]]]));
        assert_eq!(
            result[5][2],
            json!([["a", "v", "b", "f"], ["c", "v", "d", "f"]])
        );
        assert_eq!(result[6], json!(["done", [[[], []], [[2], [0]]]]));
        Ok(())
    }

    #[test]
    fn reject_missing_duplicate_and_unscheduled_completions() {
        let build = json!({"bases":[], "computes":[["k","main"],["u","main"]],
                           "sizes":[0,1], "workers":[1,1]});
        for completion in [json!([]), json!([report(1)]), json!([report(0), report(0)])] {
            assert!(simulate(&[build.clone(), completion]).is_err());
        }
        for parts in [json!([1]), json!([0, 2]), json!([3]), json!([])] {
            assert!(
                simulate(&[build.clone(), json!([report(0)]), json!([report(1)]), parts]).is_err()
            );
        }
    }
}
