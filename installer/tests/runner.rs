// SPDX-License-Identifier: MIT
//! Exercise the installed launcher's actual exec transition into a private
//! assertion binary. No game host or real app bundle runs during this test.
#![cfg(target_os = "macos")]

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

// This child verifies what reaches the host after exec, including values that
// cannot be checked with --check-launch. Its two output streams must be logged.
const PROBE: &str = r#"
use std::{env, fs, path::PathBuf};
fn var(key: &str) -> String {
    env::var(key).unwrap_or_else(|_| panic!("missing {key}"))
}
fn path(key: &str) -> PathBuf {
    PathBuf::from(var(key))
}
fn main() {
    let id = var("TEST_TITLE");
    let n: usize = var("TEST_TRIAL").parse().unwrap();
    let home = path("HOME");
    let exe = env::current_exe().unwrap();
    let contents = exe.ancestors().nth(2).unwrap();
    let res = contents.join("Resources");
    let dm = res.join("dm");
    let sup = home.join("Library/Application Support/nxnative").join(&id);
    let save = path("TEST_SAVE");
    assert_eq!(path("CFFIXED_USER_HOME"), home);
    assert_eq!(
        env::args_os().collect::<Vec<_>>(),
        [exe.as_os_str(), dm.as_os_str()]
    );
    assert_eq!(env::current_dir().unwrap(), sup);
    for (key, expected) in [
        ("DM_ROOT", sup.clone()),
        ("DM_SAVE", save.clone()),
        ("DM_TEMP", sup.join("temp")),
        ("DM_SYSTEM_DIR", sup.with_file_name("system")),
        ("DM_ALBUM_DIR", home.join("Pictures/nxnative").join(&id)),
        ("DM_PROGRAMS", sup.join("programs.tsv")),
        (
            "DM_ROMFS",
            if n.is_multiple_of(2) {
                contents.join("PlugIns/GameData.bundle/Contents/Resources/romfs.img")
            } else {
                res.join("romfs")
            },
        ),
        ("DM_MSL_DIR", res.join("msl")),
        ("DM_HTML", res.join("html")),
        ("DM_NVN_SHMAP", dm.join("shader_map.tsv")),
        ("DM_CONTROL_NACP", res.join("control.nacp")),
        ("DM_NVN_MISSING_KEYS", sup.join("shader_missing.txt")),
        ("DM_FONT_DIR", dm.join("font")),
    ] {
        assert_eq!(path(key), expected, "{key}");
    }
    for (key, expected) in [
        ("DM_AUDIO", "0"),
        ("DM_WINDOW", "0"),
        ("DM_MIC", "0"),
        ("DM_LANG", if n.is_multiple_of(2) { "en" } else { "fr" }),
        ("DM_TEST_LAUNCH", "launch"),
        ("DM_TEST_USER", "user"),
        ("DM_TEST_BUNDLE", "bundle"),
        ("DM_TEST_DEFAULT", "default"),
        ("DM_ENV_FILE_KEYS", "DM_TEST_USER DM_TEST_BUNDLE"),
    ] {
        assert_eq!(var(key), expected, "{key}");
    }
    let keys = var("DM_ENV_LAUNCH_KEYS");
    assert!(keys.split_whitespace().any(|x| x == "DM_TEST_LAUNCH"));
    assert!(!keys.contains("DM_TEST_USER"));
    assert!(!keys.contains("DM_NVN_RUNTIME"));
    for key in [
        "DM_NVN_RUNTIME_PYTHON",
        "DM_NVN_RUNTIME_COMPILER",
        "DM_unsafe",
    ] {
        assert!(env::var_os(key).is_none(), "{key}");
    }
    let layers = env::split_paths(&path("DM_ROMFS_OVERLAY")).collect::<Vec<_>>();
    assert_eq!(
        layers,
        [
            home.join("override"),
            res.join("mods/Alpha"),
            res.join("mods/Zulu")
        ]
    );
    let file = fs::read_to_string(sup.join("programs.tsv")).unwrap();
    assert_eq!(
        file,
        format!(
            "{}\tdemo\t{}/dm\t{}/Resources\t{}/temp\n",
            id,
            res.display(),
            contents.display(),
            sup.display()
        )
    );
    assert!(sup.join("temp").is_dir());
    assert!(save.is_dir() && save.starts_with(home.parent().unwrap()));
    if n == 0 {
        // Challenge the title lock from a separate process while this host
        // is still alive. It must survive the launcher's exec transition.
        let denied = std::process::Command::new(exe.with_file_name("feo-runner"))
            .env_clear()
            .env("HOME", &home)
            .env("CFFIXED_USER_HOME", &home)
            .env("TMPDIR", path("TMPDIR"))
            .env("DM_MIC", "0")
            .env("DM_AUDIO", "0")
            .env("DM_WINDOW", "0")
            .env("DM_SAVED_CHOICES", "0")
            .output()
            .unwrap();
        assert!(!denied.status.success());
        assert!(String::from_utf8_lossy(&denied.stderr).contains("Another game session"));
    }
    let token = save.join("sentinel");
    if n >= 4 {
        assert_eq!(
            fs::read_to_string(&token).unwrap(),
            format!("{id} {}", n - 4)
        );
    } else {
        assert!(!token.exists());
    }
    fs::write(token, format!("{id} {n}")).unwrap();
    println!("{} {id} {n}", std::process::id());
    eprintln!("verified");
}
"#;

fn isolated(bin: &Path, root: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(root)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("CFFIXED_USER_HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn compile_probe(root: &Path) -> Result<()> {
    fs::write(root.join("probe.rs"), PROBE)?;
    let rustc = Path::new(env!("CARGO")).with_file_name("rustc");
    let out = isolated(&rustc, root)
        .args(["--edition=2024", "probe.rs", "-o", "probe"])
        .output()?;
    ensure!(
        out.status.success(),
        "Failed to compile probe using {rustc:?}. {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

struct Title {
    id: String,
    runner: PathBuf,
    save: PathBuf,
    sup: PathBuf,
    previous: String,
}

impl Title {
    fn create(root: &Path, index: usize, runner: &Path) -> Result<Self> {
        let id = format!("010000000000{index:04X}");
        let library = root.join("Synthetic Library");
        let contents = library.join(format!("Demo {index}.app/Contents"));
        let mac = contents.join("MacOS");
        let res = contents.join("Resources");
        let dm = res.join("dm");
        let sup = root
            .join("home/Library/Application Support/nxnative")
            .join(&id);
        for dir in [&mac, &dm, &sup] {
            fs::create_dir_all(dir)?;
        }
        for name in ["html", "mods/Zulu", "mods/.ignored", "mods/Alpha"] {
            fs::create_dir_all(res.join(name))?;
        }
        let launch = mac.join("feo-runner");
        fs::copy(runner, &launch)?;
        fs::copy(root.join("probe"), mac.join("dmhost"))?;
        fs::write(
            contents.join("Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>feo-runner</string>
<key>CFBundleIdentifier</key><string>org.example.feotest.t{id}</string>
<key>CFBundleName</key><string>Demo</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
<key>DMTitleID</key><string>{id}</string>
<key>DMLanguage</key><string>fr</string>
<key>DMModuleFiles</key><array><string>main</string></array>
<key>DMRomfsMarker</key><string>data/marker</string>
</dict></plist>"#
            ),
        )?;
        for name in ["main", "shader_map.tsv"] {
            fs::write(dm.join(name), b"synthetic")?;
        }
        fs::write(res.join("control.nacp"), b"synthetic")?;
        fs::write(
            res.join("game_profile.tsv"),
            format!(
                "[program 0]\nid\t{id}\ntitle_id\t{id}\nprogram_id\t0x{id}\nname\tfixture\nmodules\tmain\n"
            ),
        )?;
        fs::write(
            dm.join("programs.tsv"),
            format!("{id}\tdemo\t@R@/dm\t@C@/Resources\t@S@/temp\n"),
        )?;
        fs::write(
            dm.join("launcher.json"),
            r#"{"settings":[
            {"env":"DM_TEST_DEFAULT","kind":"toggle","default":"default"},
            {"env":"DM_TEST_LAUNCH","kind":"toggle","default":"ignored"},
            {"env":"DM_TEST_USER","kind":"toggle","default":"ignored"},
            {"env":"DM_TEST_BUNDLE","kind":"toggle","default":"ignored"}]}"#,
        )?;
        fs::write(
            dm.join("env.txt"),
            "DM_TEST_USER=ignored\nDM_TEST_BUNDLE=bundle\nDM_NVN_RUNTIME_COMPILER=blocked\n",
        )?;
        fs::write(
            sup.join("env.txt"),
            "DM_TEST_LAUNCH=ignored\nDM_TEST_USER=user\nDM_TEST_USER=ignored\n",
        )?;
        if index.is_multiple_of(2) {
            let data = contents.join("PlugIns/GameData.bundle/Contents/Resources");
            fs::create_dir_all(&data)?;
            fs::write(data.join("romfs.img"), [0; 32])?;
        } else {
            fs::create_dir_all(res.join("romfs/data"))?;
            fs::write(res.join("romfs/data/marker"), b"test")?;
        }
        let save = match index {
            0 => sup.join("save"),
            1 => sup.join("custom save"),
            2 => {
                let path = root.join("recorded save");
                fs::create_dir(&path)?;
                fs::write(
                    sup.join("save-location"),
                    path.as_os_str().as_encoded_bytes(),
                )?;
                path
            }
            _ => {
                fs::write(library.join(".nx2apple-library"), b"")?;
                let path = library.join("save").join(&id);
                fs::create_dir_all(&path)?;
                path
            }
        };
        Ok(Self {
            id,
            runner: launch,
            save,
            sup,
            previous: String::new(),
        })
    }
    fn run(&mut self, root: &Path, n: usize) -> Result<()> {
        let home = root.join("home");
        let mut cmd = isolated(&self.runner, root);
        cmd.env("TEST_TITLE", &self.id)
            .env("TEST_SAVE", &self.save)
            .env("TEST_TRIAL", n.to_string())
            .env("DM_AUDIO", "0")
            .env("DM_WINDOW", "0")
            .env("DM_MIC", "0")
            .env("DM_SAVED_CHOICES", "0")
            .env("DM_ROOT", root.join("ignored"))
            .env("DM_ROMFS", root.join("ignored"))
            .env("DM_ROMFS_OVERLAY", home.join("override"))
            .env("DM_TEST_LAUNCH", "launch")
            .env("DM_NVN_RUNTIME_PYTHON", "blocked")
            .env("DM_unsafe", "blocked");
        if n % 4 == 1 {
            cmd.env("DM_SAVE", "custom save");
        }
        if n.is_multiple_of(2) {
            cmd.env("DM_LANG", "en");
        }
        let child = cmd.spawn()?;
        let pid = child.id();
        let out = child.wait_with_output()?;
        let logs = home.join("Library/Logs/nxnative");
        let log = logs.join(format!("{}.log", self.id));
        let text = fs::read_to_string(&log).unwrap_or_default();
        ensure!(
            out.status.success(),
            "Trial {n} failed. {} {text}",
            String::from_utf8_lossy(&out.stderr)
        );
        ensure!(
            text == format!("{pid} {} {n}\nverified\n", self.id),
            "Bad handoff at {n}. {text}"
        );
        ensure!(fs::metadata(&log)?.permissions().mode() & 0o077 == 0);
        if !self.previous.is_empty() {
            ensure!(
                fs::read_to_string(logs.join(format!("{}.prev.log", self.id)))? == self.previous
            );
        }
        self.previous = text;
        ensure!(!self.sup.join("save").exists() || n.is_multiple_of(4));
        Ok(())
    }
}

#[test]
#[ignore = "requires the installed Rust game runner"]
fn synthetic_exec_handoff() -> Result<()> {
    let runtime = env::home_dir()
        .context("Missing home")?
        .join("Library/Application Support/NX2AppleRust/runtime")
        .canonicalize()?;
    let source = runtime.join("dm/mac/feo-runner");
    ensure!(source.symlink_metadata()?.is_file());
    let scratch = tempfile::tempdir()?;
    let root = scratch.path().canonicalize()?;
    fs::create_dir(root.join("home"))?;
    fs::create_dir(root.join("tmp"))?;
    let runner = root.join("runner");
    fs::copy(source, &runner)?;
    let hash = Sha256::digest(fs::read(&runner)?);
    let mut digest = String::with_capacity(64);
    for byte in hash {
        use std::fmt::Write;
        write!(digest, "{byte:02x}")?;
    }
    ensure!(
        digest == fs::read_to_string(runtime.join(".feo-runner"))?.trim(),
        "Installed runner changed"
    );
    compile_probe(&root)?;
    let mut titles = (0..4)
        .map(|i| Title::create(&root, i, &runner))
        .collect::<Result<Vec<_>>>()?;
    for n in 0..200 {
        titles[n % 4].run(&root, n)?;
    }
    println!(
        "200 Rust exec handoffs passed across four synthetic titles and isolated save locations"
    );
    Ok(())
}
