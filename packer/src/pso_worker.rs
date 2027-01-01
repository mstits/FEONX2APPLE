// SPDX-License-Identifier: MIT
//! Cache one offline Metal batch. The key is the commit record: remove a
//! stale key before leasing scratch, then publish both sidecars and the
//! archive before installing a new key. The scheduler reads completed
//! groups itself so a hit doesn't need another process to decode the TSVs.
use crate::{files::lines, pso_archive, pso_build, pso_compiler::Pipe, regular::regular};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

type Row = Vec<String>;
pub(super) type Failed = (Vec<Row>, Vec<Row>);
pub(super) type Sparse = BTreeSet<(String, Row)>;
type Function = [String; 2];
type Declarations = HashMap<String, HashMap<String, Vec<String>>>;

#[derive(Deserialize)]
pub(super) struct Cache {
    work: PathBuf,
    arch: String,
}

#[derive(Deserialize)]
pub(super) struct Report {
    pub(super) index: usize,
    pub(super) failed: Vec<[String; 4]>,
    pub(super) kernels: Vec<Row>,
    pub(super) sparse: Sparse,
    pub(super) recovered: Vec<Function>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Action {
    ReadFailed,
    ReadSparse,
    WriteFailed { tag: String, failed: Failed },
    WriteSparse { sparse: Sparse },
}

#[derive(Deserialize)]
struct Request {
    cache: Cache,
    action: Action,
}

#[derive(Deserialize)]
struct Batch {
    cache: Cache,
    tag: String,
    count: u64,
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => Ok(other?),
    }
}

fn store(path: &Path, text: &str) -> Result<()> {
    if text.is_empty() {
        return remove(path);
    }
    pso_archive::write_changed(path, text)
}

fn rows(path: &Path) -> Result<String> {
    if !path.is_file() {
        return Ok(String::new());
    }
    Ok(io::read_to_string(regular(path)?)?)
}

fn fields(text: &str) -> impl Iterator<Item = (&str, Row)> {
    lines(text)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(|s| {
            let mut columns = s.split('\t');
            (
                columns.next().unwrap_or_default(),
                columns.map(str::to_owned).collect(),
            )
        })
}

fn append(text: &mut String, kind: &str, row: &[String]) {
    text.push_str(kind);
    for field in row {
        text.push('\t');
        text.push_str(field);
    }
    text.push('\n');
}

impl Cache {
    pub(super) fn new(work: &Path, arch: &str) -> Self {
        Self {
            work: work.to_owned(),
            arch: arch.to_owned(),
        }
    }

    fn path(&self, prefix: &str) -> PathBuf {
        self.work.join(format!("{prefix}.{}.tsv", self.arch))
    }

    pub(super) fn failed(&self) -> Result<Failed> {
        let mut bases = Vec::new();
        let mut kernels = Vec::new();
        for (kind, row) in fields(&rows(&self.path("failed"))?) {
            // The legacy reader accepts all non-base rows as kernels.
            if kind == "base" {
                bases.push(row);
            } else {
                kernels.push(row);
            }
        }
        Ok((bases, kernels))
    }

    pub(super) fn sparse(&self) -> Result<Sparse> {
        Ok(fields(&rows(&self.path("sparse_fallback"))?)
            .filter_map(|(kind, row)| match (kind, row.len()) {
                ("base", 4) => Some(("b".to_owned(), row)),
                ("compute", 2 | 3) => Some(("c".to_owned(), row)),
                _ => None,
            })
            .collect())
    }

    pub(super) fn write_failed(&self, tag: &str, (bases, kernels): &Failed) -> Result<()> {
        let mut text = String::new();
        if !bases.is_empty() || !kernels.is_empty() {
            text.push_str(tag);
            text.push('\n');
            for base in bases {
                append(&mut text, "base", base);
            }
            for kernel in kernels {
                append(&mut text, "compute", kernel);
            }
        }
        store(&self.path("failed"), &text)
    }

    pub(super) fn write_sparse(&self, sparse: &Sparse) -> Result<()> {
        let mut text = String::new();
        for (kind, row) in sparse {
            append(&mut text, if kind == "b" { "base" } else { "compute" }, row);
        }
        store(&self.path("sparse_fallback"), &text)
    }

    fn folder(&self) -> PathBuf {
        self.work.join(format!("batches.{}", self.arch))
    }

    /// Only a batch directory from a previous, longer plan can be stale.
    /// Leave sibling metadata alone. Never descend through a symlink.
    pub(super) fn prepare<'a>(&self, names: impl Iterator<Item = &'a str>) -> Result<()> {
        pso_archive::validate_arch(&self.arch)?;
        let folder = self.folder();
        if !folder.try_exists()? {
            return Ok(());
        }
        ensure!(
            folder.symlink_metadata()?.is_dir(),
            "Invalid Metal batch directory"
        );
        let keep: HashSet<_> = names.collect();
        for entry in folder.read_dir()? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name
                .strip_prefix('c')
                .unwrap_or(&name)
                .starts_with(|c: char| c.is_ascii_digit())
                && !keep.contains(name.as_ref())
            {
                ensure!(entry.file_type()?.is_dir(), "Invalid stale Metal batch");
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    pub(super) fn finish(
        &self,
        pipe: &mut Pipe<'_>,
        name: &str,
        render: bool,
        (index, reused, mut recovered): (usize, bool, Vec<Function>),
    ) -> Result<Report> {
        let batch = Self {
            work: self.folder().join(name),
            arch: self.arch.clone(),
        };
        let (bases, kernels) = batch.failed()?;
        let failed = bases
            .into_iter()
            .map(|b| {
                b.try_into()
                    .map_err(|_| anyhow::anyhow!("Invalid cached Metal base"))
            })
            .collect::<Result<_>>()?;
        let sparse = batch.sparse()?;
        if reused {
            // A hit has no compiler callbacks. Restore only the functions
            // actually declaring dm_sparse_off in the cached sparse bases.
            recovered.clear();
            if render {
                let functions: BTreeSet<_> = sparse
                    .iter()
                    .filter(|(kind, _)| kind == "b")
                    .flat_map(|(_, row)| row.as_chunks::<2>().0.iter())
                    .collect();
                if !functions.is_empty() {
                    let names: BTreeSet<_> = functions.iter().map(|f| &f[0]).collect();
                    let declared: Declarations = pipe.call(("declarations", names))?;
                    recovered.extend(
                        functions
                            .into_iter()
                            .filter(|[lib, entry]| {
                                declared
                                    .get(lib)
                                    .and_then(|entries| entries.get(entry))
                                    .is_some_and(|values| {
                                        values.iter().any(|v| v == "dm_sparse_off")
                                    })
                            })
                            .cloned(),
                    );
                }
            }
        }
        Ok(Report {
            index,
            failed,
            kernels,
            sparse,
            recovered,
        })
    }
}

// A scratch volume can differ from the persistent cache. Copy bytes only,
// staging beside the target so even an interrupted copy cannot replace it.
pub(super) fn publish(src: &Path, dst: &Path) -> Result<()> {
    let meta = src.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() > 0,
        "Invalid Metal batch output"
    );
    match fs::rename(src, dst) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {}
        Err(error) => return Err(error.into()),
    }
    let mut file = tempfile::NamedTempFile::new_in(dst.parent().context("Missing Metal cache")?)?;
    let copied = io::copy(&mut regular(src)?, &mut file)?;
    ensure!(
        copied == meta.len(),
        "Metal batch changed during publication"
    );
    file.persist(dst)?;
    remove(src)
}

impl Batch {
    fn compile(self, pipe: &mut Pipe<'_>) -> Result<()> {
        let Cache { work, arch } = &self.cache;
        pso_archive::validate_arch(arch)?;
        fs::create_dir_all(work)?;
        ensure!(
            work.symlink_metadata()?.is_dir(),
            "Invalid Metal batch folder"
        );
        let key: String = pipe.call(("key",))?;
        let dst = work.join(format!("{arch}.mtl4a"));
        if pso_build::current(work, arch, &key, &self.tag, true) {
            return pipe.send(("done", dst, true));
        }
        let stamp = work.join(format!("key.{arch}"));
        remove(&stamp)?;
        let name = work.file_name().unwrap_or_default().to_string_lossy();
        let need = self
            .count
            .checked_mul(96 << 10)
            .context("Metal scratch size overflow")?
            .max(2 << 30);
        let lease: Option<PathBuf> =
            pipe.call(("scratch", format!("batch-{arch}-{name}"), need))?;
        let dir = lease.as_ref().unwrap_or(work);
        let partial = dir.join(format!("{arch}.mtl4a.partial"));
        let (failed, sparse): (Failed, Sparse) =
            pipe.call(("compile", dir.join("bases.mtl4-json"), &partial, dir))?;
        self.cache.write_failed(&self.tag, &failed)?;
        self.cache.write_sparse(&sparse)?;
        publish(&partial, &dst)?;
        store(&stamp, &format!("{key}\n"))?;
        pipe.send(("done", dst, false))
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    if let [mode] = args
        && mode == Path::new("compile")
    {
        let mut pipe = Pipe::new(&mut input, &mut output);
        let batch: Batch = pipe.read()?;
        return match batch.compile(&mut pipe) {
            Ok(()) => Ok(()),
            Err(e) => pipe.send(("failed", e.to_string())),
        };
    }
    ensure!(args.is_empty(), "Usage: feo-pack pso-worker [compile]");
    let Request { cache, action } = serde_json::from_reader(input)?;
    pso_archive::validate_arch(&cache.arch)?;
    match action {
        Action::ReadFailed => serde_json::to_writer(&mut output, &cache.failed()?)?,
        Action::ReadSparse => serde_json::to_writer(&mut output, &cache.sparse()?)?,
        Action::WriteFailed { tag, failed } => {
            cache.write_failed(&tag, &failed)?;
            output.write_all(b"null")?;
        }
        Action::WriteSparse { sparse } => {
            cache.write_sparse(&sparse)?;
            output.write_all(b"null")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_callback_cannot_commit_a_stale_batch() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let work = folder.path().to_path_buf();
        let stamp = work.join("key.gpu");
        let piece = work.join("gpu.mtl4a");
        fs::write(&stamp, "old\n")?;
        fs::write(&piece, b"old archive")?;
        let job = Batch {
            cache: Cache {
                work,
                arch: "gpu".into(),
            },
            tag: "# sparse-fallback-v1".into(),
            count: 32_768,
        };
        let mut input = b"\"new\"\nnull\n[[[],[]],[]]".as_slice();
        let mut output = Vec::new();
        let error = job
            .compile(&mut Pipe::new(&mut input, &mut output))
            .unwrap_err();
        assert!(error.to_string().contains("Incomplete"));
        let trace = String::from_utf8(output)?;
        assert!(trace.contains("3221225472"));
        assert!(!trace.contains("\"done\""));
        assert!(!stamp.exists());
        assert_eq!(fs::read(piece)?, b"old archive");
        Ok(())
    }

    #[test]
    fn stale_batch_cleanup_never_follows_a_symlink() -> Result<()> {
        let root = tempfile::tempdir()?;
        let cache = Cache {
            work: root.path().into(),
            arch: "gpu".into(),
        };
        fs::create_dir(cache.folder())?;
        let target = root.path().join("outside");
        fs::create_dir(&target)?;
        fs::write(target.join("keep"), b"unrelated")?;
        std::os::unix::fs::symlink(&target, cache.folder().join("c99999"))?;
        assert!(cache.prepare(["00001"].into_iter()).is_err());
        assert_eq!(fs::read(target.join("keep"))?, b"unrelated");
        Ok(())
    }
}
