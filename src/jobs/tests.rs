use super::*;
use std::os::unix::fs::symlink;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("feo test {}-{sequence}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("cannot create a test directory: {e}"),
            }
        }
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
fn sample(p: &Path) {
    fs::create_dir_all(p.join("exefs")).unwrap();
    fs::create_dir_all(p.join("romfs")).unwrap();
    for file in ["main", "main.npdm"] {
        fs::write(p.join("exefs").join(file), b"invalid fixture").unwrap()
    }
}
#[test]
fn dump_layout_and_symlink() {
    let t = Temp::new();
    assert!(dump(&t.0).is_err());
    let base = t.0.join("base");
    sample(&base);
    dump(&t.0).unwrap();
    dump(&base).unwrap();
    let main = base.join("exefs/main");
    fs::remove_file(&main).unwrap();
    symlink("main.npdm", &main).unwrap();
    assert!(dump(&t.0).is_err());
}
#[test]
fn command_is_mac_only_with_literal_paths() {
    let t = Temp::new();
    let root = &t.0;
    let engine = root.join("host-fixture");
    fs::create_dir_all(engine.join("dm/host/gen")).unwrap();
    symlink(&engine, root.join("runtime")).unwrap();
    let path = root.join("$(whoami) & name");
    assert!(build_command(root, &path, root, true).is_err());
    fs::write(engine.join(".engine-id"), ENGINE).unwrap();
    assert!(installed(root).is_err());
    fs::write(engine.join("dm/host/gen/dmhost"), b"test").unwrap();
    fs::write(engine.join(".feo-revision"), "old").unwrap();
    assert!(installed(root).is_err());
    fs::write(engine.join(".feo-revision"), env!("FEO_REVISION")).unwrap();
    fixture_components(&engine);
    for bake in [true, false] {
        let cmd = build_command(root, &path, root, bake).unwrap();
        let args = cmd.get_args().collect::<Vec<_>>();
        assert_eq!(args[3], path.as_os_str());
        assert_eq!(args[5], "mac-app");
        assert_eq!(
            *args.last().unwrap(),
            if bake { "--prebake" } else { "--no-prebake" }
        );
        assert_eq!(cmd.get_envs().count(), 3);
    }
}

fn fixture_components(engine: &Path) {
    for (name, relative) in COMPONENTS {
        let file = engine.join(relative);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"synthetic").unwrap();
        fs::write(engine.join(name), digest(&file).unwrap()).unwrap();
    }
}

#[test]
fn reject_changed_or_redirected_build_components() {
    let t = Temp::new();
    let engine = t.0.canonicalize().unwrap();
    fixture_components(&engine);
    for i in 0..200 {
        let (_, name) = COMPONENTS[i % COMPONENTS.len()];
        let file = engine.join(name);
        verify_components(&engine).unwrap();
        fs::write(&file, i.to_string()).unwrap();
        assert!(verify_components(&engine).is_err());
        fs::remove_file(&file).unwrap();
        symlink(engine.join(COMPONENTS[(i + 1) % COMPONENTS.len()].1), &file).unwrap();
        assert!(verify_components(&engine).is_err());
        fs::remove_file(&file).unwrap();
        fs::write(&file, b"synthetic").unwrap();
    }
}
#[test]
fn unsigned_or_unrelated_app_refused() {
    let t = Temp::new();
    let app = t.0.join("Fake.app");
    fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    assert!(verify(&app).is_err());
    fs::write(app.join("Contents/MacOS/nxnative"), b"fake").unwrap();
    assert!(verify(&app).is_err());
}
#[test]
fn build_exit_handling() {
    for (binary, ok) in [("/usr/bin/true", true), ("/usr/bin/false", false)] {
        let (_tx, rx) = mpsc::channel();
        assert_eq!(run_build(Command::new(binary), rx).is_ok(), ok);
    }
}
#[test]
fn cancel_and_reap() {
    let (tx, rx) = mpsc::channel();
    tx.send(()).unwrap();
    let mut cmd = Command::new("/bin/sleep");
    cmd.arg("60");
    assert_eq!(
        run_build(cmd, rx).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
}
#[test]
fn logs_are_bounded() {
    let t = Temp::new();
    let log = t.0.join("log");
    fs::write(
        &log,
        format!("glslangValidator not found{}", "x".repeat(18000)),
    )
    .unwrap();
    assert!(failure_reason(&log).is_err());
    fs::write(&log, b"[RED] the Metal compiler does not run").unwrap();
    assert_eq!(
        failure_reason(&log).unwrap(),
        "the Metal compiler does not run"
    );
}
#[test]
#[ignore = "requires setup.sh and Xcode"]
fn engine_rejects_invalid_dump() {
    let t = Temp::new();
    sample(&t.0);
    let result = build_command(&root().unwrap(), &t.0, &t.0.join("Game.app"), true)
        .unwrap()
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    println!("{log}");
    assert!(!result.status.success() && !t.0.join("Game.app").exists());
    assert!(log.contains("npdm") || log.contains("NPDM"));
}

#[test]
fn signature_and_entrypoint_are_both_required() {
    let t = Temp::new();
    let app = t.0.join("Fixture.app");
    let contents = app.join("Contents");
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    fs::copy(
        std::env::current_exe().unwrap(),
        contents.join("MacOS/nxnative"),
    )
    .unwrap();
    let plist = contents.join("Info.plist");
    fs::write(
        &plist,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>org.example.fixture</string>
<key>CFBundleExecutable</key><string>nxnative</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#,
    )
    .unwrap();
    assert!(
        Command::new("/usr/bin/codesign")
            .args(["-f", "-s", "-"])
            .arg(&app)
            .status()
            .unwrap()
            .success()
    );
    verify(&app).unwrap();
    fs::write(contents.join("MacOS/nxnative"), b"changed").unwrap();
    assert!(verify(&app).is_err());
    fs::write(
        plist,
        "<plist><dict><key>CFBundleExecutable</key><string>other</string></dict></plist>",
    )
    .unwrap();
    assert!(verify(&app).unwrap_err().to_string().contains("Unexpected"));
}

#[test]
fn concurrent_workspaces_never_share_a_directory() {
    let mut dirs = Vec::new();
    for _ in 0..200 {
        let handles: Vec<_> = (0..4).map(|_| std::thread::spawn(Temp::new)).collect();
        for h in handles {
            dirs.push(h.join().unwrap());
        }
    }
    let unique: std::collections::HashSet<_> = dirs.iter().map(|d| &d.0).collect();
    assert_eq!(unique.len(), 800);
}

// Minimal NUP containing one package with an empty root and no file payload.
// The command-line driver handles game-specific compatibility separately.
fn inventory() -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut bytes = vec![0u8; 272];
    bytes[..4].copy_from_slice(b"NUP\x01");
    bytes[4] = 128;
    bytes[6] = 1;
    bytes[8] = 128;
    bytes[16] = 136;
    bytes[56..64].copy_from_slice(&272u64.to_le_bytes());
    bytes[64..72].copy_from_slice(&272u64.to_le_bytes());
    bytes[72] = 1;
    let toc = &mut bytes[128..264];
    toc[..4].copy_from_slice(b"TOC\x01");
    toc[4] = 1;
    toc[8] = 1;
    toc[24] = 136;
    toc[60..68].fill(255);
    let digest = Sha256::digest(toc);
    bytes[24..56].copy_from_slice(&digest);
    bytes
}

#[test]
fn select_one_nup_and_reject_ambiguous_folders() -> Result<()> {
    let tmp = Temp::new();
    let dir = &tmp.0;
    let raw = inventory();
    let extra = dir.join("extra.nup");
    let alias = dir.join("alias.nup");
    let resource = dir.join("._test.nup");
    fs::write(&resource, b"metadata")?;
    for i in 0..200 {
        let name = format!("Synthetic [{i}]");
        let package = dir.join(format!("{name}.NUP"));
        fs::write(&package, &raw)?;
        assert_eq!(input(dir)?, package);
        assert_eq!(input(&package)?, package);
        assert_eq!(output_name(&package), name);
        symlink(&package, &alias)?;
        assert!(input(&alias).is_err());
        assert!(input(dir).is_err());
        fs::remove_file(&alias)?;
        fs::write(&extra, &raw)?;
        assert!(input(dir).is_err());
        assert_eq!(input(&package)?, package);
        fs::remove_file(&extra)?;
        fs::write(&package, &raw[..100])?;
        assert!(input(dir).is_err());
        fs::remove_file(&package)?;
    }
    sample(dir);
    assert_eq!(input(dir)?, *dir);
    fs::write(&extra, &raw)?;
    assert!(input(dir).is_err());
    assert_eq!(input(&extra)?, extra);
    Ok(())
}
