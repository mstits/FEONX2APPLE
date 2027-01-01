// SPDX-License-Identifier: MIT
//! Mac Metal pipeline archive partitioning, publication and reuse.
//! Process every piece in one pass. Only visit the Mach-O load commands,
//! never the multi-gigabyte shader payload, when planning a merge.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

mod host {
    // The offline compiler and game host must strip the same records.
    include!("../../native/archive.rs");

    // SAFETY: caller owns both names in a private, disposable staging directory.
    pub(super) unsafe fn compact(input: &Path, output: &Path) -> Result<()> {
        unsafe { trim(input, output) }
    }
}

#[derive(Clone, Copy, Deserialize)]
struct Limits {
    bytes: u64,
    objects: u64,
    pipelines: u64,
    maximum: u64,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Inspect {
        paths: Vec<PathBuf>,
    },
    Group {
        pieces: Vec<(PathBuf, u64)>,
    },
    Published {
        out: PathBuf,
        work: PathBuf,
        arch: String,
        legacy: Option<u64>,
    },
    Record {
        count: u64,
        commit: Option<(PathBuf, String, Option<String>)>,
    },
    Trim {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    Write {
        path: PathBuf,
        text: String,
    },
    Run {
        out: PathBuf,
        work: PathBuf,
        archs: Vec<String>,
        key: Option<String>,
        save: bool,
    },
}

#[derive(Deserialize)]
struct Job {
    limits: Limits,
    most: u64,
    trim: String,
    task: Request,
}

fn open(path: &Path) -> Result<(File, Metadata)> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    ensure!(meta.is_file(), "Not a file: {}", path.display());
    Ok((f, meta))
}

fn existing(path: &Path) -> Result<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "Unsafe archive path {}", path.display());
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn unchanged(before: &Metadata, after: &Metadata) -> bool {
    before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.len() == after.len()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
}

fn read_text(path: &Path, max: u64) -> Result<String> {
    let (f, meta) = open(path)?;
    ensure!(meta.len() <= max, "Oversized Metal cache record");
    let mut text = String::new();
    f.take(max + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= max, "Oversized Metal cache record");
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

fn parent(path: &Path) -> Result<&Path> {
    let dir = path.parent().context("Missing output directory")?;
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    ensure!(dir.symlink_metadata()?.is_dir(), "Invalid output directory");
    Ok(dir)
}

pub(super) fn write_changed(path: &Path, text: &str) -> Result<()> {
    let dir = parent(path)?;
    if existing(path)?.is_some()
        && read_text(path, text.len() as u64 * 2).is_ok_and(|old| old == text)
    {
        return Ok(());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

fn u32_at(b: &[u8], n: usize) -> u64 {
    u32::from_le_bytes(b[n..n + 4].try_into().unwrap()) as u64
}
fn u64_at(b: &[u8], n: usize) -> u64 {
    u64::from_le_bytes(b[n..n + 8].try_into().unwrap())
}
fn named(b: &[u8], name: &[u8]) -> bool {
    b.starts_with(name) && b[name.len()..].iter().all(|c| *c == 0)
}

pub(super) struct Shape {
    bytes: u64,
    objects: u64,
    pub(super) valid: bool,
}

// A 64-bit Mach-O archive can be readable while its 32-bit Metal offsets
// wrap. Check each __TEXT section against its untruncated virtual address.
pub(super) fn inspect(path: &Path, maximum: u64) -> Result<Shape> {
    let (f, meta) = open(path)?;
    let size = meta.len();
    let mut shape = Shape {
        bytes: size,
        objects: size,
        valid: size < maximum,
    };
    let mut hdr = [0; 32];
    if size < 32 {
        return Ok(shape);
    }
    f.read_exact_at(&mut hdr, 0)?;
    let end = 32 + u32_at(&hdr, 20);
    if u32_at(&hdr, 0) != 0xfeed_facf || end > size {
        return Ok(shape);
    }
    let mut first = true;
    let mut at = 32;
    for _ in 0..u32_at(&hdr, 16) {
        if at + 8 > end {
            break;
        }
        let mut cmd = [0; 72];
        f.read_exact_at(&mut cmd[..8], at)?;
        let len = u32_at(&cmd, 4);
        if len < 8 || at + len > end {
            break;
        }
        if u32_at(&cmd, 0) == 0x19 && len >= 72 {
            f.read_exact_at(&mut cmd[8..], at + 8)?;
            if named(&cmd[8..24], b"__TEXT") {
                let vm = u64_at(&cmd, 24);
                let file = u64_at(&cmd, 40);
                for i in 0..u32_at(&cmd, 64).min((len - 72) / 80) {
                    let mut sect = [0; 52];
                    f.read_exact_at(&mut sect, at + 72 + 80 * i)?;
                    let offset = u32_at(&sect, 48);
                    if first && named(&sect[..16], b"__metallib") {
                        shape.objects = offset;
                        first = false;
                    }
                    shape.valid &= i128::from(u64_at(&sect, 32)) - i128::from(vm)
                        + i128::from(file)
                        == i128::from(offset);
                }
            }
        }
        at += len;
    }
    Ok(shape)
}

fn groups(pieces: &[(PathBuf, u64)], limits: &Limits, pipelines: u64) -> Result<Vec<usize>> {
    let mut result = Vec::new();
    let mut count = 0;
    let mut used = [0; 3];
    let bounds = [limits.bytes, limits.objects, pipelines];
    for (path, n) in pieces {
        let shape = inspect(path, limits.maximum)?;
        let next = [shape.bytes, shape.objects, *n];
        // A single oversized piece still gets a part of its own.
        if count > 0 && (0..3).any(|i| used[i] > bounds[i] || next[i] > bounds[i] - used[i]) {
            result.push(count);
            count = 0;
            used = [0; 3];
        }
        count += 1;
        for i in 0..3 {
            used[i] += next[i];
        }
    }
    if count > 0 {
        result.push(count);
    }
    Ok(result)
}

pub(super) fn validate_arch(arch: &str) -> Result<()> {
    ensure!(
        !arch.is_empty()
            && arch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
        "Invalid GPU architecture"
    );
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct Rules {
    limits: Limits,
    most: u64,
    trim: String,
}

impl Rules {
    pub(super) fn trimming(&self) -> bool {
        !self.trim.is_empty()
    }
    pub(super) fn without_trim(&self) -> Self {
        Self {
            limits: self.limits,
            most: self.most,
            trim: String::new(),
        }
    }
    pub(super) fn compact(&self, path: &Path) -> Result<()> {
        compact(path, path, self.limits.maximum)
    }
    pub(super) fn commit(
        &self,
        work: &Path,
        arch: &str,
        count: u64,
        key: Option<&str>,
    ) -> Result<()> {
        validate_arch(arch)?;
        ensure!(count > 0, "Empty archive part set");
        write_changed(&work.join(format!("parts.{arch}")), &self.record(count))?;
        if let Some(key) = key {
            write_changed(&work.join(format!("key.{arch}")), &format!("{key}\n"))?;
        }
        Ok(())
    }

    fn pipelines(&self) -> u64 {
        if self.most == 0 {
            self.limits.pipelines
        } else {
            self.most
        }
    }

    pub(super) fn record(&self, n: u64) -> String {
        let mut s = format!(
            "{n}\t{}\t{}\t{}",
            self.pipelines(),
            self.limits.bytes,
            self.limits.objects
        );
        if !self.trim.is_empty() {
            s.push('\t');
            s.push_str(&self.trim);
        }
        s.push('\n');
        s
    }

    pub(super) fn published(
        &self,
        out: &Path,
        work: &Path,
        arch: &str,
        legacy: Option<u64>,
    ) -> Result<Vec<PathBuf>> {
        validate_arch(arch)?;
        ensure!(
            out.symlink_metadata()?.is_dir(),
            "Missing archive directory"
        );
        let single = out.join(format!("{arch}.mtl4a"));
        let prefix = format!("{arch}-part-");
        let mut extra = HashSet::new();
        for entry in fs::read_dir(out)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with(&prefix) && name.ends_with(".mtl4a") {
                let ty = entry.file_type()?;
                ensure!(!ty.is_symlink(), "Unexpected archive link");
                if ty.is_file() {
                    extra.insert(name);
                }
            }
        }
        let marker = work.join(format!("parts.{arch}"));
        let total = if existing(&marker)?.is_some() {
            let text = read_text(&marker, 4096)?;
            let mut fields = text.split_whitespace();
            let n = fields.next().context("Empty parts marker")?;
            ensure!(
                n.as_bytes().iter().all(u8::is_ascii_digit),
                "Invalid part count"
            );
            let n: u64 = n.parse()?;
            ensure!(
                n > 0 && fields.eq(self.record(n).split_whitespace().skip(1)),
                "Changed part limits"
            );
            n
        } else {
            ensure!(
                legacy.is_some_and(|n| n <= self.limits.pipelines)
                    && self.most == 0
                    && self.trim.is_empty()
                    && extra.is_empty(),
                "Missing parts marker"
            );
            let shape = inspect(&single, self.limits.maximum)?;
            ensure!(
                shape.bytes <= self.limits.bytes
                    && shape.objects <= self.limits.objects
                    && shape.valid,
                "Invalid legacy archive"
            );
            1
        };
        let single_present = existing(&single)?.is_some();
        // Missing indexes are repairable, but a link must not make the
        // slower per-architecture fallback accept a redirected index.
        let checked = |archive: PathBuf| -> Result<PathBuf> {
            existing(&archive.with_extension("keys"))?;
            Ok(archive)
        };
        if total == 1 {
            ensure!(
                single_present && extra.is_empty(),
                "Missing or stale single archive"
            );
            return Ok(vec![checked(single)?]);
        }
        // Compare to the actual directory before allocating from a record's count.
        ensure!(
            !single_present && total == extra.len() as u64,
            "Missing or stale archive parts"
        );
        (1..=total)
            .map(|i| {
                let name = format!("{prefix}{i:02}-of-{total:02}.mtl4a");
                ensure!(extra.contains(&name), "Missing archive part");
                checked(out.join(name))
            })
            .collect()
    }

    fn reuse(&self, out: &Path, work: &Path, archs: &[String], key: &str) -> Result<Vec<String>> {
        let last: Value = serde_json::from_str(&read_text(&work.join("run.key"), 32 << 20)?)?;
        ensure!(
            !key.is_empty() && last["key"] == key && last["outputs"] == outputs(out, work, archs)?,
            "Changed run key"
        );
        let mut notes = Vec::new();
        for arch in archs {
            ensure!(!last["outputs"]["keys"][arch].is_null(), "Missing key");
            let files = self.published(out, work, arch, None)?;
            let mut size = 0u64;
            for f in &files {
                ensure!(
                    existing(&f.with_extension("keys"))?.is_some(),
                    "Missing key index"
                );
                size = size
                    .checked_add(f.symlink_metadata()?.len())
                    .context("Archive size overflow")?;
            }
            let suffix = if files.len() > 1 {
                format!(" in {} files", files.len())
            } else {
                String::new()
            };
            notes.push(format!("pso_offline: {arch}: reused ({:.0} MB{suffix}), the library and the lists as at the last run",size as f64 / 1048576.));
        }
        Ok(notes)
    }
}

fn outputs(out: &Path, work: &Path, archs: &[String]) -> Result<Value> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(out)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Invalid output name"))?;
        if name.starts_with("._") || name.contains("-prewarm-") || name == "prewarm.tsv" {
            continue;
        }
        let info = entry.path().symlink_metadata()?;
        ensure!(!info.is_symlink(), "Unexpected output symlink");
        if info.is_file() {
            let ns = info.mtime() as i128 * 1_000_000_000 + info.mtime_nsec() as i128;
            files.insert(name, json!([info.len(), i64::try_from(ns)?]));
        }
    }
    let mut keys = BTreeMap::new();
    for arch in archs {
        validate_arch(arch)?;
        let marker = work.join(format!("key.{arch}"));
        let content = existing(&marker)?
            .map(|_| read_text(&marker, 1 << 20))
            .transpose()?;
        keys.insert(arch, content);
    }
    Ok(json!({"files":files, "keys":keys}))
}

pub(super) fn compact(src: &Path, dst: &Path, maximum: u64) -> Result<()> {
    let source = existing(src)?.context("Missing archive")?;
    let previous = existing(dst)?;
    if src != dst
        && let Some(ref old) = previous
        && old.len() > 0
        && old.modified()? >= source.modified()?
        && inspect(dst, maximum)?.valid
    {
        return Ok(());
    }
    let stage = tempfile::tempdir_in(parent(dst)?)?;
    let input = stage.path().join("whole");
    let output = stage.path().join("trimmed");
    // Clone into our own directory before the mmap-based trimmer sees it.
    // On APFS this uses copy-on-write, elsewhere it falls back to a copy.
    crate::files::transfer(src, &input)?;
    // SAFETY: only this call can modify the private snapshot or create the output.
    unsafe { host::compact(&input, &output) }
        .map_err(|why| anyhow::anyhow!("{}", why.to_string_lossy()))?;
    ensure!(
        inspect(&output, maximum)?.valid,
        "the copy has wrong offsets"
    );
    File::open(&output)?.sync_all()?;
    ensure!(
        unchanged(&source, &src.symlink_metadata()?),
        "Archive changed during trim"
    );
    match (previous, existing(dst)?) {
        (None, None) => {}
        (Some(old), Some(new)) if unchanged(&old, &new) => {}
        _ => bail!("Trim destination changed during trim"),
    }
    fs::rename(&output, dst)?;
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Expected an archive request on stdin");
    let job: Job = serde_json::from_reader(io::stdin().lock().take(64 << 20))?;
    let rules = Rules {
        limits: job.limits,
        most: job.most,
        trim: job.trim,
    };
    ensure!(
        !rules.trim.chars().any(char::is_whitespace),
        "Invalid trim tag"
    );
    let result = match job.task {
        Request::Inspect { paths } => {
            let rows = paths
                .iter()
                .map(|p| {
                    inspect(p, rules.limits.maximum)
                        .ok()
                        .map(|s| (s.objects, s.valid))
                })
                .collect::<Vec<_>>();
            json!(rows)
        }
        Request::Group { pieces } => json!(groups(&pieces, &rules.limits, rules.pipelines())?),
        Request::Published {
            out,
            work,
            arch,
            legacy,
        } => json!(
            rules
                .published(&out, &work, &arch, legacy)
                .unwrap_or_default()
        ),
        Request::Record { count, commit } => {
            let line = rules.record(count);
            if let Some((work, arch, key)) = commit {
                rules.commit(&work, &arch, count, key.as_deref())?;
            }
            json!(line)
        }
        Request::Trim { pairs } => json!(
            pairs
                .iter()
                .map(|(src, dst)| compact(src, dst, rules.limits.maximum)
                    .err()
                    .map(|e| e.to_string()))
                .collect::<Vec<_>>()
        ),
        Request::Write { path, text } => {
            write_changed(&path, &text)?;
            Value::Null
        }
        Request::Run {
            out,
            work,
            archs,
            key,
            save,
        } => match key {
            None => outputs(&out, &work, &archs)?,
            Some(key) if save => {
                let marker = json!({"key":key,"outputs":outputs(&out,&work,&archs)?});
                write_changed(&work.join("run.key"), &format!("{marker}\n"))?;
                Value::Null
            }
            Some(key) => json!(rules.reuse(&out, &work, &archs, &key).ok()),
        },
    };
    println!("{result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn rules() -> Rules {
        Rules {
            limits: Limits {
                bytes: 7 << 29,
                objects: 3 << 30,
                pipelines: 64_000,
                maximum: 1 << 32,
            },
            most: 0,
            trim: String::new(),
        }
    }

    #[test]
    fn wrapped_text_offsets_and_large_sections() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("merged.mtl4a");
        let mut data = [0u8; 512];
        data[..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
        data[16..20].copy_from_slice(&1u32.to_le_bytes());
        data[20..24].copy_from_slice(&152u32.to_le_bytes());
        data[32..36].copy_from_slice(&0x19u32.to_le_bytes());
        data[36..40].copy_from_slice(&152u32.to_le_bytes());
        data[40..46].copy_from_slice(b"__TEXT");
        // A section count larger than the command is bounded by its bytes.
        data[96..100].copy_from_slice(&u32::MAX.to_le_bytes());
        data[104..114].copy_from_slice(b"__metallib");
        let offsets = 192..448u64;
        for offset in offsets {
            data[152..156].copy_from_slice(&(offset as u32).to_le_bytes());
            let wrapped = offset % 2 == 0;
            let address = offset + if wrapped { 1 << 32 } else { 0 };
            data[136..144].copy_from_slice(&address.to_le_bytes());
            fs::write(&path, data)?;
            let shape = inspect(&path, 1 << 32)?;
            assert_eq!(shape.objects, offset);
            assert_eq!(shape.valid, !wrapped);
            assert!(!inspect(&path, 512)?.valid);
        }
        Ok(())
    }

    #[test]
    fn records_are_atomic_and_only_complete_matching_sets_are_reused() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (out, work) = (tmp.path().join("out"), tmp.path().join("work"));
        fs::create_dir(&out)?;
        fs::create_dir(&work)?;
        let rules = rules();
        let marker = work.join("parts.gpu");
        write_changed(&marker, &rules.record(u64::MAX))?;
        assert!(rules.published(&out, &work, "gpu", None).is_err());
        write_changed(&marker, &rules.record(2))?;
        let old = marker.metadata()?;
        write_changed(&marker, &rules.record(2))?;
        assert!(unchanged(&old, &marker.metadata()?));
        let first = out.join("gpu-part-01-of-02.mtl4a");
        let last = out.join("gpu-part-02-of-02.mtl4a");
        fs::write(&first, b"whole")?;
        assert!(rules.published(&out, &work, "gpu", None).is_err());
        symlink(&first, &last)?;
        assert!(rules.published(&out, &work, "gpu", None).is_err());
        assert!(write_changed(&last, "changed").is_err());
        assert!(compact(&first, &last, 1 << 32).is_err());
        assert_eq!(fs::read(&first)?, b"whole");
        fs::remove_file(&last)?;
        fs::write(&last, b"leaf")?;
        let key = last.with_extension("keys");
        symlink(&first, &key)?;
        assert!(rules.published(&out, &work, "gpu", None).is_err());
        fs::remove_file(&key)?;
        assert_eq!(rules.published(&out, &work, "gpu", None)?, [first, last]);
        fs::write(out.join("gpu.mtl4a"), b"stale")?;
        assert!(rules.published(&out, &work, "gpu", None).is_err());
        Ok(())
    }
}
