//! In-process checks use private Git repositories. No test changes the
//! checkout's hooks, upstream, environment, index or credentials.
use anyhow::{Context, Result, ensure};
use feo_tools::{git, hooks, output, query, queue, sync};
use std::{
    fs,
    io::Write,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_feo-tools");
struct Case {
    _tmp: TempDir,
    project: PathBuf,
    source: PathBuf,
    id: String,
}
fn init(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    query(path, &["init", "-q", "-b", "main"])?;
    for (k, v) in [
        ("user.name", "Fixture"),
        ("user.email", "fixture@localhost"),
        ("commit.gpgsign", "false"),
    ] {
        query(path, &["config", "--local", k, v])?;
    }
    Ok(())
}
fn commit(path: &Path, message: &str) -> Result<String> {
    query(path, &["add", "."])?;
    // A synced engine is a new repository without the fixture's local
    // identity. Never depend on the developer's identity or signing key.
    output(git(path).env("GIT_CONFIG_GLOBAL", "/dev/null").args([
        "-c",
        "user.useConfigOnly=true",
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@localhost",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        message,
    ]))?;
    query(path, &["rev-parse", "HEAD"])
}
impl Case {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let project = tmp.path().join("work tree");
        let source = tmp.path().join("origin");
        init(&source)?;
        init(&project)?;
        fs::create_dir(source.join("dm"))?;
        fs::create_dir(source.join("docs"))?;
        fs::write(source.join("docs/settings.md"), "Original\n")?;
        fs::write(source.join("dm/example.txt"), "before\n")?;
        fs::write(source.join(".gitignore"), "/tmp-product\n")?;
        let id = commit(&source, "baseline")?;
        fs::write(source.join("dm/example.txt"), "after\n")?;
        commit(
            &source,
            "one patch\n\nUpstream-Status: pending\nReason: testing\nIssue: example#1",
        )?;
        let patch = output(git(&source).args(["format-patch", "--stdout", "-1"]))?;
        fs::create_dir(project.join("patches"))?;
        fs::write(project.join("patches/0001-unit.patch"), patch)?;
        fs::write(project.join("patches/series"), "# queue\n0001-unit.patch\n")?;
        fs::write(project.join("patches/fork_settings.md"), "Extra settings\n")?;
        fs::write(project.join(".upstream-ref"), &id)?;
        fs::write(project.join(".gitignore"), "engine/\nfeo-engine-*/\n")?;
        commit(&project, "base")?;
        Ok(Self {
            _tmp: tmp,
            project,
            source,
            id,
        })
    }
    fn cli(&self, argv: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.current_dir(&self.project)
            .args(argv)
            .env("NX2APPLE_ENGINE_URL", &self.source)
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        c
    }
    fn run(&self, argv: &[&str], success: bool) -> Result<String> {
        let out = self.cli(argv).output()?;
        ensure!(
            out.status.success() == success,
            "{argv:?} failed, {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    }
}
#[test]
fn clean_rebuild_and_transaction_rollback() -> Result<()> {
    let c = Case::new()?;
    let engine = c.project.join("engine");
    c.run(&["stale"], false)?;
    c.run(&["sync"], true)?;
    c.run(&["check"], true)?;
    c.run(&["stale"], true)?;
    assert_eq!(c.run(&["-q", "sync"], true)?, "");
    assert_eq!(
        fs::read_to_string(engine.join("dm/example.txt"))?,
        "after\n"
    );
    assert_eq!(query(&engine, &["rev-parse", "HEAD~2"])?, c.id);
    assert_eq!(
        fs::read_to_string(engine.join("dm/fork_patches.txt"))?,
        "unit\n"
    );
    assert_eq!(
        fs::read_to_string(engine.join("docs/settings.md"))?
            .matches("Extra settings")
            .count(),
        1
    );
    assert!(query(&c.project, &["status", "--porcelain"])?.is_empty());
    let old = query(&engine, &["rev-parse", "HEAD"])?;
    let patch = c.project.join("patches/0001-unit.patch");
    let good = fs::read_to_string(&patch)?;
    fs::write(&patch, good.replace("Reason: testing", "Reason: TODO"))?;
    c.run(&["check"], false)?;
    c.run(&["sync"], false)?;
    assert_eq!(old, query(&engine, &["rev-parse", "HEAD"])?);
    fs::write(
        &patch,
        good.replace("dm/example.txt", "dm/gfx/nvn/dmsh_chain.h"),
    )?;
    c.run(&["check"], false)?;
    fs::write(&patch, good.replace("-before", "-invalid"))?;
    c.run(&["sync"], false)?;
    assert_eq!(old, query(&engine, &["rev-parse", "HEAD"])?);
    fs::write(&patch, &good)?;
    c.run(&["sync"], true)?;
    fs::write(engine.join("notes"), "local work")?;
    c.run(&["sync"], false)?;
    c.run(&["sync", "--force"], true)?;
    let kept = c
        .project
        .read_dir()?
        .filter_map(|res| res.ok())
        .find(|entry| {
            entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"feo-engine-")
        })
        .context("Missing backup")?;
    assert_eq!(fs::read_to_string(kept.path().join("notes"))?, "local work");
    sync::current(&c.project)?;
    fs::write(engine.join("dm/example.txt"), "local edit")?;
    commit(&engine, "local edit")?;
    c.run(&["sync"], false)?;
    assert_eq!(
        fs::read_to_string(engine.join("dm/example.txt"))?,
        "local edit"
    );
    Ok(())
}
#[test]
fn isolation_and_real_hook_index() -> Result<()> {
    let c = Case::new()?;
    let parent = c.source.join(".git");
    let before = query(&c.source, &["rev-parse", "HEAD"])?;
    let index = fs::read(parent.join("index"))?;
    let status = c
        .cli(&["sync"])
        .env("GIT_DIR", &parent)
        .env("GIT_INDEX_FILE", parent.join("index"))
        .env("GIT_WORK_TREE", &c.source)
        .output()?;
    ensure!(
        status.status.success(),
        "{:?}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert_eq!(before, query(&c.source, &["rev-parse", "HEAD"])?);
    assert_eq!(index, fs::read(parent.join("index"))?);
    let root = &c.project;
    fs::write(root.join("README.md"), "local docs")?;
    let base = query(root, &["rev-parse", "HEAD"])?;
    let docs = commit(root, "docs")?;
    let input = format!("refs/heads/test {docs} refs/heads/test {base}");
    hooks::pre_push(root, &input)?;
    let patch = root.join("patches/series");
    fs::write(&patch, "0001-unit.patch\n# change\n")?;
    let tip = commit(root, "series")?;
    fs::write(&patch, "# bad\n")?;
    let refs = format!("a {docs} refs/heads/a {base}\nb {tip} refs/heads/b {docs}\n");
    assert!(hooks::pre_push(root, &refs).is_err());
    hooks::pre_push(root, &input)?;
    query(root, &["add", "patches/series"])?;
    fs::write(&patch, "0001-unit.patch\n")?;
    assert!(hooks::pre_commit(root).is_err());
    query(root, &["add", "patches/series"])?;
    fs::write(root.join("patches/extra.patch"), "untracked")?;
    assert!(hooks::pre_commit(root).is_err());
    fs::remove_file(root.join("patches/extra.patch"))?;
    hooks::pre_commit(root)?;
    let input = serde_json::json!({"tool_input":{"command":"git push origin HEAD"},"cwd":root});
    let mut guard = c
        .cli(&["guard"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    guard
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())?;
    assert_eq!(guard.wait()?.code(), Some(2));
    Ok(())
}
#[test]
fn reject_symlinks_stale_links_and_dirty_states() -> Result<()> {
    let c = Case::new()?;
    let root = &c.project;
    let path = root.join("patches/0001-unit.patch");
    let data = fs::read_to_string(&path)?;
    let one = queue::key(root, &c.id, &queue::load(root)?)?;
    fs::write(&path, data.replace('\n', "\r\n"))?;
    assert_eq!(one, queue::key(root, &c.id, &queue::load(root)?)?);
    for i in 0..200 {
        let page = root.join("README.md");
        let url = format!("https://github.com/seedds/nxnative/blob/{i:040x}/docs/{i}.md");
        fs::write(&page, &url)?;
        assert!(queue::pages(root, &c.id, false).is_err());
        queue::pages(root, &c.id, true)?;
        assert!(fs::read_to_string(&page)?.contains(&c.id));
        queue::pages(root, &c.id, false)?;
        let name = root.join(format!("patches/{i}.patch"));
        symlink(&path, &name)?;
        assert!(queue::load(root).is_err());
        fs::remove_file(&name)?;
    }
    let foreign = root.join("engine");
    fs::create_dir(&foreign)?;
    fs::write(foreign.join("mine"), "untouched")?;
    c.run(&["sync"], false)?;
    c.run(&["sync", "--force"], false)?;
    assert_eq!(fs::read_to_string(foreign.join("mine"))?, "untouched");
    Ok(())
}
#[test]
fn sync_archives_without_touching_parent_hooks() -> Result<()> {
    let c = Case::new()?;
    let config = c.project.join(".git/config");
    let before = fs::read(&config)?;
    for dir in [c._tmp.path().join("archive"), c.project.join("archive")] {
        fs::create_dir_all(dir.join(".githooks"))?;
        fs::write(dir.join(".githooks/pre-push"), "")?;
        fs::create_dir(dir.join("patches"))?;
        fs::write(dir.join("patches/series"), "")?;
        fs::write(dir.join(".upstream-ref"), &c.id)?;
        output(c.cli(&["sync"]).current_dir(&dir))?;
        sync::current(&dir)?;
        assert_eq!(fs::read(&config)?, before);
    }
    Ok(())
}

#[test]
fn install_hooks_for_linked_worktrees_only() -> Result<()> {
    let c = Case::new()?;
    let linked = c._tmp.path().join("linked");
    let copied = c._tmp.path().join("copied");
    output(
        git(&c.project)
            .args(["worktree", "add", "--detach"])
            .arg(&linked),
    )?;
    fs::create_dir(&copied)?;
    fs::copy(linked.join(".git"), copied.join(".git"))?;
    for dir in [&copied, &linked] {
        fs::create_dir(dir.join(".githooks"))?;
        fs::write(dir.join(".githooks/pre-push"), "")?;
    }
    let config = c.project.join(".git/config");
    let before = fs::read(&config)?;
    sync::install_hooks(&copied)?;
    assert_eq!(fs::read(&config)?, before);
    output(c.cli(&["sync"]).current_dir(&linked))?;
    assert_eq!(
        query(
            &c.project,
            &["config", "--local", "--get", "core.hooksPath"]
        )?,
        ".githooks"
    );
    Ok(())
}

#[test]
fn install_hooks_without_overwriting_a_choice() -> Result<()> {
    let c = Case::new()?;
    let root = &c.project;
    fs::create_dir(root.join(".githooks"))?;
    fs::write(root.join(".githooks/pre-push"), "")?;
    sync::install_hooks(root)?;
    assert_eq!(
        query(root, &["config", "--get", "core.hooksPath"])?,
        ".githooks"
    );
    query(root, &["config", "--local", "core.hooksPath", "personal"])?;
    sync::install_hooks(root)?;
    assert_eq!(
        query(root, &["config", "--get", "core.hooksPath"])?,
        "personal"
    );
    Ok(())
}
#[test]
#[ignore = "200 independent fresh syncs with a local upstream"]
fn repeated_sync() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let c = Case::new()?;
    let count = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut joins = vec![];
        for worker in 0..4 {
            let case = &c;
            let done = &count;
            joins.push(scope.spawn(move || -> Result<()> {
                for i in (worker..200).step_by(4) {
                    let t = tempfile::tempdir()?;
                    let dir = t.path();
                    fs::create_dir(dir.join("patches"))?;
                    for f in [
                        "patches/0001-unit.patch",
                        "patches/series",
                        "patches/fork_settings.md",
                        ".upstream-ref",
                    ] {
                        fs::copy(case.project.join(f), dir.join(f))?;
                    }
                    fs::write(dir.join("patches/fork_settings.md"), format!("trial {i}\n"))?;
                    output(case.cli(&["sync"]).current_dir(dir))?;
                    sync::current(dir)?;
                    let settings = fs::read_to_string(dir.join("engine/docs/settings.md"))?;
                    ensure!(
                        settings.contains(&format!("trial {i}\n")),
                        "Wrong checkout in trial {i}"
                    );
                    ensure!(
                        fs::read_to_string(dir.join("engine/dm/example.txt"))? == "after\n",
                        "Patch missing"
                    );
                    done.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }));
        }
        for j in joins {
            j.join().unwrap()?;
        }
        Ok::<_, anyhow::Error>(())
    })?;
    assert_eq!(count.into_inner(), 200);
    Ok(())
}
