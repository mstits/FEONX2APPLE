//! Pack the selected program or update layers from a validated NUP inventory.
//! Names remain bytes. Only ExeFS leaves are ever materialized as local paths.
#[path = "control.rs"]
mod control;
#[path = "dlc.rs"]
mod dlc;
#[path = "../../src/jobs/nup.rs"]
mod index;
#[path = "nup.rs"]
mod nup;
#[path = "nup_labels.rs"]
mod nup_labels;
pub(crate) use nup_labels::numeric_prefix;
#[path = "scan.rs"]
mod scan;
#[path = "selection.rs"]
mod selection;
#[path = "survey.rs"]
mod survey;
#[path = "verify.rs"]
mod verify;
use crate::{
    codec::{Extent, Worker},
    files,
    shaders::romfs,
};
use anyhow::{Context, Result, ensure};
use index::{records, wide, word};
pub(crate) use scan::Npdm;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
};

struct Source {
    file: File,
    toc: Vec<u8>,
    sha: [u8; 32],
    header: [u8; 128],
}
struct Table<'a> {
    source: &'a Source,
    packages: &'a [[u8; 64]],
    dirs: &'a [[u8; 24]],
    files: &'a [[u8; 80]],
    slots: &'a [[u8; 4]],
    pool: &'a [u8],
}
impl Source {
    fn open(path: &Path) -> Result<Self> {
        let (file, toc, header) = index::open(path)?;
        let sha = header[24..56].try_into().unwrap();
        Ok(Self {
            file,
            toc,
            sha,
            header,
        })
    }
    fn table(&self) -> Result<Table<'_>> {
        // The snapshot has passed record, offset, tree and extent checks.
        let head = &self.toc;
        let mut body = &head[48..];
        let packages = records(&mut body, word(head, 4).into())?;
        let dirs = records(&mut body, wide(head, 8))?;
        let files = records(&mut body, wide(head, 16))?;
        let count = (wide(head, 24) as usize - (head.len() - body.len())) / 4;
        let slots = records(&mut body, count as u64)?;
        Ok(Table {
            source: self,
            packages,
            dirs,
            files,
            slots,
            pool: &body[..wide(head, 32) as usize],
        })
    }
}

enum Child<'a> {
    Dir(u32),
    File(Extent<'a>),
}
impl<'a> Table<'a> {
    fn extent(&self, f: &[u8; 80]) -> Extent<'a> {
        Extent {
            file: &self.source.file,
            at: wide(f, 16),
            stored: wide(f, 24),
            size: wide(f, 8),
            codec: f[64],
            digest: f[32..64].try_into().unwrap(),
        }
    }
    fn children(&self, id: u32) -> Result<impl Iterator<Item = (&'a [u8], Child<'a>)> + '_> {
        Ok(self
            .indexed_children(id)?
            .map(|(name, child, _)| (name, child)))
    }
    fn indexed_children(
        &self,
        id: u32,
    ) -> Result<impl Iterator<Item = (&'a [u8], Child<'a>, usize)> + '_> {
        let row = self
            .dirs
            .get(id as usize)
            .context("Missing NUP directory")?;
        let first = word(row, 8) as usize;
        let n = word(row, 12) as usize;
        Ok(self.slots[first..first + n].iter().filter_map(|slot| {
            let pos = u32::from_le_bytes(*slot);
            if let Some(d) = self.dirs.get(pos as usize) {
                return Some((
                    index::name(d, self.pool).unwrap(),
                    Child::Dir(pos),
                    pos as usize,
                ));
            }
            let f = &self.files[pos as usize - self.dirs.len()];
            let name = index::name(f, self.pool).unwrap();
            if name == b".listing" {
                return None;
            }
            Some((
                name,
                Child::File(self.extent(f)),
                pos as usize - self.dirs.len(),
            ))
        }))
    }
    fn file(&self, id: u32, label: &[u8]) -> Result<Option<Extent<'a>>> {
        Ok(self.children(id)?.find_map(|(name, child)| match child {
            Child::File(extent) if name == label => Some(extent),
            _ => None,
        }))
    }
    fn directory(&self, id: u32, label: &[u8]) -> Result<Option<u32>> {
        Ok(self.children(id)?.find_map(|(key, c)| {
            if let Child::Dir(pos) = c
                && label == key
            {
                Some(pos)
            } else {
                None
            }
        }))
    }
    fn rom(&self, p: &[u8]) -> Result<Option<u32>> {
        let id = word(p, 16);
        if id != u32::MAX {
            return Ok(Some(id));
        }
        let mut result = None;
        let mut matched = false;
        if word(p, 12) != u32::MAX
            && let Some(program) = self.directory(word(p, 8), b"program")?
        {
            for (_, c) in self.children(program)? {
                if let Child::Dir(node) = c
                    && self.directory(node, b"exefs")? == Some(word(p, 12))
                {
                    // A matching program may itself have no RomFS.
                    ensure!(!matched, "Ambiguous program directories");
                    matched = true;
                    result = self.directory(node, b"romfs")?;
                }
            }
        }
        Ok(result)
    }
}

type Children<'a> = BTreeMap<&'a [u8], Child<'a>>;
struct Tree<'a>(Vec<Children<'a>>);
impl<'a> Tree<'a> {
    fn remove(&mut self, path: &[u8]) {
        let mut parts = path
            .trim_ascii()
            .split(|b| *b == b'/' || *b == b'\\')
            .filter(|v| !v.is_empty() && *v != b".");
        let Some(name) = parts.next_back() else {
            return;
        };
        let mut parents = Vec::new();
        let mut node = 0;
        for part in parts {
            let Some(Child::Dir(next)) = self.0[node].get(part) else {
                return;
            };
            parents.push((node, part));
            node = *next as usize;
        }
        if self.0[node].remove(name).is_none() {
            return;
        }
        while self.0[node].is_empty() {
            let Some((up, leaf)) = parents.pop() else {
                break;
            };
            self.0[up].remove(leaf);
            node = up;
        }
    }
    fn layer(&mut self, t: &Table<'a>, p: &[u8], partial: bool) -> Result<()> {
        if partial {
            for (key, child) in t.children(word(p, 8))? {
                if key == b"REMOVED-FILES.txt"
                    && let Child::File(x) = child
                {
                    ensure!(x.size <= 64 << 20, "Removal list exceeds 64 MiB");
                    let mut list = vec![];
                    Worker::new().copy(&x, &mut list)?;
                    let data = list.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&list);
                    for path in data.split(|b| *b == b'\r' || *b == b'\n') {
                        self.remove(path)
                    }
                    break;
                }
            }
        }
        let Some(rom) = t.rom(p)? else {
            ensure!(partial, "Selected package has no RomFS");
            return Ok(());
        };
        let mut todo = vec![(0, rom)];
        let mut budget = t.source.toc.len() * 4;
        while let Some((node, id)) = todo.pop() {
            for (key, child) in t.children(id)? {
                ensure!(key.len() <= 768, "Oversized RomFS component");
                budget = budget
                    .checked_sub(16 + key.len())
                    .context("Excessive directory references")?;
                match child {
                    Child::File(_) => {
                        self.0[node].insert(key, child);
                    }
                    Child::Dir(pos) => {
                        let dest = if let Some(Child::Dir(i)) = self.0[node].get(key) {
                            *i
                        } else {
                            let i = u32::try_from(self.0.len())?;
                            self.0.push(BTreeMap::new());
                            self.0[node].insert(key, Child::Dir(i));
                            i
                        };
                        todo.push((dest as usize, pos));
                    }
                }
            }
        }
        Ok(())
    }
    fn layout(mut self) -> Result<Image<'a>> {
        let mut ordered = vec![(&b""[..], Child::Dir(0))];
        let mut i = 0;
        let mut data = Vec::new();
        let mut index = Vec::new();
        let mut pool = Vec::new();
        let mut offset = 32u64;
        while i < ordered.len() {
            let (name, item) = std::mem::replace(&mut ordered[i], (b"", Child::Dir(0)));
            let (a, b, kind) = match item {
                Child::Dir(id) => {
                    let entries = std::mem::take(&mut self.0[id as usize]);
                    let pair = (ordered.len() as u64, entries.len() as u64, 0u8);
                    ordered.extend(entries);
                    pair
                }
                Child::File(x) => {
                    let pair = (offset, x.size, 1u8);
                    data.push((offset, x));
                    offset = offset.checked_add(pair.1).context("Image too large")?;
                    pair
                }
            };
            index.extend(a.to_le_bytes());
            index.extend(b.to_le_bytes());
            index.extend(u32::try_from(pool.len())?.to_le_bytes());
            index.extend(u16::try_from(name.len())?.to_le_bytes());
            index.extend([kind, 0]);
            pool.extend_from_slice(name);
            i += 1;
        }
        index.extend(pool);
        ensure!(
            romfs::validate(&index, i, offset) == Some(0),
            "Generated RomFS index invalid"
        );
        ensure!(
            offset <= i64::MAX as u64 - index.len() as u64,
            "Image too large"
        );
        let mut header = b"DMROMFS1".to_vec();
        for n in [offset, index.len() as u64, i as u64] {
            header.extend(n.to_le_bytes())
        }
        Ok(Image {
            header,
            index,
            data,
            offset,
        })
    }
}

struct Image<'a> {
    header: Vec<u8>,
    index: Vec<u8>,
    data: Vec<(u64, Extent<'a>)>,
    offset: u64,
}
struct Writer<'a>(&'a File, u64);
impl Write for Writer<'_> {
    fn write(&mut self, s: &[u8]) -> std::io::Result<usize> {
        self.0.write_all_at(s, self.1)?;
        self.1 += s.len() as u64;
        Ok(s.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn same(file: &File, offset: u64, n: u64, hash: &[u8; 32], buf: &mut [u8]) -> Result<bool> {
    let mut h = Sha256::new();
    let mut pos = 0;
    while pos < n {
        let size = buf.len().min((n - pos) as usize);
        file.read_exact_at(&mut buf[..size], offset + pos)?;
        h.update(&buf[..size]);
        pos += size as u64;
    }
    Ok(h.finalize()[..] == *hash)
}
impl Image<'_> {
    fn matches(&self, path: &Path) -> Result<bool> {
        let file = crate::metadata::regular(path)?;
        if file.metadata()?.len() != self.offset + self.index.len() as u64 {
            return Ok(false);
        }
        let mut buf = vec![0; 512 << 10];
        for (off, area) in [(0, &self.header), (self.offset, &self.index)] {
            let capacity = buf.len();
            for (i, chunk) in area.chunks(buf.len()).enumerate() {
                file.read_exact_at(&mut buf[..chunk.len()], off + (i * capacity) as u64)?;
                if &buf[..chunk.len()] != chunk {
                    return Ok(false);
                }
            }
        }
        for (off, x) in &self.data {
            if !same(&file, *off, x.size, &x.digest, &mut buf)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn write(&self, file: &File) -> Result<()> {
        file.set_len(self.offset + self.index.len() as u64)?;
        file.write_all_at(&self.header, 0)?;
        // Per-file disjoint writes preserve deterministic layout. Keep big
        // extents independently scheduled and cap concurrent decoder memory.
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let count = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(6)
            .min(self.data.len());
        thread::scope(|s| -> Result<()> {
            let jobs: Vec<_> = (0..count)
                .map(|_| {
                    s.spawn(|| -> Result<()> {
                        let mut worker = Worker::new();
                        while !stop.load(Ordering::Relaxed) {
                            let k = next.fetch_add(1, Ordering::Relaxed);
                            let Some((off, x)) = self.data.get(k) else {
                                break;
                            };
                            if let Err(error) = worker.copy(x, &mut Writer(file, *off)) {
                                stop.store(true, Ordering::Relaxed);
                                return Err(error.context(format!("RomFS file {k}")));
                            }
                        }
                        Ok(())
                    })
                })
                .collect();
            for job in jobs {
                job.join()
                    .map_err(|_| anyhow::anyhow!("NUP worker failed"))??;
            }
            Ok(())
        })?;
        file.write_all_at(&self.index, self.offset)?;
        file.sync_all()?;
        Ok(())
    }
}

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) => {
            ensure!(!m.is_symlink(), "Refusing output symlink");
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
pub(crate) fn identity(path: &Path) -> Result<[u64; 4]> {
    let m = path.symlink_metadata()?;
    ensure!(m.is_file(), "Expected a regular cache file");
    Ok([
        m.ino(),
        m.len(),
        (m.mtime() as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(m.mtime_nsec() as u64),
        (m.ctime() as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(m.ctime_nsec() as u64),
    ])
}
fn exefs(table: &Table<'_>, p: &[u8], out: &Path, version: bool) -> Result<&'static str> {
    ensure!(
        out.file_name() == Some(OsStr::new("ExeFS")),
        "Unexpected module output path"
    );
    let mut modules = BTreeMap::new();
    for (name, child) in table.children(word(p, 12))? {
        if let Child::File(x) = child
            && !name.starts_with(b".")
        {
            ensure!(
                modules.insert(OsStr::from_bytes(name), x).is_none(),
                "Duplicate ExeFS module"
            );
        }
    }
    ensure!(!modules.is_empty(), "Empty ExeFS");
    // A previous NSP extraction may have used this version directory. Drop
    // its cache marker under the output lock before publishing NUP modules,
    // even when ExeFS itself is reusable. A cancelled build must never leave
    // a valid NSP key beside a mixture of new code and old data.
    let invalidate = || -> Result<()> {
        if version {
            let key = out.with_file_name("extract.key");
            if let Err(err) = fs::remove_file(&key)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                return Err(err).context("Cannot invalidate previous extraction");
            }
        }
        Ok(())
    };
    let old = exists(out)?;
    if old {
        let children = files::children(out)?;
        let mut buffer = vec![0; 512 << 10];
        let mut reuse = children.len() == modules.len();
        for entry in children {
            let file = crate::metadata::regular(&entry)?;
            let name = entry.file_name().unwrap();
            if let Some(x) = modules.get(name) {
                if file.metadata()?.len() != x.size
                    || !same(&file, 0, x.size, &x.digest, &mut buffer)?
                {
                    reuse = false
                }
            } else {
                ensure!(
                    out.join("main.npdm").is_file() && out.join("main").is_file(),
                    "Unrecognized ExeFS directory"
                );
                reuse = false;
            }
        }
        if reuse {
            invalidate()?;
            return Ok("kept");
        }
    }
    let stage = tempfile::tempdir_in(out.parent().unwrap())?;
    let mut worker = Worker::new();
    for (name, x) in modules {
        let mut file = File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(stage.path().join(name))?;
        worker.copy(&x, &mut file)?;
        file.sync_all()?;
    }
    invalidate()?;
    files::swap(stage.path(), out, old)?;
    Ok("packed")
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(2 * bytes.len());
    for b in bytes {
        write!(text, "{b:02x}").unwrap();
    }
    text
}

pub fn run(args: Vec<OsString>) -> Result<()> {
    let [mode, dest, layers @ ..] = args.as_slice() else {
        anyhow::bail!("Missing NUP output")
    };
    if mode == "nup-index" {
        return nup::run(Path::new(dest), layers);
    }
    if mode == "nup-verify" {
        return verify::run(Path::new(dest), layers);
    }
    if mode == "nup-scan" {
        return scan::run(Path::new(dest), layers);
    }
    if mode == "nup-label" {
        return nup_labels::run(Path::new(dest), layers);
    }
    let out = std::env::current_dir()?.join(dest);
    if mode == "nup-control" {
        return control::run(&out, layers);
    }
    if mode == "nup-dlc" {
        println!("{}", dlc::run(&out, layers)?);
        return Ok(());
    }
    let parent = out.parent().context("No output parent")?;
    let survey = mode == "nup-survey" || mode == "nup-size";
    // The build driver supplies the selected program ID after its package.
    // Standalone extractions without a selection keep the four-field form.
    let (layers, expected) = if mode == "nup-exefs" && layers.len() == 5 {
        let program = layers[4]
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
            .context("Invalid expected program ID")?;
        (&layers[..4], Some(program))
    } else {
        (layers, None)
    };
    let width = if survey { 5 } else { 4 };
    ensure!(
        !layers.is_empty() && layers.len().is_multiple_of(width) && layers.len() <= 64 * width,
        "Invalid NUP layer arguments"
    );
    let mut sources = HashMap::new();
    let mut total = 0usize;
    for layer in layers.chunks_exact(width) {
        let path = PathBuf::from(&layer[0]);
        if let std::collections::hash_map::Entry::Vacant(e) = sources.entry(path.clone()) {
            let source = Source::open(&path)?;
            total += source.toc.len();
            ensure!(total <= 768 << 20, "Combined NUP indexes too large");
            e.insert(source);
        }
    }
    let mut selected = Vec::new();
    let mut hash = Sha256::new();
    hash.update(b"FEONX2APPLE RomFS v2");
    for layer in layers.chunks_exact(width) {
        let source = &sources[Path::new(&layer[0])];
        let table = source.table()?;
        let index = layer[1]
            .to_str()
            .context("Invalid package number")?
            .parse::<u32>()?;
        ensure!(layer[2] == "0" || layer[2] == "1", "Invalid layer flag");
        let partial = layer[2] == "1";
        ensure!(
            layer[3] == OsStr::new(&hex(&source.sha)),
            "Package index changed since selection"
        );
        let p = table
            .packages
            .get(index as usize)
            .context("Invalid package number")?;
        hash.update(source.sha);
        hash.update(index.to_le_bytes());
        hash.update([partial as u8]);
        selected.push((table, p, partial));
    }
    if survey {
        let scopes = layers.chunks_exact(width).map(|row| row[4].as_os_str());
        let groups = survey::groups(selected, scopes)?;
        if mode == "nup-size" {
            println!("{}", survey::size(&groups)?);
        } else {
            println!("{}", survey::write(&groups, &out)?);
        }
        return Ok(());
    }
    if mode == "nup-exefs" {
        ensure!(selected.len() == 1, "Expected one ExeFS package");
        if let Some(expected) = expected {
            scan::require_program(
                &selected[0].0,
                selected[0].1,
                Path::new(&layers[0]),
                expected,
            )?;
        }
    }
    fs::create_dir_all(parent)?;
    // Sibling programs and DLC share a folder that is also enumerated and
    // pruned by the build driver. Never place lock files among the images.
    let lock = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)?;
    lock.try_lock().context("Another NUP build is active")?;
    if mode == "nup-exefs" {
        println!(
            "{}",
            exefs(&selected[0].0, selected[0].1, &out, expected.is_some())?
        );
        return Ok(());
    }
    ensure!(
        out.extension() == Some(OsStr::new("img")),
        "Expected an image destination"
    );
    let digest = hex(&hash.finalize());
    let mut stamp = out.as_os_str().to_owned();
    stamp.push(".inputs.json");
    let stamp = PathBuf::from(stamp);
    let old = if exists(&out)? {
        let meta = identity(&out)?;
        let mut magic = [0; 8];
        crate::metadata::regular(&out)?.read_exact(&mut magic)?;
        ensure!(
            &magic == b"DMROMFS1",
            "Refusing to replace unrelated output"
        );
        Some(meta)
    } else {
        None
    };
    if exists(&stamp)? {
        let cache = crate::metadata::regular(&stamp)?;
        ensure!(cache.metadata()?.len() < 4096, "Unexpected cache file");
        if let Some(meta) = old
            && serde_json::from_reader::<_, serde_json::Value>(cache).ok()
                == Some(serde_json::json!({"source":digest,"image":meta}))
        {
            println!("kept");
            return Ok(());
        }
    }
    let mut tree = Tree(vec![BTreeMap::new()]);
    for (t, p, partial) in selected {
        tree.layer(&t, p, partial)?
    }
    let image = tree.layout()?;
    let status = if let Some(meta) = old
        && image.matches(&out)?
        && identity(&out)? == meta
    {
        "verified"
    } else {
        let stage = tempfile::NamedTempFile::new_in(parent)?;
        image.write(stage.as_file())?;
        if let Some(before) = old {
            ensure!(identity(&out)? == before, "Image changed during extraction");
            stage.persist(&out)?;
        } else {
            stage.persist_noclobber(&out)?;
        }
        "packed"
    };
    let mut cache = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(
        &mut cache,
        &serde_json::json!({"source":digest,"image":identity(&out)?}),
    )?;
    cache.as_file().sync_all()?;
    cache.persist(stamp)?;
    println!("{status}");
    Ok(())
}
