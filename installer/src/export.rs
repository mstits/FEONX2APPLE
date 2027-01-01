//! Materialize a clean player tree from the pinned Git objects. Never copy
//! worktree files or run checkout filters, and never mutate the engine index.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Seek, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

// A fresh sync can have different commit dates and HEAD IDs, but the same
// tree. Pin its selected paths/modes and the raw cat-file --batch stream too.
const TREE: &str = "d1a801ab9e7da6daa3d8dbb6fd894e411bedbc6b";
const LIST: &str = "3fcff8684956e13043ff1a2705b5e72d3abb9bce939628268458e905d51ade29";
const BLOBS: &str = "26a25ece208c69ee68f44988396195e816e5759453f46d0eb63d8a44729e0e9b";
const DATE: &str = "2026-12-30T12:38:05Z";

fn git() -> Command {
    let mut cmd = Command::new("/usr/bin/git");
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "--no-replace-objects",
            "--no-optional-locks",
            "-C",
            "engine",
            "-c",
            "core.fsmonitor=false",
        ]);
    cmd
}

fn query(args: &[&str]) -> Result<String> {
    let out = git().args(args).output()?;
    ensure!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn regular(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Invalid file {}",
        path.display()
    );
    Ok(fs::read_to_string(path)?.replace("\r\n", "\n"))
}

// Same LF normalization and ordering as the pinned engine stamp.
fn stamp(pin: &str) -> Result<String> {
    let patches = Path::new("patches");
    let mut key = format!("pin {pin}\n");
    for line in regular(&patches.join("series"))?.lines() {
        let name = line.split('#').next().unwrap().trim();
        if name.is_empty() {
            continue;
        }
        ensure!(
            name.ends_with(".patch") && !name.contains('/'),
            "Invalid patch name"
        );
        let hash = crate::hash(regular(&patches.join(name))?.as_bytes());
        key.push_str(&format!("patch {name}\n{hash}\n"));
    }
    let hash = crate::hash(regular(&patches.join("fork_env_switches.tsv"))?.as_bytes());
    key.push_str(&format!("switches {hash}\n"));
    Ok(crate::hash(key.as_bytes()))
}

fn verify() -> Result<&'static str> {
    for dir in ["engine", "engine/.git", "patches"] {
        ensure!(
            Path::new(dir).symlink_metadata()?.is_dir(),
            "Invalid {dir} directory"
        );
    }
    let (pin, id) = crate::ID
        .trim()
        .split_once('-')
        .context("Invalid engine ID")?;
    let key = stamp(pin)?;
    ensure!(
        regular(Path::new(".upstream-ref"))?.trim() == pin && &key[..12] == id,
        "Engine pin or patch queue changed"
    );
    let head = query(&["rev-parse", "--verify", "HEAD"])?;
    ensure!(
        regular(Path::new("engine/.git/nx2apple-stamp"))?
            == format!("nx2apple-engine 1\npin {pin}\nkey {key}\nhead {head}"),
        "Stale engine checkout"
    );
    ensure!(
        query(&["rev-parse", "--verify", "HEAD^{tree}"])?.trim() == TREE,
        "Unexpected engine tree"
    );
    ensure!(
        query(&["status", "--porcelain=v1", "--untracked-files=normal"])?.is_empty(),
        "Engine checkout has local changes"
    );
    ensure!(
        query(&["show", "-s", "--format=%ct", pin])?.trim() == "1798634285",
        "Unexpected upstream date"
    );
    Ok(pin)
}

fn create(dest: &Path, data: &[u8], mode: u32) -> Result<()> {
    let mut f = fs::File::create_new(dest)?;
    f.write_all(data)?;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn mac_input(name: &str) -> bool {
    // The Rust translator replaces both the managed build and the upstream
    // executable. Preserve the original licensing and attribution files.
    if let Some(file) = name.strip_prefix("dm/third_party/ryujinx/") {
        return matches!(
            file,
            "LICENSE.txt" | "README.md" | "src/Spv.Generator/LICENSE"
        );
    }
    if name.starts_with("dm/gfx/tools/dmsh_xlate/")
        || name == "dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"
        || name == "dm/tools/native_tools.sh"
    {
        return false;
    }
    if name.starts_with("dm/ios/") {
        // Mac GL and Vulkan tools import this module. Its bytes also
        // participate in the shader chain ID checked by the host.
        return name == "dm/ios/tools/ios_metal.py";
    }
    // The comparison harnesses read upstream tests from the pinned checkout.
    // The parser fuzz corpus and harnesses are inputs to tools/tests.
    // ampere_orin records and compares Linux GPU fixtures for gfx/tests.
    // The Mac shader chain uses dmsh_ampere.py, outside that directory.
    if name.starts_with("dm/tools/tests/")
        || name.starts_with("dm/tools/fuzz/")
        || name.starts_with("dm/gfx/tools/ampere_orin/")
    {
        return false;
    }
    if let Some(fixture) = name.strip_prefix("dm/host/tests/") {
        return matches!(
            fixture,
            "t_motion.c"
                | "t_stick_deadzone.c"
                | "t_front_present.c"
                | "t_game_profile.c"
                | "t_fs.c"
                | "t_fs_stub.c"
                | "t_fs_case.c"
                | "t_audio.c"
                | "audio_input_platform_stub.c"
                | "Makefile"
                | "t_audio_live.c"
        );
    }
    if let Some(fixture) = name.strip_prefix("dm/gfx/tests/") {
        return matches!(
            fixture,
            "t_sparse_layout.c" | "Makefile" | "nvn_replay.m" | "t_host_stubs.c"
        );
    }
    !matches!(
        name,
        "dm/mac/Launcher.swift"
            | "dm/mac/launcher.c"
            | "dm/mac/pack_app.py"
            | "dm/tools/gen_arm32_bridges.py"
            | "dm/gfx/tools/host_msl.py"
            | "dm/host/audio_input_ios.m"
            | "dm/host/ios_audio_session.h"
            | "scripts/push_romfs.sh"
            | "scripts/check_ci.py"
            | "dm/tools/coverage_report.py"
            | "dm/tools/docs_games.py"
            // The Mac driver only prepares unencrypted inputs. Keep the
            // extractor's third-party notices in the installed tree.
            | "dm/tools/nx_extract/Program.cs"
            | "dm/tools/nx_extract/nx_extract.csproj"
            | "dm/tools/nx_extract_bin/nx_extract"
            | "dm/tools/issue_areas.py"
            | "dm/tools/lint_c.py"
            | "dm/tools/lint_c_baseline.tsv"
            | "dm/tools/lint_python.py"
            | "dm/tools/lint_python_baseline.tsv"
            | "dm/tools/pr_areas.py"
            | "dm/tools/run_tool_tests.py"
            | "dm/tools/triage_report.py"
            | "docs/images/nier-iphone17-pro-max-bunker-gameplay.png"
    )
}

fn extract<'a>(
    tree: &Path,
    entries: &[(&'a str, &str, u32)],
    mut stream: impl BufRead,
    expected_digest: &str,
) -> Result<Vec<&'a str>> {
    let mut digest = Sha256::new();
    let mut buf = Vec::new();
    let mut names = Vec::with_capacity(entries.len());
    for &(name, oid, mode) in entries {
        buf.clear();
        stream.by_ref().take(128).read_until(b'\n', &mut buf)?;
        digest.update(&buf);
        let header = std::str::from_utf8(&buf)?;
        let size: usize = header
            .strip_prefix(oid)
            .and_then(|s| s.strip_prefix(" blob "))
            .and_then(|s| s.strip_suffix('\n'))
            .context("Unexpected object header")?
            .parse()?;
        ensure!(size <= 16 * 1024 * 1024, "Oversized engine file {name}");
        buf.resize(size + 1, 0);
        stream.read_exact(&mut buf)?;
        ensure!(buf[size] == b'\n', "Missing object delimiter");
        digest.update(&buf);
        // Verify every pinned object, even those omitted from the Mac tree.
        if !mac_input(name) {
            continue;
        }
        let dest = tree.join(name);
        fs::create_dir_all(dest.parent().unwrap())?;
        create(&dest, &buf[..size], mode)?;
        names.push(name);
    }
    ensure!(
        stream.fill_buf()?.is_empty(),
        "Unexpected extra Git objects"
    );
    let mut hash = String::new();
    for byte in digest.finalize() {
        use std::fmt::Write;
        write!(hash, "{byte:02x}")?;
    }
    ensure!(hash == expected_digest, "Unexpected engine object data");
    Ok(names)
}

/// The caller owns this empty staging directory and discards it on failure.
pub fn export(tree: &Path) -> Result<()> {
    ensure!(
        tree.symlink_metadata()?.is_dir() && tree.read_dir()?.next().is_none(),
        "Expected an empty engine staging directory"
    );
    let pin = verify()?;
    let listing = query(&[
        "ls-tree",
        "-rz",
        TREE,
        "--",
        "dm",
        "scripts",
        "docs",
        "ref",
        "AGENTS.md",
        "LICENSE",
    ])?;
    ensure!(
        crate::hash(listing.as_bytes()) == LIST,
        "Unexpected engine paths or modes"
    );
    // File-backed input avoids filling the subprocess pipe while Git writes
    // the first batches of objects. Only one blob at a time lives in memory.
    let mut ids = tempfile::tempfile()?;
    let mut entries = Vec::new();
    for row in listing.split_terminator('\0') {
        let (object, name) = row.split_once('\t').context("Invalid tree entry")?;
        let (mode, oid) = object.split_once(" blob ").context("Expected a blob")?;
        ensure!(
            name.split('/')
                .all(|s| !matches!(s, "" | "." | ".." | ".git")),
            "Unsafe engine path"
        );
        let mode = match mode {
            "100755" => 0o755,
            "100644" => 0o644,
            _ => anyhow::bail!("Unsupported file type at {name}"),
        };
        writeln!(ids, "{oid}")?;
        entries.push((name, oid, mode));
    }
    ids.rewind()?;
    let mut proc = git()
        .args(["cat-file", "--batch"])
        .stdin(ids)
        .stdout(Stdio::piped())
        .spawn()?;
    let result = extract(
        tree,
        &entries,
        BufReader::new(proc.stdout.take().unwrap()),
        BLOBS,
    );
    let status = proc.wait()?;
    let names = result?;
    ensure!(status.success(), "git cat-file failed: {status}");
    write_manifest(tree, pin, names)
}

fn write_manifest(tree: &Path, pin: &str, mut names: Vec<&str>) -> Result<()> {
    ensure!(
        names.contains(&"dm/fork_patches.txt"),
        "Missing fork patch list"
    );
    for (name, value) in [
        (".upstream-ref", pin),
        (".upstream-date", DATE),
        (".engine-id", crate::ID.trim()),
    ] {
        create(&tree.join(name), format!("{value}\n").as_bytes(), 0o644)?;
        names.push(name);
    }
    names.sort_unstable();
    create(
        &tree.join(".engine-files"),
        (names.join("\n") + "\n").as_bytes(),
        0o644,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_export_and_manifest_preserve_shader_inputs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let tree = temp.path();
        let omitted = [
            "dm/gfx/tools/dmsh_xlate/Program.cs",
            "dm/gfx/tools/dmsh_xlate/dmsh_xlate.csproj",
            "dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate",
            "dm/third_party/ryujinx/src/Test.cs",
            "dm/third_party/ryujinx/Directory.Build.props",
            "dm/tools/native_tools.sh",
            "dm/mac/Launcher.swift",
            "dm/mac/launcher.c",
            "dm/mac/pack_app.py",
            "dm/tools/gen_arm32_bridges.py",
            "dm/gfx/tools/host_msl.py",
            "dm/tools/lint_python.py",
            "dm/tools/nx_extract/Program.cs",
            "dm/tools/nx_extract/nx_extract.csproj",
            "dm/tools/nx_extract_bin/nx_extract",
            "dm/tools/tests/test_ci.py",
            "dm/tools/fuzz/fuzz_shader_split.py",
            "dm/tools/fuzz/corpus/romfs/magic-only.img",
            "dm/gfx/tools/ampere_orin/compare.py",
            "dm/gfx/tests/t_unrelated.c",
            "dm/host/tests/t_unrelated.c",
            "dm/host/audio_input_ios.m",
            "dm/host/ios_audio_session.h",
            "dm/ios/Sources/Launcher.swift",
            "dm/ios/Sources/main.m",
            "dm/ios/framework/ShellGlue.m",
            "dm/ios/project.yml",
            "dm/ios/tests/duo/Tests/Menu.swift",
            "dm/ios/tests/test_pack_ipa.py",
            "dm/ios/tools/build_ipa.sh",
            "dm/ios/tools/pack_ipa.py",
            "dm/ios/tools/xcode_projects.py",
            "dm/tools/tests/test_uepak_iostore.py",
            "dm/tools/tests/test_ipa_tables.py",
            "dm/tools/tests/test_nsp_nup.py",
            "docs/images/nier-iphone17-pro-max-bunker-gameplay.png",
            "scripts/push_romfs.sh",
        ];
        let kept = [
            "dm/gfx/tools/dmsh_xlate_bin/THIRD-PARTY-NOTICES.txt",
            "dm/third_party/ryujinx/LICENSE.txt",
            "dm/third_party/ryujinx/src/Spv.Generator/LICENSE",
            "dm/fork_patches.txt",
            "dm/gfx/tools/dmsh_ampere.py",
            "dm/host/audio_input_mac.m",
            "dm/ios/tools/ios_metal.py",
            "dm/mac/min_os.mk",
            "dm/tools/nx_extract_bin/THIRD-PARTY-NOTICES.txt",
            "scripts/build_ipa_from_nsp.py",
        ];
        let entries: Vec<_> = omitted
            .into_iter()
            .chain(kept)
            .map(|path| (path, "abc", 0o644))
            .collect();
        let blobs = b"abc blob 1\nx\n".repeat(entries.len());
        let names = extract(tree, &entries, blobs.as_slice(), &crate::hash(&blobs))?;
        assert_eq!(names, kept);
        write_manifest(tree, "test", names)?;
        for path in kept {
            assert!(tree.join(path).is_file(), "{path}");
        }
        for path in omitted {
            assert!(!tree.join(path).try_exists()?, "{path}");
        }
        assert_eq!(
            fs::read_to_string(tree.join(".engine-files"))?,
            concat!(
                ".engine-id\n.upstream-date\n.upstream-ref\ndm/fork_patches.txt\n",
                "dm/gfx/tools/dmsh_ampere.py\n",
                "dm/gfx/tools/dmsh_xlate_bin/THIRD-PARTY-NOTICES.txt\n",
                "dm/host/audio_input_mac.m\ndm/ios/tools/ios_metal.py\ndm/mac/min_os.mk\n",
                "dm/third_party/ryujinx/LICENSE.txt\ndm/third_party/ryujinx/src/Spv.Generator/LICENSE\n",
                "dm/tools/nx_extract_bin/THIRD-PARTY-NOTICES.txt\n",
                "scripts/build_ipa_from_nsp.py\n"
            )
        );
        Ok(())
    }

    #[test]
    fn omitted_blobs_are_still_verified() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dirs = [
            "dm/ios/Sources",
            "dm/ios/framework",
            "dm/ios/tests/duo",
            "dm/ios/tools",
            "dm/tools/fuzz",
            "dm/tools/fuzz/corpus",
            "dm/gfx/tools/ampere_orin",
        ];
        for n in 1..=200 * dirs.len() {
            let name = format!("{}/fixture-{n}", dirs[n % dirs.len()]);
            let entries = [(name.as_str(), "abc", 0o644)];
            let mut blob = format!("abc blob {n}\n{}\n", "x".repeat(n)).into_bytes();
            let expected = crate::hash(&blob);
            assert!(extract(temp.path(), &entries, blob.as_slice(), &expected)?.is_empty());
            let start = blob.len() - n - 1;
            let offset = [0, n / 2, n - 1][n % 3];
            blob[start + offset] ^= 1;
            let result = extract(temp.path(), &entries, blob.as_slice(), &expected);
            assert_eq!(
                result.unwrap_err().to_string(),
                "Unexpected engine object data"
            );
        }
        assert!(temp.path().read_dir()?.next().is_none());
        Ok(())
    }
}
