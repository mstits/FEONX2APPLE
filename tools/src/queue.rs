use crate::*;
use anyhow::bail;
use regex::Regex;
use std::{collections::BTreeSet, path::PathBuf, sync::LazyLock};
#[derive(Debug)]
pub struct Patch {
    pub path: PathBuf,
    pub name: String,
    pub subject: String,
    pub status: String,
    pub reason: String,
    pub issue: String,
    pub digest: String,
    pub files: BTreeSet<String>,
}
pub fn series(text: &str) -> Result<Vec<String>> {
    let mut names = BTreeSet::new();
    let mut list = Vec::new();
    for line in text.lines() {
        let name = line.split('#').next().unwrap().trim();
        if name.is_empty() {
            continue;
        }
        ensure!(
            name.ends_with(".patch")
                && !name.contains(['/', '\\', '\0'])
                && !name.starts_with('-')
                && names.insert(name),
            "Unsafe or duplicate patch {name}"
        );
        list.push(name.to_owned());
    }
    Ok(list)
}
pub fn load(root: &Path) -> Result<Vec<Patch>> {
    let dir = root.join("patches");
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Invalid patch queue directory"
    );
    let names = series(&regular(&dir.join("series"))?)?;
    for entry in dir.read_dir()? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_file() || entry.file_name() == ".DS_Store",
            "Non-regular patch queue entry"
        );
        if entry.path().extension().is_some_and(|e| e == "patch") {
            ensure!(
                names.iter().any(|s| s.as_str() == entry.file_name()),
                "Patch absent from series: {:?}",
                entry.file_name()
            );
        }
    }
    names
        .into_iter()
        .map(|name| {
            let path = dir.join(&name);
            let text = regular(&path)?;
            let head = text.split("\n---\n").next().unwrap();
            let field = |key: &str| {
                head.lines()
                    .find_map(|l| l.strip_prefix(key))
                    .unwrap_or("")
                    .trim()
                    .to_string()
            };
            let files = text
                .lines()
                .filter_map(|line| line.strip_prefix("diff --git a/"))
                .filter_map(|s| s.split_once(" b/"))
                .flat_map(|(a, b)| [a.to_string(), b.to_string()])
                .collect();
            Ok(Patch {
                path,
                name,
                subject: field("Subject:"),
                status: field("Upstream-Status:"),
                reason: field("Reason:"),
                issue: field("Issue:"),
                files,
                digest: hash(text.as_bytes()),
            })
        })
        .collect()
}
pub fn key(root: &Path, pin: &str, patches: &[Patch]) -> Result<String> {
    let mut text = format!("pin {pin}\n");
    for p in patches {
        writeln!(text, "patch {}\n{}", p.name, p.digest)?;
    }
    let switches = root.join("patches/fork_env_switches.tsv");
    if switches.try_exists()? {
        writeln!(text, "switches {}", hash(regular(&switches)?.as_bytes()))?;
    }
    Ok(hash(text.as_bytes()))
}
pub fn forbidden(file: &str) -> bool {
    GENERATED.contains(&file)
        || matches!(
            file,
            "dm/gfx/nvn/dmsh_chain.h"
                | "dm/gfx/nvn/dmsh_abi.h"
                | "dm/gfx/tools/Program.cs"
                | "dm/gfx/tools/ios_metal.py"
        )
        || file.starts_with("dm/gfx/tools/dmsh_")
}
pub fn headers(p: &Patch) -> Result<()> {
    static PR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#[0-9]+").unwrap());
    static COMMIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[0-9a-f]{7,40}\b").unwrap());
    match p.status.split_whitespace().next().unwrap_or("") {
        "forwarded" => ensure!(PR.is_match(&p.status), "Missing upstream PR"),
        "backport" => ensure!(COMMIT.is_match(&p.status), "Missing upstream commit"),
        "pending" | "fork-only" => {}
        _ => bail!("Invalid Upstream-Status"),
    }
    for (key, v) in [("Issue", &p.issue), ("Reason", &p.reason)] {
        ensure!(
            !v.is_empty() && !v.starts_with("TODO"),
            "Missing {key} or unresolved template"
        );
    }
    for file in &p.files {
        ensure!(!forbidden(file), "Protected path {file}");
    }
    Ok(())
}
pub fn pages(root: &Path, id: &str, update: bool) -> Result<()> {
    let pattern = Regex::new(
        r"(https://(?:github\.com/seedds/nxnative/(?:blob|tree)|raw\.githubusercontent\.com/seedds/nxnative))/[0-9a-f]{40}/",
    )?;
    for entry in root.read_dir()? {
        let path = entry?.path();
        if path.extension().is_none_or(|x| x != "md")
            || path
                .file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b"CHANGELOG")
        {
            continue;
        }
        let old = regular(&path)?;
        let next = pattern.replace_all(&old, format!("$1/{id}/"));
        if old != next {
            ensure!(update, "Stale upstream link in {}", path.display());
            atomic(&path, next.as_bytes())?;
        }
    }
    Ok(())
}
pub fn slug(name: &str) -> &str {
    let stem = name.strip_suffix(".patch").unwrap_or(name);
    stem.split_once('-')
        .filter(|(n, _)| n.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stem, |(_, rest)| rest)
}
pub fn apply(tree: &Path, p: &Patch) -> Result<()> {
    let before = query(tree, &["rev-parse", "HEAD^{tree}"])?;
    let mut cmd = git(tree);
    cmd.args([
        "-c",
        "user.name=FEONX2APPLE patches",
        "-c",
        "user.email=patches@localhost",
        "-c",
        "commit.gpgsign=false",
        "am",
        "-3",
        "--quiet",
    ])
    .arg(&p.path);
    let result = output(&mut cmd);
    if result.is_err() {
        let _ = query(tree, &["am", "--abort"]);
    }
    result.with_context(|| format!("Applying {} ({})", p.name, p.reason))?;
    let after = query(tree, &["rev-parse", "HEAD^{tree}"])?;
    ensure!(before != after, "{} is already present upstream", p.name);
    // Inspect actual object names too. Quoting, renames and combined diffs
    // cannot disguise an edit to a generated file or the shader chain.
    let changed =
        output(git(tree).args(["diff", "--name-only", "--no-renames", "-z", &before, &after]))?;
    for file in changed.split_terminator('\0') {
        ensure!(!forbidden(file), "{} edits protected path {file}", p.name);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queue_cases() {
        for i in 0..200 {
            let name = format!("{i:04}-unit-{i}.patch");
            assert_eq!(slug(&name), format!("unit-{i}"));
            assert_eq!(
                series(&format!(" # comment\r\n {name} # more")).unwrap(),
                [name.as_str()]
            );
            assert!(series(&format!("{name}\n{name}")).is_err());
            assert!(series(&format!("../{name}")).is_err());
            assert!(forbidden(&format!("dm/gfx/tools/dmsh_{i}.py")));
            assert!(!forbidden(&format!("dm/host/{i}.c")));
            let mut patch = Patch {
                path: name.clone().into(),
                name,
                subject: String::new(),
                files: BTreeSet::new(),
                digest: String::new(),
                status: format!("forwarded org/repo#{i}"),
                reason: "example".into(),
                issue: "fork#2".into(),
            };
            headers(&patch).unwrap();
            for s in ["pending", "fork-only", "backport abc1234"] {
                patch.status = s.into();
                headers(&patch).unwrap();
            }
            for s in ["", "forwarded", "backport", "backport 123", "other"] {
                patch.status = s.into();
                assert!(headers(&patch).is_err());
            }
            patch.status = "pending".into();
            patch.reason = "TODO: reason".into();
            assert!(headers(&patch).is_err());
        }
    }
}
