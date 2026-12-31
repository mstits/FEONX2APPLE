//! Publish the selected NUP add-ons as one directory. A stale image from
//! another source never replaces a new one or causes a partial mixed set.
use super::{Source, Tree, exists, hex, identity, wide};
use crate::{files, metadata::regular};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

fn desktop_metadata(name: &str) -> bool {
    name == ".DS_Store" || name.starts_with("._")
}

fn inventory(out: &Path) -> Result<BTreeMap<String, [u64; 4]>> {
    let mut files = BTreeMap::new();
    if exists(out)? {
        for entry in out.read_dir()? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .ok()
                .context("Invalid DLC cache name")?;
            let id = identity(&entry.path())?;
            if desktop_metadata(&name) {
                files.insert(name, id);
                continue;
            }
            let image = name
                .strip_suffix(".inputs.json")
                .or_else(|| name.strip_suffix(".formats"))
                .unwrap_or(&name);
            let index = image
                .strip_suffix(".img")
                .context("Unrecognized file in DLC directory")?
                .parse::<u16>()?;
            ensure!(
                (1..=2000).contains(&index) && image == format!("{index}.img"),
                "Invalid DLC cache index"
            );
            files.insert(name, id);
        }
    }
    Ok(files)
}

fn cached(out: &Path, name: &str, key: &str) -> Result<bool> {
    let image = out.join(name);
    let stamp = out.join(format!("{name}.inputs.json"));
    if !exists(&image)? || !exists(&stamp)? {
        return Ok(false);
    }
    let file = regular(&stamp)?;
    ensure!(file.metadata()?.len() < 4096, "Unexpected DLC stamp");
    let mut magic = [0; 8];
    Ok(regular(&image)?.read_exact(&mut magic).is_ok()
        && &magic == b"DMROMFS1"
        && serde_json::from_reader::<_, serde_json::Value>(file).ok()
            == Some(serde_json::json!({"source":key,"image":identity(&image)?})))
}

pub(super) fn run(out: &Path, args: &[OsString]) -> Result<&'static str> {
    let [first, groups @ ..] = args else {
        anyhow::bail!("Missing DLC base")
    };
    let first = first.to_str().context("Invalid DLC base")?.parse::<u64>()?;
    ensure!(
        out.file_name() == Some(OsStr::new("aoc"))
            && groups.len().is_multiple_of(3)
            && groups.len() <= 6000,
        "Expected a DLC output directory and groups"
    );
    let parent = out.parent().context("No DLC parent")?;
    fs::create_dir_all(parent)?;
    let lock = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)?;
    lock.try_lock().context("Another DLC build is active")?;
    let old = exists(out)?;
    let before = inventory(out)?;
    let mut images = BTreeMap::new();
    let mut sources = vec![];
    let mut total = 0;
    for group in groups.as_chunks::<3>().0 {
        let source = Source::open(Path::new(&group[0]))?;
        total += source.toc.len();
        ensure!(total <= 768 << 20, "Combined NUP indexes too large");
        let sha = hex(&source.sha);
        ensure!(
            group[1] == OsStr::new(&sha),
            "DLC package changed since selection"
        );
        let table = source.table()?;
        for s in group[2]
            .to_str()
            .context("Invalid package list")?
            .split(',')
        {
            let index = s.parse::<usize>()?;
            let package = table.packages.get(index).context("Missing DLC package")?;
            let slot = wide(package, 0)
                .checked_sub(first)
                .context("Invalid DLC title")?;
            ensure!(
                package[24] == 2 && (1..=2000).contains(&slot),
                "Invalid DLC index or kind"
            );
            let name = format!("{slot}.img");
            let key = format!("feo-dlc-v2-{sha}-{index}");
            let keep = cached(out, &name, &key)?;
            ensure!(
                images
                    .insert(name, (sources.len(), index, key, keep))
                    .is_none(),
                "Duplicate DLC index"
            );
        }
        sources.push(source);
    }
    let generated = before.keys().filter(|name| !desktop_metadata(name)).count();
    if generated == images.len() * 2 && images.values().all(|item| item.3) {
        return Ok("kept");
    }
    let staging = tempfile::tempdir_in(parent)?;
    // An empty selection retires the old images. Preserve regular Finder
    // and AppleDouble files across every exchange, including that last one.
    for (name, id) in &before {
        if desktop_metadata(name) {
            let mut src = regular(&out.join(name))?;
            let mut dst = File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(staging.path().join(name))?;
            ensure!(
                std::io::copy(&mut src, &mut dst)? == id[1],
                "DLC metadata changed"
            );
            dst.sync_all()?;
        } else if images.is_empty() && name.ends_with(".img") {
            let mut magic = [0; 8];
            regular(&out.join(name))?.read_exact(&mut magic)?;
            ensure!(&magic == b"DMROMFS1", "Refusing to retire unrelated output");
        }
    }
    for (name, (source, index, key, keep)) in images {
        let path = staging.path().join(&name);
        if keep {
            files::transfer(&out.join(&name), &path)?;
        } else {
            let table = sources[source].table()?;
            let mut tree = Tree(vec![BTreeMap::new()]);
            tree.layer(&table, &table.packages[index], false)?;
            let f = File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            tree.layout()?.write(&f)?;
        }
        let mut stamp = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(staging.path().join(format!("{name}.inputs.json")))?;
        serde_json::to_writer(
            &mut stamp,
            &serde_json::json!({"source":key,"image":identity(&path)?}),
        )?;
        stamp.flush()?;
        stamp.sync_all()?;
    }
    ensure!(
        before == inventory(out)?,
        "DLC images changed while staging"
    );
    files::swap(staging.path(), out, old)?;
    Ok("packed")
}
