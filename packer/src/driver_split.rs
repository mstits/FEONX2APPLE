//! Split planning and upgrade staging share a shader worker. The driver
//! retains live profile/decoder callbacks, process groups and publication
//! of the package via its recoverable swap.
use crate::{
    check_formats::{MAX_INDEX, identity},
    driver_lib::reused,
    dump_image, files,
    pso_build::KeyFormat,
    regular::regular,
    shader_keys::{hex, quoted},
    shader_rows::{TABLES, reconcile},
    shaders::{Entry, Image},
};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufRead, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tempfile::NamedTempFile;

// The split worker still accepts the original line protocol. The installed
// driver also runs the library plans directly through the module dylib.
pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Unexpected shader driver argument");
    let mut session = crate::driver_lib::Session::default();
    let mut out = io::stdout().lock();
    for row in io::stdin().lock().lines() {
        let row = row?;
        let response = match serde_json::from_str(&row)
            .map_err(anyhow::Error::from)
            .and_then(|job| session.request(job, Request::plan))
        {
            Ok(value) => json!({"value":value}),
            Err(err) => json!({"error":format!("{err:#}")}),
        };
        serde_json::to_writer(&mut out, &response)?;
        out.write_all(b"\n")?;
        out.flush()?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub(crate) enum Request {
    Upgrade {
        game: PathBuf,
        app: u64,
        dlc: Vec<PathBuf>,
    },
    Proofs {
        pkg: PathBuf,
        key: Option<String>,
        dlc: bool,
        compute: bool,
    },
    Prepare(Prepare),
    Report(Report),
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Upgrade { game, app, dlc } => upgrade(&game, app, &dlc),
            Self::Proofs {
                pkg,
                key,
                dlc,
                compute,
            } => {
                // Both proofs bind the same registered tables, extractor
                // inputs and verifier. Prefer optional content if both match.
                let mut kind = None;
                let mut stamps = Vec::new();
                for (name, enabled, note) in [
                    ("dlc", dlc, "Optional shader content"),
                    ("compute", compute, "Newly decoded compute kernels"),
                ] {
                    let path = pkg.with_added_extension(format!("{name}.key"));
                    let proof = key.as_deref().filter(|s| enabled && !s.is_empty());
                    if kind.is_none() && proof.is_some() && reused(&path, proof).is_some() {
                        kind = Some(name);
                    }
                    stamps.push((name, path, proof.map(|k| format!("{k}\n{note}\n"))));
                }
                Ok(json!([kind, stamps]))
            }
            Self::Prepare(job) => job.plan(),
            Self::Report(job) => job.inspect(),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Prepare {
    tmp: PathBuf,
    roms: Vec<String>,
    mains: Vec<String>,
    siblings: Vec<String>,
    mods: Vec<String>,
    dlc: Vec<String>,
    play: Vec<String>,
    provisional: bool,
    decoder: bool,
    nro: bool,
    capture: bool,
    experimental: bool,
}

// Match the driver's json.dumps(list(map(str, paths))), including spaces
// and UTF-16 escapes. The play manifest is also a persisted byte contract.
fn paths(items: &[String]) -> Result<String> {
    let mut bytes = Vec::new();
    items.serialize(&mut serde_json::Serializer::with_formatter(
        &mut bytes, KeyFormat,
    ))?;
    Ok(String::from_utf8(bytes)?)
}

fn has_capture(rom: &str) -> bool {
    let root = Path::new(rom).parent().unwrap_or(Path::new("."));
    [
        ("glslc_capture", ".glslc"),
        ("ue_shaders", ".ushaderbytecode"),
    ]
    .into_iter()
    .any(|(dir, suffix)| {
        root.join(dir).read_dir().is_ok_and(|mut files| {
            files.any(|entry| {
                entry.is_ok_and(|e| {
                    e.file_name()
                        .as_encoded_bytes()
                        .ends_with(suffix.as_bytes())
                })
            })
        })
    })
}

impl Prepare {
    fn plan(&self) -> Result<Value> {
        let plain = !self.provisional
            && !self.decoder
            && !self.nro
            && self.siblings.is_empty()
            && self.dlc.is_empty()
            && self.mods.is_empty()
            && self.play.is_empty()
            && !self.roms.iter().any(|r| self.capture || has_capture(r));
        let note = (!plain && self.experimental).then_some(
            "shader split: a provisional or derived profile, DLC, sibling RomFS, run-time captures, mods or a game decoder is not supported yet, the standard builder runs it");
        let mut args = vec![String::from("--json-paths")];
        for (flag, values) in [("--sibling-roms", &self.siblings), ("--mods", &self.mods)] {
            if !values.is_empty() {
                args.extend([flag.to_owned(), paths(values)?]);
            }
        }
        args.extend([paths(&self.roms)?, paths(&self.mains)?]);
        // geo_pairs.tsv is generated beside shader_pairs.tsv, never an
        // additional positional argument to the extractor.
        let mut extra = Vec::new();
        if !self.dlc.is_empty() || !self.play.is_empty() {
            extra.push(paths(&self.dlc)?);
        }
        let manifest = if self.play.is_empty() {
            None
        } else {
            let path = self.tmp.join("glslc_play.json");
            extra.push(
                path.to_str()
                    .context("Invalid play manifest path")?
                    .to_owned(),
            );
            Some((path, paths(&self.play)?))
        };
        Ok(json!([plain, note, args, &TABLES[..4], extra, manifest]))
    }
}

#[derive(Deserialize)]
pub(crate) struct Report {
    log: PathBuf,
    text: Option<String>,
    provisional: bool,
    damaged: bool,
    tables: PathBuf,
    profile: Option<[PathBuf; 5]>,
    id: String,
    dlc: bool,
    compute: bool,
}

fn grouped(value: &str) -> String {
    let digits = value.trim_start_matches('0');
    if digits.is_empty() {
        return "0".into();
    }
    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.char_indices() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(c);
    }
    result
}

impl Report {
    fn inspect(&self) -> Result<Value> {
        static COUNT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"shaders: ([0-9]+) \(").unwrap());
        static BAD: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?m)^\[RED\] ([0-9]+) file\(s\) could not be read.*$").unwrap()
        });
        let log = self.log.display();
        let contents;
        let text = if let Some(s) = self.text.as_deref() {
            s
        } else {
            let bytes = fs::read(&self.log).with_context(|| format!("Reading {log}"))?;
            let s = String::from_utf8_lossy(&bytes);
            contents = if s.contains('\r') {
                s.replace("\r\n", "\n").replace('\r', "\n")
            } else {
                s.into_owned()
            };
            &contents
        };
        let count = COUNT
            .captures(text)
            .and_then(|m| m.get(1))
            .map(|s| s.as_str());
        let unread = BAD.captures(text);
        let mut note = count
            .map(|n| format!("{} shaders", grouped(n)))
            .unwrap_or_default();
        let mut warning = None;
        if let Some(bad) = &unread {
            ensure!(
                self.provisional || self.damaged,
                "{}; some game files could not be read (each file in {log})",
                &bad[0][6..]
            );
            warning = Some(format!(
                "{}; the app goes without them (each file in {log})",
                &bad[0]
            ));
            note.push_str(&format!(", {} file(s) unreadable", &bad[1]));
        }
        if count == Some("0") {
            return Ok(
                json!({"warning":warning, "empty":"the shader split found no shaders in main or the RomFS: the game keeps them in a form shader_split.py does not read; locate them (docs/agents) and add a reader"}),
            );
        }
        // A registered profile compares all core tables plus the side
        // tables it owns. Missing side tables are copied beside the package
        // even on mismatch, but a promoted profile takes every table.
        let mut copies = Vec::new();
        let mut error = None;
        let mut kind = "";
        if let Some(profile) = &self.profile {
            let flag = |b| PathBuf::from(if b { "1" } else { "0" });
            let mut args = vec![flag(self.dlc), flag(self.compute), self.tables.clone()];
            args.extend_from_slice(profile);
            for (i, name) in TABLES.iter().enumerate() {
                if i < 3 || profile[i].is_file() {
                    args.push(name.into());
                } else {
                    copies.push(*name);
                }
            }
            match reconcile(&args, text) {
                Ok((promote, rows)) => {
                    kind = promote;
                    if !rows.is_empty() {
                        error = Some(format!(
                            "the split shader tables differ from game profile {}'s:\n{rows}\nEither these game files are not the versions the profile registers, or shader_split.py now reads them differently and the profile's tables were not split again (the split's tables: {})",
                            self.id,
                            self.tables.display()
                        ));
                    }
                }
                Err(e) => {
                    // The warning is emitted before a table read failure.
                    copies.clear();
                    error = Some(format!("{e:#}"));
                }
            }
        }
        if self.profile.is_none() || !kind.is_empty() {
            copies = TABLES.to_vec();
        }
        Ok(
            json!({"warning":warning, "bad":unread.is_some(), "note":note,
                  "kind":kind, "copies":copies, "error":error}),
        )
    }
}

// Upgrade layouts only need a handful of marker files and direct
// children of three directories. Keep the image payload off the heap.
fn lookup<'a>(image: &'a Image, path: &str) -> Option<Entry<'a>> {
    let mut entry = image.entry(0);
    for part in path.split('/') {
        if !entry.directory {
            return None;
        }
        let mut lo = entry.start;
        let end = lo + entry.size;
        let mut hi = end;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if image.entry(mid as usize).name < part.as_bytes() {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == end {
            return None;
        }
        entry = image.entry(lo as usize);
        if entry.name != part.as_bytes() {
            return None;
        }
    }
    Some(entry)
}

fn file(image: &Image, path: &str) -> bool {
    lookup(image, path).is_some_and(|e| !e.directory)
}

fn children<'a>(image: &'a Image, path: &str) -> impl Iterator<Item = Entry<'a>> {
    lookup(image, path)
        .filter(|e| e.directory)
        .into_iter()
        .flat_map(|e| e.start..e.start + e.size)
        .map(|i| image.entry(i as usize))
        .filter(|e| !e.directory)
}

const NRR_VERSION: &str = "System/AoCUpgradeVersion.txt";
const TABLE_VERSION: &str = "System/AocUpgradeVersion.txt";
const ADDRESS: &str = "System/AddressTable";
const MASK: &str = "System/RegionLangMask.txt";

fn separate(base: &Image, dlc: &[PathBuf], tables: bool) -> Result<bool> {
    let version = if tables { TABLE_VERSION } else { NRR_VERSION };
    for path in dlc {
        let image = if path.is_file()
            && path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("img"))
        {
            let input = regular(path)?;
            let mut magic = [0; 8];
            if input.read_exact_at(&mut magic, 0).is_err() || &magic != b"DMROMFS1" {
                continue;
            }
            Some(Image::from_file(input, path, MAX_INDEX)?)
        } else {
            None
        };
        if !image
            .as_ref()
            .map_or_else(|| path.join(version).is_file(), |img| file(img, version))
        {
            continue;
        }
        if !tables {
            return Ok(true);
        }
        for sub in [ADDRESS, "System/HeapSize"] {
            if let Some(img) = &image {
                for child in children(img, sub) {
                    if !file(base, &format!("{sub}/{}", str::from_utf8(child.name)?)) {
                        return Ok(true);
                    }
                }
            } else if path.join(sub).is_dir() {
                for entry in path.join(sub).read_dir()? {
                    let p = entry?.path();
                    if p.is_file()
                        && !file(
                            base,
                            &format!("{sub}/{}", p.file_name().unwrap().to_string_lossy()),
                        )
                    {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

fn fingerprint(fields: &[&str]) -> String {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update(b"\0repr\0");
        hash.update(field.as_bytes());
    }
    hex(&hash.finalize())
}

fn stamp(path: &Path, key: &str) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().context("Missing upgrade folder")?)?;
    writeln!(tmp, "{key}")?;
    tmp.persist(path)?;
    Ok(())
}

fn image_key(input: &str, path: &Path) -> Result<String> {
    Ok(fingerprint(&[input, &identity(&path.metadata()?)]))
}

// The first rename can change ctime, so only the final .staged stamp uses
// it. Tie a pending publication to the copy, not just to its destination.
fn pending_key(path: &Path) -> Result<String> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file(), "Not a program image");
    Ok(format!(
        "{} {} {} {}",
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec()
    ))
}

fn payload(
    image: &Image,
    entry: &Entry<'_>,
    buf: &mut [u8],
    mut sink: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut at = entry.start;
    let end = at + entry.size;
    while at < end {
        let n = (end - at).min(buf.len() as u64) as usize;
        image.file.read_exact_at(&mut buf[..n], at)?;
        sink(&buf[..n])?;
        at += n as u64;
    }
    Ok(())
}

fn upgrade(game: &Path, app: u64, dlc: &[PathBuf]) -> Result<Value> {
    let program = app & 0xfff;
    let programs = game.join("romfs_programs");
    let prog0 = programs.join("0.img");
    let mark = programs.join("0.img.staged");
    if program == 0 || dlc.is_empty() {
        return Ok(Value::Null);
    }
    let pending = game.join("RomFS.upgrade_stub.pending");
    let existing = prog0.try_exists()?;
    let interrupted = if existing && !mark.is_file() {
        // An unmarked program belongs to the input unless publication of
        // this exact copy stopped between its rename and the final stamp.
        if !pending.is_file() {
            return Ok(Value::Null);
        }
        let Some(original) = reused(&pending, Some(&pending_key(&prog0)?)) else {
            return Ok(Value::Null);
        };
        Some(original)
    } else {
        None
    };
    let source = game.join("RomFS.img");
    let image = Image::from_file(regular(&source)?, &source, MAX_INDEX)?;
    let mut selected = Vec::new();
    // Once the .nrr layout matches, an empty list or missing add-on must
    // not fall through to the address-table layout.
    let (tag, label, keep) = if file(&image, "System/Version.txt")
        && !file(&image, NRR_VERSION)
        && !file(&image, "Model/TexH.sbyml")
        && lookup(&image, ".nrr").is_some_and(|e| e.directory)
    {
        for e in children(&image, ".nrr").filter(|e| e.name.ends_with(b".nrr")) {
            selected.push((format!(".nrr/{}", str::from_utf8(e.name)?), e));
        }
        if selected.is_empty() || !separate(&image, dlc, false)? {
            return Ok(Value::Null);
        }
        ("'upgrade-stub-v1'", ".nrr-only", false)
    } else if lookup(&image, ADDRESS).is_some_and(|e| e.directory)
        && file(&image, MASK)
        && !file(&image, TABLE_VERSION)
        && separate(&image, dlc, true)?
    {
        selected.push((MASK.to_owned(), lookup(&image, MASK).unwrap()));
        ("'upgrade-stub-v2'", "System/RegionLangMask.txt-only", true)
    } else {
        return Ok(Value::Null);
    };

    // The image index is already in filename order. Hash just the selected
    // file ranges before cloning or creating any stage, including on reuse.
    let mut repr = String::from("[");
    let mut buffer = vec![0; 256 << 10];
    for (i, (name, entry)) in selected.iter().enumerate() {
        if i != 0 {
            repr.push_str(", ");
        }
        repr.push('(');
        quoted(&mut repr, name);
        let mut hash = Sha256::new();
        payload(&image, entry, &mut buffer, |chunk| {
            hash.update(chunk);
            Ok(())
        })?;
        repr.push_str(&format!(", '{}')", hex(&hash.finalize())));
    }
    repr.push(']');
    let source_id = identity(&image.file.metadata()?);
    fs::create_dir_all(&programs)?;
    ensure!(
        programs.symlink_metadata()?.is_dir(),
        "Invalid program folder"
    );
    if let Some(original) = interrupted {
        stamp(&mark, &image_key(&original, &prog0)?)?;
    }
    if !(prog0.is_file() && reused(&mark, Some(&image_key(&source_id, &prog0)?)).is_some()) {
        let part = programs.join("0.img.part");
        if let Err(e) = fs::remove_file(&part)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        files::transfer(&source, &part)?;
        if existing {
            fs::rename(&part, &prog0)?;
        } else {
            // Never overwrite a native image created while cloning.
            stamp(&pending, &format!("{}\n{source_id}", pending_key(&part)?))?;
            files::swap(&part, &prog0, false)?;
        }
        stamp(&mark, &image_key(&source_id, &prog0)?)?;
    }
    if pending.is_file() {
        fs::remove_file(&pending)?;
    }
    let stub = game.join("RomFS.upgrade_stub.img");
    let key = stub.with_extension("key");
    let input = format!("'{}'", fingerprint(&[tag, &source_id, &repr]));
    if !(stub.is_file() && reused(&key, Some(&image_key(&input, &stub)?)).is_some()) {
        let tmp = tempfile::Builder::new()
            .prefix("upgrade-stub-")
            .tempdir_in(game)?;
        let root = tmp.path().join("romfs");
        for (name, entry) in selected {
            let target = root.join(name);
            fs::create_dir_all(target.parent().unwrap())?;
            let mut out = File::create(&target)?;
            payload(&image, &entry, &mut buffer, |chunk| {
                Ok(out.write_all(chunk)?)
            })?;
        }
        let part = tmp.path().join("RomFS.upgrade_stub.img");
        dump_image::pack(&root, &part, None)?;
        fs::rename(&part, &stub)?;
        stamp(&key, &image_key(&input, &stub)?)?;
    }
    let note = format!(
        "Switch 2 Edition upgrade pack: staged flattened base RomFS as romfs_programs/0.img and {label} program {program} stub (RomFS.upgrade_stub.img)"
    );
    Ok(json!([stub, keep, note]))
}
