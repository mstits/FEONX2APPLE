//! Package inert, synthetic inputs and verify the installed Rust host and launcher.
//! Only the runner's non-executing launch-plan check may run from this bundle.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env, fs,
    io::{Read, Seek},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[path = "../../src/jobs/components.rs"]
mod components;

const VERIFIED: &str = "FEONX2APPLE launch plan verified";
include!("../src/ported.rs");
#[path = "../src/services.rs"]
mod services;

fn digest(path: &Path) -> Result<String> {
    use std::fmt::Write;
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Invalid {}",
        path.display()
    );
    let mut hash = String::with_capacity(64);
    for byte in Sha256::digest(fs::read(path)?) {
        write!(hash, "{byte:02x}")?;
    }
    Ok(hash)
}

fn installed(runtime: &Path, marker: &str, relative: &str) -> Result<PathBuf> {
    let path = runtime.join(relative);
    let expected = fs::read_to_string(runtime.join(marker))
        .with_context(|| format!("Missing {marker}. Run setup with the Rust game runner first"))?;
    ensure!(expected.trim() == digest(&path)?, "Changed {relative}");
    Ok(path)
}

struct Fixture<'a>(&'a Path);

impl Fixture<'_> {
    fn run(&self, cmd: &mut Command) -> Result<String> {
        self.check(cmd, true)
    }

    fn check(&self, cmd: &mut Command, success: bool) -> Result<String> {
        // A file avoids pipe backpressure from nm while the parent checks the deadline.
        let mut log = tempfile::tempfile_in(self.0)?;
        let mut child = cmd
            .current_dir(self.0)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("CFFIXED_USER_HOME", self.0.join("home"))
            .env("TMPDIR", self.0.join("tmp"))
            .env("LANG", "en_US.UTF-8")
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()
            .with_context(|| format!("Running {cmd:?}"))?;
        let deadline = Instant::now() + Duration::from_secs(180);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait()?;
                bail!("Timed out running {cmd:?}");
            }
            thread::sleep(Duration::from_millis(5));
        };
        log.rewind()?;
        let mut bytes = Vec::new();
        log.read_to_end(&mut bytes)?;
        ensure!(
            status.code().is_some() && status.success() == success,
            "{cmd:?} returned {status}: {}",
            String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(2000)..])
        );
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn uuid(&self, path: &Path) -> Result<String> {
        let out = self.run(Command::new("/usr/bin/dwarfdump").arg("--uuid").arg(path))?;
        let uuid = out
            .lines()
            .filter_map(|l| l.strip_prefix("UUID: "))
            .find(|l| l.contains("(arm64)"))
            .and_then(|line| line.split_whitespace().next())
            .with_context(|| format!("No arm64 UUID on {}", path.display()))?;
        Ok(uuid.to_owned())
    }

    fn kernels(&self, lib: &Path, packed: &Path) -> Result<()> {
        // Apple's nm cannot necessarily decode LLVM bitcode from the Rust standard
        // library. Inspect only the object members of the feo crate.
        let members = self.run(Command::new("/usr/bin/ar").arg("t").arg(lib))?;
        let own = Regex::new(r"^libfeo[.a-zA-Z0-9_-]*\.rcgu\.o$")?;
        let mut exports = String::new();
        for member in members.lines().filter(|m| own.is_match(m)) {
            self.run(Command::new("/usr/bin/ar").arg("x").arg(lib).arg(member))?;
            exports.push_str(
                &self.run(
                    Command::new("/usr/bin/nm")
                        .arg("-gmU")
                        .arg(self.0.join(member)),
                )?,
            );
            exports.push('\n');
        }
        check_symbols(&exports).context("Invalid Rust host archive")?;
        check_symbols(&self.run(Command::new("/usr/bin/nm").arg("-gmU").arg(packed))?)
            .context("Invalid packaged host")?;
        Ok(())
    }
}

fn no_python(folder: &Path) -> Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        ensure!(
            !name.contains("python") && !name.ends_with(".py") && !name.ends_with(".pyc"),
            "Unexpected Python content at {}",
            entry.path().display()
        );
        if entry.file_type()?.is_dir() {
            no_python(&entry.path())?;
        }
    }
    Ok(())
}

// The export manifest describes the original pin. Measure the files actually
// left after specialization and count only host units that the linker used.
// Count newline bytes like wc -l so these totals compare with prior releases.
#[derive(Debug, Default, PartialEq, Eq)]
struct Sources {
    files: usize,
    lines: usize,
}

impl Sources {
    fn add(&mut self, source: &Path) -> Result<()> {
        self.files += 1;
        self.lines += fs::read(source)?.iter().filter(|&&b| b == b'\n').count();
        Ok(())
    }
}

fn source_inventory(runtime: &Path, units: &HashSet<&str>) -> Result<[Sources; 3]> {
    let dm = runtime.join("dm");
    let mut folders = vec![runtime.to_owned()];
    let mut native = Sources::default();
    let mut managed = Sources::default();
    let mut python = Sources::default();
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file() {
                match path.extension().and_then(|s| s.to_str()) {
                    Some("cs") => managed.add(&path)?,
                    Some("py") => python.add(&path)?,
                    Some("swift") => bail!("Unexpected Swift file in the installed Mac runtime"),
                    Some("c" | "cpp" | "cc" | "cxx" | "m" | "mm") => {
                        if let Ok(name) = path.strip_prefix(&dm)
                            && units.contains(format!("{}.o", name.display()).as_str())
                        {
                            native.add(&path)?;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok([native, managed, python])
}

#[test]
fn source_counts_follow_staged_files_and_linked_objects() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("dm/host"))?;
    fs::write(root.join(".engine-files"), "omitted.cs\n")?;
    for name in ["host/demo.m", "host/other.c", "worker.cs", "compile.py"] {
        fs::write(root.join("dm").join(name), "one\n\n")?;
    }
    std::os::unix::fs::symlink(root.join("dm"), root.join("alias"))?;
    let units = HashSet::from(["host/demo.m.o", "host/entry.S.o"]);
    let tally = source_inventory(root, &units)?;
    for group in tally {
        assert_eq!(group, Sources { files: 1, lines: 2 });
    }
    fs::remove_file(root.join("dm/worker.cs"))?;
    assert_eq!(source_inventory(root, &units)?[1], Sources::default());
    fs::write(root.join("dm/new.swift"), "")?;
    assert!(source_inventory(root, &units).is_err());
    Ok(())
}

#[test]
#[ignore = "requires an installed Rust host and game runner, Xcode, and codesign"]
fn package() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    // Resolve once so an atomic runtime update cannot mix installations.
    let runtime = base.join("runtime").canonicalize()?;
    let exported = fs::read_to_string(runtime.join(".engine-files"))?;
    ensure!(
        !exported.lines().any(|s| s.ends_with(".swift")),
        "Swift source in Mac runtime manifest"
    );
    for obsolete in [
        "dm/mac/Launcher.swift",
        "dm/ios/Sources/Launcher.swift",
        "dm/mac/pack_app.py",
        "dm/tools/gen_arm32_bridges.py",
        "dm/gfx/tools/host_msl.py",
        "dm/mac/launcher.c",
        "dm/host/gen/obj",
        "dm/host/gen/dav1d",
        "dm/host/gen/vpx",
        "dm/host/gen/vorbis",
        "dm/host/gen/opus",
        "dm/host/gen/spirv_cross",
    ] {
        ensure!(
            !runtime.join(obsolete).try_exists()?,
            "Retired runtime component {obsolete}"
        );
    }
    for &(marker, path) in components::COMPONENTS {
        installed(&runtime, marker, path)?;
    }
    let runner = runtime.join("dm/mac/feo-runner");
    let packer = runtime.join("dm/mac/feo-pack");
    let host = runtime.join("dm/host/gen/dmhost");
    // Check the linker map as well as the presence of each Rust symbol. A
    // second implementation can otherwise survive behind a weak definition.
    let map = Command::new("/usr/bin/nm").arg("-pa").arg(&host).output()?;
    ensure!(map.status.success(), "Cannot inspect host debug map");
    let map = String::from_utf8(map.stdout)?;
    let units: HashSet<_> = map
        .lines()
        .filter(|s| s.contains(" OSO "))
        .filter_map(|s| s.split_once("/dm/host/gen/obj/").map(|(_, unit)| unit))
        .collect();
    ensure!(!units.is_empty(), "Empty host debug map");
    for path in EXCLUDED {
        ensure!(
            !units.contains(format!("{path}.o").as_str()),
            "Unexpected linked source {path}"
        );
    }
    for (label, suffix) in [
        ("C", ".c.o"),
        ("Objective-C", ".m.o"),
        ("C++", ".cpp.o"),
        ("assembly", ".S.o"),
    ] {
        let mut names: Vec<_> = units
            .iter()
            .filter_map(|p| p.strip_suffix(suffix))
            .collect();
        names.sort_unstable();
        println!(
            "First-party {label} objects linked in the game host: {}\n  {}",
            names.len(),
            names.join(", ")
        );
    }
    let [native, managed, python] = source_inventory(&runtime, &units)?;
    ensure!(managed.files == 0, "Managed source in the Rust runtime");
    for (label, count) in [
        ("Linked C-family sources", native),
        ("Staged C# sources", managed),
        ("Staged Python sources", python),
    ] {
        println!("{label}  {} files, {} lines", count.files, count.lines);
    }
    let archive = fs::read_to_string(runtime.join(".feo-library"))?;
    let archive = archive.trim();
    ensure!(
        Regex::new(r"^feo-[0-9a-f]{24}\.a$")?.is_match(archive),
        "Invalid library marker"
    );
    let lib = runtime.join("dm/host").join(archive);
    ensure!(
        digest(&lib)?[..24] == archive[4..28],
        "Changed Rust archive"
    );

    let temp = tempfile::Builder::new()
        .prefix("feo-")
        .tempdir_in("/private/tmp")?;
    let work = temp.path();
    let fixture = Fixture(work);
    for directory in ["home", "tmp", "romfs", "modules", "profile", "fonts"] {
        fs::create_dir(work.join(directory))?;
    }
    // Copy the real host alone so no installed profile can be discovered.
    fs::copy(&host, work.join("dmhost"))?;
    let profile = "[program 0]\nid\t0100000000000000\ntitle_id\t0100000000000000\n\
                   program_id\t0x0100000000000000\nname\tfixture\nmodules\tmain\n";
    fs::write(work.join("game_profile.tsv"), profile)?;
    fs::write(
        work.join("modules/main.patched.bin"),
        b"FEONX synthetic module",
    )?;
    fs::write(work.join("modules/main.fixups.tsv"), "# empty\n")?;
    fs::write(work.join("romfs/fixture.txt"), "FEONX synthetic data\n")?;
    let app = work.join("Synthetic Host.app");
    let mut pack = Command::new(&packer);
    pack.arg(&app).args([
        "--host",
        "dmhost",
        "--patched",
        "modules",
        "--romfs",
        "romfs",
        "--msl",
        "",
        "--tables",
        "profile",
        "--font",
        "fonts",
        "--title-id",
        "0100000000000000",
        "--name",
        "Synthetic Host",
        "--bundle-id",
        "org.example.feonx.smoke",
        "--prewarm-upload-url",
        "",
        "--marker",
        "fixture.txt",
        "--sign",
        "-",
    ]);
    fixture.run(&mut pack)?;
    let contents = app.join("Contents");
    no_python(&contents)?;
    ensure!(
        fs::read_to_string(contents.join("Resources/game_profile.tsv"))? == profile,
        "Synthetic profile missing or changed"
    );
    for (key, expected) in [
        ("CFBundleExecutable", "nxnative"),
        ("CFBundlePackageType", "APPL"),
        ("CFBundleIdentifier", "org.example.feonx.smoke"),
    ] {
        let value = fixture.run(
            Command::new("/usr/bin/plutil")
                .args(["-extract", key, "raw"])
                .arg(contents.join("Info.plist")),
        )?;
        ensure!(value.trim() == expected, "Unexpected {key}: {value}");
    }
    let packed = contents.join("MacOS/dmhost");
    let launcher = contents.join("MacOS/nxnative");
    for (exe, source) in [(&launcher, &runner), (&packed, &host)] {
        let meta = exe.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            "Expected executable {}",
            exe.display()
        );
        fixture.run(
            Command::new("/usr/bin/lipo")
                .args(["-verify_arch", "arm64"])
                .arg(exe),
        )?;
        let sig = fixture.run(Command::new("/usr/bin/codesign").arg("-dv").arg(exe))?;
        ensure!(
            sig.contains("Signature=adhoc"),
            "Expected an ad hoc signature on {}",
            exe.display()
        );
        ensure!(
            fixture.uuid(exe)? == fixture.uuid(source)?,
            "Wrong UUID for {}",
            exe.display()
        );
    }
    let mut verify = Command::new("/usr/bin/codesign");
    verify.args(["--verify", "--strict", "--deep"]).arg(&app);
    fixture.run(&mut verify)?;
    let frameworks = fixture.run(Command::new("/usr/bin/otool").arg("-L").arg(&packed))?;
    for name in ["Metal", "CoreAudio"] {
        ensure!(
            frameworks.contains(&format!("/{name}.framework/")),
            "Missing {name} linkage"
        );
    }
    let deps = fixture
        .run(Command::new("/usr/bin/otool").arg("-L").arg(&launcher))?
        .to_ascii_lowercase();
    ensure!(
        !deps.contains("swift") && !deps.contains("python"),
        "Unexpected runner dependency: {deps}"
    );
    fixture.kernels(&lib, &packed)?;
    services::validate(&packed)?;
    // The resolver walks these sections in fixed strides. A table can be
    // present by name even when a member is missing or a retired C table
    // survived the link. Preserve the pinned host's complete inventories.
    let sections = fixture.run(Command::new("/usr/bin/size").arg("-m").arg(&packed))?;
    for (section, entries, bytes) in [("swforce", 1475, 32), ("swhle", 602, 16), ("swsf", 5, 16)] {
        let row = format!("Section {section}: {}", entries * bytes);
        ensure!(
            sections.lines().filter(|s| s.trim() == row).count() == 1,
            "Expected {entries} entries in {section}"
        );
    }
    ensure!(
        fixture
            .run(&mut pack)?
            .contains("reused (inputs unchanged)"),
        "Bundle reuse failed"
    );

    // Older launchers can ignore unknown options. Refuse to execute one, even
    // with inert inputs, until we have verified the Rust check-mode marker.
    ensure!(
        fs::read(&launcher)?
            .windows(VERIFIED.len())
            .any(|w| w == VERIFIED.as_bytes()),
        "Missing Rust check mode"
    );
    let report = fixture.run(Command::new(&launcher).arg("--check-launch"))?;
    ensure!(report.contains(VERIFIED), "Launch plan failed: {report}");
    println!(
        "Ad hoc arm64 app, Rust runner, {} linked kernels, {} service table(s), Metal, CoreAudio and warm reuse passed",
        KERNELS.len(),
        REGISTRATIONS.len() + services::REGISTRATIONS.len()
    );

    let paths = [
        contents.join("Resources/dm/main.patched.bin"),
        contents.join("PlugIns/GameData.bundle/Contents/Resources/romfs/fixture.txt"),
    ];
    for i in 0..200 {
        let path = &paths[i % 2];
        let original = fs::read(path)?;
        let mut changed = original.clone();
        changed[(i / 2) % original.len()] ^= 1 + (i / 2) as u8;
        fs::write(path, changed)?;
        let rejection = fixture.check(&mut verify, false);
        fs::write(path, original)?;
        rejection.with_context(|| format!("Tamper round {i}"))?;
        fixture.run(&mut verify)?;
    }
    println!("Rejected 200 modified bundles and accepted 200 restored bundles");
    Ok(())
}

#[test]
#[ignore = "requires the installed host, profile compiler and Mac settings table"]
fn profiles_and_settings() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let runtime = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust/runtime")
        .canonicalize()?;
    let pack = installed(&runtime, ".feo-pack", "dm/mac/feo-pack")?;
    installed(&runtime, ".feo-compile", "dm/host/feo-compile")?;
    let host = installed(&runtime, ".feo-executable", "dm/host/gen/dmhost")?;
    let temp = tempfile::tempdir()?;
    let work = temp.path().canonicalize()?;
    let folder = work.join("test games");
    let id = "0100000000000000";
    let game = folder.join(id).join("game.tsv");
    fs::create_dir_all(game.parent().unwrap())?;
    fs::create_dir(work.join("modules"))?;
    let exe = work.join("working copy/dmhost");
    let profile = exe.with_file_name("game_profile.tsv");
    let launch = work.join("launcher.json");
    let mut prev = None;
    let mut stage = Command::new(&pack);
    stage
        .current_dir(&work)
        .env_clear()
        .env("HOME", &work)
        .env("DM_GAMES_DIR", &folder)
        .env("DM_GAMES_FIRST", "1")
        .args(["host", id])
        .arg(&exe);
    let mut settings = Command::new(&pack);
    settings
        .current_dir(&work)
        .env_clear()
        .env("HOME", &work)
        .env("DM_LANG", "ja")
        .arg("settings")
        .arg(runtime.join("dm/games/settings.tsv"))
        .arg(&game)
        .arg(&profile)
        .args(["modules", "control.nacp"])
        .arg(&launch);
    for i in 0..200u32 {
        let fps = if i % 2 == 0 { 30 } else { 60 };
        fs::write(
            &game,
            format!(
                "title_id\t{id}\nprogram_id\t{id}\nname\tTest {i}\nmodules\tmain\nromfs_marker\t\nmem_reserve\t0x40000000\nmem_alias\t256\nmem_stack\t512\napp_pool\t0x30000000\nfps_target\t{fps}\nfps_max\t120\nrender_base\t1280x720 960x540\n"
            ),
        )?;
        if i == 67 {
            fs::write(&exe, b"modified host")?;
        }
        let result = stage.output()?;
        ensure!(
            result.status.success(),
            "Host preparation failed. {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let inode = exe.metadata()?.ino();
        if let Some(old) = prev {
            assert_eq!(inode != old, i == 67);
        }
        prev = Some(inode);
        if i == 0 || i == 67 {
            assert_eq!(digest(&host)?, digest(&exe)?);
        }
        assert!(fs::read_to_string(&profile)?.contains(&format!("name\tTest {i}\n")));
        let mut control = vec![0u8; 0x3030];
        let mask = [0u32, 1, 5, 3][i as usize % 4];
        control[0x302c..].copy_from_slice(&mask.to_le_bytes());
        fs::write(work.join("control.nacp"), control)?;
        fs::write(
            work.join("modules/main.fixups.tsv"),
            format!("# RENDER_SCALE\t{:x}\n# FRAME_STEP_120\t1\n", 2 + i % 4),
        )?;
        let nvn = i % 3 == 0;
        let result = settings
            .env("GFXAPI", if nvn { "nvn" } else { "gl" })
            .output()?;
        ensure!(
            result.status.success(),
            "Settings failed. {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let document: serde_json::Value = serde_json::from_slice(&fs::read(&launch)?)?;
        assert_eq!(document["game"], id);
        let find = |name: &str| {
            document["settings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["env"] == name)
        };
        assert_eq!(find("DM_FPS_TARGET").unwrap()["default"], fps.to_string());
        assert_eq!(find("DM_FRAMEGEN").is_some(), nvn);
        assert_eq!(find("DM_RENDER_SCALE").unwrap()["base"]["handheld"][0], 960);
        assert_eq!(find("DM_RENDER_SCALE").unwrap()["max"], (2 + i % 4) as f64);
        assert!(find("DM_ROTATION").is_none());
        assert_eq!(find("DM_LANG").is_none(), mask == 1);
        if let Some(row) = find("DM_LANG") {
            assert_eq!(row["default"], if mask == 3 { "en-US" } else { "ja" });
        }
    }
    let last = fs::read(&profile)?;
    fs::write(&game, "invalid")?;
    ensure!(
        !stage.output()?.status.success(),
        "Accepted invalid game profile"
    );
    assert_eq!(last, fs::read(&profile)?);
    println!(
        "200 Rust profile, binary reuse and settings rounds passed, including cache damage and invalid profile recovery"
    );
    Ok(())
}
