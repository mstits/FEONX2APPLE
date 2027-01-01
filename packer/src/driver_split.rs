//! Retain the line protocol for CLI clients and isolate upgrade image I/O
//! here. Normal shader splits use the same planning code in the module.
#[path = "driver_split_shared.rs"]
mod shared;
use crate::{
    check_formats::{MAX_INDEX, identity},
    driver_lib::reused,
    dump_image, files,
    pso_build::KeyFormat,
    regular::regular,
    shader_keys::{hex, quoted},
    shaders::{Entry, Image},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use shared::{Prepare, Proofs, Report};
use std::{
    fs::{self, File},
    io::{self, BufRead, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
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
    Proofs(Proofs),
    Prepare(Prepare),
    Report(Report),
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Upgrade { game, app, dlc } => upgrade(&game, app, &dlc),
            Self::Proofs(job) => Ok(serde_json::to_value(job.plan())?),
            Self::Prepare(job) => Ok(serde_json::to_value(job.plan(paths)?)?),
            Self::Report(job) => Ok(serde_json::to_value(job.inspect()?)?),
        }
    }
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
