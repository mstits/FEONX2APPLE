//! Check the queue that is actually being committed or pushed. A multi-ref
//! push is allowed only if every lower queue is a prefix of the tip.
use crate::*;
use crate::{queue, sync};
use std::collections::{BTreeMap, BTreeSet};
const ZERO: &str = "0000000000000000000000000000000000000000";
#[derive(Default, Debug, PartialEq)]
struct Checks {
    queue: bool,
    tools: bool,
    mac: bool,
}
impl Checks {
    fn add(&mut self, file: &str) {
        self.queue |= file == PIN_FILE || file.starts_with("patches/");
        self.tools |= ["tools/", ".claude/", ".githooks/"]
            .iter()
            .any(|p| file.starts_with(p));
        self.mac |= [
            "src/",
            "native/",
            "installer/",
            "runner/",
            "packer/",
            "shader/",
            "translator/",
            "build.rs",
            "Cargo.",
            "package.sh",
            "setup.sh",
            ".github/workflows/macos.yml",
        ]
        .iter()
        .any(|p| file.starts_with(p));
    }
}
fn unchanged(root: &Path, rev: Option<&str>) -> Result<()> {
    for args in [
        &["diff", "--name-only", "-z"][..],
        &["ls-files", "--others", "--exclude-standard", "-z"][..],
    ] {
        let mut cmd = if rev.is_some() {
            git(root)
        } else {
            // The actual index of a partial commit may be a temporary file.
            let mut cmd = Command::new("/usr/bin/git");
            cmd.current_dir(root);
            cmd
        };
        cmd.args(args);
        if let Some(id) = rev
            && args[0] == "diff"
        {
            cmd.arg(id);
        }
        let dirty = output(cmd.args(["--", "patches", PIN_FILE]))?;
        ensure!(
            dirty.is_empty(),
            "Working patch queue differs from the selected revision. Check {:?}",
            dirty.split_terminator('\0').collect::<Vec<_>>()
        );
    }
    Ok(())
}
type Entries = BTreeMap<String, (String, String)>;
fn files(root: &Path, rev: &str) -> Result<Entries> {
    let mut map = Entries::new();
    for row in output(git(root).args(["ls-tree", "-rz", rev, "--", "patches", PIN_FILE]))?
        .split_terminator('\0')
    {
        let (meta, path) = row.split_once('\t').context("Malformed tree row")?;
        let mut fields = meta.split_whitespace();
        let mode = fields.next().context("Missing mode")?;
        ensure!(
            matches!(mode, "100644" | "100755") && fields.next() == Some("blob"),
            "Non-regular queue entry {path}"
        );
        map.insert(
            path.into(),
            (mode.into(), fields.next().context("Missing object")?.into()),
        );
    }
    Ok(map)
}
fn series(root: &Path, map: &Entries) -> Result<Vec<String>> {
    match map.get("patches/series") {
        Some((_, sha)) => queue::series(&query(root, &["cat-file", "blob", sha])?),
        None => Ok(Vec::new()),
    }
}
fn prefix(lower: &Entries, tip: &Entries, left: &[String], right: &[String]) -> Result<()> {
    ensure!(
        lower.get(PIN_FILE) == tip.get(PIN_FILE),
        "Stack pins differ"
    );
    ensure!(
        lower.contains_key("patches/series") == tip.contains_key("patches/series")
            && right.starts_with(left),
        "Non-prefix patch stack"
    );
    let expected: BTreeSet<_> = left.iter().map(|x| format!("patches/{x}")).collect();
    for file in lower.keys() {
        if !matches!(
            file.as_str(),
            ".upstream-ref"
                | "patches/series"
                | "patches/README.md"
                | "patches/fork_env_switches.tsv"
                | "patches/fork_settings.md"
        ) {
            ensure!(
                expected.contains(file),
                "Unlisted patch in lower revision {file}"
            );
        }
    }
    for file in expected {
        ensure!(
            lower.contains_key(&file) && lower.get(&file) == tip.get(&file),
            "Missing or changed patch {file}"
        );
    }
    Ok(())
}
fn queue_stack(root: &Path, revs: BTreeSet<&str>) -> Result<()> {
    let mut chain = Vec::new();
    for id in revs {
        chain.push((
            query(root, &["rev-list", "--count", id])?.parse::<u64>()?,
            id,
        ));
    }
    chain.sort();
    for pair in chain.windows(2) {
        query(root, &["merge-base", "--is-ancestor", pair[0].1, pair[1].1])
            .context("Push a linear stack or one patch queue at a time")?;
    }
    let (_, tip) = chain.pop().context("No pushed revision")?;
    unchanged(root, Some(tip))?;
    let tree = files(root, tip)?;
    let names = series(root, &tree)?;
    for (_, sha) in chain {
        let lower = files(root, sha)?;
        prefix(&lower, &tree, &series(root, &lower)?, &names)?;
    }
    Ok(())
}
fn push<'a>(root: &Path, lines: &'a str) -> Result<(Checks, BTreeSet<&'a str>)> {
    let mut selected = Checks::default();
    let mut revs = BTreeSet::new();
    for line in lines.lines().filter(|s| !s.trim().is_empty()) {
        let f: Vec<_> = line.split_whitespace().collect();
        ensure!(
            f.len() == 4 && oid(f[1]) && oid(f[3]),
            "Invalid Git ref update"
        );
        ensure!(
            !matches!(f[2], "refs/heads/main" | "refs/heads/master"),
            "Direct pushes to protected branches are disabled. Open a pull request."
        );
        if f[1] == ZERO {
            continue;
        }
        revs.insert(f[1]);
        let base = if f[3] != ZERO
            && query(root, &["cat-file", "-e", &format!("{}^{{commit}}", f[3])]).is_ok()
        {
            Ok(f[3].to_string())
        } else {
            query(root, &["merge-base", f[1], "origin/main"])
        };
        match base.and_then(|b| {
            output(git(root).args(["diff", "--no-renames", "--name-only", "-z", &b, f[1], "--"]))
        }) {
            Ok(changes) => {
                for name in changes.split_terminator('\0') {
                    selected.add(name);
                }
            }
            Err(_) => {
                selected = Checks {
                    queue: true,
                    tools: true,
                    mac: true,
                }
            }
        }
    }
    Ok((selected, revs))
}
fn check(root: &Path, args: &[&str]) -> Result<()> {
    eprintln!("Checking {}", args.join(" "));
    let mut cmd = Command::new(args[0]);
    let result = clean(&mut cmd)
        .args(&args[1..])
        .current_dir(root)
        .status()?;
    ensure!(result.success(), "{} failed with {result}", args[0]);
    Ok(())
}
pub fn pre_commit(root: &Path) -> Result<()> {
    let staged = output(Command::new("/usr/bin/git").current_dir(root).args([
        "diff",
        "--cached",
        "--no-renames",
        "--name-only",
        "-z",
    ]))?;
    let mut checks = Checks::default();
    for path in staged.split_terminator('\0') {
        checks.add(path);
    }
    if checks.queue {
        unchanged(root, None)?;
        sync::check(root)?;
    }
    Ok(())
}
pub fn pre_push(root: &Path, lines: &str) -> Result<()> {
    let (checks, revs) = push(root, lines)?;
    if checks.queue {
        queue_stack(root, revs)?;
        sync::check(root)?;
    }
    if checks.tools {
        sync::sync(root, false)?;
        if !checks.queue {
            sync::check(root)?;
        }
    }
    if checks.mac || checks.tools {
        check(root, &["cargo", "fmt", "--all", "--check"])?;
        check(
            root,
            &[
                "cargo",
                "clippy",
                "--locked",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        )?;
        check(root, &["cargo", "test", "--locked", "--workspace"])?;
        check(root, &["./package.sh"])?;
    }
    eprintln!("All selected pre-push checks passed");
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selectors() {
        for i in 0..200 {
            let mut c = Checks::default();
            c.add(&format!("README-{i}.md"));
            assert_eq!(c, Checks::default());
            c.add(&format!("tools/t{i}.rs"));
            assert!(c.tools && !c.mac && !c.queue);
            c.add(&format!("patches/{i}.patch"));
            assert!(c.queue);
            for area in [
                "native",
                "src",
                "runner",
                "installer",
                "packer",
                "shader",
                "translator",
            ] {
                let mut m = Checks::default();
                m.add(&format!("{area}/x{i}.rs"));
                assert!(m.mac);
            }
            let p = Path::new(".");
            for name in ["main", "master"] {
                assert!(
                    push(
                        p,
                        &format!("refs/heads/topic{i} {ZERO} refs/heads/{name} {ZERO}")
                    )
                    .is_err()
                );
            }
            assert_eq!(
                push(p, &format!("(delete) {ZERO} refs/heads/topic{i} {ZERO}"))
                    .unwrap()
                    .0,
                Checks::default()
            );
        }
    }
    #[test]
    fn enforce_prefix() {
        let mut tip = Entries::new();
        let mut series = Vec::new();
        for i in 0..200 {
            let blob = ("100644".to_string(), format!("{i:040x}"));
            let name = format!("{i}.patch");
            let path = format!("patches/{name}");
            let mut lower = tip.clone();
            let mut left = series.clone();
            tip.insert(path.clone(), blob.clone());
            series.push(name.clone());
            prefix(&lower, &tip, &left, &series).unwrap();
            lower.insert(path.clone(), blob);
            assert!(prefix(&lower, &tip, &left, &series).is_err());
            left.push(name);
            prefix(&lower, &tip, &left, &series).unwrap();
            lower.get_mut(&path).unwrap().1.push('0');
            assert!(prefix(&lower, &tip, &left, &series).is_err());
            lower.remove(&path);
            assert!(prefix(&lower, &tip, &left, &series).is_err());
        }
    }
}
