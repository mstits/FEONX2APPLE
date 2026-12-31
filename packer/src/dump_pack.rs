//! Batch the dump driver's version checks, numbered images and publication.
//! Standalone packing uses the same paths without a subprocess per image.
use crate::{
    dump, dump_files as source, dump_image, dump_index, dump_prune, dump_stage, dump_tree, files,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json, to_value};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
};

type Roots = Vec<(u64, PathBuf)>;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Scan(PathBuf),
    Programs(PathBuf),
    Updates(PathBuf),
    Base(PathBuf),
    IsDump(PathBuf),
    IsVersion(PathBuf),
    HasCode(PathBuf),
    Id(PathBuf),
    Version(PathBuf, u64),
    Select(u64, Option<PathBuf>, Roots, String),
    Icon(PathBuf),
    Sources(PathBuf, Option<u64>),
    Control(PathBuf, PathBuf),
    Clone(PathBuf, PathBuf),
    Size(PathBuf, Option<PathBuf>),
    Stage(PathBuf, u64, PathBuf, Option<PathBuf>, Roots),
    Image(PathBuf, PathBuf, Option<PathBuf>, Option<Roots>),
    Dlc(u64, Option<u64>, PathBuf, Roots),
    Cli(PathBuf, Option<String>, Option<PathBuf>),
}

fn version(src: &Path, app: u64) -> Result<u64> {
    let npdm =
        source::code(src)?.with_context(|| format!("{}: no exefs/main.npdm", src.display()))?;
    let id = source::program_id(&npdm)?;
    ensure!(
        id == app || (app >> 56 == 1 && id == app + (3 << 56)),
        "{}: program ID {id:016X}, the base is {app:016X}",
        src.display()
    );
    Ok(id)
}

// The driver can build several versions. A complete update may switch
// platforms. Omit other programs but retain RomFS-only updates.
fn select(app: u64, base: Option<PathBuf>, mut updates: Roots, package: &str) -> Result<Value> {
    updates.sort_unstable_by_key(|row| row.0);
    let mut paths = updates
        .iter()
        .map(|(n, p)| (*n, p))
        .collect::<BTreeMap<_, _>>();
    if let Some(root) = &base {
        paths.entry(0).or_insert(root);
    }
    let selected = if package.is_empty() {
        paths.last_key_value().map(|(n, _)| *n)
    } else {
        package
            .strip_prefix('v')
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| format!("v{n}") == package)
    };
    let Some((n, root)) = selected.and_then(|n| paths.get_key_value(&n)) else {
        let available = paths
            .keys()
            .map(|n| format!("v{n}"))
            .collect::<Vec<_>>()
            .join(", ");
        bail!("the version to pack (-p / PACKAGE) is not in the folder, which holds {available}");
    };
    let id = version(root, app)?;
    let mut kept = Vec::new();
    for (key, path) in &updates {
        if key == n || source::code(path)?.is_none() || version(path, app)? == id {
            kept.push((*key, path));
        }
    }
    Ok(to_value((id, base.as_ref().filter(|_| id == app), kept))?)
}

fn edition(src: &Path, app: Option<u64>) -> Result<bool> {
    Ok(source::code(src)?
        .and_then(|p| source::program_id(&p).ok())
        .or(app)
        .is_some_and(|id| id >> 56 == 4))
}

fn lock(path: &Path) -> Result<File> {
    let guard = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
        .open(path)?;
    guard.try_lock().context("Another dump build is active")?;
    Ok(guard)
}

fn control(src: &Path, out: &Path) -> Result<()> {
    let root = dump::folder(src)?;
    let inputs = [root.join("romfs"), root.join("exefs")];
    let dest = dump::destination(out, &root, &inputs, false)?;
    fs::create_dir_all(&dest)?;
    let _guard = lock(&dest)?;
    let tmp = tempfile::tempdir_in(&dest)?;
    source::stage_control(&root, tmp.path(), edition(&root, None)?)?;
    dump_stage::publish(tmp, &dest, false)?;
    Ok(())
}

fn kind(path: &Path) -> Result<Option<fs::FileType>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta.file_type())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

// Only an old extractor's marked html/html<n>/ trees belong to us.
// An old layered directory has no marker. Never remove a nonempty one.
fn clear_legacy(out: &Path) -> Result<()> {
    let out = dump::folder(out)?;
    let _guard = lock(&out)?;
    let html = out.join("html");
    let key = out.join("html.key");
    let layered = out.join("romfs.layered");
    let marker = kind(&key)?;
    ensure!(
        !marker.is_some_and(|k| k.is_dir()),
        "Invalid HTML key at {}",
        key.display()
    );
    if let Some(ty) = kind(&html)? {
        if ty.is_symlink() {
            fs::remove_file(&html)?;
        } else if ty.is_dir() {
            for child in html.read_dir()? {
                let child = child?;
                let name = child.file_name();
                let suffix = name.as_encoded_bytes().strip_prefix(b"html");
                ensure!(
                    marker.is_some_and(|k| k.is_file())
                        && child.file_type()?.is_dir()
                        && suffix
                            .is_some_and(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit)),
                    "Unrecognized HTML output at {}",
                    html.display()
                );
            }
            fs::remove_dir_all(&html)?;
        }
    }
    if marker.is_some() {
        fs::remove_file(&key)?;
    }
    if let Some(ty) = kind(&layered)? {
        if ty.is_symlink() {
            fs::remove_file(&layered)?;
        } else if ty.is_dir() && layered.read_dir()?.next().is_none() {
            fs::remove_dir(&layered)?;
        }
    }
    Ok(())
}

// Frame progress as JSON lines so paths containing newlines do not split
// a callback. A successful operation always ends with a separate result.
fn say(message: String) -> Result<()> {
    writeln!(io::stdout().lock(), "{}", json!({"say":message}))?;
    Ok(())
}

fn image(own: &Path, img: &Path, under: Option<&Path>) -> Result<()> {
    if under.is_none() {
        say(format!("packing {} → {}", own.display(), img.display()))?;
    }
    let (entries, reused) = dump_image::pack(own, img, under)?;
    if let Some(lower) = under {
        let suffix = if reused { " (reused)" } else { "" };
        say(format!(
            "packing {} over {} → {}{suffix}",
            own.display(),
            lower.display(),
            img.display()
        ))?;
        if reused {
            return Ok(());
        }
    }
    let mut count = entries.to_string();
    for i in (1..count.len()).rev().skip(2).step_by(3) {
        count.insert(i, ',');
    }
    let size = img.metadata()?.len() as f64 / (1u64 << 30) as f64;
    say(format!("  {count} entries, {size:.2} GB"))
}

fn siblings(roots: &mut Roots) -> Result<()> {
    roots.sort_unstable_by_key(|row| row.0);
    ensure!(
        roots.last().is_none_or(|row| row.0 < 4096)
            && roots.windows(2).all(|pair| pair[0].0 != pair[1].0),
        "Invalid sibling program index"
    );
    Ok(())
}

// Prune only after all of the requested images have been published.
fn numbered(folder: &Path, roots: &Roots) -> Result<()> {
    ensure!(
        !folder.components().any(|p| p == Component::ParentDir),
        "Invalid image cache path"
    );
    let mut keep = vec![folder.to_owned()];
    for (index, root) in roots {
        image(root, &folder.join(format!("{index}.img")), None)?;
        keep.push(index.to_string().into());
    }
    dump_prune::run(&keep)
}

fn images(own: &Path, img: &Path, under: Option<&Path>, mut others: Option<Roots>) -> Result<()> {
    let Some(roots) = others.as_mut() else {
        return image(own, img, under);
    };
    siblings(roots)?;
    let out = img.parent().context("Missing version output")?;
    ensure!(
        img.file_name() == Some("RomFS.img".as_ref())
            && source::directory(&out.join("ExeFS"))?
            && source::file(out.join("ExeFS/main"))?.is_some()
            && source::file(out.join("ExeFS/main.npdm"))?.is_some(),
        "Expected a staged dump version"
    );
    image(own, img, under)?;
    numbered(&out.join("romfs_programs"), roots)?;
    clear_legacy(out)
}

fn dlc(app: u64, base: Option<u64>, out: &Path, mut roots: Roots) -> Result<()> {
    let base = base
        .or_else(|| (app & !0xfff).checked_add(0x1000))
        .context("Invalid DLC output or index")?;
    ensure!(
        out.file_name() == Some("aoc".as_ref()),
        "Invalid DLC output or index"
    );
    // Preserve insertion order in progress reports. Validate the entire set
    // before a bad late ID could replace an existing image.
    let mut seen = HashSet::new();
    for (id, _) in &mut roots {
        *id = id
            .checked_sub(base)
            .filter(|n| (1..=2000).contains(n) && seen.insert(*n))
            .context("Invalid DLC output or index")?;
    }
    numbered(out, &roots)
}

fn cli(root: &Path, requested: Option<String>, work: Option<PathBuf>) -> Result<()> {
    let inventory = dump_index::scan(root)?;
    let updates: BTreeMap<_, _> = inventory.updates.into_iter().collect();
    let available = || {
        updates
            .keys()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let ver =
        requested.unwrap_or_else(|| updates.keys().next_back().copied().unwrap_or(0).to_string());
    let src = if ver == "0" {
        inventory.base.as_ref().with_context(|| {
            format!(
                "{}: no base game (base/), only updates {}",
                root.display(),
                available()
            )
        })?
    } else {
        ver.parse::<u64>()
            .ok()
            .and_then(|n| updates.get(&n))
            .with_context(|| {
                let have = if updates.is_empty() {
                    "none".to_owned()
                } else {
                    available()
                };
                format!("no updates/{ver} (have: {have})")
            })?
    };
    let pid = version(src, inventory.app)?;
    let work = work.unwrap_or_else(|| root.join(format!("{pid:016X}_build")));
    let out = work.join("extract").join(format!("v{ver}"));
    let aoc = work.join("aoc");
    say(format!("{pid:016X} version {ver}: {}", src.display()))?;
    dump_stage::stage(src, &out, pid, &[])?;
    images(
        &src.join("romfs"),
        &out.join("RomFS.img"),
        None,
        Some(vec![]),
    )?;
    let count = inventory.dlc.len();
    dlc(inventory.app, Some(inventory.aoc_base), &aoc, inventory.dlc)?;
    let extra = if count == 0 {
        String::new()
    } else {
        format!(", {count} DLC in {}", aoc.display())
    };
    say(format!("done: {}{extra}", out.display()))
}

fn execute(action: Request) -> Result<Value> {
    match action {
        Request::Scan(root) => return Ok(to_value(dump_index::scan(&root)?)?),
        Request::Programs(root) => return Ok(to_value(dump_index::programs(&root)?)?),
        Request::Updates(root) => return Ok(to_value(dump_index::updates(&root)?)?),
        Request::Base(root) => {
            return Ok(to_value(dump_index::base(
                &root,
                &dump_index::programs(&root)?,
            )?)?);
        }
        Request::IsDump(root) => {
            let base = dump_index::base(&root, &dump_index::programs(&root)?)?;
            let updates = dump_index::updates(&root)?;
            return Ok(json!(
                dump_index::source(&base, &updates.iter().collect::<Vec<_>>())?.is_some()
            ));
        }
        Request::IsVersion(src) => return Ok(json!(dump_index::complete(&src)?)),
        Request::HasCode(src) => return Ok(json!(source::code(&src)?.is_some())),
        Request::Id(path) => return Ok(json!(source::program_id(&path)?)),
        Request::Version(src, app) => return Ok(json!(version(&src, app)?)),
        Request::Select(app, base, updates, package) => {
            return select(app, base, updates, &package);
        }
        Request::Icon(dir) => {
            if source::directory(&dir)? {
                return Ok(to_value(source::pick_icon(&dir)?)?);
            }
        }
        Request::Sources(src, app) => {
            return Ok(to_value(source::sources(&src, edition(&src, app)?)?)?);
        }
        Request::Control(src, out) => control(&src, &out)?,
        Request::Clone(src, dst) => {
            ensure!(src.symlink_metadata()?.is_file(), "Expected a regular file");
            files::transfer(&src, &dst)?;
        }
        Request::Size(own, under) => {
            return Ok(json!(dump_tree::scan(&own, under.as_deref())?.bytes));
        }
        Request::Stage(src, app, out, under, mut roots) => {
            siblings(&mut roots)?;
            let extra = under
                .into_iter()
                .chain(roots.into_iter().map(|(_, path)| path))
                .collect::<Vec<_>>();
            dump_stage::stage(&src, &out, app, &extra)?;
        }
        Request::Image(own, img, under, roots) => images(&own, &img, under.as_deref(), roots)?,
        Request::Dlc(app, base, out, roots) => dlc(app, base, &out, roots)?,
        Request::Cli(root, requested, work) => cli(&root, requested, work)?,
    }
    Ok(Value::Null)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Unexpected dump packer arguments");
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take((16 << 20) + 1)
        .read_to_end(&mut input)?;
    ensure!(input.len() <= 16 << 20, "Oversized dump request");
    let value = execute(serde_json::from_slice(&input)?)?;
    writeln!(io::stdout().lock(), "{}", json!({"value":value}))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn validate_all_indices_before_publishing_any_image() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let cache = tmp.path().join("aoc");
        let input = tmp.path().join("romfs");
        fs::create_dir(&input)?;
        let base = 0x2000;
        for bad in [0, base - 1, base, base + 1, base + 2001, u64::MAX] {
            let roots = vec![(base + 1, input.clone()), (bad, input.clone())];
            assert!(dlc(0x1001, None, &cache, roots).is_err());
            assert!(!cache.exists());
        }
        assert!(dlc(u64::MAX, None, &cache, vec![]).is_err());
        assert!(dlc(0, Some(0), tmp.path(), vec![]).is_err());
        for second in [7, 4096, u64::MAX] {
            let mut roots = vec![(7, input.clone()), (second, input.clone())];
            assert!(siblings(&mut roots).is_err());
        }
        for invalid in ["true", "null", "-1", "1.0", r#""9""#] {
            let json = format!(r#"{{"dlc":[1,null,"aoc",[[{invalid},"src"]]]}}"#);
            assert!(serde_json::from_str::<Request>(&json).is_err());
        }
        Ok(())
    }

    #[test]
    fn legacy_cleanup_requires_a_marked_owned_tree() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let out = tmp.path();
        let html = out.join("html");
        let page = html.join("html2/page");
        let key = out.join("html.key");
        let layered = out.join("romfs.layered");
        fs::create_dir_all(page.parent().unwrap())?;
        fs::write(&page, b"old")?;
        fs::create_dir(&layered)?;
        fs::write(layered.join("keep"), b"mine")?;
        assert!(clear_legacy(out).is_err());
        fs::create_dir(&key)?;
        assert!(clear_legacy(out).is_err());
        fs::remove_dir(&key)?;
        fs::write(&key, b"stamp")?;
        for name in ["html", "html1x", "notes"] {
            let foreign = html.join(name);
            fs::create_dir(&foreign)?;
            assert!(clear_legacy(out).is_err());
            fs::remove_dir(&foreign)?;
        }
        symlink(&layered, html.join("html3"))?;
        assert!(clear_legacy(out).is_err());
        fs::remove_file(html.join("html3"))?;
        let guard = lock(&dump::folder(out)?)?;
        assert!(clear_legacy(out).is_err());
        drop(guard);
        assert!(page.is_file() && key.is_file());
        clear_legacy(out)?;
        assert!(!html.exists() && !key.exists());
        assert_eq!(fs::read(layered.join("keep"))?, b"mine");
        let external = tempfile::tempdir()?;
        fs::write(external.path().join("item"), b"unchanged")?;
        fs::remove_file(layered.join("keep"))?;
        fs::remove_dir(&layered)?;
        for link in [&html, &key, &layered] {
            symlink(external.path(), link)?;
        }
        clear_legacy(out)?;
        assert!(out.read_dir()?.next().is_none());
        assert_eq!(fs::read(external.path().join("item"))?, b"unchanged");
        Ok(())
    }

    #[test]
    fn metadata_only_publication_does_not_retire_code_or_marker() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let src = tmp.path().join("version");
        let out = tmp.path().join("published");
        fs::create_dir_all(src.join("control"))?;
        fs::create_dir_all(out.join("ExeFS"))?;
        fs::write(out.join("ExeFS/main"), b"code")?;
        fs::write(out.join("extract.key"), b"keep")?;
        fs::write(out.join("icon.jpg"), b"old")?;
        fs::write(src.join("control/control.nacp"), b"updated")?;
        control(&src, &out)?;
        assert!(!out.join("icon.jpg").exists());
        assert_eq!(fs::read(out.join("control.nacp"))?, b"updated");
        assert_eq!(fs::read(out.join("ExeFS/main"))?, b"code");
        assert_eq!(fs::read(out.join("extract.key"))?, b"keep");
        Ok(())
    }
}
