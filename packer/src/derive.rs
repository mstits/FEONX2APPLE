//! Derive a profile for a different build or title. Cache inputs include the
//! rendered TSV and content digests, never checkout paths or timestamps.
//! Keep later computed rows and shader tables when their inputs still match.
use crate::files::lines;
use crate::{
    dump, dump_files, files,
    metadata::regular,
    nacp_meta, prewarm,
    profile_guess::load_order,
    shader_keys::{hex, quoted},
    shaders::Image,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cmp::max,
    collections::{HashMap, HashSet},
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const SHADERS: &[&str] = &[
    "shader_map.tsv",
    "shader_facts.tsv",
    "shader_pairs.tsv",
    "pso_pairs.tsv",
    "geo_pairs.tsv",
    "c1_full.tsv",
    "cb_extent.tsv",
];

fn field(v: &Value) -> Result<&str> {
    let s = v.as_str().context("Expected profile field")?;
    ensure!(
        !s.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
        "Invalid profile field"
    );
    Ok(s)
}

pub(crate) fn module(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !matches!(name, "." | "..")
            && !name.contains(['/', '\\', '='])
            && !name.contains(char::is_whitespace)
            && !name.contains(char::is_control),
        "Invalid module name"
    );
    Ok(())
}

pub(crate) fn build_id(path: &Path) -> Result<String> {
    let mut f = regular(path)?;
    f.seek(SeekFrom::Start(0x40))?;
    let mut bytes = Vec::with_capacity(16);
    f.take(16).read_to_end(&mut bytes)?;
    Ok(hex(&bytes))
}

// An alternate region may rename the marker. Match the survey's largest
// file rule (including its path tie-break) without reading payload bytes.
fn marker(root: &Path, old: &str) -> Result<Option<String>> {
    if old.is_empty() {
        return Ok(None);
    }
    ensure!(
        !old.starts_with(['/', '\\']) && !old.split(['/', '\\']).any(|s| s == ".."),
        "Invalid profile marker"
    );
    let mut best: Option<(u64, String)> = None;
    let path = root.join("RomFS.img");
    if dump_files::file(path.clone())?.is_some() {
        let image = Image::from_file(regular(&path)?, &path, 512 << 20)?;
        if image.contains(old)? {
            return Ok(None);
        }
        let mut dirs = vec![(0usize, String::new())];
        while let Some((i, prefix)) = dirs.pop() {
            let dir = image.entry(i);
            for j in dir.start..dir.start + dir.size {
                let e = image.entry(j as usize);
                if !e.directory && best.as_ref().is_some_and(|b| e.size < b.0) {
                    continue;
                }
                let name = format!("{prefix}{}", str::from_utf8(e.name)?);
                if e.directory {
                    ensure!(name.len() < 65536, "Oversized RomFS path");
                    dirs.push((j as usize, name + "/"));
                } else {
                    best = max(best, Some((e.size, name)));
                }
            }
        }
    } else {
        let rom = root.join("RomFS");
        if !dump_files::directory(&rom)? || rom.join(old).try_exists()? {
            return Ok(None);
        }
        let mut dirs = vec![rom.clone()];
        while let Some(path) = dirs.pop() {
            for entry in path.read_dir()? {
                let p = entry?.path();
                let meta = p.symlink_metadata()?;
                if meta.is_dir() {
                    dirs.push(p);
                } else if meta.is_file() && best.as_ref().is_none_or(|b| meta.len() >= b.0) {
                    let name = p
                        .strip_prefix(&rom)?
                        .to_str()
                        .context("Invalid RomFS filename")?;
                    best = max(best, Some((meta.len(), name.to_owned())));
                }
            }
        }
    }
    if let Some((_, name)) = best {
        ensure!(
            !name.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
            "Invalid RomFS marker"
        );
        Ok(Some(name))
    } else {
        Ok(None)
    }
}

fn merge<'a>(names: &mut Vec<&'a str>, imports: &[(&'a str, &str)]) {
    if !imports.is_empty() {
        names.extend(imports.iter().map(|p| p.0));
        names.sort_by(|a, b| load_order(a).cmp(&load_order(b)).then(a.cmp(b)));
        names.dedup();
    }
}

fn render(
    req: &Value,
    source: &str,
    root: &Path,
    alias: Option<u64>,
    shader_only: bool,
) -> Result<(String, String)> {
    let id = field(&req["id"])?;
    let version = field(&req["version"])?;
    let code = root.join("ExeFS");
    let has_code = dump_files::directory(&code)?;
    let mut display = nacp_meta::raw_version(root)?;
    if display.is_empty() {
        let rows = req["builds"]
            .as_array()
            .context("Missing registered builds")?
            .iter()
            .map(|r| Ok((field(&r[0])?, field(&r[1])?)))
            .collect::<Result<Vec<_>>>()?;
        display = nacp_meta::registered_display(root, rows)?
            .unwrap_or("")
            .to_owned();
    }
    if display.is_empty() {
        display = field(&req["label"])?.to_owned();
    }
    if display.is_empty() {
        display.push('?');
    }
    let mut text = String::new();
    if shader_only {
        writeln!(
            text,
            "# Derived shader tables from game profile {id}; registered module builds and settings are preserved."
        )?;
    } else {
        writeln!(
            text,
            "# Derived from game profile {id} by scripts/build_ipa_from_nsp.py for {version} ({display}), a version that profile was not brought up on:"
        )?;
    }
    let mut program = 0;
    if let Some(app) = alias {
        let title = req["title"].as_u64().context("Missing title ID")?;
        writeln!(
            text,
            "# under title ID {app:016X}, not the profile's {title:016X}"
        )?;
        let npdm = code.join("main.npdm");
        program = if dump_files::file(npdm.clone())?.is_some() {
            dump_files::program_id(&npdm)
                .ok()
                .filter(|id| *id != 0)
                .unwrap_or(app)
        } else {
            app
        };
    }
    if !shader_only {
        writeln!(
            text,
            "# its keys as they are, this version's build row, and shader tables made from this version's own files"
        )?;
    }
    let imports = req["imports"]
        .as_array()
        .context("Missing import list")?
        .iter()
        .map(|r| Ok((field(&r[0])?, field(&r[1])?)))
        .collect::<Result<Vec<_>>>()?;
    let mut names = req["modules"]
        .as_array()
        .context("Missing modules")?
        .iter()
        .map(field)
        .collect::<Result<Vec<_>>>()?;
    merge(&mut names, &imports);
    let mut row = format!("build\t{version}\t{display}");
    let mut main = None;
    for name in names {
        module(name)?;
        if let Some(path) = dump_files::file(code.join(name))? {
            let bid = build_id(&path)?;
            write!(row, "\t{name}={bid}")?;
            if name == "main" {
                main = Some(bid);
            }
        }
    }
    let steps = req["steps"]
        .as_array()
        .context("Missing frame step information")?;
    if main.is_none()
        && !steps.is_empty()
        && let Some(path) = dump_files::file(code.join("main"))?
    {
        main = Some(build_id(&path)?);
    }
    let reset_fps = !shader_only
        && !steps.is_empty()
        && req["matched"] == false
        && main
            .as_ref()
            .is_some_and(|bid| !steps.iter().any(|v| v == bid));
    let mut put = false;
    for line in lines(source) {
        let (key, value) = line.split_once('\t').unwrap_or((line, ""));
        match key {
            "fps_target" if reset_fps && value.trim() != "0" => {
                writeln!(
                    text,
                    "# the profile has frame step stubs for other builds only: this version's main has none, so it keeps the game's own step\nfps_target\t0"
                )?;
            }
            "title_id" | "program_id" if alias.is_some() => {
                let n = if key == "title_id" {
                    alias.unwrap()
                } else {
                    program
                };
                writeln!(text, "{key}\t{n:016X}")?;
            }
            "romfs_marker" if !shader_only && alias.is_some() => {
                if let Some(name) = marker(root, value.trim())? {
                    writeln!(text, "romfs_marker\t{name}")?;
                } else {
                    writeln!(text, "{line}")?;
                }
            }
            "modules" if !shader_only && has_code => {
                let want: Vec<_> = value.split_whitespace().collect();
                let mut have = Vec::new();
                for &m in &want {
                    module(m)?;
                    if dump_files::file(code.join(m))?.is_some() {
                        have.push(m);
                    }
                }
                merge(&mut have, &imports);
                if have == want {
                    writeln!(text, "{line}")?;
                    continue;
                }
                let gone: Vec<_> = want.into_iter().filter(|m| !have.contains(m)).collect();
                if !gone.is_empty() {
                    writeln!(text, "# this version ships no {}", gone.join(" "))?;
                }
                if !imports.is_empty() {
                    let extra: Vec<_> = imports.iter().map(|(m, k)| format!("{m} ({k})")).collect();
                    writeln!(
                        text,
                        "# main imports from {}, which the profile does not list",
                        extra.join(", ")
                    )?;
                }
                writeln!(text, "modules\t{}", have.join(" "))?;
            }
            "build" | "package" | "shader_versions" | "shader_covers" if !shader_only => {
                if !put {
                    writeln!(
                        text,
                        "{row}\npackage\t{version}\nshader_versions\t{version}"
                    )?;
                    put = true;
                }
            }
            _ => writeln!(text, "{line}")?,
        }
    }
    Ok((text, display))
}

fn rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    lines(text)
        .filter(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#'))
        .map(|s| s.split('\t').map(str::trim).collect())
}

// Later steps append computed settings. Compare the exact multiplicity of
// every row with an original key, ignoring new keys, comments and order.
fn kept(text: &str, old: &str) -> bool {
    let mut expected = HashMap::new();
    let mut keys = HashSet::new();
    for row in rows(text) {
        keys.insert(row[0]);
        *expected.entry(row).or_insert(0usize) += 1;
    }
    for row in rows(old) {
        if !keys.contains(row[0]) {
            continue;
        }
        let Some(count) = expected.get_mut(&row) else {
            return false;
        };
        *count -= 1;
        if *count == 0 {
            expected.remove(&row);
        }
    }
    expected.is_empty()
}

fn source_files(dir: &Path, shader_only: bool) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in dir.read_dir()? {
        let entry = entry?;
        let hidden = entry.file_name();
        let name = hidden.to_str().context("Invalid profile name")?;
        if SHADERS.contains(&name)
            || matches!(name, "game.tsv" | "vk_capture.tsv" | "patches.py")
            || (name == "gl_capture.tsv" && !shader_only)
        {
            continue;
        }
        let ty = entry.file_type()?;
        if ty.is_dir() {
            continue;
        }
        ensure!(ty.is_file(), "Invalid profile file {name}");
        out.push(entry.path());
    }
    out.sort_unstable();
    Ok(out)
}

// Match the stage fingerprint wire format. Generated tables are absent
// from the copied list, leaving only manual facts as a split input.
// Stream each input once, using its digest for both keys.
fn cache_keys(src: &[PathBuf], list: Option<&Path>, text: &str) -> Result<[String; 2]> {
    let mut all = Sha256::new();
    all.update(b"\0files\0");
    let mut split = all.clone();
    let mut buf = vec![0; 256 << 10];
    for path in src.iter().map(PathBuf::as_path).chain(list) {
        let name = path
            .file_name()
            .context("Expected filename")?
            .as_encoded_bytes();
        let mut reader = regular(path)?;
        let mut hash = Sha256::new();
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        let content = hash.finalize();
        let append = |h: &mut Sha256| {
            h.update(name);
            h.update([0]);
            h.update(content);
        };
        append(&mut all);
        if name == b"shader_facts_manual.tsv" {
            append(&mut split);
        }
    }
    let mut repr = String::with_capacity(text.len() + 32);
    quoted(&mut repr, text);
    Ok([all, split].map(|mut h| {
        h.update(b"\0repr\0");
        h.update(repr.as_bytes());
        hex(&h.finalize())
    }))
}

fn stored(path: &Path) -> Result<Option<String>> {
    if dump_files::file(path.to_owned())?.is_none() {
        ensure!(
            !path.try_exists()?,
            "Invalid profile stamp {}",
            path.display()
        );
        return Ok(None);
    }
    let mut bytes = Vec::new();
    regular(path)?.take(65).read_to_end(&mut bytes)?;
    Ok(Some(
        String::from_utf8_lossy(&bytes)
            .split(['\n', '\r'])
            .next()
            .unwrap_or("")
            .to_owned(),
    ))
}

fn text(path: &Path) -> Result<String> {
    let mut s = String::new();
    regular(path)?.read_to_string(&mut s)?;
    Ok(s)
}

fn sidecar(dir: &Path, kind: &str) -> Result<PathBuf> {
    let mut name = dir
        .file_name()
        .context("Missing derived profile name")?
        .to_owned();
    name.push(kind);
    Ok(dir.with_file_name(name))
}

fn publish(
    dir: &Path,
    source: &Path,
    game: &str,
    shader_only: bool,
    title_list: Option<(&Path, u64)>,
) -> Result<()> {
    let parent = dir.parent().context("Missing profile parent")?;
    let lock = File::open(parent)?;
    lock.try_lock().context("Another profile build is active")?;
    let src = source_files(source, shader_only)?;
    let keys = cache_keys(&src, title_list.map(|v| v.0), game)?;
    let full = sidecar(dir, ".derived.key")?;
    let split = sidecar(dir, ".derived.split.key")?;
    let old_full = stored(&full)?;
    let old_split = stored(&split)?;
    let exists = dump_files::directory(dir)?;
    let game_path = dir.join("game.tsv");
    let reason = if dump_files::file(game_path.clone())?.is_none() {
        ensure!(
            !exists || dir.read_dir()?.next().is_none() || old_full.is_some(),
            "Unrecognized profile directory {}",
            dir.display()
        );
        Some("no folder yet")
    } else if !text(&game_path).is_ok_and(|old| kept(game, &old)) {
        Some("game.tsv changed since")
    } else if old_full.as_ref() == Some(&keys[0]) {
        return Ok(());
    } else if old_split.as_ref() == Some(&keys[1]) {
        None
    } else if old_split.is_none() {
        Some("no split key")
    } else {
        Some("the split's inputs changed")
    };

    // Clone into a private sibling. A failed copy or malformed source must
    // never leave a half-written game.tsv or a mix of old and new tables.
    let stage = tempfile::tempdir_in(parent)?;
    let tmp = stage.path();
    if let Some(why) = reason {
        println!("derived profile {}: made again ({why})", dir.display());
        fs::write(tmp.join("game.tsv"), game)?;
    } else {
        files::transfer(&game_path, &tmp.join("game.tsv"))?;
        for &name in SHADERS
            .iter()
            .chain((!shader_only).then_some(&"gl_capture.tsv"))
        {
            if let Some(input) = dump_files::file(dir.join(name))? {
                files::transfer(&input, &tmp.join(name))?;
            }
        }
    }
    for p in &src {
        files::transfer(p, &tmp.join(p.file_name().unwrap()))?;
    }
    if let Some((list, app)) = title_list {
        let gz = source.join("pso_manifest.tsv.gz");
        let own = if gz.is_file() {
            gz
        } else {
            source.join("pso_manifest.tsv")
        };
        prewarm::run(&[
            own,
            list.to_owned(),
            format!("{app:016X}").into(),
            tmp.to_owned(),
        ])?;
    }
    let mut stamps = [
        NamedTempFile::new_in(parent)?,
        NamedTempFile::new_in(parent)?,
    ];
    for (stamp, key) in stamps.iter_mut().zip(keys) {
        writeln!(stamp, "{key}")?;
    }
    // Drop both stale keys before replacing the directory. Interrupted
    // publication then forces a rebuild even if a later run changes back.
    if old_full.is_some() {
        fs::remove_file(&full)?;
    }
    if old_split.is_some() {
        fs::remove_file(&split)?;
    }
    files::swap(tmp, dir, exists)?;
    let [kf, skf] = stamps;
    skf.persist(split)?;
    kf.persist(full)?;
    if reason.is_none() {
        println!(
            "derived profile {}: copied files changed, the split's tables kept",
            dir.display()
        );
    }
    Ok(())
}

fn derive(req: &Value) -> Result<String> {
    let path = |name: &str| {
        req[name]
            .as_str()
            .map(Path::new)
            .with_context(|| format!("Missing profile {name}"))
    };
    let source = dump::folder(path("profile")?)?;
    let extract = dump::folder(path("extract")?)?;
    let dir = dump::destination(
        path("target")?,
        &source,
        &[source.clone(), extract.clone()],
        false,
    )?;
    let title = req["title"].as_u64().context("Invalid title ID")?;
    let alias = match req.get("app") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().context("Invalid alternate title ID")?).filter(|&v| v != title),
    };
    let shader_only = req["shader_only"]
        .as_bool()
        .context("Invalid profile mode")?;
    let source_text = text(&source.join("game.tsv"))?;
    let (game, display) = render(req, &source_text, &extract, alias, shader_only)?;
    let mut list = None;
    if let Some(app) = alias {
        let profile = path("games")?.join(format!("{app:016X}"));
        if dump_files::directory(&profile)? {
            let canonical = dump::folder(&profile)?;
            ensure!(
                !canonical.starts_with(&dir) && !dir.starts_with(&canonical),
                "Derived folder overlaps alternate profile"
            );
            list = dump_files::file(canonical.join("pso_manifest.tsv.gz"))?.map(|p| (p, app));
        }
    }
    publish(
        &dir,
        &source,
        &game,
        shader_only,
        list.as_ref().map(|(p, id)| (p.as_path(), *id)),
    )?;
    Ok(display)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "Expected a derivation request on standard input"
    );
    const LIMIT: u64 = 8 << 20;
    let mut data = Vec::new();
    io::stdin().lock().take(LIMIT + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= LIMIT, "Oversized profile request");
    let result = derive(&serde_json::from_slice(&data)?)?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn check_computed_settings_without_accepting_duplicate_overrides() {
        for i in 0..200 {
            let row = format!("key\t{i}\tvalue\n");
            let source = format!("# configuration\r\nname\tTest {i}\n{row}{row}");
            let expected = format!("computed\tvalue\n {row}name\t Test {i} \n{row}");
            assert!(kept(&source, &expected));
            assert!(!kept(&source, &format!("{expected}{row}")));
            assert!(!kept(&source, &expected.replacen(&row, "", 1)));
            assert!(!kept(&source, &format!(" name\toverride\n{expected}")));
        }
    }

    #[test]
    fn refusal_leaves_the_published_profile_and_both_keys_intact() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("source");
        let dest = tmp.path().join("output");
        fs::create_dir(&source)?;
        let recipe = "name\tOriginal\n";
        fs::write(source.join("guide.txt"), "first")?;
        publish(&dest, &source, recipe, false, None)?;
        let key = sidecar(&dest, ".derived.key")?;
        let split = sidecar(&dest, ".derived.split.key")?;
        let expected = [text(&key)?, text(&split)?];
        let old = dest.join("game.tsv");
        // A cold regeneration must honor an active writer's directory lock.
        let lock = File::open(tmp.path())?;
        lock.try_lock()?;
        assert!(publish(&dest, &source, "name\tChanged\n", false, None).is_err());
        drop(lock);
        // A copied input changed. Fail during staging of a generated table,
        // after the old game.tsv has already been cloned into staging.
        fs::write(source.join("guide.txt"), "second")?;
        symlink(&old, dest.join("shader_pairs.tsv"))?;
        assert!(publish(&dest, &source, recipe, false, None).is_err());
        assert_eq!(text(&old)?, recipe);
        assert_eq!(text(&dest.join("guide.txt"))?, "first");
        assert_eq!([text(&key)?, text(&split)?], expected);
        fs::remove_file(dest.join("shader_pairs.tsv"))?;
        publish(&dest, &source, recipe, false, None)?;
        assert_eq!(text(&dest.join("guide.txt"))?, "second");
        assert_ne!(text(&key)?, expected[0]);
        assert_eq!(text(&split)?, expected[1]);
        Ok(())
    }
}
