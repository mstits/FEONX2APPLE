//! Plan Metal prewarm jobs in one pass over the exported descriptors. Retain
//! complete groups before trying partial reuse. A retained member must match
//! both its host lookup key and its individual Metal compiler inputs.
use crate::{pso_schedule, regular::regular, shader_keys::hex};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write,
    io::{self, BufWriter, Read, Write as _},
    path::{Path, PathBuf},
    thread,
};

type Table<'a> = HashMap<String, &'a RawValue>;
type Digest32 = [u8; 32];

#[derive(Deserialize)]
struct Entry<'a> {
    key: Option<String>,
    sparse_fallback_key: Option<String>,
    kind: String,
    #[serde(borrow)]
    desc: &'a RawValue,
}

#[derive(Deserialize)]
struct Plan<'a> {
    #[serde(borrow)]
    entries: Vec<Entry<'a>>,
    fields: Vec<String>,
    libs: Table<'a>,
    lfns: Table<'a>,
    sfns: Table<'a>,
    size: usize,
    out: Option<PathBuf>,
    pw: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Request<'a> {
    #[serde(borrow)]
    plan: Option<Plan<'a>>,
    schedule: Option<Schedule<'a>>,
    config: Option<&'a RawValue>,
    archs: Vec<String>,
    platform: String,
    os_min: &'a RawValue,
    toolchain: &'a RawValue,
}

#[derive(Default, Deserialize)]
struct FunctionsIn<'a> {
    #[serde(default, borrow)]
    library_function_descriptors: Vec<&'a RawValue>,
    #[serde(default, borrow)]
    specialized_function_descriptors: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct Export<'a> {
    #[serde(default, borrow)]
    pipelines: Option<Vec<Entry<'a>>>,
    #[serde(default, borrow)]
    libraries: Vec<&'a RawValue>,
    #[serde(default, borrow)]
    function_descriptors: FunctionsIn<'a>,
}

#[derive(Deserialize)]
struct Schedule<'a> {
    #[serde(borrow)]
    doc: Export<'a>,
    fields: Vec<String>,
    size: usize,
    out: PathBuf,
    pw: PathBuf,
    export: PathBuf,
    trim: String,
    maximum: u64,
}

// Python sends sorted, compact, ensure_ascii JSON. Borrow descriptor values
// verbatim so float spelling, large integer constants and nested maps survive.
// Only newly synthesized labels and object names need escaping.
pub(super) fn canonical(value: &impl Serialize) -> Result<String> {
    let json = serde_json::to_string(value)?;
    if json.is_ascii() && !json.as_bytes().contains(&127) {
        return Ok(json);
    }
    let mut out = String::with_capacity(json.len());
    for c in json.encode_utf16() {
        if c < 127 {
            out.push(c as u8 as char);
        } else {
            write!(out, "\\u{c:04x}")?;
        }
    }
    Ok(out)
}

struct Target {
    start: Sha256,
    end: String,
}

impl Target {
    fn new(req: &Request, arch: &str) -> Result<Self> {
        Ok(Self {
            start: Sha256::new()
                .chain_update(b"prewarm-batch-1{\"arch\":")
                .chain_update(canonical(&arch)?)
                .chain_update(b",\"config\":"),
            end: format!(
                ",\"format\":1,\"os_min\":{},\"platform\":{},\"toolchain\":{}}}",
                req.os_min,
                canonical(&req.platform)?,
                req.toolchain
            ),
        })
    }
    fn digest(&self, config: &str) -> Digest32 {
        self.start
            .clone()
            .chain_update(config)
            .chain_update(&self.end)
            .finalize()
            .into()
    }
}

#[derive(Default, Serialize)]
struct Labels<'a> {
    libs: Vec<&'a str>,
    lfns: Vec<&'a str>,
    sfns: Vec<&'a str>,
}

#[derive(Default)]
struct Selection<'a> {
    labels: Labels<'a>,
    functions: HashSet<&'a str>,
    libraries: HashSet<&'a str>,
}

impl<'a> Selection<'a> {
    fn add(&mut self, plan: &'a Plan, reference: &str) -> Result<()> {
        let mut next = reference.to_owned();
        let start = self.labels.sfns.len();
        while !next.is_empty() {
            let name = next.strip_prefix("fnd:").unwrap_or(&next);
            if let Some((label, raw)) = plan.sfns.get_key_value(name) {
                if !self.functions.insert(label) {
                    ensure!(
                        !self.labels.sfns[start..].contains(&name),
                        "Cyclic Metal specialization"
                    );
                    break;
                }
                self.labels.sfns.push(label);
                #[derive(Deserialize)]
                struct Specialized {
                    #[serde(default)]
                    function_descriptor: Option<String>,
                }
                next = serde_json::from_str::<Specialized>(raw.get())?
                    .function_descriptor
                    .unwrap_or_default();
                continue;
            }
            if let Some((label, raw)) = plan.lfns.get_key_value(name)
                && self.functions.insert(label)
            {
                self.labels.lfns.push(label);
                #[derive(Deserialize)]
                struct Function {
                    #[serde(default)]
                    library: String,
                }
                let lib = serde_json::from_str::<Function>(raw.get())?.library;
                let lib = lib.strip_prefix("lib:").unwrap_or(&lib);
                if let Some((label, _)) = plan.libs.get_key_value(lib)
                    && self.libraries.insert(label)
                {
                    self.labels.libs.push(label);
                }
            }
            break;
        }
        // The compiler expects a specialization's dependencies first.
        self.labels.sfns[start..].reverse();
        Ok(())
    }
}

// Declaration order is the sorted order used by the v1 cache identity.
#[derive(Serialize)]
struct Library {
    label: String,
    path: String,
}
#[derive(Serialize)]
struct Functions<'a> {
    library_function_descriptors: Vec<&'a RawValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    specialized_function_descriptors: Vec<&'a RawValue>,
}
#[derive(Serialize)]
struct Script<'a> {
    function_descriptors: Functions<'a>,
    libraries: Vec<Library>,
    pipeline_descriptors: BTreeMap<&'a str, Vec<&'a RawValue>>,
}

impl Plan<'_> {
    fn script(&self, rows: &[usize]) -> Result<(Labels<'_>, String)> {
        let mut selection = Selection::default();
        let mut pd = BTreeMap::<&str, Vec<_>>::new();
        for &row in rows {
            let e = &self.entries[row];
            let fields: Table = serde_json::from_str(e.desc.get())?;
            for field in &self.fields {
                if let Some(raw) = fields.get(field)
                    && let Some(name) = serde_json::from_str::<Option<String>>(raw.get())?
                {
                    selection.add(self, &name)?;
                }
            }
            pd.entry(&e.kind).or_default().push(e.desc);
        }
        let labels = selection.labels;
        let script = Script {
            function_descriptors: Functions {
                library_function_descriptors: labels.lfns.iter().map(|&k| self.lfns[k]).collect(),
                specialized_function_descriptors: labels
                    .sfns
                    .iter()
                    .map(|&k| self.sfns[k])
                    .collect(),
            },
            libraries: labels
                .libs
                .iter()
                .map(|l| {
                    let label = l.to_uppercase();
                    Library {
                        path: format!("{label}.metallib"),
                        label,
                    }
                })
                .collect(),
            pipeline_descriptors: pd,
        };
        Ok((labels, canonical(&script)?))
    }
    fn member(&self, target: &Target, row: usize) -> Result<Digest32> {
        Ok(target.digest(&self.script(&[row])?.1))
    }
}

fn read_record(path: &Path, size: usize, width: usize, offset: usize) -> Option<Vec<u8>> {
    let expected = width.checked_mul(size)?.checked_add(offset)?;
    let file = regular(path).ok()?;
    if file.metadata().ok()?.len() != expected as u64 {
        return None;
    }
    let mut data = Vec::with_capacity(expected);
    file.take(expected as u64 + 1).read_to_end(&mut data).ok()?;
    (data.len() == expected).then_some(data)
}

pub(crate) fn index(path: &Path, size: usize) -> Option<Vec<u64>> {
    let data = read_record(path, size, 8, 16)?;
    if !data.starts_with(b"DMPSOIX2\x01\0\0\0")
        || data[12..16] != u32::try_from(size).ok()?.to_le_bytes()
    {
        return None;
    }
    let keys: Vec<_> = data[16..]
        .as_chunks::<8>()
        .0
        .iter()
        .map(|b| u64::from_le_bytes(*b))
        .collect();
    (keys.iter().collect::<HashSet<_>>().len() == size).then_some(keys)
}

fn members(path: &Path, size: usize) -> Option<Vec<u8>> {
    let data = read_record(path, size, 40, 64)?;
    (data[..32] == Sha256::digest(&data[32..])[..]).then_some(data)
}

fn complete(folder: &Path, key: &str) -> bool {
    let base = folder.join(&key[..24]);
    let size = |ext| {
        Some(
            regular(&base.with_extension(ext))
                .ok()?
                .metadata()
                .ok()?
                .len(),
        )
    };
    let mut stamp = String::new();
    size("mtl4a").is_some_and(|n| n > 0)
        && size("failed") == Some(0)
        && matches!(base.with_extension("sparse").try_exists(), Ok(false))
        && regular(&base.with_extension("key")).is_ok_and(|f| {
            f.take(4097)
                .read_to_string(&mut stamp)
                .is_ok_and(|n| n <= 4096 && stamp.trim() == key)
        })
}

fn indexes(folder: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut paths: Vec<_> = folder
        .read_dir()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with(prefix) && name.ends_with(".keys"))
                .then(|| (name.chars().count(), name, entry.path()))
        })
        .collect();
    paths.sort_unstable();
    paths.into_iter().map(|(_, _, p)| p).collect()
}

struct Group {
    rows: Vec<usize>,
    subset: Option<Vec<u8>>,
}

#[derive(Serialize)]
struct Job<'a> {
    rows: Vec<usize>,
    labels: Option<Labels<'a>>,
    keys: Vec<String>,
    // None removes an obsolete record, "" preserves a verified record.
    members: Option<String>,
}

struct Planner<'a> {
    plan: &'a Plan<'a>,
    keys: Vec<Option<u64>>,
    targets: Vec<Target>,
    folder: Option<PathBuf>,
    size: usize,
}

impl<'a> Planner<'a> {
    fn subset(&self, path: &Path, pending: &mut HashMap<u64, usize>) -> Result<Option<Group>> {
        // Require 90% of the original archive, even after repeated edits.
        let minimum = self.size - self.size / 10;
        if pending.len() < minimum {
            return Ok(None);
        }
        let Some(data) = members(path, self.size) else {
            return Ok(None);
        };
        if !complete(path.parent().unwrap(), &hex(&data[32..64])) {
            return Ok(None);
        }
        let candidates: Vec<_> = data[64..]
            .as_chunks::<40>()
            .0
            .iter()
            .filter_map(|record| {
                let key = u64::from_le_bytes(record[..8].try_into().unwrap());
                pending.get(&key).map(|&i| (i, &record[8..]))
            })
            .collect();
        if candidates.len() < minimum {
            return Ok(None);
        }
        let mut rows = Vec::new();
        let mut used = HashSet::new();
        for (i, hash) in candidates {
            if !used.insert(i) {
                return Ok(None);
            }
            if self.plan.member(&self.targets[0], i)? == hash {
                rows.push(i);
            }
        }
        if rows.len() < minimum {
            return Ok(None);
        }
        for &i in &rows {
            pending.remove(&self.keys[i].unwrap());
        }
        Ok(Some(Group {
            rows,
            subset: Some(data),
        }))
    }

    fn groups(&self, archs: &[String]) -> Result<Vec<Group>> {
        let mut pending: HashMap<_, _> = self
            .keys
            .iter()
            .enumerate()
            .filter_map(|(i, k)| Some(((*k)?, i)))
            .collect();
        let mut groups = Vec::new();
        let mut candidates = Vec::new();
        let unique = pending.len() == self.keys.len();
        if unique && let (Some(pw), Some(out)) = (&self.plan.pw, &self.plan.out) {
            for arch in archs {
                let work = pw.join(arch);
                for (folder, prefix) in [(&work, "batch-"), (out, &format!("{arch}-prewarm-"))] {
                    for file in indexes(folder, prefix) {
                        if pending.len() >= self.size
                            && let Some(keys) = index(&file, self.size)
                            && keys.iter().all(|k| pending.contains_key(k))
                        {
                            let rows = keys.iter().map(|k| pending.remove(k).unwrap()).collect();
                            groups.push(Some(Group { rows, subset: None }));
                        } else if self.folder.is_some() && folder != out {
                            // Reserve the old position even if a later full group wins.
                            candidates.push((groups.len(), file.with_extension("members")));
                            groups.push(None);
                        }
                    }
                }
            }
            for (i, path) in candidates {
                groups[i] = self.subset(&path, &mut pending)?;
            }
        }
        let tail: Vec<_> = (0..self.keys.len())
            .filter(|&i| !unique || pending.contains_key(&self.keys[i].unwrap()))
            .collect();
        Ok(groups
            .into_iter()
            .flatten()
            .chain(tail.chunks(self.size).map(|rows| Group {
                rows: rows.to_vec(),
                subset: None,
            }))
            .collect())
    }

    fn record(&self, n: usize, rows: &[usize], digest: Digest32) -> Result<Option<String>> {
        let Some(folder) = &self.folder else {
            return Ok(None);
        };
        if rows.len() != self.size {
            return Ok(None);
        }
        let Some(keys) = rows
            .iter()
            .map(|&i| self.keys[i])
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(None);
        };
        if keys.iter().collect::<HashSet<_>>().len() != self.size {
            return Ok(None);
        }
        let path = folder.join(format!("batch-{n:02}.members"));
        if let Some(old) = members(&path, self.size)
            && old[32..64] == digest
            && old[64..]
                .as_chunks::<40>()
                .0
                .iter()
                .zip(&keys)
                .all(|(r, k)| r[..8] == k.to_le_bytes())
        {
            return Ok(Some(String::new()));
        }
        let mut data = vec![0; 32];
        data.extend(digest);
        for (key, &i) in keys.into_iter().zip(rows) {
            data.extend(key.to_le_bytes());
            data.extend(if self.size == 1 {
                digest
            } else {
                self.plan.member(&self.targets[0], i)?
            });
        }
        let sum = Sha256::digest(&data[32..]);
        data[..32].copy_from_slice(&sum);
        Ok(Some(hex(&data)))
    }

    fn job(&self, n: usize, group: &Group) -> Result<Job<'a>> {
        let rows = group.rows.clone();
        if let Some(record) = &group.subset {
            return Ok(Job {
                rows,
                labels: None,
                keys: vec![hex(&record[32..64])],
                members: Some(hex(record)),
            });
        }
        let (labels, config) = self.plan.script(&rows)?;
        let digests: Vec<_> = self.targets.iter().map(|t| t.digest(&config)).collect();
        let members = self.record(n, &rows, digests[0])?;
        Ok(Job {
            rows,
            labels: Some(labels),
            keys: digests.iter().map(|d| hex(d)).collect(),
            members,
        })
    }

    fn jobs(&self, archs: &[String]) -> Result<Vec<Job<'a>>> {
        let groups = self.groups(archs)?;
        // Parallelize independent descriptor walks only for large exports.
        // Cache winners and result order are fixed before spawning any workers.
        let workers = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
            .min(self.keys.len().div_ceil(512))
            .min(groups.len());
        if workers <= 1 {
            return groups
                .iter()
                .enumerate()
                .map(|(n, g)| self.job(n, g))
                .collect();
        }
        let width = groups.len().div_ceil(workers);
        thread::scope(|s| {
            let handles: Vec<_> = groups
                .chunks(width)
                .enumerate()
                .map(|(n, chunk)| {
                    s.spawn(move || {
                        chunk
                            .iter()
                            .enumerate()
                            .map(|(i, g)| self.job(n * width + i, g))
                            .collect::<Result<Vec<_>>>()
                    })
                })
                .collect();
            let mut jobs = Vec::with_capacity(groups.len());
            for handle in handles {
                jobs.extend(
                    handle
                        .join()
                        .map_err(|_| anyhow::anyhow!("Metal job worker panicked"))??,
                );
            }
            Ok(jobs)
        })
    }
}

fn jobs<'a>(req: &Request<'_>, plan: &'a Plan<'a>, targets: Vec<Target>) -> Result<Vec<Job<'a>>> {
    let keys = plan
        .entries
        .iter()
        .map(|e| crate::pso_records::key(e.key.as_deref()))
        .collect::<Result<Vec<_>>>()?;
    let folder = if targets.len() == 1 && plan.size != 0 && req.platform == "macos" {
        plan.pw.as_ref().map(|pw| pw.join(&req.archs[0]))
    } else {
        None
    };
    let size = if plan.size == 0 {
        keys.len().max(1)
    } else {
        plan.size
    };
    let planner = Planner {
        plan,
        keys,
        targets,
        folder,
        size,
    };
    planner.jobs(&req.archs)
}

#[derive(Deserialize)]
struct Label {
    label: String,
}

type Indices = HashMap<String, usize>;

// Mirror the exporter's "last label wins" rule for duplicate definitions.
// The planner views sorted descriptors for cache identities. The callbacks
// fetch the corresponding unsorted originals only when compilation is needed.
fn by_label<'a>(values: Vec<&'a RawValue>) -> Result<(Table<'a>, Indices)> {
    let mut table = Table::with_capacity(values.len());
    let mut indices = Indices::with_capacity(values.len());
    for (n, value) in values.into_iter().enumerate() {
        let Label { label } = serde_json::from_str(value.get())?;
        indices.insert(label.clone(), n);
        table.insert(label, value);
    }
    Ok((table, indices))
}

fn project(
    job: Job<'_>,
    entries: &[Entry<'_>],
    libs: &Indices,
    lfns: &Indices,
    sfns: &Indices,
) -> pso_schedule::Job {
    let rows = job
        .rows
        .iter()
        .map(|&i| {
            let row = &entries[i];
            (
                row.kind.clone(),
                row.key.clone(),
                row.sparse_fallback_key.clone(),
            )
        })
        .collect();
    let compile = job.labels.map(|labels| pso_schedule::Projection {
        rows: job.rows,
        libraries: labels.libs.into_iter().map(|k| libs[k]).collect(),
        functions: labels.lfns.into_iter().map(|k| lfns[k]).collect(),
        specialized: labels.sfns.into_iter().map(|k| sfns[k]).collect(),
    });
    pso_schedule::Job {
        rows,
        subset: compile.is_none(),
        compile,
        keys: job.keys,
        members: job.members,
    }
}

impl Schedule<'_> {
    fn plan(self, req: &Request<'_>, targets: Vec<Target>) -> Result<pso_schedule::Plan> {
        let entries = self.doc.pipelines.unwrap_or_default();
        ensure!(
            !entries.is_empty(),
            "the prebuild exporter produced 0 pipelines"
        );
        let fns = self.doc.function_descriptors;
        let (libs, lib_indices) = by_label(self.doc.libraries)?;
        let (lfns, lfn_indices) = by_label(fns.library_function_descriptors)?;
        let (sfns, sfn_indices) = by_label(fns.specialized_function_descriptors)?;
        let plan = Plan {
            entries,
            libs,
            lfns,
            sfns,
            fields: self.fields,
            size: self.size,
            out: Some(self.out.clone()),
            pw: Some(self.pw.clone()),
        };
        let jobs = jobs(req, &plan, targets)?
            .into_iter()
            .map(|job| project(job, &plan.entries, &lib_indices, &lfn_indices, &sfn_indices))
            .collect();
        Ok(pso_schedule::Plan {
            out: self.out,
            export: self.export,
            pw: self.pw,
            archs: req.archs.clone(),
            platform: req.platform.clone(),
            trim: self.trim,
            maximum: self.maximum,
            jobs,
        })
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "metal-jobs reads a JSON request on stdin");
    let mut data = Vec::new();
    io::stdin().lock().read_to_end(&mut data)?;
    let mut req: Request = serde_json::from_slice(&data)?;
    ensure!(!req.archs.is_empty(), "Missing Metal target");
    let targets: Vec<_> = req
        .archs
        .iter()
        .map(|a| Target::new(&req, a))
        .collect::<Result<_>>()?;
    if let Some(config) = req.config {
        serde_json::to_writer(io::stdout().lock(), &hex(&targets[0].digest(config.get())))?;
        return Ok(());
    }
    if let Some(schedule) = req.schedule.take() {
        #[derive(Serialize)]
        struct Message {
            op: &'static str,
            plan: pso_schedule::Plan,
        }
        let message = Message {
            op: "schedule",
            plan: schedule.plan(&req, targets)?,
        };
        let mut out = BufWriter::new(io::stdout().lock());
        serde_json::to_writer(&mut out, &message)?;
        out.write_all(b"\n")?;
        out.flush()?;
        return Ok(());
    }
    let plan = req.plan.as_ref().context("Missing Metal prewarm plan")?;
    serde_json::to_writer(io::stdout().lock(), &jobs(&req, plan, targets)?)?;
    Ok(())
}
