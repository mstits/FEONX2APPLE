//! Invoke the real packer in an isolated layout. Inert files stand in for
//! modules, RomFS and shader data. Never run anything from a packaged app.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Instant,
};
use tempfile::TempDir;

const APP: &str = "Two Programs.app";
const SECOND: &str = "1\tsecond/modules\tsecond/romfs\tsecond/vk\tsecond/tables\tsecond/html";
const PAYLOAD: &str = "PlugIns/GameData1.bundle/Contents/Resources/p1/romfs/fixture.txt";
const SETTINGS: &str = r#"{"settings":[{"env":"DM_LANG","default":"en-US"}]}"#;

struct Case {
    temp: TempDir,
    app: PathBuf,
    key: PathBuf,
}

impl Case {
    fn new() -> Result<Self> {
        let temp = tempfile::Builder::new()
            .prefix("feo-pack-")
            .tempdir_in("/private/tmp")?;
        let root = temp.path();
        for dir in [
            "dm/mac",
            "host",
            "home",
            "tmp",
            "fonts",
            "first/b-synthetic",
            "second/vk",
            "first/modules",
            "first/romfs",
            "first/tables",
            "second/modules",
            "second/romfs",
            "second/tables",
            "second/html",
        ] {
            fs::create_dir_all(root.join(dir))?;
        }
        // Cargo's packer and test binaries are already arm64 Mach-O files.
        // Use copies as signing fixtures without requiring an installed host.
        let pack = env!("CARGO_BIN_EXE_feo-pack");
        fs::copy(pack, root.join("dm/mac/feo-pack"))?;
        fs::copy(pack, root.join("dm/mac/feo-runner"))?;
        fs::copy(std::env::current_exe()?, root.join("host/dmhost"))?;
        fs::write(root.join("dm/mac/mac_menu_l10n.json"), "{}")?;
        fs::write(root.join("dm/fork_patches.txt"), "synthetic\n")?;
        fs::write(root.join("settings.json"), SETTINGS)?;
        let mut profile = String::new();
        for (i, folder) in ["first", "second"].into_iter().enumerate() {
            let base = root.join(folder);
            fs::write(base.join("modules/main.patched.bin"), folder)?;
            fs::write(base.join("modules/main.fixups.tsv"), "# synthetic\n")?;
            fs::write(base.join("romfs/fixture.txt"), folder)?;
            fs::write(base.join("tables/shader_map.tsv"), "key\tlabel\n")?;
            profile.push_str(&format!("[program {i}]\nid\t010000000000000{i}\ntitle_id\t010000000000000{i}\n\
                                       program_id\t0x010000000000000{i}\nname\t{folder}\nmodules\tmain\n"));
        }
        fs::write(root.join("host/game_profile.tsv"), profile)?;
        fs::write(root.join("first/b-synthetic/runtime.metallib"), b"inert")?;
        fs::write(root.join("first/b-synthetic/build.metal"), b"omit")?;
        fs::write(root.join("second/vk/runtime.metallib"), b"secondary")?;
        fs::write(root.join("second/html/index.html"), "fixture")?;
        let app = root.join(APP);
        let key = app.with_extension("app.key");
        Ok(Self { temp, app, key })
    }

    fn command(&self, exe: impl AsRef<Path>) -> Command {
        let root = self.temp.path();
        let mut cmd = Command::new(exe.as_ref());
        cmd.env_clear()
            .current_dir(root)
            .stdin(Stdio::null())
            .env("HOME", root.join("home"))
            .env("CFFIXED_USER_HOME", root.join("home"))
            .env("LANG", "en_US.UTF-8")
            .env("TMPDIR", root.join("tmp"))
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        cmd
    }

    fn invoke(&self, extra: &[&str], success: bool) -> Result<String> {
        let Output {
            status,
            stdout,
            stderr,
        } = self
            .command(self.temp.path().join("dm/mac/feo-pack"))
            .args([
                APP,
                "--host",
                "host/dmhost",
                "--patched",
                "first/modules",
                "--romfs",
                "first/romfs",
                "--msl",
                "first/b-synthetic",
                "--tables",
                "first/tables",
                "--font",
                "fonts",
                "--marker",
                "fixture.txt",
                "--settings",
                "settings.json",
                "--program",
                SECOND,
                "--title-id",
                "0100000000000000",
                "--name",
                "Two Programs",
                "--bundle-id",
                "org.example.feonx.twoprogram",
                "--sign",
                "-",
            ])
            .args(extra)
            .output()?;
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        ensure!(
            status.code().is_some() && status.success() == success,
            "Unexpected packer status {status}: {log}"
        );
        Ok(log)
    }

    fn verify(&self) -> Result<()> {
        let check = self
            .command("/usr/bin/codesign")
            .args(["--verify", "--strict", "--deep"])
            .arg(&self.app)
            .output()?;
        ensure!(
            check.status.success(),
            "Invalid app signature: {}",
            String::from_utf8_lossy(&check.stderr)
        );
        let detail = self
            .command("/usr/bin/codesign")
            .arg("-dv")
            .arg(&self.app)
            .output()?;
        ensure!(
            detail.status.success()
                && String::from_utf8_lossy(&detail.stderr).contains("Signature=adhoc"),
            "Missing ad hoc seal"
        );
        Ok(())
    }

    fn contents(&self, relative: &str) -> PathBuf {
        self.app.join("Contents").join(relative)
    }

    fn programs(&self) -> Result<()> {
        let info = plist::Value::from_file(self.contents("Info.plist"))?;
        let info = info.as_dictionary().context("Missing bundle metadata")?;
        assert_eq!(info["CFBundleExecutable"].as_string(), Some("nxnative"));
        assert_eq!(info["DMChain"].as_string(), Some("synthetic"));
        assert_eq!(info["DMTitleID"].as_string(), Some("0100000000000000"));
        assert_eq!(
            fs::read(self.contents("Resources/dm/main.patched.bin"))?,
            b"first"
        );
        assert_eq!(
            fs::read(self.contents("Resources/dm/p1/main.patched.bin"))?,
            b"second"
        );
        assert_eq!(fs::read(self.contents(PAYLOAD))?, b"second");
        let table = fs::read_to_string(self.contents("Resources/dm/programs.tsv"))?;
        let rows = table
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 2);
        for (index, row) in rows.iter().enumerate() {
            let fields = row.split('\t').collect::<Vec<_>>();
            assert_eq!(fields[0], index.to_string());
            assert!(fields.contains(&"exe=@C@/MacOS/dmhost") && fields.contains(&"cwd=@S@"));
            let expected = if index == 0 {
                [
                    "arg=@R@/dm",
                    "DM_ROMFS=@C@/PlugIns/GameData.bundle/Contents/Resources/romfs",
                    "DM_MSL_DIR=@C@/PlugIns/ShaderLibraries.bundle/Contents/Resources/msl",
                    "DM_NVN_SHMAP=@R@/dm/shader_map.tsv",
                ]
            } else {
                assert!(
                    fields.contains(&"DM_PROGRAM=1") && fields.contains(&"DM_HTML=@R@/p1/html")
                );
                [
                    "arg=@R@/dm/p1",
                    "DM_ROMFS=@C@/PlugIns/GameData1.bundle/Contents/Resources/p1/romfs",
                    "DM_MSL_DIR=@C@/PlugIns/ShaderLibraries.bundle/Contents/Resources/msl/p1",
                    "DM_NVN_SHMAP=@R@/dm/p1/shader_map.tsv",
                ]
            };
            for field in expected {
                assert!(fields.contains(&field), "Missing field {field} in {row}");
            }
        }
        let shaders = self.contents("PlugIns/ShaderLibraries.bundle/Contents/Resources/msl");
        let image = fs::read(shaders.join("b-synthetic.img"))?;
        assert!(image.starts_with(b"DMROMFS1"));
        assert!(!image.windows(11).any(|s| s == b"build.metal"));
        assert_eq!(
            fs::read(shaders.join("p1/vk/runtime.metallib"))?,
            b"secondary"
        );
        assert_eq!(
            fs::read(self.contents("Resources/p1/html/index.html"))?,
            "fixture".as_bytes()
        );
        Ok(())
    }

    fn identity(&self) -> Result<[u64; 4]> {
        Ok([
            self.app.metadata()?.ino(),
            self.contents("MacOS/nxnative").metadata()?.ino(),
            self.contents(PAYLOAD).metadata()?.ino(),
            self.key.metadata()?.ino(),
        ])
    }
}

#[test]
fn two_programs_reuse_then_refresh() -> Result<()> {
    let case = Case::new()?;
    let first = case.invoke(&[], true)?;
    assert!(!first.contains("reused"));
    case.verify()?;
    case.programs()?;
    let original = case.identity()?;
    let key = fs::read(&case.key)?;
    let mut times = Vec::new();
    for i in 0..200 {
        let start = Instant::now();
        let log = case.invoke(&[], true)?;
        times.push(start.elapsed());
        ensure!(
            log.contains("reused (inputs unchanged)") && !log.contains("step: signing"),
            "Request {i} rebuilt unchanged inputs: {log}"
        );
        assert_eq!(case.identity()?, original, "Request {i} replaced files");
        assert_eq!(fs::read(&case.key)?, key);
    }
    case.verify()?;
    times.sort_unstable();
    println!(
        "200 warm requests preserved the signed app and cache, median {:.2} ms",
        times[100].as_secs_f64() * 1e3
    );

    // Same size, changed secondary input. A cache keyed only to program zero
    // would incorrectly skip this rebuild.
    fs::write(case.temp.path().join("second/romfs/fixture.txt"), "edited")?;
    assert!(!case.invoke(&[], true)?.contains("reused"));
    assert_ne!(case.identity()?, original);
    assert_ne!(fs::read(&case.key)?, key);
    assert_eq!(fs::read(case.contents(PAYLOAD))?, b"edited");
    case.verify()?;
    assert!(case.invoke(&[], true)?.contains("reused"));
    // A modified signed resource cannot be reused, even with identical inputs.
    fs::write(case.contents(PAYLOAD), "broken")?;
    assert!(!case.invoke(&[], true)?.contains("reused"));
    assert_eq!(fs::read(case.contents(PAYLOAD))?, b"edited");
    case.verify()
}

#[test]
fn failed_repackage_retains_original_bundle_and_cache() -> Result<()> {
    let case = Case::new()?;
    case.invoke(&[], true)?;
    let original = case.identity()?;
    let key = fs::read(&case.key)?;
    let preserved = || -> Result<()> {
        assert_eq!(case.identity()?, original);
        assert_eq!(fs::read(&case.key)?, key);
        case.verify()?;
        case.programs()?;
        for item in case.temp.path().read_dir()? {
            assert!(
                !item?
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(b".feo-stage-")
            );
        }
        Ok(())
    };
    // Early validation, exclusive destination lock, and failed metadata creation.
    case.invoke(&["--program", SECOND], false)?;
    preserved()?;
    let lock = fs::File::open(case.app.with_extension("app.feo-lock"))?;
    lock.try_lock()?;
    case.invoke(&[], false)?;
    drop(lock);
    preserved()?;
    fs::write(case.temp.path().join("settings.json"), "{}")?;
    let log = case.invoke(&[], false)?;
    assert!(
        log.contains("assembling") && log.contains("Missing launcher settings"),
        "{log}"
    );
    preserved()?;

    // A name longer than Darwin permits fails the final cache rename. The
    // signed replacement has already been assembled and must be rolled back.
    fs::write(case.temp.path().join("settings.json"), SETTINGS)?;
    let invalid_key = format!("{}.key", "a".repeat(300));
    let failed = case.invoke(&["--version", "2.0", "--key", &invalid_key], false)?;
    assert!(failed.contains("step: signing"), "{failed}");
    preserved()
}
