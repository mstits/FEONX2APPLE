//! Check all tables from one shader split against the same profile snapshot.
//! The ordered byte comparison and the optional shader rules intentionally
//! differ. Only a proven addition or optional change can promote a profile.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    str,
    sync::LazyLock,
};

// bytes.splitlines() recognizes CR, LF and CRLF only. Empty rows matter,
// as do leading spaces before a '#'. Ignore a final line terminator.
fn rows(mut src: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        while !src.is_empty() {
            let n = src
                .iter()
                .position(|c| matches!(c, b'\n' | b'\r'))
                .unwrap_or(src.len());
            let (row, end) = src.split_at(n);
            src = if let Some(rest) = end.strip_prefix(b"\r\n") {
                rest
            } else {
                end.get(1..).unwrap_or_default()
            };
            if !row.starts_with(b"#") {
                return Some(row);
            }
        }
        None
    })
}

fn grouped(count: usize) -> String {
    let mut text = count.to_string();
    for i in (1..text.len()).rev().skip(2).step_by(3) {
        text.insert(i, ',');
    }
    text
}

fn difference(name: &str, old: &[u8], new: &[u8]) -> String {
    // Repeat counts are significant. Choose the first *distinct* differing
    // row in each input's insertion order, never HashMap iteration order.
    let mut counts = HashMap::new();
    for row in rows(old) {
        *counts.entry(row).or_insert(0isize) += 1;
    }
    for row in rows(new) {
        *counts.entry(row).or_default() -= 1;
    }
    let mut removed = 0;
    let mut added = 0;
    for &delta in counts.values() {
        if delta > 0 {
            removed += delta as usize;
        } else {
            added += delta.unsigned_abs();
        }
    }
    if removed == 0 && added == 0 {
        return format!("{name}: the same rows in another order");
    }
    let mut out = format!(
        "{name}: {} row(s) only in the profile, {} only in the split",
        grouped(removed),
        grouped(added)
    );
    if let Some(line) = rows(old).find(|r| counts[r] > 0) {
        out.push_str("\n  profile: ");
        out.push_str(&String::from_utf8_lossy(line));
    }
    if let Some(line) = rows(new).find(|r| counts[r] < 0) {
        out.push_str("\n  split:   ");
        out.push_str(&String::from_utf8_lossy(line));
    }
    out
}

fn read(path: &Path) -> Result<Vec<u8>> {
    let mut f = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    ensure!(meta.is_file(), "Expected a shader table");
    let mut data = Vec::with_capacity(meta.len().min(1 << 20) as usize);
    f.read_to_end(&mut data)?;
    Ok(data)
}

pub(crate) const TABLES: [&str; 5] = [
    "shader_map.tsv",
    "shader_facts.tsv",
    "shader_pairs.tsv",
    "pso_pairs.tsv",
    "geo_pairs.tsv",
];

type Pair = (Vec<u8>, Vec<u8>);
struct Table<'a> {
    profile: &'a Path,
    split: PathBuf,
    data: OnceCell<Result<Pair>>,
}

impl Table<'_> {
    fn pair(&self) -> Result<(&[u8], &[u8])> {
        self.data
            .get_or_init(|| {
                let load = |path: &Path| {
                    read(path).with_context(|| format!("Reading shader table {}", path.display()))
                };
                Ok((load(self.profile)?, load(&self.split)?))
            })
            .as_ref()
            .map(|(a, b)| (a.as_slice(), b.as_slice()))
            .map_err(|e| anyhow::anyhow!("{e:#}"))
    }
}

// The map, facts and log are UTF-8 text. Preserve the text reader's extra
// line boundaries independently of the byte-record rules used for pairs.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
    .filter(|line| {
        !line.starts_with('#')
            && !line
                .trim_matches(|c: char| c.is_whitespace() || c == '\x1f')
                .is_empty()
    })
}

// Python's isdigit accepts decimal digits and the Unicode Digit class
// (e.g. superscripts). Most indices don't require a Unicode lookup.
fn digits(field: &str) -> bool {
    if field.is_ascii() {
        return !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit());
    }
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^[\p{Nd}\x{b2}\x{b3}\x{b9}\x{1369}-\x{1371}\x{19da}",
            r"\x{2070}\x{2074}-\x{2079}\x{2080}-\x{2089}\x{2460}-\x{2468}",
            r"\x{2474}-\x{247c}\x{2488}-\x{2490}\x{24ea}\x{24f5}-\x{24fd}\x{24ff}",
            r"\x{2776}-\x{277e}\x{2780}-\x{2788}\x{278a}-\x{2792}",
            r"\x{10a40}-\x{10a43}\x{10e60}-\x{10e68}\x{11052}-\x{1105a}\x{1f100}-\x{1f10a}]+$"
        ))
        .unwrap()
    });
    DIGITS.is_match(field)
}

#[derive(Eq, PartialEq)]
struct Shader<'a> {
    package: &'a str,
    stage: &'a str,
    source: &'a str,
}
impl Shader<'_> {
    fn capture_or_mod(&self) -> bool {
        self.source.starts_with("/glslc_play/") || self.source.starts_with("/mods/")
    }
    fn optional(&self) -> bool {
        self.source.starts_with("/aoc/") || self.capture_or_mod()
    }
}

struct Map<'a> {
    shaders: HashMap<&'a str, Shader<'a>>,
    numeric: bool,
}

fn parse_map(data: &[u8]) -> Option<Map<'_>> {
    let mut shaders = HashMap::new();
    let mut numeric = true;
    for line in lines(str::from_utf8(data).ok()?) {
        if line.starts_with("package\t") {
            continue;
        }
        let mut parts = line.split('\t');
        let package = parts.next()?;
        numeric &= digits(parts.next()?);
        let stage = parts.next()?;
        let key = parts.next()?;
        let source = parts.next()?;
        let shader = Shader {
            package,
            stage,
            source,
        };
        if parts.next().is_some()
            || !package.ends_with(".bin")
            || shaders.insert(key, shader).is_some()
        {
            return None;
        }
    }
    Some(Map { shaders, numeric })
}

struct Facts<'a> {
    values: HashMap<&'a str, &'a str>,
    ordered: Vec<(&'a str, &'a str)>,
}
fn parse_facts(data: &[u8]) -> Option<Facts<'_>> {
    let mut values = HashMap::new();
    let mut ordered = Vec::new();
    for line in lines(str::from_utf8(data).ok()?) {
        let (key, value) = line.split_once('\t')?;
        if values.insert(key, value).is_some() {
            return None;
        }
        ordered.push((key, value));
    }
    Some(Facts { values, ordered })
}

struct Comparison<'a> {
    old: Map<'a>,
    new: Map<'a>,
    before: Facts<'a>,
    after: Facts<'a>,
}

type RowSet<'a> = HashSet<&'a [u8]>;
fn pairs<'a>(table: &'a Table<'_>) -> Option<(RowSet<'a>, RowSet<'a>)> {
    let (a, b) = table.pair().ok()?;
    Some((rows(a).collect(), rows(b).collect()))
}

impl<'a> Comparison<'a> {
    fn parse(tables: &'a [Table<'_>; 5]) -> Option<Self> {
        let (a, b) = tables[0].pair().ok()?;
        let old = parse_map(a)?;
        let new = parse_map(b)?;
        let (a, b) = tables[1].pair().ok()?;
        Some(Self {
            old,
            new,
            before: parse_facts(a)?,
            after: parse_facts(b)?,
        })
    }

    fn optional(&self, tables: &[Table<'_>; 5]) -> Option<bool> {
        let old = &self.old.shaders;
        let new = &self.new.shaders;
        for (a, b) in [(old, new), (new, old)] {
            if a.iter().any(|(k, v)| !v.optional() && b.get(k) != Some(v)) {
                return Some(false);
            }
        }
        let required = |(k, _): &&(&str, &str)| {
            !old.get(k).is_some_and(Shader::optional) && !new.get(k).is_some_and(Shader::optional)
        };
        let before = self.before.ordered.iter().filter(required);
        let after = self.after.ordered.iter().filter(required);
        if !before.eq(after) {
            return Some(false);
        }
        if old != new {
            return Some(true);
        }
        if !old.values().any(Shader::capture_or_mod) {
            return Some(false);
        }
        let allowed = |k: &[u8]| {
            str::from_utf8(k)
                .ok()
                .and_then(|key| old.get(key))
                .is_some_and(Shader::capture_or_mod)
        };
        let mut changed = false;
        let checks = if tables[3].profile.is_file() {
            &tables[2..4]
        } else {
            &tables[2..3]
        };
        for table in checks {
            let (a, b) = pairs(table)?;
            for line in a.symmetric_difference(&b) {
                let mut pair = line.split(|&v| v == b'\t');
                let (left, right) = (pair.next()?, pair.next()?);
                if !(allowed(left) || allowed(right)) || pair.next().is_some() {
                    return Some(false);
                }
                changed = true;
            }
        }
        Some(changed)
    }

    fn compute(&self, tables: &[Table<'_>; 5], log: &str) -> Option<bool> {
        let old = &self.old.shaders;
        let new = &self.new.shaders;
        if !self.old.numeric
            || !self.new.numeric
            || new.len() <= old.len()
            || old.iter().any(|(k, v)| new.get(k) != Some(v))
        {
            return Some(false);
        }
        let mut evidence = HashSet::new();
        for text in lines(log).filter_map(|l| l.strip_prefix("unity compute source: ")) {
            let [key, source]: [String; 2] = serde_json::from_str(text).ok()?;
            if new
                .get(key.as_str())
                .is_some_and(|shader| shader.source == source)
            {
                evidence.insert(key);
            }
        }
        let before = &self.before.values;
        let after = &self.after.values;
        if after.len() != before.len() + new.len() - old.len()
            || before.iter().any(|(k, v)| after.get(k) != Some(v))
        {
            return Some(false);
        }
        for (&key, shader) in new.iter().filter(|(k, _)| !old.contains_key(*k)) {
            if shader.stage != "compute"
                || !evidence.contains(key)
                || before.contains_key(key)
                || !after.contains_key(key)
            {
                return Some(false);
            }
        }
        let (a, b) = tables[2].pair().ok()?;
        if !rows(a).eq(rows(b)) {
            return Some(false);
        }
        if tables[3].profile.is_file() {
            let (a, b) = pairs(&tables[3])?;
            if !a.is_subset(&b) {
                return Some(false);
            }
            for line in b.difference(&a) {
                if line
                    .iter()
                    .all(|c| c.is_ascii_whitespace() || *c == b'\x0b')
                {
                    continue;
                }
                let (v, p) = str::from_utf8(line).ok()?.split_once('\t')?;
                if p.contains('\t') || old.get(v)?.stage != "vertex" || old.get(p)?.stage != "pixel"
                {
                    return Some(false);
                }
            }
        }
        if tables[4].profile.is_file() {
            let (a, b) = pairs(&tables[4])?;
            if !a.is_subset(&b) {
                return Some(false);
            }
        }
        Some(true)
    }
}

pub(crate) fn reconcile(args: &[PathBuf], log: &str) -> Result<(&'static str, String)> {
    let [dlc, compute, dir, rest @ ..] = args else {
        bail!("Expected shader promotion flags and tables")
    };
    ensure!(rest.len() >= TABLES.len(), "Missing shader table paths");
    let (paths, names) = rest.split_at(TABLES.len());
    let tables: [Table<'_>; 5] = std::array::from_fn(|i| Table {
        profile: &paths[i],
        split: dir.join(TABLES[i]),
        data: OnceCell::new(),
    });
    let flag = |p: &Path| match p.to_str() {
        Some("1") => Ok(true),
        Some("0") => Ok(false),
        _ => bail!("Invalid shader promotion flag"),
    };
    let (dlc, compute) = (flag(dlc)?, flag(compute)?);
    if (dlc || compute)
        && let Some(cmp) = Comparison::parse(&tables)
    {
        if dlc && cmp.optional(&tables) == Some(true) {
            return Ok(("dlc", String::new()));
        }
        if compute && cmp.compute(&tables, log) == Some(true) {
            return Ok(("compute", String::new()));
        }
    }
    let mut differences = Vec::new();
    for path in names {
        let name = path.to_str().context("Invalid shader table name")?;
        let i = TABLES
            .iter()
            .position(|&n| n == name)
            .context("Unknown shader table")?;
        let (a, b) = tables[i].pair()?;
        if a != b && !rows(a).eq(rows(b)) {
            differences.push(difference(name, a, b));
        }
    }
    Ok(("", differences.join("\n")))
}

/// Keep CLI input lazy so invalid arguments fail before any blocking read.
/// The in-process driver borrows the original bytes. Only a compute log
/// needs to be text, while diagnostics accept NUL and invalid UTF-8.
pub(crate) fn evaluate<'a>(
    args: &[PathBuf],
    input: impl FnOnce() -> Result<Cow<'a, [u8]>>,
) -> Result<(&'static str, String)> {
    match args {
        [mode, name, len] if mode == "difference" => {
            let name = name.to_str().context("Invalid table name")?;
            let offset = len.to_str().context("Missing profile size")?.parse()?;
            let bytes = input()?;
            let (a, b) = bytes
                .split_at_checked(offset)
                .context("Truncated profile")?;
            Ok(("", difference(name, a, b)))
        }
        [mode, rest @ ..] if mode == "check" => {
            let bytes = input()?;
            let text = str::from_utf8(&bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stream did not contain valid UTF-8",
                )
            })?;
            reconcile(rest, text)
        }
        _ => bail!("Expected shader-rows check or difference"),
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let result = evaluate(args, || {
        let mut bytes = Vec::new();
        io::stdin().read_to_end(&mut bytes)?;
        Ok(Cow::Owned(bytes))
    })?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_before_borrowing_the_table_buffer() {
        let args = ["difference", "test", "wrong"].map(PathBuf::from);
        assert!(evaluate(&args, || panic!("unexpected read")).is_err());
        let args = ["difference", "test", "3"].map(PathBuf::from);
        let err = evaluate(&args, || Ok(Cow::Borrowed(b"ab"))).unwrap_err();
        assert_eq!(err.to_string(), "Truncated profile");
    }

    #[test]
    fn raw_and_text_rows_have_different_line_boundaries() {
        let data = "# header\r\nfirst\r\n\nsecond\x0bthird\u{2028}fourth\rlast\r";
        assert_eq!(
            lines(data).collect::<Vec<_>>(),
            ["first", "second", "third", "fourth", "last"]
        );
        assert_eq!(
            rows(data.as_bytes()).collect::<Vec<_>>(),
            ["first", "", "second\x0bthird\u{2028}fourth", "last"].map(str::as_bytes)
        );
        assert!(digits("12²٢"));
        assert!(!digits(""));
        assert!(!digits("½"));
    }

    #[test]
    fn report_first_unmatched_row_by_original_order() {
        let profile = b"# header\rA\nB\nA\n";
        let split = b"A\n\xff\n";
        assert_eq!(
            difference("test", profile, split),
            "test: 2 row(s) only in the profile, 1 only in the split\n  profile: A\n  split:   �"
        );
        assert_eq!(
            difference("test", profile, b"A\nA\nB"),
            "test: the same rows in another order"
        );
        assert!(difference("test", &b"line\n".repeat(1200), b"").starts_with("test: 1,200 row(s)"));
    }

    #[test]
    fn promotion_requires_provenance_and_preserves_priority() -> Result<()> {
        let root = tempfile::tempdir()?;
        let new = root.path().join("new");
        std::fs::create_dir(&new)?;
        let mut args = vec!["1".into(), "1".into(), new.clone()];
        for name in TABLES {
            let old = root.path().join(name);
            std::fs::write(&old, b"")?;
            std::fs::write(new.join(name), b"")?;
            args.push(old);
        }
        args.extend(TABLES.map(PathBuf::from));
        let record = "main.bin\t4\tcompute\tk\t/mods/path\n";
        let log = "unity compute source: [\"k\", \"/mods/path\"]";
        std::fs::write(new.join(TABLES[0]), record)?;
        std::fs::write(new.join(TABLES[1]), "k\t{}\n")?;
        assert_eq!(reconcile(&args, log)?.0, "dlc");
        args[0] = "0".into();
        assert_eq!(reconcile(&args, log)?.0, "compute");
        let (promotion, diff) = reconcile(&args, "unity compute source: {}")?;
        assert!(promotion.is_empty());
        assert!(diff.starts_with("shader_map.tsv:"));
        assert!(diff.contains("\nshader_facts.tsv:"));
        std::fs::write(new.join(TABLES[1]), "k\t{}\nk\t{}\n")?;
        assert!(reconcile(&args, log)?.0.is_empty());
        Ok(())
    }
}
