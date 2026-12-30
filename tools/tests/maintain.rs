//! CLI integration against private, local upstreams. No persistent Git configuration.
use anyhow::{Context, Result, ensure};
use feo_tools::{git, output, pin, query, queue};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    root: PathBuf,
    upstream: PathBuf,
    base: String,
}

fn setup(dir: &Path) -> Result<()> {
    fs::create_dir(dir)?;
    query(dir, &["init", "-q", "-b", "main"])?;
    identity(dir)
}
fn identity(dir: &Path) -> Result<()> {
    for (key, value) in [
        ("user.name", "Fixture"),
        ("user.email", "test@localhost"),
        ("commit.gpgsign", "false"),
    ] {
        query(dir, &["config", "--local", key, value])?;
    }
    Ok(())
}
fn commit(dir: &Path, subject: &str) -> Result<String> {
    query(dir, &["add", "-A"])?;
    query(dir, &["commit", "-qm", subject])?;
    query(dir, &["rev-parse", "HEAD"])
}
impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let upstream = temp.path().join("upstream");
        let root = temp.path().join("project");
        setup(&upstream)?;
        setup(&root)?;
        fs::create_dir(upstream.join("dm"))?;
        fs::create_dir(upstream.join("docs"))?;
        fs::write(upstream.join("dm/a"), "old\n")?;
        fs::write(upstream.join("dm/b"), "b\n")?;
        fs::write(upstream.join("docs/settings.md"), "settings\n")?;
        let base = commit(&upstream, "base")?;
        fs::write(upstream.join("dm/a"), "fork\n")?;
        commit(
            &upstream,
            "Fix naïve input\n\nUpstream-Status: pending\nReason: test\nIssue: example#1",
        )?;
        let patch = output(git(&upstream).args(["format-patch", "--stdout", "-1"]))?;
        query(&upstream, &["reset", "--hard", &base])?;
        fs::write(root.join(".upstream-ref"), &base)?;
        fs::create_dir(root.join("patches"))?;
        fs::write(root.join("patches/0001-unit.patch"), patch)?;
        fs::write(
            root.join("patches/series"),
            "# keep\n0001-unit.patch # one\n",
        )?;
        let link = format!("[doc](https://github.com/seedds/nxnative/blob/{base}/doc)\n");
        fs::write(root.join("README.md"), &link)?;
        fs::write(root.join("CHANGELOG.md"), &link)?;
        Ok(Self {
            temp,
            root,
            upstream,
            base,
        })
    }
    fn run(&self, args: &[&str], ok: bool) -> Result<String> {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_feo-tools"))
            .current_dir(&self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("NX2APPLE_ENGINE_URL", &self.upstream)
            .env("NX2APPLE_NO_CANDIDATES", "1")
            .env("PATCHES_TMP", self.temp.path())
            .args(args)
            .output()?;
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        ensure!(result.status.success() == ok, "{args:?}: {log}");
        Ok(log)
    }
}

#[test]
fn export_preserves_headers_and_excludes_generated_files() -> Result<()> {
    let f = Fixture::new()?;
    f.run(&["sync"], true)?;
    let eng = f.root.join("engine");
    identity(&eng)?;
    fs::write(eng.join("dm/b"), "edited\n")?;
    fs::write(eng.join("docs/settings.md"), "generated settings\n")?;
    fs::create_dir_all(eng.join("dm/ios/Sources"))?;
    fs::write(
        eng.join("dm/ios/Sources/player_env.h"),
        "generated header\n",
    )?;
    commit(&eng, "Change b2 in engine")?;
    let out = f.run(
        &["export", "--reason", "test", "--issue", "example#9"],
        true,
    )?;
    let rel = "patches/0002-change-b2-in-engine.patch";
    assert!(out.contains(rel));
    let patch = fs::read_to_string(f.root.join(rel))?;
    for field in [
        "Subject: [PATCH] Change b2 in engine",
        "Upstream-Status: pending",
        "Reason: test",
        "Issue: example#9",
        "dm/b",
    ] {
        assert!(patch.contains(field), "{field}");
    }
    for file in feo_tools::GENERATED {
        assert!(!patch.contains(file));
    }
    f.run(&["sync"], true)?;
    assert_eq!(fs::read_to_string(eng.join("dm/b"))?, "edited\n");
    assert_eq!(
        fs::read_to_string(eng.join("dm/fork_patches.txt"))?,
        "unit\nchange-b2-in-engine\n"
    );
    f.run(&["check"], true)?;
    Ok(())
}

#[test]
fn protected_change_cannot_partially_publish_a_range() -> Result<()> {
    let f = Fixture::new()?;
    f.run(&["sync"], true)?;
    let eng = f.root.join("engine");
    identity(&eng)?;
    fs::write(eng.join("dm/b"), "edited\n")?;
    commit(&eng, "valid first patch")?;
    fs::create_dir_all(eng.join("dm/gfx/nvn"))?;
    fs::write(eng.join("dm/gfx/nvn/dmsh_chain.h"), "invalid\n")?;
    commit(&eng, "protected change")?;
    let log = f.run(&["export"], false)?;
    assert!(log.contains("shader chain"));
    assert_eq!(queue::load(&f.root)?.len(), 1);
    Ok(())
}

#[test]
fn bump_dry_branch_landed_relink_and_backup() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(f.upstream.join("dm/a"), "fork\n")?;
    let next = commit(&f.upstream, "already landed")?;
    let preview = f.run(&["bump", "--dry", "--to", &next], true)?;
    assert!(preview.contains("landed upstream, dropped (1): unit"));
    assert!(preview.contains("## Candidate commits"));
    assert_eq!(pin(&f.root)?, f.base);
    assert_eq!(queue::load(&f.root)?.len(), 1);
    let updated = f.run(&["bump", "--to", "main"], true)?;
    assert!(updated.contains("## Candidate commits"));
    assert_eq!(pin(&f.root)?, next);
    assert!(queue::load(&f.root)?.is_empty());
    assert!(fs::read_to_string(f.root.join("README.md"))?.contains(&next));
    assert!(fs::read_to_string(f.root.join("CHANGELOG.md"))?.contains(&f.base));
    let backup = f
        .root
        .join(".git")
        .read_dir()?
        .filter_map(Result::ok)
        .find(|entry| entry.path().join("patches/0001-unit.patch").is_file())
        .context("Missing queue backup")?;
    assert_eq!(pin(&backup.path())?, f.base);
    f.run(&["sync"], true)?;
    assert_eq!(
        fs::read_to_string(f.root.join("engine/dm/fork_patches.txt"))?,
        ""
    );
    Ok(())
}

#[test]
fn conflict_is_recoverable_and_refresh_matches_decoded_subject() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(f.upstream.join("dm/a"), "new upstream\n")?;
    let next = commit(&f.upstream, "conflicting upstream")?;
    f.run(&["bump", "--dry", "--to", &next], false)?;
    let log = f.run(&["bump", "--to", &next], false)?;
    assert!(
        log.contains("0001-unit.patch") && log.contains("Reason: test"),
        "{log}"
    );
    assert_eq!(pin(&f.root)?, f.base);
    let work = f
        .temp
        .path()
        .read_dir()?
        .filter_map(Result::ok)
        .find(|e| e.path().join(".git/rebase-apply").is_dir())
        .context("No recoverable conflict")?
        .path();
    let dir = work.to_str().unwrap();
    f.run(&["refresh", dir, "--to", &next], false)?;
    fs::write(work.join("dm/a"), "resolved\n")?;
    query(&work, &["add", "dm/a"])?;
    query(&work, &["am", "--continue"])?;
    f.run(&["refresh", dir, "--to", &next[..12]], true)?;
    assert_eq!(pin(&f.root)?, next);
    f.run(&["sync"], true)?;
    assert_eq!(
        fs::read_to_string(f.root.join("engine/dm/a"))?,
        "resolved\n"
    );
    Ok(())
}
