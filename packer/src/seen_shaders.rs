//! Select a partial NVN library and compare successive Metal build reports.
//! Parse each shader map once, even when a key has multiple source rows.
use crate::shaders::Image;
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};
use tempfile::NamedTempFile;

fn open(path: &Path) -> Result<File> {
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("Opening {}", path.display()))?;
    ensure!(
        f.metadata()?.is_file(),
        "Expected file at {}",
        path.display()
    );
    Ok(f)
}

fn text(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    open(path)?.read_to_end(&mut bytes)?;
    let contents = String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
    Ok(if contents.contains('\r') {
        contents.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        contents
    })
}

fn map_text(path: &Path) -> Result<String> {
    if path.is_file() {
        text(path)
    } else {
        Ok(String::new())
    }
}

fn rows(map: &str) -> impl Iterator<Item = (&str, &str)> {
    map.split([
        '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
    .filter_map(|row| {
        let mut columns = row.split('\t');
        if !columns.next()?.ends_with(".bin") {
            return None;
        }
        Some((columns.nth(2)?, columns.next()?))
    })
}

fn hex_key(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn listed(input: &str) -> HashSet<&str> {
    input
        .lines()
        .filter_map(|line| {
            let (key, tail) = line.split_at_checked(16)?;
            let word = tail
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            (hex_key(key) && !word).then_some(key)
        })
        .collect()
}

fn publish(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Invalid output directory {}",
        dir.display()
    );
    let target = dir.join(name);
    if let Ok(meta) = target.symlink_metadata() {
        ensure!(meta.is_file(), "Invalid output {}", target.display());
    }
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.persist(target)?;
    Ok(())
}

fn locations(work: &Path, home: &Path, id: &str) -> Result<([PathBuf; 3], [PathBuf; 2])> {
    let id = u64::from_str_radix(id, 16)?;
    let logs = home.join("Library/Logs/nxnative");
    Ok((
        [
            work.join("run/host.log"),
            logs.join(format!("{id:016X}.log")),
            logs.join(format!("{id:016X}.prev.log")),
        ],
        [
            work.join("run/shader_missing.txt"),
            home.join(format!(
                "Library/Application Support/nxnative/{id:016X}/shader_missing.txt"
            )),
        ],
    ))
}

fn merge(
    map: &Path,
    seen: &Path,
    out: &Path,
    logs: &[PathBuf],
    lists: &[PathBuf],
) -> Result<Value> {
    const PLAY: u8 = 1;
    const MOD: u8 = 2;
    const PROFILE: u8 = 4;
    const EXTRA: u8 = 8;
    let profile = text(seen)?;
    let listed = listed(&profile);
    let map = map_text(map)?;
    let mut known = HashMap::new();
    for (key, source) in rows(&map) {
        *known.entry(key).or_insert(0u8) |= if source.starts_with("/glslc_play/") {
            PLAY
        } else if source.starts_with("/mods/") {
            MOD
        } else {
            0
        };
    }
    for &key in &listed {
        if let Some(flags) = known.get_mut(key) {
            *flags |= PROFILE;
        }
    }
    let mut mark = |key: &str| {
        if let Some(flags) = known.get_mut(key) {
            *flags |= EXTRA;
        }
    };
    if let Ok(prior) = text(&out.join("partial-keys.txt")) {
        for key in prior.split_whitespace() {
            mark(key);
        }
    }
    let missing = Regex::new(
        r"\[RED\] (?:shader ([0-9a-f]{16}) \([^)]*\) failed to load:|failed to load shader ([0-9a-f]{16})_b:)",
    )?;
    for log in logs {
        if let Ok(data) = text(log) {
            for groups in missing.captures_iter(&data) {
                if let Some(hit) = groups.get(1).or_else(|| groups.get(2)) {
                    mark(hit.as_str());
                }
            }
        }
    }
    for path in lists {
        if let Ok(data) = text(path) {
            for key in data.lines().filter(|key| hex_key(key)) {
                mark(key);
            }
        }
    }
    let mut keys = Vec::new();
    let (mut seen_count, mut played, mut mods, mut extra) = (0, 0, 0, 0);
    for (&key, &flags) in &known {
        if flags & PROFILE != 0 {
            seen_count += 1;
        } else if flags & PLAY != 0 {
            played += 1;
        } else if flags & MOD != 0 {
            mods += 1;
        } else if flags & EXTRA != 0 {
            extra += 1;
        } else {
            continue;
        }
        keys.push(key);
    }
    keys.sort_unstable();
    if !keys.is_empty() {
        fs::create_dir_all(out)?;
        let mut lines = String::new();
        for key in &keys {
            lines.push_str(key);
            lines.push('\n');
        }
        publish(out, "partial-keys.txt", lines.as_bytes())?;
    }
    Ok(json!([
        keys,
        known.len(),
        listed.len(),
        seen_count,
        extra,
        played,
        mods
    ]))
}

const REPORT: &str = "_b_build.json";
const STAMP: &str = "inputs.tsv";

struct Report {
    file: File,
    offset: u64,
    size: u64,
    modified: SystemTime,
}

fn read_range(file: &File, offset: u64, size: u64) -> Result<Vec<u8>> {
    let size = usize::try_from(size)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size)?;
    bytes.resize(size, 0);
    file.read_exact_at(&mut bytes, offset)?;
    Ok(bytes)
}

impl Report {
    fn rows(&self) -> Result<Vec<Value>> {
        let bytes = read_range(&self.file, self.offset, self.size)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

#[derive(Default)]
struct Library {
    base: bool,
    game: String,
    inputs: String,
    report: Option<Report>,
}

impl Library {
    fn stamp(&mut self, text: &str) {
        for (name, value) in text.lines().filter_map(|line| line.split_once('\t')) {
            match name {
                "game" => self.game = value.into(),
                "inputs" => self.inputs = value.into(),
                _ => {}
            }
        }
    }

    // A completed folder outranks its packed image. Without a stamp the
    // directory may contain an incomplete restart, so prefer the image.
    fn load(root: &Path, name: &str, compare: bool) -> Result<Self> {
        let folder = root.join(name);
        let packed = root.join(format!("{name}.img"));
        let mut lib = Self::default();
        if packed.is_file() && !folder.join(STAMP).is_file() {
            let image = Image::from_file(open(&packed)?, &packed, u64::MAX)?;
            let top = image.entry(0);
            for idx in top.start..top.start + top.size {
                let e = image.entry(idx as usize);
                if e.directory {
                    continue;
                }
                if e.name.ends_with(b"_b.metallib") {
                    lib.base = true;
                }
                if e.name == STAMP.as_bytes() {
                    ensure!(!e.damaged, "Invalid shader stamp");
                    lib.stamp(&String::from_utf8_lossy(&read_range(
                        &image.file,
                        e.start,
                        e.size,
                    )?));
                } else if compare && e.name == REPORT.as_bytes() {
                    ensure!(!e.damaged, "Invalid shader report");
                    lib.report = Some(Report {
                        file: image.file.try_clone()?,
                        offset: e.start,
                        size: e.size,
                        modified: image.file.metadata()?.modified()?,
                    });
                }
            }
        } else if folder.is_dir() {
            if let Ok(stamp) = text(&folder.join(STAMP)) {
                lib.stamp(&stamp);
            }
            if compare {
                let report = folder.join(REPORT);
                if report.is_file() {
                    let file = open(&report)?;
                    let meta = file.metadata()?;
                    lib.report = Some(Report {
                        file,
                        offset: 0,
                        size: meta.len(),
                        modified: meta.modified()?,
                    });
                }
            } else {
                for entry in folder.read_dir()? {
                    if entry?
                        .file_name()
                        .as_encoded_bytes()
                        .ends_with(b"_b.metallib")
                    {
                        lib.base = true;
                        break;
                    }
                }
            }
        }
        Ok(lib)
    }
}

fn folders(root: &Path, skip: &str, compare: bool) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    if root.is_dir() {
        for entry in root.read_dir()? {
            let Ok(name) = entry?.file_name().into_string() else {
                continue;
            };
            let name = name.strip_suffix(".img").unwrap_or(&name);
            if name.starts_with("b-") && name != skip && !(compare && name.ends_with(".part")) {
                names.insert(name.to_owned());
            }
        }
    }
    Ok(names)
}

fn stale(chain: &str, roots: &[PathBuf]) -> Result<Value> {
    let mut old = BTreeSet::new();
    let mut stamps = Vec::new();
    let current = format!("b-{chain}");
    for root in roots {
        let lib = Library::load(root, &current, false)?;
        if lib.base {
            let complete = !lib.inputs.is_empty();
            stamps.push(lib.inputs);
            if complete {
                continue;
            }
        }
        for name in folders(root, &current, false)? {
            if Library::load(root, &name, false)?.base {
                old.insert(name);
            }
        }
    }
    Ok(json!([old, stamps]))
}

fn required<'a>(row: &'a Value, name: &str) -> Result<&'a str> {
    row.get(name)
        .and_then(Value::as_str)
        .with_context(|| format!("Missing {name} in shader report"))
}

fn regressions(root: &Path, chain: &str, logs: &Path) -> Result<Value> {
    use std::fmt::Write as _;
    let current = format!("b-{chain}");
    let lib = Library::load(root, &current, true)?;
    let Some(report) = lib.report else {
        return Ok(Value::Null);
    };
    let mut prev: Option<(SystemTime, String, Report)> = None;
    for name in folders(root, &current, true)? {
        let other = Library::load(root, &name, true)?;
        if !other.game.is_empty() && !lib.game.is_empty() && other.game != lib.game {
            continue;
        }
        let Some(entry) = other.report else {
            continue;
        };
        if prev
            .as_ref()
            .is_none_or(|(time, old, _)| (entry.modified, &name) > (*time, old))
        {
            prev = Some((entry.modified, name, entry));
        }
    }
    let Some((_, name, old)) = prev else {
        let message = format!(
            "shader regressions: no earlier build in {} to compare {current} with\n",
            root.display()
        );
        publish(logs, "shader_regressions.log", message.as_bytes())?;
        return Ok(Value::Null);
    };
    let mut ok = HashSet::new();
    for row in old.rows()? {
        if required(&row, "st")? == "ok" {
            ok.insert(required(&row, "key")?.to_owned());
        }
    }
    let mut failures = String::new();
    let mut n = 0;
    for row in report.rows()? {
        let st = required(&row, "st")?;
        if st == "ok" {
            continue;
        }
        let key = required(&row, "key")?;
        if ok.contains(key) {
            let err = required(&row, "err")?;
            writeln!(
                &mut failures,
                "[RED] {key}: translated in {name}, {st} in {current}: {err}"
            )?;
            n += 1;
        }
    }
    let log = format!("shader regressions against {name}: {n}\n{failures}");
    publish(logs, "shader_regressions.log", log.as_bytes())?;
    if n == 0 {
        return Ok(Value::Null);
    }
    let preview = failures.lines().take(10).collect::<Vec<_>>().join("\n");
    Ok(json!([name, n, preview]))
}

fn string(path: &Path) -> Result<&str> {
    path.to_str().context("Expected a UTF-8 argument")
}

fn process(args: &[PathBuf]) -> Result<Value> {
    let (operation, args) = args.split_first().context("Missing shader operation")?;
    match (string(operation)?, args) {
        ("map", [map, prefix]) => {
            let data = map_text(map)?;
            let prefix = string(prefix)?;
            let keys: HashSet<_> = rows(&data)
                .filter_map(|(key, src)| src.starts_with(prefix).then_some(key))
                .collect();
            Ok(json!(keys))
        }
        ("listed", [seen]) => Ok(json!(listed(&text(seen)?))),
        ("sizes", [map, rest @ ..]) if rest.len() <= 1 => {
            let size = rows(&map_text(map)?)
                .map(|(key, _)| key)
                .collect::<HashSet<_>>()
                .len();
            match rest.first() {
                Some(seen) => Ok(json!([size, listed(&text(seen)?).len()])),
                None => Ok(json!(size)),
            }
        }
        ("paths", [work, home, id]) => Ok(json!(locations(work, home, string(id)?)?)),
        ("partial", [map, seen, out, work, home, id]) => {
            let (logs, lists) = locations(work, home, string(id)?)?;
            merge(map, seen, out, &logs, &lists)
        }
        ("merge", [map, seen, out, count, paths @ ..]) => {
            let (logs, lists) = paths
                .split_at_checked(string(count)?.parse()?)
                .context("Missing shader log path")?;
            merge(map, seen, out, logs, lists)
        }
        ("stale", [chain, roots @ ..]) => {
            let chain = string(chain)?;
            ensure!(!chain.contains('/'), "Invalid shader chain");
            stale(chain, roots)
        }
        ("regressions", [root, chain, logs]) => {
            let chain = string(chain)?;
            ensure!(!chain.contains('/'), "Invalid shader chain");
            regressions(root, chain, logs)
        }
        _ => bail!("Invalid shader operation"),
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    serde_json::to_writer(io::stdout().lock(), &process(args)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_combined_before_counting_and_publishing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let map = dir.join("map");
        let seen = dir.join("seen");
        let log = dir.join("log");
        let kept = dir.join("kept");
        fs::write(&map,b"1.bin\t0\t0\t1111111111111111\t/root\r\n2.bin\t0\t0\t2222222222222222\t/mods/m\n3.bin\t0\t0\t3333333333333333\t/mods/m\n4.bin\t0\t0\t4444444444444444\t/root\n5.bin\t0\t0\t5555555555555555\t/root\n6.bin\t0\t0\t2222222222222222\t/glslc_play/a\n")?;
        fs::write(
            &seen,
            "1111111111111111\tprofile\n4444444444444444é\n5555555555555555_suffix\n",
        )?;
        fs::write(&log,b"\xff[RED] shader 4444444444444444 (fragment) failed to load:\r[RED] failed to load shader 6666666666666666_b:")?;
        fs::write(&kept, "555555555555555\n5555555555555555\r\n")?;
        let result = merge(&map, &seen, dir, &[log], &[kept])?;
        assert_eq!(result[0].as_array().unwrap().len(), 5);
        assert_eq!(
            &result.as_array().unwrap()[1..],
            &[5, 1, 1, 2, 1, 1].map(Value::from)
        );
        assert_eq!(result, merge(&map, &seen, dir, &[], &[])?);
        let before = fs::read(dir.join("partial-keys.txt"))?;
        fs::write(&map, "")?;
        assert_eq!(merge(&map, &seen, dir, &[], &[])?[0], json!([]));
        assert_eq!(before, fs::read(dir.join("partial-keys.txt"))?);
        Ok(())
    }

    #[test]
    fn reject_redirected_outputs_and_nested_chain_names() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let file = root.join("original");
        fs::write(&file, b"preserve")?;
        std::os::unix::fs::symlink(&file, root.join("partial-keys.txt"))?;
        assert!(publish(root, "partial-keys.txt", b"replacement").is_err());
        assert_eq!(fs::read(file)?, b"preserve");
        assert!(process(&["stale".into(), "x/../b-next".into(), root.into()]).is_err());
        assert!(
            process(&[
                "regressions".into(),
                root.into(),
                "x/../b-next".into(),
                root.into()
            ])
            .is_err()
        );
        Ok(())
    }
}
