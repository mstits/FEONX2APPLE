//! Patch queue maintenance. Work in disposable repositories until the whole
//! requested change is ready. Never reset the developer's engine checkout.
use crate::{
    queue::{self, Patch},
    *,
};
use anyhow::bail;
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};
use tempfile::TempDir;

const SWITCHES: &str = "patches/fork_env_switches.tsv";
const GENERATED_SUBJECT: &str = "NX2Apple: generated files (indexes, dm/fork_patches.txt)";

#[derive(Default)]
struct Options {
    argument: Option<String>,
    to: Option<String>,
    dry: bool,
    tmp: Option<PathBuf>,
    headers: BTreeMap<String, String>,
}

impl Options {
    fn parse(command: &str, args: &[String]) -> Result<Self> {
        let mut opt = Self::default();
        let mut input = args.iter();
        while let Some(arg) = input.next() {
            let mut next = || {
                input
                    .next()
                    .cloned()
                    .with_context(|| format!("Missing value for {arg}"))
            };
            match (command, arg.as_str()) {
                ("bump", "--dry") => opt.dry = true,
                ("bump", "--tmp") => opt.tmp = Some(next()?.into()),
                ("bump" | "refresh", "--to") => opt.to = Some(next()?),
                ("export", "--status" | "--reason" | "--issue") => {
                    let key = match arg.as_str() {
                        "--status" => "Upstream-Status",
                        "--reason" => "Reason",
                        _ => "Issue",
                    };
                    let value = next()?;
                    ensure!(
                        !value.contains(['\n', '\r', '\0']),
                        "Expected a single line for {arg}"
                    );
                    opt.headers.insert(key.into(), value);
                }
                ("export" | "refresh", s) if !s.starts_with('-') && opt.argument.is_none() => {
                    opt.argument = Some(arg.clone())
                }
                _ => bail!("Unexpected argument {arg}"),
            }
        }
        Ok(opt)
    }
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    let command = args
        .first()
        .context("Expected a maintenance command")?
        .as_str();
    let opt = Options::parse(command, &args[1..])?;
    let admin = if root
        .join(".git")
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir())
    {
        root.join(".git")
    } else {
        root.to_owned()
    };
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(admin.join(if admin == root {
            ".feo-sync.lock"
        } else {
            "feo-sync.lock"
        }))?;
    lock.try_lock()
        .context("A sync or maintenance operation is already active")?;
    let old = pin(root)?;
    let patches = queue::load(root)?;
    match command {
        "export" => export(root, &old, &patches, &opt),
        "refresh" | "bump" => {
            let to = opt.to.as_deref().context("Specify --to")?;
            if command == "refresh" {
                let work = Path::new(
                    opt.argument
                        .as_deref()
                        .context("Specify a clean worktree")?,
                );
                refresh(root, work, to, &patches)
            } else {
                bump(root, &old, to, &patches, &opt)
            }
        }
        _ => bail!("Unknown command {command}"),
    }
}

type Files = BTreeMap<PathBuf, Vec<u8>>;

fn snapshot(root: &Path) -> Result<Files> {
    let mut files = Files::new();
    for parent in ["", "patches"] {
        let dir = root.join(parent);
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "Invalid directory {}",
            dir.display()
        );
        for entry in dir.read_dir()? {
            let entry = entry?;
            let path = Path::new(parent).join(entry.file_name());
            if parent.is_empty()
                && path != Path::new(PIN_FILE)
                && path.extension().is_none_or(|ext| ext != "md")
            {
                continue;
            }
            if entry.file_name() == ".DS_Store" {
                continue;
            }
            ensure!(
                entry.file_type()?.is_file(),
                "Unexpected queue entry {}",
                path.display()
            );
            files.insert(path, fs::read(entry.path())?);
        }
    }
    Ok(files)
}

// Preserve the exact old bytes (including CRLF) and stage metadata, queue and
// documentation together. No write to the checkout precedes the final checks.
struct Revision {
    before: Files,
    stage: TempDir,
}

impl Revision {
    fn new(root: &Path) -> Result<Self> {
        let stage = tempfile::tempdir()?;
        fs::create_dir(stage.path().join("patches"))?;
        let before = snapshot(root)?;
        for (rel, bytes) in &before {
            fs::write(stage.path().join(rel), bytes)?;
        }
        Ok(Self { before, stage })
    }
    fn publish(self, root: &Path) -> Result<()> {
        let after = snapshot(self.stage.path())?;
        let mut changed: BTreeSet<_> = self
            .before
            .keys()
            .chain(after.keys())
            .filter(|p| self.before.get(*p) != after.get(*p))
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        ensure!(
            snapshot(root)? == self.before,
            "Patch queue or documentation changed during maintenance"
        );
        let backup = if root
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
        {
            tempfile::Builder::new()
                .prefix("feo-queue-")
                .tempdir_in(root.join(".git"))?
        } else {
            tempfile::Builder::new().prefix("feo-queue-").tempdir()?
        };
        fs::create_dir(backup.path().join("patches"))?;
        for (rel, bytes) in &self.before {
            fs::write(backup.path().join(rel), bytes)?;
        }
        let backup = backup.keep();
        println!("Previous patch queue and pin saved at {}", backup.display());
        // Publish the pin last. Restore previously published files on any error.
        let mut order = Vec::new();
        let pin = PathBuf::from(PIN_FILE);
        let update_pin = changed.remove(&pin);
        order.extend(changed);
        if update_pin {
            order.push(&pin);
        }
        let write = |rel: &Path, files: &Files| -> Result<()> {
            let path = root.join(rel);
            match files.get(rel) {
                Some(bytes) => atomic(&path, bytes),
                None => Ok(fs::remove_file(path)?),
            }
        };
        for (i, rel) in order.iter().enumerate() {
            if let Err(err) = write(rel, &after) {
                for prev in order[..i].iter().rev() {
                    if let Err(problem) = write(prev, &self.before) {
                        eprintln!("Rollback failed for {}: {problem}", prev.display());
                    }
                }
                return Err(err).with_context(|| {
                    format!(
                        "Publishing {}. Original files at {}",
                        rel.display(),
                        backup.display()
                    )
                });
            }
            println!("wrote {}", rel.display());
        }
        Ok(())
    }
}

fn slug(subject: &str) -> String {
    let words = subject
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let slug = words.join("-").to_ascii_lowercase();
    if slug.is_empty() {
        "patch".to_owned()
    } else {
        slug[..slug.len().min(48)].trim_end_matches('-').to_owned()
    }
}

fn verify_repo(dir: &Path) -> Result<()> {
    ensure!(
        dir.symlink_metadata()?.is_dir()
            && Path::new(&query(dir, &["rev-parse", "--show-toplevel"])?).canonicalize()?
                == dir.canonicalize()?,
        "Expected a Git checkout at {}",
        dir.display()
    );
    Ok(())
}
fn commit(dir: &Path, rev: &str) -> Result<String> {
    let id = query(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )?;
    ensure!(oid(&id), "Invalid revision {rev}");
    Ok(id)
}
fn commits(dir: &Path, spec: &str) -> Result<Vec<String>> {
    ensure!(
        !spec.starts_with('-') && !spec.is_empty(),
        "Invalid revision range"
    );
    let ids = query(dir, &["rev-list", "--reverse", spec, "--"])?;
    ids.lines()
        .map(|s| {
            ensure!(oid(s), "Invalid revision");
            let parents = query(dir, &["show", "-s", "--format=%P", s])?;
            ensure!(
                oid(&parents),
                "Expected a non-merge commit with one parent at {s}"
            );
            Ok(s.to_owned())
        })
        .collect()
}
fn format_commit(dir: &Path, id: &str, export: bool) -> Result<Option<String>> {
    let paths = output(git(dir).args([
        "diff",
        "--name-only",
        "--no-renames",
        "-z",
        &format!("{id}^"),
        id,
    ]))?;
    for file in paths.split_terminator('\0') {
        if export && GENERATED.contains(&file) {
            continue;
        }
        ensure!(
            !queue::forbidden(file),
            "{} touches the shader chain, tool pins or generated path {file}",
            &id[..10]
        );
    }
    let mut cmd = git(dir);
    cmd.args([
        "format-patch",
        "--binary",
        "--zero-commit",
        "--no-signature",
        "--no-numbered",
        "--stdout",
        "-1",
        id,
        "--",
        ".",
    ]);
    if export {
        for skip in GENERATED {
            cmd.arg(format!(":(exclude){skip}"));
        }
    }
    let patch = output(&mut cmd)?;
    Ok(patch
        .lines()
        .any(|l| l.starts_with("diff --git "))
        .then_some(patch))
}

fn add_headers(text: &str, opt: &Options) -> Result<String> {
    let (head, body) = text
        .split_once("\n---\n")
        .context("Missing format-patch separator")?;
    let mut out = head.to_owned();
    let mut added = false;
    for (field, default) in [
        ("Upstream-Status", "pending"),
        ("Reason", "TODO: why the fork carries this"),
        ("Issue", "TODO: LNPANDY/NX2Apple#<n>"),
    ] {
        if head.lines().any(|l| l.starts_with(&format!("{field}:"))) {
            continue;
        }
        if !added {
            out.push('\n');
            added = true;
        }
        let value = opt.headers.get(field).map_or(default, String::as_str);
        write!(out, "\n{field}: {value}")?;
    }
    write!(out, "\n---\n{body}")?;
    Ok(out)
}

fn rows(text: &str) -> BTreeMap<&str, &str> {
    text.lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| Some((l.split_once('\t')?.0, l)))
        .collect()
}

fn export_switches(eng: &Path, base: &str, id: &str, stage: &Path) -> Result<()> {
    let get = |rev: &str| query(eng, &["show", &format!("{rev}:docs/env_switches.tsv")]);
    let (Ok(original), Ok(current)) = (get(base), get(id)) else {
        return Ok(());
    };
    let upstream = rows(&original);
    let path = stage.join(SWITCHES);
    let old = if path.try_exists()? {
        regular(&path)?
    } else {
        String::new()
    };
    let mut kept = rows(&old);
    let mut changed = false;
    for (key, row) in rows(&current) {
        if upstream.get(key) != Some(&row) && kept.insert(key, row) != Some(row) {
            changed = true;
        }
    }
    if changed {
        let mut text = String::from("name\tclass\tmeaning\n");
        for line in kept.values() {
            writeln!(text, "{line}")?;
        }
        fs::write(path, text)?;
    }
    Ok(())
}

fn export(root: &Path, base: &str, patches: &[Patch], opt: &Options) -> Result<()> {
    let eng = root.join("engine");
    verify_repo(&eng)?;
    ensure!(
        eng.join(".git").symlink_metadata()?.is_dir(),
        "Expected an engine checkout"
    );
    sync::install_hooks(root)?;
    let stamp = eng.join(STAMP);
    let old = if stamp.try_exists()? {
        regular(&stamp)?
    } else {
        String::new()
    };
    let start = old
        .lines()
        .find_map(|l| l.strip_prefix("head "))
        .filter(|s| oid(s));
    let head = commit(&eng, "HEAD")?;
    let all = start.map(|from| format!("{from}..{head}"));
    let range = match opt.argument.as_deref() {
        Some(s) if s.contains("..") => s.to_owned(),
        Some(s) => {
            let c = commit(&eng, s)?;
            format!("{c}^..{c}")
        }
        None => all
            .clone()
            .context("Engine has no stamp. Specify a commit or revision range")?,
    };
    let ids = commits(&eng, &range)?;
    ensure!(
        !ids.is_empty(),
        "No commits in {range}. Commit your change in engine/ first"
    );
    let revision = Revision::new(root)?;
    let stage = revision.stage.path();
    let series_path = stage.join("patches/series");
    let mut series = regular(&series_path)?;
    if !series.is_empty() && !series.ends_with('\n') {
        series.push('\n');
    }
    let mut n = patches
        .iter()
        .filter_map(|p| p.name.split_once('-')?.0.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    for id in &ids {
        let subject = query(&eng, &["show", "-s", "--format=%s", id])?;
        if subject == GENERATED_SUBJECT {
            continue;
        }
        let patch = format_commit(&eng, id, true)?;
        export_switches(&eng, base, id, stage)?;
        let Some(text) = patch else {
            println!("Skipped {} (generated files only)", &id[..10]);
            continue;
        };
        n = n.checked_add(1).context("Patch number overflow")?;
        let name = format!("{n:04}-{}.patch", slug(&subject));
        let dest = stage.join("patches").join(&name);
        ensure!(!dest.try_exists()?, "Patch {name} already exists");
        fs::write(dest, add_headers(&text, opt)?)?;
        writeln!(series, "{name}")?;
    }
    fs::write(series_path, series)?;
    queue::load(stage)?;
    ensure!(
        commit(&eng, "HEAD")? == head,
        "Engine HEAD moved during export"
    );
    let complete = if let Some(full) = all {
        range == full || commits(&eng, &full)? == ids
    } else {
        false
    };
    let changed = snapshot(stage)? != revision.before;
    revision.publish(root)?;
    // Keep the stale queue key, allowing sync to rebuild and preserve the old
    // checkout. A partial export must never mark unrelated commits as exported.
    if changed
        && complete
        && let Some(start) = start
    {
        ensure!(
            regular(&stamp)? == old,
            "Engine stamp changed during export"
        );
        atomic(
            &stamp,
            old.replace(&format!("head {start}"), &format!("head {head}"))
                .as_bytes(),
        )?;
    }
    println!("Review Reason and Issue, then run feo-tools check and feo-tools sync.");
    Ok(())
}

fn source() -> std::ffi::OsString {
    env::var_os("NX2APPLE_ENGINE_URL")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| URL.into())
}

pub fn resolve_target(root: &Path, to: &str) -> Result<String> {
    if oid(to) {
        return Ok(to.to_owned());
    }
    ensure!(
        !to.is_empty() && !to.starts_with('-'),
        "Expected a branch or commit ID"
    );
    let branch = to.strip_prefix("refs/heads/").unwrap_or(to);
    query(root, &["check-ref-format", "--branch", branch])?;
    let full = format!("refs/heads/{branch}");
    let result = output(git(root).args(["ls-remote", "--"]).arg(source()).arg(&full))?;
    result
        .lines()
        .find_map(|l| {
            l.split_once('\t')
                .filter(|(id, name)| oid(id) && *name == full)
        })
        .map(|(id, _)| id.to_owned())
        .with_context(|| format!("No upstream branch {branch}"))
}

fn fetch(root: &Path, work: &Path, id: &str) -> Result<()> {
    let engine = root.join("engine");
    let src = if verify_repo(&engine).is_ok() && commit(&engine, id).is_ok() {
        engine.canonicalize()?.into_os_string()
    } else {
        source()
    };
    output(
        git(work)
            .args(["fetch", "--quiet", "--no-tags", "--depth=1", "--"])
            .arg(src)
            .arg(id),
    )?;
    ensure!(commit(work, id)? == id, "Fetched wrong upstream commit");
    Ok(())
}

fn rewrite(
    root: &Path,
    revision: Revision,
    work: &Path,
    sha: &str,
    original: &[Patch],
    applied: &[(usize, String)],
) -> Result<()> {
    let stage = revision.stage.path();
    let mut keep = BTreeSet::new();
    for (index, c) in applied {
        let p = &original[*index];
        let patch =
            format_commit(work, c, false)?.with_context(|| format!("{} became empty", p.name))?;
        fs::write(stage.join("patches").join(&p.name), patch)?;
        ensure!(keep.insert(p.name.as_str()), "Duplicate patch {}", p.name);
    }
    for p in original {
        if !keep.contains(p.name.as_str()) {
            fs::remove_file(stage.join("patches").join(&p.name))?;
        }
    }
    let series = stage.join("patches/series");
    let mut text = String::new();
    for line in regular(&series)?.lines() {
        let name = line.split('#').next().unwrap().trim();
        if name.is_empty() || keep.contains(name) {
            writeln!(text, "{line}")?;
        }
    }
    ensure!(
        queue::series(&text)?
            .iter()
            .map(String::as_str)
            .eq(applied.iter().map(|(i, _)| original[*i].name.as_str())),
        "Commits do not follow patch order"
    );
    fs::write(series, text)?;
    for patch in queue::load(stage)? {
        queue::headers(&patch)
            .with_context(|| format!("Invalid refreshed patch {}", patch.name))?;
    }
    fs::write(stage.join(PIN_FILE), format!("{sha}\n"))?;
    queue::pages(stage, sha, true)?;
    revision.publish(root)?;
    println!("Run feo-tools sync to rebuild the engine at {sha}");
    Ok(())
}

fn summary(label: &str, names: &[&str]) {
    let text = if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    };
    println!("  {label} ({}): {text}", names.len());
}

fn bump(root: &Path, old: &str, to: &str, patches: &[Patch], opt: &Options) -> Result<()> {
    let revision = Revision::new(root)?;
    let temp = opt
        .tmp
        .clone()
        .or_else(|| env::var_os("PATCHES_TMP").map(PathBuf::from))
        .unwrap_or_else(env::temp_dir);
    let scratch = tempfile::Builder::new()
        .prefix("feo-bump-")
        .tempdir_in(temp)?;
    let work = scratch.path();
    let sha = resolve_target(root, to)?;
    query(work, &["init", "-q", "-b", "refresh"])?;
    for (key, value) in [
        ("user.name", "FEONX2APPLE patches"),
        ("user.email", "patches@localhost"),
        ("commit.gpgsign", "false"),
    ] {
        query(work, &["config", "--local", key, value])?;
    }
    // Include preimage blobs for three-way patches without touching engine/.
    fetch(root, work, old)?;
    if old != sha {
        fetch(root, work, &sha)?;
    }
    query(work, &["checkout", "-q", "--detach", &sha])?;
    let mut applied = Vec::new();
    let mut landed = Vec::new();
    let mut conflicts = Vec::new();
    for (index, p) in patches.iter().enumerate() {
        queue::headers(p).with_context(|| format!("Invalid patch {}", p.name))?;
        let before = commit(work, "HEAD")?;
        let path = revision.stage.path().join("patches").join(&p.name);
        let result = git(work).args(["am", "-3", "--quiet"]).arg(path).output()?;
        if result.status.success() {
            let after = commit(work, "HEAD")?;
            if before == after
                || query(work, &["rev-parse", &format!("{before}^{{tree}}")])?
                    == query(work, &["rev-parse", "HEAD^{tree}"])?
            {
                if before != after {
                    query(work, &["reset", "--hard", "-q", &before])?;
                }
                landed.push(queue::slug(&p.name));
            } else {
                ensure!(
                    commit(work, "HEAD^")? == before,
                    "Expected one commit in {}",
                    p.name
                );
                applied.push((index, after));
            }
            continue;
        }
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let files = query(work, &["diff", "--name-only", "--diff-filter=U"])?;
        if files.is_empty()
            && query(work, &["status", "--porcelain"])?.is_empty()
            && (log.contains("No changes") || log.contains("already applied"))
        {
            query(work, &["am", "--skip"])?;
            landed.push(queue::slug(&p.name));
            continue;
        }
        conflicts.push(queue::slug(&p.name));
        eprintln!(
            "{}\nReason: {}\nUpstream-Status: {}\n{files}\n{}",
            p.name,
            p.reason,
            p.status,
            log.trim()
        );
        if !opt.dry {
            break;
        }
        query(work, &["am", "--abort"])?;
    }
    println!("bump {} -> {}", &old[..12], &sha[..12]);
    summary(
        "applied cleanly",
        &applied
            .iter()
            .map(|(i, _)| queue::slug(&patches[*i].name))
            .collect::<Vec<_>>(),
    );
    summary("landed upstream, dropped", &landed);
    summary("conflicts", &conflicts);
    if !conflicts.is_empty() {
        if opt.dry {
            bail!("Patch conflicts. The queue is unchanged");
        }
        let path = scratch.keep();
        bail!(
            "Conflict preserved at {}. Resolve with git am --continue, apply remaining patches in series order, then run feo-tools refresh {:?} --to {sha}",
            path.display(),
            path
        );
    }
    if !opt.dry {
        rewrite(root, revision, work, &sha, patches, &applied)?;
    }
    println!("\n{}", crate::candidates::report(root, old, &sha));
    Ok(())
}

fn mail_subject(work: &Path, patch: &Patch) -> Result<String> {
    // Let the same mail decoder as git am handle folded or RFC 2047 subjects.
    let dir = tempfile::tempdir()?;
    let out = output(
        git(work)
            .arg("mailinfo")
            .arg(dir.path().join("message"))
            .arg(dir.path().join("diff"))
            .stdin(fs::File::open(&patch.path)?),
    )?;
    out.lines()
        .find_map(|l| l.strip_prefix("Subject: "))
        .map(str::to_owned)
        .with_context(|| format!("Missing subject in {}", patch.name))
}

fn refresh(root: &Path, work: &Path, to: &str, patches: &[Patch]) -> Result<()> {
    verify_repo(work)?;
    ensure!(
        query(work, &["status", "--porcelain"])?.is_empty(),
        "Finish or save local work before refresh"
    );
    for state in [
        "rebase-apply",
        "rebase-merge",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
    ] {
        let path = query(work, &["rev-parse", "--git-path", state])?;
        ensure!(
            !work.join(path).try_exists()?,
            "Finish the active Git operation before refresh"
        );
    }
    let revision = Revision::new(root)?;
    let sha = commit(work, to)?;
    let head = commit(work, "HEAD")?;
    query(work, &["merge-base", "--is-ancestor", &sha, &head])?;
    let ids = commits(work, &format!("{sha}..{head}"))?;
    ensure!(ids.len() <= patches.len(), "More commits than patches");
    let mut subjects = BTreeMap::new();
    for (i, p) in patches.iter().enumerate() {
        let sub = mail_subject(work, p)?;
        ensure!(
            subjects.insert(sub.clone(), i).is_none(),
            "Ambiguous patch subject {sub}"
        );
    }
    let mut applied = Vec::new();
    for c in ids {
        let sub = query(work, &["show", "-s", "--format=%s", &c])?;
        let index = subjects
            .remove(&sub)
            .with_context(|| format!("Commit {sub:?} matches no unused patch subject"))?;
        applied.push((index, c));
    }
    let dropped: Vec<_> = subjects
        .values()
        .map(|&i| queue::slug(&patches[i].name))
        .collect();
    summary("landed upstream, dropped", &dropped);
    ensure!(
        commit(work, "HEAD")? == head,
        "Worktree HEAD moved during refresh"
    );
    rewrite(root, revision, work, &sha, patches, &applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_two_hundred_revisions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir(root.join(".git"))?;
        fs::create_dir(root.join("patches"))?;
        for i in 1..=200 {
            let from = format!("{i:040x}");
            let to = format!("{:040x}", i + 1);
            let subject = format!("Fix #{i}   (α) docs");
            let name = format!("{i:04}-{}.patch", slug(&subject));
            assert_eq!(name, format!("{i:04}-fix-{i}-docs.patch"));
            fs::write(root.join(PIN_FILE), &from)?;
            fs::write(
                root.join("README.md"),
                format!("[file](https://github.com/seedds/nxnative/blob/{from}/file)"),
            )?;
            fs::write(
                root.join("patches/series"),
                format!("# keep\n{name} # obsolete\n"),
            )?;
            let text = format!("Subject: [PATCH] {subject}\n\nIssue: test#{i}\n---\nbody\n");
            let options = Options::parse(
                "export",
                &[
                    "--reason".into(),
                    format!("test {i}"),
                    "--issue".into(),
                    "ignored".into(),
                ],
            )?;
            let mail = add_headers(&text, &options)?;
            assert!(mail.contains(&format!("Reason: test {i}\n")));
            assert!(mail.contains(&format!("Issue: test#{i}\n")));
            assert_eq!(mail, add_headers(&mail, &options)?);
            fs::write(root.join("patches").join(&name), &mail)?;
            let prev = queue::load(root)?;
            let rev = Revision::new(root)?;
            rewrite(root, rev, root, &to, &prev, &[])?;
            assert_eq!(pin(root)?, to);
            assert_eq!(regular(&root.join("patches/series"))?, "# keep\n");
            assert!(!root.join("patches").join(name).exists());
            assert!(regular(&root.join("README.md"))?.contains(&to));
            let stale = Revision::new(root)?;
            fs::write(root.join("patches/series"), "concurrent edit\n")?;
            fs::write(stale.stage.path().join(PIN_FILE), &from)?;
            assert!(stale.publish(root).is_err());
            assert_eq!(pin(root)?, to);
        }
        Ok(())
    }
}
