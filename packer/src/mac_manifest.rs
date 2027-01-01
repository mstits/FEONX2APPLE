//! Build-time records shared with the runner and the Mac host. Keep fields
//! ordered in programs.tsv since the profile and run recipes are user-editable.
use crate::files::lines;
use crate::profile_writer::{TABLES, exists};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    fmt::Write as _,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const MANIFEST: &str = "pso_manifest.tsv";
const COMPRESSED: &str = "pso_manifest.tsv.gz";
pub(crate) const REQUEST_LIMIT: u64 = 32 << 20;

fn text(item: &Value) -> Result<&str> {
    item.as_str().context("Missing Mac manifest text")
}

fn items(item: &Value) -> Result<&[Value]> {
    item.as_array()
        .map(Vec::as_slice)
        .context("Missing Mac manifest rows")
}

fn field(item: &Value) -> Result<&str> {
    let value = text(item)?;
    ensure!(
        !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
        "Invalid TSV field"
    );
    Ok(value)
}

fn lock(dir: &Path) -> Result<File> {
    let lock = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)?;
    lock.try_lock()
        .context("Another Mac manifest writer is active")?;
    Ok(lock)
}

fn reader(path: &Path) -> Result<File> {
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        f.metadata()?.is_file(),
        "Not a regular file: {}",
        path.display()
    );
    Ok(f)
}

fn publish(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    ensure!(
        !exists(path)? || replace,
        "Unexpected existing file {}",
        path.display()
    );
    let mut new = NamedTempFile::new_in(path.parent().context("Missing manifest directory")?)?;
    new.write_all(bytes)?;
    if replace {
        new.persist(path)?;
    } else {
        new.persist_noclobber(path)?;
    }
    Ok(())
}

// Programs use the parent host and save location. Window and audio switches
// remain inherited from the run command. Preserve the original assignment
// order, including overridden keys and paths containing '='.
fn programs(input: &Value) -> Result<Value> {
    let rows = items(&input["rows"])?;
    ensure!((2..=16).contains(&rows.len()), "Expected up to 16 programs");
    let host = field(&input["host"])?;
    let save = items(&rows[0][3])?
        .iter()
        .find(|kv| kv[0] == "DM_SAVE")
        .context("Missing parent save directory")?;
    let save = field(&save[1])?;
    ensure!(
        !host.is_empty() && !save.is_empty(),
        "Empty host or save path"
    );
    let mut out = String::from(
        "# The programs of this multi-program application on the Mac (build_ipa_from_nsp.py): index, the host (exe), rewritten modules (arg), run folder (cwd) and environment; DM_PROGRAMS names this file (hle_oe.c)\n",
    );
    let mut seen = [false; 256];
    for (i, row) in rows.iter().enumerate() {
        let index = row[0].as_u64().context("Missing program index")? as usize;
        ensure!(
            index < seen.len() && !seen[index] && (index == 0) == (i == 0),
            "Invalid or repeated program index"
        );
        seen[index] = true;
        let arg = field(&row[1])?;
        let cwd = field(&row[2])?;
        ensure!(!arg.is_empty() && !cwd.is_empty(), "Missing program paths");
        write!(out, "{index}\texe={host}\targ={arg}\tcwd={cwd}")?;
        let mut has_save = false;
        let mut has_index = false;
        for pair in items(&row[3])? {
            match field(&pair[0])? {
                "DM_WINDOW" | "DM_AUDIO" => {}
                "DM_SAVE" => {
                    has_save = true;
                    write!(out, "\tDM_SAVE={save}")?;
                }
                "DM_PROGRAM" if index != 0 => {
                    has_index = true;
                    write!(out, "\tDM_PROGRAM={index}")?;
                }
                key => {
                    ensure!(
                        !key.contains('=') && !matches!(key, "exe" | "arg" | "cwd" | ""),
                        "Invalid environment key"
                    );
                    write!(out, "\t{key}={}", field(&pair[1])?)?;
                }
            }
        }
        if !has_save {
            write!(out, "\tDM_SAVE={save}")?;
        }
        if index != 0 && !has_index {
            write!(out, "\tDM_PROGRAM={index}")?;
        }
        out.push('\n');
    }
    let dir = Path::new(text(&rows[0][2])?)
        .parent()
        .context("Missing run folder parent")?;
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let _lock = lock(dir)?;
    let path = dir.join("programs.tsv");
    publish(&path, out.as_bytes(), true)?;
    Ok(json!(path))
}

fn child_index(v: &Value) -> Result<u8> {
    let n = match v.as_str() {
        Some(s) => s.parse::<u8>()?,
        None => u8::try_from(v.as_u64().context("Missing child program number")?)?,
    };
    ensure!(n != 0, "Program zero is the parent");
    Ok(n)
}

fn targets(input: &Value) -> Result<Value> {
    let declared = text(&input["declared"])?;
    let parent = input["base"].as_u64().context("Invalid parent title")?;
    let mut targets = Vec::new();
    if !declared.is_empty() {
        for word in declared.split_whitespace() {
            let (number, profile) = word.split_once('=').context("Malformed sibling profile")?;
            let index = child_index(&json!(number))?;
            let pid = u64::from_str_radix(profile, 16)
                .ok()
                .filter(|id| profile.len() == 16 && parent >> 56 == 1 && id >> 56 == 4);
            targets.push((index, pid, false));
        }
    } else {
        for row in items(&input["discovered"])? {
            targets.push((
                child_index(&row[0])?,
                None,
                row[1] == true && row[2] != true,
            ));
        }
        targets.sort_unstable_by_key(|t| t.0);
    }
    Ok(json!(targets))
}

fn program_value(input: &Value) -> Result<String> {
    let mut refs = BTreeMap::new();
    for entry in items(&input["entries"])? {
        let name = match entry[1].as_str() {
            Some(s) if !s.is_empty() => {
                ensure!(
                    !matches!(s, "." | "..")
                        && !s.contains(['=', '/', '\\'])
                        && !s.chars().any(|c| c.is_control() || c.is_whitespace()),
                    "Invalid sibling profile name"
                );
                s.to_owned()
            }
            _ => format!(
                "{:016X}",
                entry[2].as_u64().context("Missing sibling title")?
            ),
        };
        ensure!(
            refs.insert(child_index(&entry[0])?, name).is_none(),
            "Repeated sibling program"
        );
    }
    ensure!((1..=15).contains(&refs.len()), "Expected up to 15 siblings");
    Ok(refs
        .into_iter()
        .map(|(i, p)| format!("{i}={p}"))
        .collect::<Vec<_>>()
        .join(" "))
}

// The row callback runs in the driver, potentially surveying module files.
// Commit only if its input still agrees with the profile under the lock.
fn revise(input: &Value, siblings: bool) -> Result<Value> {
    let folder = Path::new(text(&input["folder"])?);
    let _lock = lock(folder)?;
    let path = folder.join("game.tsv");
    let mut src = String::new();
    reader(&path)?
        .take(REQUEST_LIMIT + 1)
        .read_to_string(&mut src)?;
    ensure!(src.len() as u64 <= REQUEST_LIMIT, "Profile too large");
    let old: Vec<_> = lines(&src).collect();
    let rows = if input["before"].is_null() {
        old.clone()
    } else {
        ensure!(
            items(&input["before"])?
                .iter()
                .map(Value::as_str)
                .eq(old.iter().copied().map(Some)),
            "Profile changed during module discovery"
        );
        items(&input["after"])?
            .iter()
            .map(text)
            .collect::<Result<Vec<_>>>()?
    };
    let changes;
    let (changes, section, reply) = if siblings {
        if rows.iter().any(|line| {
            line.split_once('\t')
                .is_some_and(|(k, v)| k.trim() == "programs" && !v.trim().is_empty())
        }) {
            return Ok(Value::Null);
        }
        let value = program_value(input)?;
        changes = json!([[
            "programs",
            [
                value,
                "discovered AArch64 programs of this multi-program application"
            ]
        ]]);
        (items(&changes)?, "Programs", Value::String(value))
    } else {
        (
            items(&input["changes"])?,
            field(&input["section"])?,
            Value::Null,
        )
    };
    let mut kept: Vec<&str> = Vec::with_capacity(rows.len());
    for line in rows {
        let name = line.split('\t').next().unwrap_or_default();
        if changes.iter().any(|change| change[0] == name) {
            if kept
                .last()
                .is_some_and(|prev| prev.starts_with("# ") && !prev.starts_with("# ----"))
            {
                kept.pop();
            }
        } else {
            kept.push(line);
        }
    }
    let mut body = String::new();
    for change in changes {
        if change[1][0].is_null() {
            continue;
        }
        if body.is_empty() {
            writeln!(body, "\n# ---- {section} ----")?;
        }
        let comment = field(&change[1][1])?;
        if !comment.is_empty() {
            writeln!(body, "# {comment}")?;
        }
        writeln!(body, "{}\t{}", field(&change[0])?, field(&change[1][0])?)?;
    }
    if !body.is_empty() || kept != old {
        let mut output = kept.join("\n");
        if !kept.is_empty() || body.is_empty() {
            output.push('\n');
        }
        output.push_str(&body);
        if old.iter().copied().ne(output.lines()) {
            publish(&path, output.as_bytes(), true)?;
        }
    }
    Ok(reply)
}

fn has_rows(path: &Path) -> Result<bool> {
    let mut source = BufReader::new(reader(path)?);
    let mut row = Vec::new();
    while source.read_until(b'\n', &mut row)? != 0 {
        let text = String::from_utf8_lossy(&row);
        if lines(&text)
            .map(str::trim_start)
            .any(|line| !line.is_empty() && !line.starts_with('#'))
        {
            return Ok(true);
        }
        row.clear();
    }
    Ok(false)
}

fn prepare(input: &Value) -> Result<()> {
    let folder = Path::new(text(&input["folder"])?);
    let _lock = lock(folder)?;
    let seed = Path::new(text(&input["seed"])?);
    let compressed = folder.join(COMPRESSED);
    let plain = folder.join(MANIFEST);
    let seeded = exists(&compressed)?;
    let plain_exists = exists(&plain)?;
    let copy_seed = !seeded && exists(seed)? && !(plain_exists && has_rows(&plain)?);
    let mut missing = Vec::with_capacity(TABLES.len());
    for name in TABLES {
        let path = folder.join(name);
        if (name != MANIFEST || !(seeded || copy_seed)) && !exists(&path)? {
            missing.push((path, text(&input["tables"][name])?));
        }
    }
    // Validate all destinations before replacing even a comment-only
    // manifest. A later table may be a symlink or an invalid directory.
    if copy_seed {
        let mut temp = NamedTempFile::new_in(folder)?;
        io::copy(&mut reader(seed)?, &mut temp)?;
        temp.persist_noclobber(&compressed)?;
        if plain_exists {
            fs::remove_file(&plain)?;
        }
    }
    for (path, contents) in missing {
        publish(&path, contents.as_bytes(), false)?;
    }
    Ok(())
}

fn last_path(input: &Value) -> Result<PathBuf> {
    let title = input["app"]
        .as_u64()
        .context("Invalid Mac application ID")?;
    let home = PathBuf::from(env::var_os("HOME").context("Missing HOME")?);
    ensure!(home.is_absolute(), "Invalid home directory");
    Ok(home
        .join("Library/Application Support/nxnative")
        .join(format!("{title:016X}"))
        .join("last_build.json"))
}

fn last_record(input: &Value) -> Result<Value> {
    let opts = &input["options"];
    let mut obj =
        json!({"inputPath": text(&input["source"])?, "platform":"mac-app", "outputPath":""});
    for (name, key) in [
        ("keysPath", "keys"),
        ("workDir", "work_dir_path"),
        ("buildRoot", "build_root_path"),
        ("aocDir", "aoc_dir"),
        ("iconPath", "icon_path"),
        ("fallbackIconPath", "fallback_icon_path"),
        ("appName", "app_name"),
        ("bundleID", "bundle_id"),
        ("packageVersion", "package_version"),
        ("titleID", "title_id"),
        ("language", "language"),
        ("exefsPatchesDir", "exefs_patches"),
        ("romfsOverlayDir", "romfs_overlay"),
    ] {
        let value = &opts[key];
        obj[name] = if value.is_null() || value == false || value == 0 {
            json!("")
        } else {
            value.clone()
        };
    }
    for (name, key, default) in [
        ("seenShadersOnly", "seen_shaders", false),
        ("prebakePipelines", "prebake", true),
        ("enableMotion", "motion", true),
        ("keepExtracted", "keep_extracted", false),
        ("allowDamaged", "allow_damaged", false),
        ("allowOtherMetal", "allow_other_metal", false),
        ("allowShaderRegressions", "allow_shader_regressions", false),
    ] {
        obj[name] = json!(opts.get(key).map_or(default, |v| {
            v.as_bool().unwrap_or(!v.is_null() && v != 0 && v != "")
        }));
    }
    if let Some(build) = opts["build_folder"].as_str().filter(|s| !s.is_empty()) {
        obj["buildFolder"] = json!(build);
    }
    let program = &opts["program"];
    if !program.is_null() && !program.is_boolean() {
        obj["program"] = json!(if let Some(s) = program.as_str() {
            s.parse::<i64>()?
        } else {
            program.as_i64().context("Invalid program number")?
        });
    }
    Ok(obj)
}

fn save(input: &Value) -> Result<()> {
    let path = last_path(input)?;
    let folder = path.parent().context("Invalid output directory")?;
    let mut dir = PathBuf::from(env::var_os("HOME").context("Missing HOME")?);
    for part in folder.strip_prefix(&dir)? {
        dir.push(part);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => ensure!(
                dir.symlink_metadata()?.is_dir(),
                "Invalid settings directory"
            ),
            Err(err) => return Err(err.into()),
        }
    }
    let mut data = serde_json::to_vec_pretty(&last_record(input)?)?;
    data.push(b'\n');
    publish(&path, &data, true)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [action] = args else {
        bail!("Expected Mac manifest action")
    };
    let mut buf = Vec::new();
    io::stdin()
        .lock()
        .take(REQUEST_LIMIT + 1)
        .read_to_end(&mut buf)?;
    ensure!(
        buf.len() as u64 <= REQUEST_LIMIT,
        "Oversized manifest request"
    );
    let input: Value = serde_json::from_slice(&buf)?;
    let output = evaluate(action.to_str(), &input)?;
    println!("{output}");
    Ok(())
}

// The CLI and the in-process driver publish the same manifests. The caller
// checks the request size before invoking any operation with side effects.
pub(crate) fn evaluate(action: Option<&str>, input: &Value) -> Result<Value> {
    Ok(match action {
        Some("targets") => targets(input)?,
        Some("programs") => programs(input)?,
        Some("profile") => revise(input, true)?,
        Some("keys") => revise(input, false)?,
        Some("prep") => {
            prepare(input)?;
            Value::Null
        }
        Some("path") => json!(last_path(input)?),
        Some("last") => {
            save(input)?;
            Value::Null
        }
        _ => bail!("Unknown Mac manifest action"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_mac_lines_preserve_plain_manifest_entries() -> Result<()> {
        assert_eq!(lines("a\rb\r").collect::<Vec<_>>(), ["a", "b"]);
        let temp = NamedTempFile::new()?;
        fs::write(temp.path(), b"# comment\ruser row\r")?;
        assert!(has_rows(temp.path())?);
        Ok(())
    }

    #[test]
    fn validate_missing_tables_before_replacing_a_manifest() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path();
        let seed = folder.join("seed.gz");
        fs::write(&seed, b"fixture")?;
        fs::write(folder.join(MANIFEST), b"# comment\n")?;
        let tables: BTreeMap<_, _> = TABLES.into_iter().map(|k| (k, "# empty\n")).collect();
        let request = json!({"folder": folder, "seed":seed,"tables": tables});
        fs::create_dir(folder.join("shader_pairs.tsv"))?;
        assert!(prepare(&request).is_err());
        assert!(!folder.join(COMPRESSED).exists());
        assert_eq!(fs::read(folder.join(MANIFEST))?, b"# comment\n");
        assert!(!folder.join("shader_map.tsv").exists());
        Ok(())
    }

    #[test]
    fn sibling_limits_follow_the_host_profile() -> Result<()> {
        let mut entries: Vec<_> = (1..=15).rev().map(|n| json!([n, "", n])).collect();
        let value = program_value(&json!({"entries": entries}))?;
        assert!(value.starts_with("1=0000000000000001 "));
        assert!(value.ends_with("15=000000000000000F"));
        entries.push(json!([16, "extra", 0]));
        assert!(program_value(&json!({"entries":entries})).is_err());
        for invalid in [
            json!([0, "parent"]),
            json!([1, ".."]),
            json!([1, "alias\tX"]),
            json!([256, "large"]),
        ] {
            assert!(program_value(&json!({"entries":[invalid]})).is_err());
        }
        Ok(())
    }

    #[test]
    fn last_record_keeps_defaults_and_explicit_zero() -> Result<()> {
        let record = last_record(&json!({"source":"input","options":{"program":0}}))?;
        assert_eq!(record["program"], 0);
        assert_eq!(record["prebakePipelines"], true);
        assert_eq!(record["enableMotion"], true);
        assert_eq!(record["allowDamaged"], false);
        assert!(record.get("buildFolder").is_none());
        Ok(())
    }
}
