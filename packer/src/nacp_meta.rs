//! Mac bundle metadata selection. Read just the version bytes for a version
//! query. A title query shares the packer's bounded NACP title decoder.
use crate::{
    dump, dump_files, dump_index,
    extraction::numeric_prefix,
    files,
    metadata::{control_titles, regular},
};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::LazyLock,
};

fn version_bytes(dir: &Path) -> Result<Vec<u8>> {
    let path = dir.join("control.nacp");
    let mut bytes = Vec::new();
    if path.is_file() {
        let mut file = regular(&path)?;
        file.seek(SeekFrom::Start(0x3060))?;
        file.take(16).read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

// A derived profile preserves printable build suffixes. A bundle instead
// takes a numeric prefix, including from a truncated control file.
pub(crate) fn raw_version(dir: &Path) -> Result<String> {
    let bytes = version_bytes(dir)?;
    if bytes.len() != 16 {
        return Ok(String::new());
    }
    let raw = bytes.split(|b| *b == 0).next().unwrap();
    if !raw.is_ascii() {
        return Ok(String::new());
    }
    let raw = std::str::from_utf8(raw)?.trim_matches(|c: char| {
        c.is_ascii_whitespace() || ('\x1c'..='\x1f').contains(&c) || c == '\x0b'
    });
    Ok(if raw.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        raw.to_owned()
    } else {
        String::new()
    })
}

pub(crate) fn registered_display<'a>(
    dir: &Path,
    rows: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<Option<&'a str>> {
    let main = dir.join("ExeFS/main");
    if !main.is_file() {
        return Ok(None);
    }
    let id = crate::derive::build_id(&main)?;
    if id.is_empty() {
        return Ok(None);
    }
    Ok(rows
        .into_iter()
        .find_map(|(bid, display)| (bid == id && !matches!(display, "" | "?")).then_some(display)))
}

fn path<'a>(v: &'a Value, key: &str) -> Result<&'a Path> {
    v[key]
        .as_str()
        .map(Path::new)
        .with_context(|| format!("Missing metadata path {key}"))
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn registered(req: &Value) -> Result<Option<&str>> {
    let rows = req["rows"].as_array().context("Missing profile rows")?;
    registered_display(
        path(req, "game")?,
        rows.iter().map(|row| {
            (
                row[0].as_str().unwrap_or_default(),
                row[1].as_str().unwrap_or_default(),
            )
        }),
    )
}

// A Mac update never uses the base game's version. The seed and ordinary
// builds deliberately use different fallback orders for profile metadata.
fn version(req: &Value) -> Result<String> {
    static DISPLAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\d+(\.\d+){0,2}\z").unwrap());
    let game = path(req, "game")?;
    let own = version_bytes(game)?;
    let own = numeric_prefix(&own);
    if !own.is_empty() {
        return Ok(own.to_owned());
    }
    let mode = text(req, "mode");
    let profile = numeric_prefix(text(req, "display").as_bytes());
    let label = text(req, "label");
    if mode != "package" {
        if let Some(display) = registered(req)?
            && DISPLAY.is_match(display)
        {
            return Ok(display.to_owned());
        }
        if mode == "update" {
            return Ok(if profile.is_empty() { label } else { profile }.to_owned());
        }
        ensure!(mode == "seed", "Invalid version mode");
    } else if !profile.is_empty() {
        return Ok(profile.to_owned());
    }

    if let Some(dir) = req["base"].as_str().map(Path::new).filter(|d| *d != game) {
        let data = version_bytes(dir)?;
        let base = numeric_prefix(&data);
        if !base.is_empty() {
            return Ok(base.to_owned());
        }
    }
    if mode == "seed" {
        let seed = text(req, "seed");
        return Ok(if seed.is_empty() { profile } else { seed }.to_owned());
    }
    Ok(label.to_owned())
}

fn title(req: &Value) -> Result<String> {
    for key in ["requested", "configured"] {
        if let Some(s) = req[key].as_str().filter(|s| !s.is_empty()) {
            return Ok(s.to_owned());
        }
    }
    for key in ["edition", "game", "base"] {
        let Some(dir) = req[key].as_str() else {
            continue;
        };
        if key == "base" && req["base"] == req["game"] {
            continue;
        }
        let control = Path::new(dir).join("control.nacp");
        if !control.is_file() {
            continue;
        }
        // An invalid first nonempty entry means this control file has no
        // usable default name, even if later languages are valid.
        if let Some(Some(name)) = control_titles(&control)?
            .into_iter()
            .find(|s| s.as_deref() != Some(""))
        {
            return Ok(name);
        }
    }
    Ok(text(req, "profile").to_owned())
}

fn stem(name: &str) -> String {
    static RESERVED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\s\x1c-\x1f]*[:/][\s\x1c-\x1f]*").unwrap());
    let replaced = RESERVED.replace_all(name, " - ");
    let result = replaced.trim_matches([' ', '.', '-']);
    if result.is_empty() {
        "nxnative".to_owned()
    } else {
        result.to_owned()
    }
}

// Only a single resource leaf named by this app's property list can be
// reused. Broken bundles are optional inputs and yield no fallback icon.
fn resource(app: &Path) -> Option<PathBuf> {
    let contents = app.join("Contents");
    let resources = contents.join("Resources");
    for dir in [app, contents.as_path(), resources.as_path()] {
        if !dir.symlink_metadata().ok()?.is_dir() {
            return None;
        }
    }
    let file = regular(&contents.join("Info.plist")).ok()?;
    if file.metadata().ok()?.len() > 16 << 20 {
        return None;
    }
    let plist = plist::Value::from_reader(file).ok()?;
    let name = plist
        .as_dictionary()?
        .get("CFBundleIconFile")?
        .as_string()?;
    if Path::new(name).file_name()? != name || name.contains('/') {
        return None;
    }
    let mut path = resources.join(name);
    if !path.is_file() && !name.ends_with(".icns") {
        path = resources.join(format!("{name}.icns"));
    }
    path.symlink_metadata().ok()?.is_file().then_some(path)
}

fn icon(req: &Value) -> Result<Value> {
    if let Some(given) = req["given"].as_str().filter(|s| !s.is_empty()) {
        return Ok(json!([given, false]));
    }
    let dirs = req["dirs"].as_array().context("Missing icon sources")?;
    for dir in dirs {
        let Some(dir) = dir.as_str() else {
            continue;
        };
        if let Some(path) = dump_files::file(Path::new(dir).join("icon.jpg"))? {
            return Ok(json!([path, false]));
        }
    }
    let spare = req["spare"].as_str().filter(|s| !s.is_empty());
    Ok(json!([spare, spare.is_some()]))
}

// The profile decides which linked Switch 2 program is the edition. Never
// let an unrelated sibling or detached package supply its name or icon.
fn edition(req: &Value) -> Result<Value> {
    let programs: Vec<u64> = serde_json::from_value(req["programs"].clone())?;
    let Some(target) = programs.iter().copied().filter(|id| id >> 56 == 4).min() else {
        return Ok(Value::Null);
    };
    if let Some(root) = req["dump"].as_str() {
        let root = dump::folder(Path::new(root))?;
        for (_, src, id) in dump_index::programs(&root)? {
            if id == target {
                // Stage both files together so a missing icon never leaves a
                // previous edition's image in the working folder. Only the
                // two known outputs may be retired during the exchange.
                let work = dump::folder(path(req, "work")?)?;
                let lock = std::fs::File::open(&work)?;
                lock.try_lock().context("Edition metadata is in use")?;
                let out = work.join("edition_control");
                let replace = dump_files::directory(&out)?;
                if replace {
                    for entry in out.read_dir()? {
                        let entry = entry?;
                        ensure!(
                            entry.file_type()?.is_file()
                                && matches!(
                                    entry.file_name().to_str(),
                                    Some("icon.jpg" | "control.nacp")
                                ),
                            "Unknown file in {}",
                            out.display()
                        );
                    }
                } else {
                    ensure!(!out.try_exists()?, "Invalid edition destination");
                }
                let tmp = tempfile::tempdir_in(&work)?;
                dump_files::stage_control(&src, tmp.path(), true)?;
                files::swap(tmp.path(), &out, replace)?;
                if !replace {
                    let _ = tmp.keep();
                }
                return Ok(json!(true));
            }
        }
        return Ok(Value::Null);
    }
    let siblings: Vec<(u64, u64)> = serde_json::from_value(req["siblings"].clone())?;
    Ok(json!(
        siblings
            .into_iter()
            .filter_map(|(index, id)| (id == target).then_some(index))
            .min()
    ))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [action] = args else {
        bail!("Expected a metadata operation")
    };
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take((4 << 20) + 1)
        .read_to_end(&mut input)?;
    ensure!(input.len() <= 4 << 20, "Oversized metadata request");
    let req: Value = serde_json::from_slice(&input)?;
    ensure!(req.is_object(), "Invalid metadata request");
    let result = match action.to_str().context("Invalid metadata operation")? {
        "registered" => json!(registered(&req)?),
        "title" => json!(title(&req)?),
        "stem" => json!(stem(text(&req, "name"))),
        "icon" => icon(&req)?,
        "resource" => json!(resource(path(&req, "app")?)),
        "version" => json!(version(&req)?),
        "app" => json!([version(&req)?, stem(text(&req, "name")), icon(&req)?]),
        "edition" => edition(&req)?,
        _ => bail!("Unknown metadata operation"),
    };
    println!("{result}");
    Ok(())
}
