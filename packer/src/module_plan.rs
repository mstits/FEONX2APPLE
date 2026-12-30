//! Inventory rewrite inputs and complete provisional profile rows. Only
//! metadata is read here. The host's collector still handles archive payloads.
use crate::{
    check_formats::{MAX_INDEX, guest_path},
    derive::{build_id, module},
    metadata::regular,
    profile_guess::load_order,
    shaders::Image,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

fn patches(repo: &Path, exe: &Path, input: impl Read) -> Result<Value> {
    let (modules, selected, extra): (Vec<String>, Option<PathBuf>, Vec<PathBuf>) =
        serde_json::from_reader(input)?;
    let ids = modules
        .iter()
        .map(|m| {
            module(m)?;
            build_id(&exe.join(m))
        })
        .collect::<Result<HashSet<_>>>()?;
    let selected = selected.as_deref().and_then(Path::file_name);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for path in [
        repo.join("dm/tools/sdk_patches.py"),
        repo.join("dm/tools/engine_patches.py"),
    ] {
        if seen.insert(path.canonicalize().unwrap_or_else(|_| path.clone())) {
            out.push(path);
        }
    }
    let mut bytes = Vec::new();
    for dir in std::iter::once(repo.join("dm/games")).chain(extra) {
        let entries = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e).with_context(|| format!("Reading {}", dir.display())),
        };
        let mut candidates = Vec::new();
        for entry in entries {
            let path = entry?.path().join("patches.py");
            if path.is_file() {
                candidates.push(path);
            }
        }
        candidates.sort_unstable();
        for path in candidates {
            // Resolve aliases only for deduplication. The original first
            // spelling participates in tool discovery and diagnostics.
            let source = path.canonicalize()?;
            if !seen.insert(source.clone()) {
                continue;
            }
            if path.parent().and_then(Path::file_name) != selected {
                if ids.is_empty() {
                    continue;
                }
                bytes.clear();
                regular(&source)?.read_to_end(&mut bytes)?;
                let text = String::from_utf8_lossy(&bytes);
                if !ids.iter().any(|id| text.contains(id)) {
                    continue;
                }
            }
            out.push(path);
        }
    }
    Ok(serde_json::to_value(out)?)
}

fn provisional(exe: &Path, input: impl Read) -> Result<Value> {
    let (mut modules, added, mut lines): (Vec<String>, Vec<(String, String)>, Vec<String>) =
        serde_json::from_reader(input)?;
    modules.extend(added.iter().map(|(m, _)| m.to_owned()));
    let mut seen = HashSet::new();
    modules.retain(|m| seen.insert(m.clone()));
    for m in &modules {
        module(m)?;
    }
    modules.sort_by(|a, b| load_order(a).cmp(&load_order(b)));
    let mut messages = Vec::new();
    let mut changes = json!({});
    if !added.is_empty() {
        let why = added
            .iter()
            .map(|(m, k)| format!("{m} ({k})"))
            .collect::<Vec<_>>()
            .join(", ");
        let names = modules.join(" ");
        messages.push(format!(
            "modules {names}: the NROs the game loads import from {why}"
        ));
        changes["modules"] = json!([
            names,
            format!("the NROs the game loads at run time import from {why}, which main does not")
        ]);
    }
    // Only repair rows naming this exact main. An update and the base
    // can share a single provisional profile.
    if exe.join("main").is_file() {
        let id = format!("main={}", build_id(&exe.join("main"))?);
        for line in &mut lines {
            let fields: Vec<_> = line.split('\t').map(str::trim).collect();
            if fields[0] != "build" || fields.len() < 4 || !fields[3..].contains(&id.as_str()) {
                continue;
            }
            let existing: HashSet<_> = fields[3..]
                .iter()
                .map(|s| s.split('=').next().unwrap())
                .collect();
            let mut more = Vec::new();
            let mut row = fields.join("\t");
            for m in &modules {
                if !existing.contains(m.as_str()) && exe.join(m).is_file() {
                    let bid = build_id(&exe.join(m))?;
                    more.push(m.as_str());
                    row.push_str(&format!("\t{m}={bid}"));
                }
            }
            if !more.is_empty() {
                messages.push(format!(
                    "build {}: the row gains {}, which modules lists (the host loads what the row names)",
                    fields[1], more.join(" ")
                ));
                *line = row;
            }
        }
    }
    Ok(json!([lines, changes, messages]))
}

// Keep parent links compact even on a large image. Only allocate full
// paths for registrations, without extracting the rest of the filesystem.
fn image_nrrs(path: &Path, root: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let image = Image::from_file(regular(path)?, path, MAX_INDEX)?;
    let mut parents = vec![0u32; image.len()];
    for i in 0..image.len() {
        let entry = image.entry(i);
        if entry.directory {
            parents[entry.start as usize..(entry.start + entry.size) as usize].fill(i as u32);
        } else if entry.name.ends_with(b".nrr") {
            let leaf = path.join(guest_path(&image, &parents, i as u32)?);
            if leaf.starts_with(root) && leaf != root {
                out.push(leaf);
            }
        }
    }
    Ok(())
}

fn nrrs(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if root.is_dir() {
        let mut pending = vec![root.to_owned()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    pending.push(entry.path());
                } else if entry.file_name().as_encoded_bytes().ends_with(b".nrr")
                    && (kind.is_file() || (kind.is_symlink() && entry.path().is_file()))
                {
                    // Match the loose-tree reader: file links are included,
                    // but directory links are never traversed.
                    out.push(entry.path());
                }
            }
        }
    } else if let Some(path) = root.ancestors().find(|p| {
        p.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("img"))
            && p.is_file()
    }) {
        image_nrrs(path, root, &mut out)?;
    }
    out.sort_unstable();
    Ok(out)
}

enum Manifest<'a> {
    Seed,
    Cached(&'a str),
    Fresh,
}

fn manifest(dst: &Path, mode: Manifest<'_>) -> Result<Value> {
    let file = dst.join("nro.tsv");
    let seed = matches!(mode, Manifest::Seed);
    if seed && !file.is_file() {
        return Ok(json!([]));
    }
    if let Manifest::Cached(key) = mode {
        let stamp = dst.with_file_name(format!(
            "{}.key",
            dst.file_name()
                .and_then(|s| s.to_str())
                .context("Invalid NRO folder")?
        ));
        let hit = file.is_file()
            && regular(&stamp)
                .ok()
                .and_then(|f| {
                    BufReader::new(f.take(key.len() as u64 + 2))
                        .lines()
                        .next()?
                        .ok()
                })
                .is_some_and(|s| s == key);
        if !hit {
            return Ok(Value::Null);
        }
    }
    let mut out = Vec::new();
    for line in BufReader::new(regular(&file)?).lines() {
        let line = line?;
        for line in crate::files::lines(&line) {
            if line.is_empty() || line.starts_with('#') || line.starts_with("refused\t") {
                continue;
            }
            let name = line.split('\t').next().unwrap();
            module(name)?;
            if !seed || dst.join(format!("{name}.nro")).is_file() {
                out.push(name.to_owned());
            }
        }
    }
    Ok(json!(out))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let (mode, rest) = args.split_first().context("Missing module operation")?;
    let output = match (mode.to_str(), rest) {
        (Some("patches"), [repo, exe]) => patches(repo, exe, io::stdin().lock())?,
        (Some("provisional"), [exe]) => provisional(exe, io::stdin().lock())?,
        (Some("inventory"), roots) if !roots.is_empty() => {
            let mut out = Vec::new();
            for path in roots {
                out.extend(nrrs(path)?);
            }
            serde_json::to_value(out)?
        }
        (Some("manifest"), [dst, policy, extra @ ..]) => {
            let mode = match (policy.to_str(), extra) {
                (Some("seed"), []) => Manifest::Seed,
                (Some("fresh"), []) => Manifest::Fresh,
                (Some("cached"), [key]) => {
                    Manifest::Cached(key.to_str().context("Invalid module key")?)
                }
                _ => bail!("Invalid manifest mode"),
            };
            manifest(dst, mode)?
        }
        _ => bail!("Invalid module operation"),
    };
    serde_json::to_writer(io::stdout().lock(), &output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn manifest_reuse_and_seed_require_different_inputs() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("pack");
        fs::create_dir(&dir)?;
        let table = dir.join("nro.tsv");
        fs::write(&table, b"# status\nrefused\t01\nfirst\t01\nsecond\t02\n")?;
        fs::write(dir.join("first.nro"), b"")?;
        assert_eq!(manifest(&dir, Manifest::Seed)?, json!(["first"]));
        assert_eq!(manifest(&dir, Manifest::Cached("stamp"))?, Value::Null);
        let key = dir.with_extension("key");
        fs::write(&key, b"stamp\r\nnotes\n")?;
        assert_eq!(
            manifest(&dir, Manifest::Cached("stamp"))?,
            json!(["first", "second"])
        );
        assert_eq!(manifest(&dir, Manifest::Cached("stam"))?, Value::Null);
        for name in [
            "../out",
            "bad/name",
            "bad\\name",
            "foo =x",
            "..",
            "\u{7f}",
            "",
        ] {
            fs::write(&table, format!("{name}\t00\n"))?;
            assert!(manifest(&dir, Manifest::Fresh).is_err());
        }
        Ok(())
    }

    #[test]
    fn directory_links_are_not_followed_and_registrations_sort_by_component() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let sub = root.join("pack");
        fs::create_dir(&sub)?;
        fs::write(sub.join("a.nrr"), b"test")?;
        fs::write(root.join("pack-.nrr"), b"test")?;
        fs::write(root.join("ignored.NRR"), b"test")?;
        symlink(&sub, root.join(".nrr"))?;
        symlink(root, sub.join("cycle"))?;
        symlink("missing", sub.join("bad.nrr"))?;
        symlink("a.nrr", sub.join("b.nrr"))?;
        assert_eq!(
            nrrs(root)?,
            [sub.join("a.nrr"), sub.join("b.nrr"), root.join("pack-.nrr")]
        );
        Ok(())
    }
}
