// SPDX-License-Identifier: MIT
//! Review upstream changes between two engine pins. Prefer local history,
//! falling back to a read-only GitHub compare for a shallow engine checkout.
use crate::{git, oid, pin, regular};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
    process::{Command, Stdio},
    sync::LazyLock,
};

const UPSTREAM: &str = "seedds/nxnative";
const SCRIPT: &str = "scripts/build_ipa_from_nsp.py";
const LAUNCHER: &str = "dm/launcher.json";
const SWITCHES: &str = "docs/env_switches.tsv";
const CHAIN: &str = "shader chain moves: every game built with the old chain is rebuilt (#449)";

macro_rules! re {
    ($s:literal) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($s).expect("constant regex"));
        &*PATTERN
    }};
}

#[derive(Debug)]
struct Change {
    file: String,
    patch: String,
}
#[derive(Debug)]
struct Commit {
    sha: String,
    message: String,
    files: Vec<Change>,
}

// Only pass hexadecimal revisions to git and gh. Abbreviations are useful
// when rerunning the comparison printed in a previous report.
fn revision(value: &str) -> bool {
    (7..=40).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn local(engine: &Path, old: &str, new: &str) -> Option<Vec<Commit>> {
    if !engine.join(".git").exists() {
        return None;
    }
    let read = |args: &[&str]| {
        let out = git(engine)
            .env("GIT_NO_LAZY_FETCH", "1")
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    read(&["merge-base", "--is-ancestor", old, new])?;
    let ids = read(&["rev-list", "--reverse", &format!("{old}..{new}")])?;
    let mut commits = Vec::new();
    for id in ids.split_ascii_whitespace() {
        if !oid(id) {
            return None;
        }
        let message = read(&["show", "-s", "--format=%B", id])?;
        let diff = read(&[
            "show",
            "--format=",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-U0",
            id,
        ])?;
        let mut files = Vec::new();
        for part in re!(r"(?m)^diff --git a/").split(&diff).skip(1) {
            let header = part.lines().next()?;
            let (_, path) = header.split_once(" b/")?;
            let patch = part.split_once("\n@@").map_or("", |(_, hunk)| hunk);
            files.push(Change {
                file: path.into(),
                patch: patch.into(),
            });
        }
        commits.push(Commit {
            sha: id.into(),
            message,
            files,
        });
    }
    Some(commits)
}

fn gh(endpoint: &str) -> Result<Value> {
    // Never echo gh diagnostics, authentication details or error responses.
    let out = Command::new("gh")
        .args(["api", endpoint])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_PAGER", "cat")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    ensure!(out.status.success(), "GitHub request failed");
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn remote(old: &str, new: &str, mut api: impl FnMut(&str) -> Result<Value>) -> Result<Vec<Commit>> {
    let mut request =
        |endpoint: &str| api(endpoint).map_err(|_| anyhow::anyhow!("GitHub request failed"));
    let compare = request(&format!(
        "repos/{UPSTREAM}/compare/{old}...{new}?per_page=100"
    ))?;
    let list = compare["commits"]
        .as_array()
        .context("Invalid GitHub comparison")?;
    if let Some(total) = compare["total_commits"].as_u64()
        && total > list.len() as u64
    {
        bail!(
            "the compare lists {} of {total} commits: split the range",
            list.len()
        );
    }
    let mut commits = Vec::with_capacity(list.len());
    for item in list {
        let sha = item["sha"]
            .as_str()
            .filter(|s| oid(s))
            .context("Invalid upstream commit ID")?;
        let message = item["commit"]["message"]
            .as_str()
            .context("Missing upstream commit message")?;
        let endpoint = format!("repos/{UPSTREAM}/commits/{sha}?per_page=100");
        let mut files = Vec::new();
        for page in 1..=30 {
            let full = if page == 1 {
                request(&endpoint)?
            } else {
                request(&format!("{endpoint}&page={page}"))?
            };
            let entries = full["files"]
                .as_array()
                .context("Missing upstream file list")?;
            for entry in entries {
                files.push(Change {
                    file: entry["filename"]
                        .as_str()
                        .context("Missing upstream filename")?
                        .into(),
                    patch: entry["patch"].as_str().unwrap_or_default().into(),
                });
            }
            if entries.len() < 100 {
                break;
            }
            ensure!(
                page < 30,
                "Upstream commit exceeds the supported file count"
            );
        }
        commits.push(Commit {
            sha: sha.into(),
            message: message.into(),
            files,
        });
    }
    Ok(commits)
}

#[derive(Default)]
struct Inputs {
    patches: BTreeMap<String, Vec<String>>,
    settings: BTreeSet<String>,
    failures: Vec<Regex>,
}

fn optional(path: &Path) -> Result<String> {
    if path.try_exists()? {
        regular(path)
    } else {
        Ok(String::new())
    }
}

impl Inputs {
    fn read(root: &Path) -> Result<Self> {
        let mut ctx = Self::default();
        let dir = root.join("patches");
        if dir.try_exists()? {
            let mut names = fs::read_dir(dir)?
                .map(|entry| entry.map(|v| v.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            names.sort();
            for path in names {
                if path.extension().is_none_or(|ext| ext != "patch") {
                    continue;
                }
                let number = path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .chars()
                    .take(4)
                    .collect::<String>();
                for caps in re!(r"(?m)^diff --git a/(\S+) b/(\S+)$").captures_iter(&regular(&path)?)
                {
                    for name in [&caps[1], &caps[2]] {
                        if name == "/dev/null" {
                            continue;
                        }
                        let list = ctx.patches.entry(name.to_owned()).or_default();
                        if !list.contains(&number) {
                            list.push(number.clone());
                        }
                    }
                }
            }
        }
        for path in [
            "frontend/l10n/en.json",
            "engine/dm/launcher.json",
            "src/jobs.rs",
        ] {
            let pattern = if path == "src/jobs.rs" {
                re!(r#""((?:DM|MTL)_[A-Z0-9_]+)="#)
            } else {
                re!(r"launch\.set\.([A-Z][A-Z0-9_]*)")
            };
            for caps in pattern.captures_iter(&optional(&root.join(path))?) {
                ctx.settings.insert(caps[1].to_owned());
            }
        }
        let failures = root.join("src/failures.txt");
        if failures.is_file() {
            for line in regular(&failures)?.lines().filter(|s| !s.is_empty()) {
                ctx.failures.push(Regex::new(&regex::escape(line))?);
            }
        } else {
            let text =
                optional(&root.join("frontend/Sources/NXCore/BuildFailureClassifier.swift"))?;
            for cap in re!(r#"\(\s*"[\w.]+"\s*,\s*\.\w+\s*,\s*"((?:[^"\\]|\\.)*)"\s*\)"#)
                .captures_iter(&text)
            {
                let pattern = cap[1].replace(r"\\", r"\");
                ctx.failures
                    .push(Regex::new(&pattern).or_else(|_| Regex::new(&regex::escape(&pattern)))?);
            }
        }
        Ok(ctx)
    }

    fn environment(&self, patch: &str) -> Vec<String> {
        if patch.is_empty() {
            return vec!["env_switches.tsv changed (no diff to read)".into()];
        }
        let rows = |sign| {
            patch
                .lines()
                .filter_map(|line| line.strip_prefix(sign))
                .filter_map(|row| {
                    let name = row.split('\t').next()?.trim();
                    re!(r"^[A-Z][A-Z0-9_]*$")
                        .is_match(name)
                        .then_some((name, row))
                })
                .collect::<BTreeMap<_, _>>()
        };
        let old = rows('-');
        let new = rows('+');
        let mut removed = Vec::new();
        let mut rewritten = Vec::new();
        for (key, line) in old {
            let names = match new.get(key) {
                Some(now) if *now == line => continue,
                Some(_) => &mut rewritten,
                None => &mut removed,
            };
            names.push(if self.settings.contains(key) {
                format!("{key} (launcher shows it)")
            } else {
                key.to_owned()
            });
        }
        [("removed", removed), ("rewritten", rewritten)]
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(kind, names)| format!("env row {kind}: {}", names.join(", ")))
            .collect()
    }
}

fn changed_lines(diff: &str) -> impl Iterator<Item = &str> {
    diff.lines()
        .filter(|l| !l.starts_with("+++") && !l.starts_with("---"))
        .filter_map(|l| l.strip_prefix(['+', '-']))
}

#[derive(Clone, Debug, Default)]
struct Row {
    shas: Vec<String>,
    title: String,
    files: Vec<String>,
    why: Vec<String>,
    patched: Vec<String>,
    breaking: bool,
    chain: Option<(String, String)>,
}

impl Row {
    fn moves(&self) -> bool {
        !self.breaking && self.why.iter().any(|w| w == CHAIN)
    }
    fn likely(&self) -> bool {
        !self.why.is_empty()
    }
    fn reasons(&mut self, why: Vec<String>) {
        for reason in why {
            if !self.why.contains(&reason) {
                self.why.push(reason);
            }
        }
    }
    fn inspect(&mut self, change: &Change, ctx: &Inputs) {
        let name = change.file.as_str();
        let base = name.rsplit('/').next().unwrap_or(name);
        let patch = &change.patch;
        let lines = changed_lines(patch).collect::<Vec<_>>();
        let matches = |re: &Regex| lines.iter().any(|line| re.is_match(line));
        let contains = |needle: &str| lines.iter().any(|line| line.contains(needle));
        let mut why = Vec::new();
        match base {
            "dmsh_chain.h" | "dmsh_chain.lock" => {
                why.push(CHAIN.into());
                if base == "dmsh_chain.h" && self.chain.is_none() {
                    let old = re!(r#"(?m)^-#define DMSH_CHAIN "([0-9a-f]+)""#).captures(patch);
                    let new = re!(r#"(?m)^\+#define DMSH_CHAIN "([0-9a-f]+)""#).captures(patch);
                    if let Some((a, b)) = old.zip(new) {
                        self.chain = Some((a[1].into(), b[1].into()));
                    }
                }
            }
            "own_compilers.py" => why.push(
                "tool requirement or chain input (own_compilers.py): a new minimum, or a rebuild"
                    .into(),
            ),
            "romfs_image.h" | "romfs_image.py" | "romfs.py" => {
                why.push(format!("{base}: a binary layout without a version"))
            }
            _ => {}
        }
        match name {
            SWITCHES => why.extend(ctx.environment(patch)),
            SCRIPT => {
                if patch.is_empty() {
                    why.push("NSP script changed (no diff to read)".into());
                }
                for (label, pattern) in [
                    ("an argument", re!(r"add_argument\(")),
                    ("the setting block", re!(r"^[A-Z][A-Z0-9_]* = ")),
                    (
                        "an exit or an error text",
                        re!(r"sys\.exit|SystemExit|BuildError|\bdie\("),
                    ),
                ] {
                    if matches(pattern) {
                        why.push(format!("NSP script: {label}"));
                    }
                }
            }
            "docs/frontends.md" | LAUNCHER => {
                why.push(format!("{name} changed: the interface the launchers read"))
            }
            _ => {}
        }
        let source = !name.contains("/tests/")
            && !name.starts_with("tests/")
            && !name.ends_with(".md")
            && !name.ends_with(".tsv");
        if source
            && !name.ends_with("Makefile")
            && let Some(patches) = ctx.patches.get(name)
        {
            self.patched.push(format!(
                "{base} ({})",
                patches[..patches.len().min(3)].join(", ")
            ));
        }
        if source && !lines.is_empty() {
            if name != SCRIPT
                && name.ends_with(".py")
                && matches(re!(r#"['"]ev['"]\s*:|\.event\(|\b_json\("#))
            {
                why.push("a JSON event is written or changed".into());
            }
            if contains("game.manifest.json") {
                why.push("game.manifest.json is written or read here".into());
            }
            if name != SCRIPT
                && ["scripts/", "dm/tools/", "dm/gfx/tools/", "dm/ios/tools/"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                && contains("[RED]")
            {
                why.push("a [RED] message changed: a failure row may not match it".into());
            }
            let hits = ctx
                .failures
                .iter()
                .filter(|re| matches(re))
                .take(2)
                .map(Regex::as_str)
                .collect::<Vec<_>>();
            if !hits.is_empty() {
                why.push(format!(
                    "text a failure row matches changed: {}",
                    hits.join("; ")
                ));
            }
        }
        if !why.is_empty() {
            self.files.push(change.file.clone());
            self.reasons(why);
        }
    }
}

fn candidates(commits: &[Commit], ctx: &Inputs) -> Vec<Row> {
    let mut rows = Vec::new();
    for commit in commits {
        let breaking =
            re!(r"(?mi)^\s*Breaking:|^\s*#*\s*For front ends\b").is_match(&commit.message);
        let mut row = Row {
            shas: vec![commit.sha.clone()],
            title: commit.message.lines().next().unwrap_or_default().into(),
            breaking,
            ..Default::default()
        };
        if breaking {
            row.why
                .push(r#"the message says Breaking: or has a "For front ends" section"#.into());
        }
        for change in &commit.files {
            row.inspect(change, ctx);
        }
        if row.likely() || !row.patched.is_empty() {
            rows.push(row);
        }
    }
    rows.sort_by_key(|r| !r.breaking);
    rows
}

fn group(rows: &[Row]) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    for row in rows.iter().filter(|r| r.likely()) {
        if row.moves()
            && let Some(prev) = out.last_mut().filter(|r| r.moves())
        {
            prev.shas.extend(row.shas.iter().cloned());
            prev.files.extend(row.files.iter().cloned());
            prev.files.sort();
            prev.files.dedup();
            prev.reasons(row.why.clone());
            prev.chain = prev
                .chain
                .take()
                .zip(row.chain.as_ref())
                .map(|((before, _), (_, after))| (before, after.clone()));
        } else {
            out.push(row.clone());
        }
    }
    for row in out.iter_mut().filter(|r| r.moves()) {
        if row.shas.len() > 1 {
            row.title = format!("Shader chain moves {} times", row.shas.len());
        }
        let change = row.chain.as_ref().map_or_else(String::new, |(old, new)| {
            format!(" from `{old}` to `{new}`")
        });
        row.why.retain(|w| w != CHAIN);
        row.why.insert(
            0,
            format!("DMSH_CHAIN{change}: every game built with the old chain is rebuilt (#449)"),
        );
    }
    out
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|")
        .replace(['\n', '\r'], " ")
        .replace(['\u{1b}', '\0'], "")
}
fn short(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
fn limited(values: &[String], max: usize, code: bool) -> String {
    let mut text = values
        .iter()
        .take(max)
        .map(|s| if code { format!("`{s}`") } else { s.clone() })
        .collect::<Vec<_>>()
        .join(", ");
    if values.len() > max {
        text.push_str(&format!(" (+{} more)", values.len() - max));
    }
    cell(&text)
}
fn tables(rows: &[Row], old: &str, new: &str, total: usize) -> String {
    let first = group(rows);
    let second = rows.iter().filter(|r| !r.likely()).collect::<Vec<_>>();
    let count = first.iter().map(|r| r.shas.len()).sum::<usize>();
    let range = format!("{}...{}", short(old, 12), short(new, 12));
    let mut out = vec![
        format!("## Candidate commits, `{range}`"),
        String::new(),
        format!(
            "This is a list of candidates, not a verdict. {} of the {total} commits touch something the front ends or the players depend on. A commit that is in neither table can still matter: read the compare when in doubt. Write \"handled\" or an issue number in the last column of the first table.",
            count + second.len()
        ),
        String::new(),
        format!("Upstream: https://github.com/{UPSTREAM}/compare/{range}"),
        String::new(),
        format!(
            "### Likely matters to the front ends ({} rows, {count} commits)",
            first.len()
        ),
        String::new(),
    ];
    if first.is_empty() {
        out.push("No commit of the range matches.".into());
    } else {
        out.extend([
            "| Commit | Title | Files | Why | Handled |".into(),
            "|---|---|---|---|---|".into(),
        ]);
        for r in first {
            let ids = r
                .shas
                .iter()
                .map(|sha| format!("`{}`", short(sha, 8)))
                .collect::<Vec<_>>()
                .join(", ");
            let why = cell(&r.why[..4.min(r.why.len())].join("; "));
            out.push(format!(
                "| {ids} | {} | {} | {why} | |",
                cell(&short(&r.title, 90)),
                limited(&r.files, 4, true)
            ));
        }
    }
    out.extend([String::new(),"<details>".into(),format!("<summary>Touches files our patches change ({} commits)</summary>",second.len()),String::new(),
        "`feo-tools bump` and `sync` already apply the patches and fail on a conflict, so these need no reading, unless a patch did not conflict but its behavior might have shifted.".into(),String::new()]);
    if second.is_empty() {
        out.push("None.".into());
    } else {
        out.extend([
            "| Commit | Title | Patched file (patches) |".into(),
            "|---|---|---|".into(),
        ]);
        for r in second {
            out.push(format!(
                "| `{}` | {} | {} |",
                short(&r.shas[0], 8),
                cell(&short(&r.title, 90)),
                limited(&r.patched, 3, false)
            ));
        }
    }
    out.extend([String::new(), "</details>".into(), String::new()]);
    out.join("\n")
}

fn collect(
    root: &Path,
    old: &str,
    new: &str,
    skip: bool,
    api: impl FnMut(&str) -> Result<Value>,
) -> Result<String> {
    ensure!(!skip, "NX2APPLE_NO_CANDIDATES is set");
    ensure!(revision(old) && revision(new), "Expected two commit IDs");
    let commits = match local(&root.join("engine"), old, new) {
        Some(v) => v,
        None => remote(old, new, api)?,
    };
    let inputs =
        Inputs::read(root).map_err(|_| anyhow::anyhow!("Could not read project dependencies"))?;
    Ok(tables(
        &candidates(&commits, &inputs),
        old,
        new,
        commits.len(),
    ))
}

/// A failed lookup cannot block an otherwise successful engine update.
pub fn report(root: &Path, old: &str, new: &str) -> String {
    let skip = env::var_os("NX2APPLE_NO_CANDIDATES").is_some_and(|s| !s.is_empty());
    collect(root, old, new, skip, gh).unwrap_or_else(|reason| {
        let retry = if revision(old) && revision(new) {
            format!(
                "\nRun `feo-tools candidates --from {} --to {}` when `gh` can reach GitHub.\n",
                short(old, 12),
                short(new, 12)
            )
        } else {
            String::new()
        };
        format!("## Candidate commits\n\nNot made: {reason}\n{retry}")
    })
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    let mut path = root.to_path_buf();
    let mut old = None;
    let mut new = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if matches!(arg.as_str(), "-h" | "--help") {
            println!("feo-tools candidates [--from OLD] --to NEW [--repo PATH]");
            return Ok(());
        }
        let (name, value) = if let Some(pair) = arg.split_once('=') {
            pair
        } else {
            (
                arg.as_str(),
                args.next().context("Expected a value")?.as_str(),
            )
        };
        match name {
            "--from" => old = Some(value.to_owned()),
            "--to" => new = Some(value),
            "--repo" => path = root.join(value),
            _ => bail!("Expected --from OLD, --to NEW or --repo PATH"),
        }
    }
    let new = new.context("Expected --to NEW")?;
    let old = match old {
        Some(s) => s,
        None => pin(&path)?,
    };
    ensure!(
        revision(&old) && revision(new),
        "Expected hexadecimal commit IDs"
    );
    println!("{}", report(&path, &old, new));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Result<(Value, Inputs, Vec<Commit>)> {
        let data: Value =
            serde_json::from_str(include_str!("../tests/fixtures/bump_range_v1_0_1.json"))?;
        let ctx = Inputs {
            patches: serde_json::from_value(data["ctx"]["patch_paths"].clone())?,
            settings: serde_json::from_value(data["ctx"]["launch_vars"].clone())?,
            failures: data["ctx"]["fragments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| Regex::new(s.as_str().unwrap()))
                .collect::<Result<_, _>>()?,
        };
        let commits = data["commits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| Commit {
                sha: c["sha"].as_str().unwrap().into(),
                message: c["message"].as_str().unwrap().into(),
                files: c["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| Change {
                        file: f["filename"].as_str().unwrap().into(),
                        patch: f["patch"].as_str().unwrap_or_default().into(),
                    })
                    .collect(),
            })
            .collect();
        Ok((data, ctx, commits))
    }

    #[test]
    fn previous_release_review() -> Result<()> {
        let (data, ctx, commits) = fixture()?;
        let rows = candidates(&commits, &ctx);
        let grouped = group(&rows);
        let primary: Vec<Vec<_>> = grouped
            .iter()
            .map(|g| g.shas.iter().map(|s| &s[..8]).collect())
            .collect();
        let secondary: Vec<_> = rows
            .iter()
            .filter(|r| !r.likely())
            .map(|r| &r.shas[0][..8])
            .collect();
        let skipped: BTreeSet<_> = commits
            .iter()
            .filter(|c| !rows.iter().any(|r| r.shas[0] == c.sha))
            .map(|c| &c.sha[..8])
            .collect();
        assert_eq!(commits.len(), 53);
        assert_eq!(
            (
                primary.len(),
                primary.iter().flatten().count(),
                secondary.len()
            ),
            (11, 17, 21)
        );
        assert_eq!(json!(primary), data["table1"]);
        assert_eq!(json!(secondary), data["table2"]);
        assert_eq!(
            skipped,
            serde_json::from_value::<BTreeSet<String>>(data["not_listed"].clone())?
                .iter()
                .map(String::as_str)
                .collect()
        );
        let chain = grouped.iter().find(|r| r.shas.len() == 7).unwrap();
        assert_eq!(
            chain.chain,
            Some(("a7dbbce711c3".into(), "b7cd656abd7c".into()))
        );
        assert_eq!(chain.title, "Shader chain moves 7 times");
        let first = grouped
            .iter()
            .find(|r| r.shas[0].starts_with("d76c45f7"))
            .unwrap();
        assert_eq!(
            first.chain,
            Some(("e65a4ebd3322".into(), "a7dbbce711c3".into()))
        );
        assert!(first.why.join(" ").contains("own_compilers.py"));
        let text = tables(
            &rows,
            data["old"].as_str().unwrap(),
            data["new"].as_str().unwrap(),
            53,
        );
        assert!(text.contains("11 rows, 17 commits"));
        assert!(text.contains("| `c87bb116` | Drain GPU completion temporaries on guest waiters (#818) | nvn_mtl.m (0008, 0053) |"));
        let (a, b) = text.split_once("<details>").unwrap();
        assert!(
            a.lines()
                .filter(|s| s.starts_with("| `"))
                .all(|s| s.ends_with("| |"))
        );
        for id in primary.iter().flatten() {
            assert!(!b.contains(id));
        }
        // Exact Markdown digest from the previous implementation with the
        // command name updated to the Rust CLI. Includes ordering and escaping.
        assert_eq!(
            crate::hash(text.as_bytes()),
            "e77f70dd747e1885ed5b7498a5678a4944a34bf04193085b53c814127c60d421"
        );
        Ok(())
    }

    fn item(n: usize, file: &str, patch: &str, message: &str) -> Commit {
        Commit {
            sha: format!("{n:040x}"),
            message: message.into(),
            files: vec![Change {
                file: file.into(),
                patch: patch.into(),
            }],
        }
    }

    #[test]
    fn two_hundred_ranges() {
        let mut ctx = Inputs::default();
        ctx.patches
            .insert("dm/host/ui.m".into(), vec!["0001".into(), "0003".into()]);
        for i in 0..200 {
            let var = format!("DM_TEST_{i}");
            if i % 2 == 0 {
                ctx.settings.insert(var.clone());
            }
            let chain = |start| {
                item(
                    start,
                    "dm/gfx/nvn/dmsh_chain.h",
                    &format!(
                        "-#define DMSH_CHAIN \"{start:x}\"\n+#define DMSH_CHAIN \"{:x}\"",
                        start + 1
                    ),
                    "chain",
                )
            };
            let commits = [
                chain(i),
                item(i + 1, "dm/host/ui.m", "", "patch only"),
                chain(i + 2),
                item(
                    i + 3,
                    SWITCHES,
                    &format!("-{var}\tx\told\n+{var}\tx\tnew\n-DM_GONE\tgone\n+DM_NEW\tadded"),
                    "settings | changed",
                ),
                item(i + 4, "README.md", "", "Attention\n\nBreaking: change"),
                item(i + 5, "README.md", "", "New interface\n\n## For front ends"),
                item(i + 6, "README.md", "", "a breaking change of the lint"),
                chain(i + 7),
                item(i + 8, "dm/gfx/tools/dmsh_chain.lock", "", "lock only"),
            ];
            let rows = candidates(&commits, &ctx);
            assert_eq!(rows.len(), 8);
            assert_eq!(rows[0].shas[0], commits[4].sha);
            assert_eq!(rows[1].shas[0], commits[5].sha);
            assert!(rows[0].breaking && rows[1].breaking && !rows[2].breaking);
            assert_eq!(rows[3].patched, ["ui.m (0001, 0003)"]);
            assert!(!rows[3].likely());
            let groups = group(&rows);
            assert_eq!(groups.len(), 5);
            assert_eq!(groups[2].shas.len(), 2);
            assert_eq!(
                groups[2].chain,
                Some((format!("{i:x}"), format!("{:x}", i + 3)))
            );
            assert_eq!(groups[4].chain, None);
            assert_eq!(groups[3].why[0], "env row removed: DM_GONE");
            assert!(groups[3].why[1].starts_with(&format!("env row rewritten: {var}")));
            assert_eq!(groups[3].why[1].contains("(launcher shows it)"), i % 2 == 0);
            let rendered = tables(&rows, &commits[0].sha, &commits[8].sha, commits.len());
            assert!(rendered.contains(r"settings \| changed"));
            assert!(rendered.contains("8 of the 9 commits"));
        }
    }

    #[test]
    fn changed_lines_and_rule_boundaries() {
        let mut ctx = Inputs::default();
        ctx.failures
            .push(Regex::new("need the zbic package").unwrap());
        for (file, patch, expected) in [
            (SWITCHES, "+DM_NEW\tnew", ""),
            (SWITCHES, "-DM_X\tone\n+DM_X\tone", ""),
            (SWITCHES, "", "no diff"),
            (SCRIPT, "+    arg.add_argument('--id')", "an argument"),
            (SCRIPT, "+TITLE_ID = None", "setting block"),
            (SCRIPT, "+    sys.exit(3)", "exit or an error"),
            (SCRIPT, "-    die('missing')", "exit or an error"),
            (SCRIPT, "+    x = compute()", ""),
            (SCRIPT, "", "no diff"),
            ("dm/host/tests/test.c", "+need the zbic package", ""),
            (
                "dm/tools/nso.py",
                "-need the zbic package",
                "failure row matches",
            ),
            ("dm/gfx/tools/pso_offline.py", "+[RED]", "[RED]"),
            ("dm/host/game.c", "+[RED]", ""),
            ("scripts/pack.py", "+P.event('step')", "JSON event"),
            ("dm/tools/x.py", r#"+{"ev": "done"}"#, "JSON event"),
            ("dm/tools/x.py", "+ _json('step')", "JSON event"),
            ("dm/host/x.c", "+P.event('stage')", ""),
            (
                "dm/host/x.c",
                "--- game.manifest.json\n+++ game.manifest.json",
                "",
            ),
            (
                "dm/tools/pack.py",
                "-game.manifest.json",
                "game.manifest.json",
            ),
            ("dm/host/romfs_image.h", "", "without a version"),
            ("dm/tools/romfs_image.py", "", "without a version"),
            ("dm/tools/romfs.py", "", "without a version"),
            ("dm/gfx/tools/own_compilers.py", "", "tool requirement"),
            ("dm/gfx/nvn/dmsh_chain.lock", "", "shader chain"),
            ("docs/frontends.md", "", "interface"),
            (LAUNCHER, "", "interface"),
        ] {
            let hits = candidates(&[item(0, file, patch, "sample")], &ctx);
            if expected.is_empty() {
                assert!(hits.is_empty(), "{file} {patch}");
            } else {
                assert!(hits[0].why.join(" ").contains(expected), "{file} {patch}");
            }
        }
        for ignored in [
            "docs/development.md",
            "docs/switches.tsv",
            "dm/host/tests/t.c",
            "dm/host/Makefile",
        ] {
            ctx.patches.insert(ignored.into(), vec!["0001".into()]);
            assert!(candidates(&[item(0, ignored, "", "")], &ctx).is_empty());
        }
        ctx.patches
            .insert("dm/host/x.c".into(), vec!["0001".into()]);
        let mut mixed = item(1, "dm/host/x.c", "", "mixed");
        mixed.files.push(Change {
            file: LAUNCHER.into(),
            patch: String::new(),
        });
        let rows = candidates(&[mixed], &ctx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].files, [LAUNCHER]);
        assert!(rows[0].likely());
    }

    #[test]
    fn project_inputs() -> Result<()> {
        let checkout = Path::new(file!());
        let checkout = if checkout.is_absolute() {
            checkout.ancestors().nth(3).unwrap()
        } else {
            Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
        };
        let current = Inputs::read(checkout)?;
        assert!(!current.patches.is_empty());
        assert!(
            current.settings.contains("DM_AUDIO_MUTE")
                && current.settings.contains("MTL_HUD_ENABLED")
        );
        assert!(
            current
                .failures
                .iter()
                .any(|re| re.is_match("the Metal compiler does not run"))
        );
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        for dir in ["patches", "frontend/l10n", "frontend/Sources/NXCore", "src"] {
            fs::create_dir_all(root.join(dir))?;
        }
        fs::write(
            root.join("patches/0007-x.patch"),
            "diff --git a/dm/a.c b/dm/a.c\ndiff --git a/dm/old.c b/dm/new.c\n",
        )?;
        fs::write(
            root.join("frontend/l10n/en.json"),
            "launch.set.DM_FPS_TARGET.note launch.set.DM_FPS_TARGET launch.set.DM_RUMBLE",
        )?;
        fs::write(
            root.join("frontend/Sources/NXCore/BuildFailureClassifier.swift"),
            r#"("a.b", .kind, "the shader translator does not run ("),
            ("c", .k, "(?m)^\\[RED\\] no such file: "),"#,
        )?;
        let ctx = Inputs::read(root)?;
        assert_eq!(ctx.patches.len(), 3);
        for file in ["dm/a.c", "dm/old.c", "dm/new.c"] {
            assert_eq!(ctx.patches[file], ["0007"]);
        }
        assert_eq!(ctx.settings.len(), 2);
        assert!(ctx.settings.contains("DM_RUMBLE"));
        assert!(ctx.failures[0].is_match("the shader translator does not run (x)"));
        assert!(ctx.failures[1].is_match("[RED] no such file: /k"));
        fs::write(root.join("src/failures.txt"), "[RED] file missing (")?;
        let ctx = Inputs::read(root)?;
        assert_eq!(ctx.failures.len(), 1);
        assert!(ctx.failures[0].is_match("[RED] file missing ("));
        Ok(())
    }

    #[test]
    fn api_paths_pagination_and_private_errors() -> Result<()> {
        let old = "a".repeat(40);
        let new = "b".repeat(40);
        let mut calls = Vec::new();
        let got = remote(&old, &new, |path| {
            calls.push(path.to_owned());
            Ok(if path.contains("/compare/") {
                json!({"total_commits":1,"commits":[{"sha":new,"commit":{"message":"T\n\nbody"}}]})
            } else if path.contains("&page=2") {
                json!({"files":[{"filename":"docs/frontends.md","patch":"@@\n+x"}]})
            } else {
                json!({"files":vec![json!({"filename":"binary"});100]})
            })
        })?;
        assert_eq!(
            calls,
            [
                format!("repos/{UPSTREAM}/compare/{old}...{new}?per_page=100"),
                format!("repos/{UPSTREAM}/commits/{new}?per_page=100"),
                format!("repos/{UPSTREAM}/commits/{new}?per_page=100&page=2")
            ]
        );
        assert_eq!(got[0].message, "T\n\nbody");
        assert_eq!(got[0].files.len(), 101);
        assert!(got[0].files[0].patch.is_empty());
        assert_eq!(got[0].files[100].patch, "@@\n+x");
        let temp = tempfile::tempdir()?;
        let error = collect(temp.path(), &old, &new, false, |_| {
            bail!("PRIVATE ERROR TEXT")
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "GitHub request failed");
        assert!(
            remote(&old, &new, |_| Ok(
                json!({"total_commits":300,"commits":[]})
            ))
            .is_err()
        );
        assert!(
            remote(&old, &new, |_| Ok(
                json!({"commits":[{"sha":"?token=SENSITIVE"}]})
            ))
            .is_err()
        );
        assert!(
            collect(temp.path(), &old, &new, true, |_| panic!(
                "unexpected lookup"
            ))
            .is_err()
        );
        assert!(
            run(
                temp.path(),
                &["--to".into(), "--help".into(), "--from".into(), old]
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn local_history_and_range_flags() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let engine = root.join("engine");
        fs::create_dir(&engine)?;
        let g = |args: &[&str]| {
            crate::output(
                git(&engine)
                    .env("HOME", root)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .args([
                        "-c",
                        "user.name=fixture",
                        "-c",
                        "user.email=test@example.invalid",
                        "-c",
                        "commit.gpgsign=false",
                    ])
                    .args(args),
            )
        };
        g(&["init", "-q"])?;
        fs::write(engine.join("base"), "base")?;
        g(&["add", "base"])?;
        g(&["commit", "-qm", "base"])?;
        let old = g(&["rev-parse", "HEAD"])?.trim().to_owned();
        fs::create_dir(engine.join("docs"))?;
        fs::write(engine.join("docs/frontends.md"), "change\n")?;
        g(&["add", "docs"])?;
        g(&["commit", "-qm", "two\n\nBreaking: yes"])?;
        let new = g(&["rev-parse", "HEAD"])?.trim().to_owned();
        let text = collect(root, &old, &new, false, |_| {
            panic!("used network instead of local history")
        })?;
        assert!(text.contains("docs/frontends.md") && text.contains("Breaking:"));
        assert!(local(&engine, &"f".repeat(40), &new).is_none());
        assert!(local(&engine, &new, &old).is_none());
        fs::write(root.join(".upstream-ref"), &old)?;
        run(root, &["--to".into(), new.clone()])?;
        run(root, &[format!("--from={old}"), format!("--to={new}")])?;
        Ok(())
    }
}
