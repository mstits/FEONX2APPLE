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
    assert!(build_command(root, &path, root, root, true).is_err());
    fs::write(engine.join(".engine-id"), ENGINE).unwrap();
    assert!(installed(root).is_err());
    fs::write(engine.join("dm/host/gen/dmhost"), b"test").unwrap();
    fs::write(engine.join(".feo-revision"), "old").unwrap();
    assert!(installed(root).is_err());
    fs::write(engine.join(".feo-revision"), env!("FEO_REVISION")).unwrap();
    fixture_components(&engine);
    for bake in [true, false] {
        let cmd = build_command(root, &path, root, root, bake).unwrap();
        let args = cmd.get_args().collect::<Vec<_>>();
        assert_eq!(args[3], path.as_os_str());
        assert_eq!(args[5], "mac-app");
        assert_eq!(args[8], "--build-root");
        assert_eq!(args[9], root);
        assert_eq!(args[10], "--progress");
        assert_eq!(args[11], "lines");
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
    let progress = Progress(Arc::new(Mutex::new(Phase::Verifying)));
    for host_cap in [true, false] {
        let options = PlayOptions {
            hud: false,
            mute: false,
            host_cap,
        };
        assert!(play(&app, options, &progress).is_err());
    }
    assert!(*progress.0.lock().unwrap() == Phase::Verifying);
}

#[test]
fn frame_cap_override_is_scoped_to_the_selected_launch() {
    for i in 0..256 {
        let app = PathBuf::from(format!("/Example {i} & test.app"));
        let hud = i & 1 != 0;
        let mute = i & 2 != 0;
        for host_cap in [true, false, true] {
            let cmd = play_command(
                &app,
                PlayOptions {
                    hud,
                    mute,
                    host_cap,
                },
            );
            assert_eq!(cmd.get_program(), "/usr/bin/open");
            let mut args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(args.pop(), app.to_str());
            let (pairs, rest) = args.as_chunks::<2>();
            assert!(rest.is_empty());
            assert!(pairs.iter().all(|[flag, _]| *flag == "--env"));
            let settings: Vec<_> = pairs.iter().map(|[_, s]| *s).collect();
            assert!(settings.contains(&format!("DM_METAL_HUD={}", u8::from(hud)).as_str()));
            assert!(settings.contains(&format!("DM_AUDIO_MUTE={}", u8::from(mute)).as_str()));
            let overrides: Vec<_> = settings
                .into_iter()
                .filter(|s| s.starts_with("DM_FPS_TARGET="))
                .collect();
            if host_cap {
                assert!(overrides.is_empty());
            } else {
                assert_eq!(overrides, ["DM_FPS_TARGET=0"]);
            }
        }
    }
}
#[test]
fn build_exit_handling() {
    for (binary, ok) in [("/usr/bin/true", true), ("/usr/bin/false", false)] {
        let (_tx, rx) = mpsc::channel();
        assert_eq!(run_build(Command::new(binary), rx, || {}).is_ok(), ok);
    }
}
#[test]
fn cancel_and_reap() {
    let (tx, rx) = mpsc::channel();
    tx.send(()).unwrap();
    let mut cmd = Command::new("/bin/sleep");
    cmd.arg("60");
    assert_eq!(
        run_build(cmd, rx, || {}).unwrap_err().kind(),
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
    let file = fs::File::open(&log).unwrap();
    assert!(failure_reason(&file).is_err());
    fs::write(&log, b"[RED] the Metal compiler does not run").unwrap();
    assert_eq!(
        failure_reason(&file).unwrap(),
        "the Metal compiler does not run"
    );
}
#[test]
#[ignore = "requires setup.sh and Xcode"]
fn engine_rejects_invalid_dump() {
    let t = Temp::new();
    sample(&t.0);
    let result = build_command(&root().unwrap(), &t.0, &t.0.join("Game.app"), &t.0, true)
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

#[test]
fn progress_uses_whole_driver_lines_and_private_labels() -> Result<()> {
    use std::io::{Seek, Write};
    let t = Temp::new();
    let mut log = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(t.0.join("progress"))?;
    let now = Instant::now();
    let mut monitor = BuildLog::default();
    for i in 0..200 {
        let k = 1 + i % 11;
        let pct = i % 100;
        let line =
            format!("[12:34:56] [{k}/11] Mac shaders · compiling: {pct}%, 98/200 shaders, 0:30\n");
        let cut = i % line.len();
        log.write_all(&line.as_bytes()[..cut])?;
        assert!(monitor.sample(&log, now).is_none());
        log.write_all(&line.as_bytes()[cut..])?;
        let end = log.stream_position()?;
        let message = Phase::Building(monitor.sample(&log, now)).message(3661);
        assert_eq!(log.stream_position()?, end);
        assert_eq!(
            message,
            format!(
                "Compiling Metal shaders…  ·  1:01:01 elapsed\nStage {k} of 11  ·  {pct}% of this step"
            )
        );
        writeln!(
            log,
            "[12:35:00] [{k}/11] Pipeline archive · /private/fixture-{i}\u{202e} …"
        )?;
        let message = Phase::Building(monitor.sample(&log, now)).message(59);
        assert_eq!(
            message,
            format!("Building the Metal pipeline archive…  ·  0:59 elapsed\nStage {k} of 11")
        );
        let mark = ["✓", "⚠", "✗"][i % 3];
        writeln!(
            log,
            "[12:35:01] {mark} [{k}/11] Pipeline archive (0:31): private"
        )?;
        assert!(monitor.sample(&log, now).is_none());
    }
    Ok(())
}

#[test]
fn progress_recovers_from_long_invalid_stale_or_truncated_output() -> Result<()> {
    use std::io::Write;
    let t = Temp::new();
    let mut log = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(t.0.join("progress"))?;
    let now = Instant::now();
    let mut monitor = BuildLog::default();
    log.write_all(&vec![b'x'; 48000])?;
    log.write_all(b"\n[12:34:56] [4/6] Mac app \xff\n")?;
    writeln!(log, "[12:34:56] [7/6] Mac app …")?;
    writeln!(log, "[12:34:56] [0/6] Mac app …")?;
    writeln!(log, "[12:34:56] [999999/999999] Mac app …")?;
    assert!(monitor.sample(&log, now).is_none());
    log.write_all(&vec![b'x'; 48000])?;
    writeln!(log, "\n[12:34:56] [4/6] Mac app · signing …")?;
    let phase = Phase::Building(monitor.sample(&log, now));
    assert!(
        phase
            .message(60)
            .starts_with("Signing the Mac app…  ·  1:00")
    );
    writeln!(log, "arbitrary diagnostic with no progress")?;
    assert!(
        monitor
            .sample(&log, now + Duration::from_secs(60))
            .is_some()
    );
    assert!(
        monitor
            .sample(&log, now + Duration::from_secs(76))
            .is_none()
    );
    writeln!(log, "[12:36:12] [1/2] unpack base: 75%, 1.5/~2.0 GB, 0:30")?;
    let phase = Phase::Building(monitor.sample(&log, now + Duration::from_secs(77)));
    assert!(
        phase
            .message(77)
            .ends_with("Stage 1 of 2  ·  About 75% of this step")
    );
    log.set_len(0)?;
    assert!(monitor.sample(&log, now).is_none());
    Ok(())
}

#[test]
fn cancellation_is_sticky_and_terminal_outcomes_win() {
    for i in 0..1600 {
        let (cancel, rx) = mpsc::channel();
        let (tx, result) = mpsc::channel();
        let started = Instant::now();
        let phase = [
            Phase::Input,
            Phase::Tools,
            Phase::Building(None),
            Phase::Verifying,
        ][i % 4];
        let progress = Progress(Arc::new(Mutex::new(phase)));
        let mut job = Running {
            cancel,
            result,
            progress: progress.clone(),
            started,
            displayed: None,
        };
        let time = started + Duration::from_secs(i as u64 * 37);
        let Some(Update::Active { text, cancellable }) = job.poll_at(time) else {
            panic!()
        };
        assert!(text.contains(&elapsed(i as u64 * 37)));
        assert!(job.poll_at(time).is_none());
        if phase == Phase::Verifying {
            assert!(!cancellable && !job.cancel());
            progress.advance(Phase::Opening).unwrap();
            assert!(!job.cancel());
            let Some(Update::Active {
                text,
                cancellable: false,
            }) = job.poll_at(time)
            else {
                panic!()
            };
            assert!(text.starts_with("Asking macOS to open the app"));
            let (outcome, expected) = if i % 8 == 3 {
                (
                    Ok(LAUNCH_ACCEPTED.into()),
                    "Launch request accepted by macOS.",
                )
            } else {
                (
                    Err(Error::other("macOS declined the launch")),
                    "macOS declined the launch",
                )
            };
            tx.send((outcome, Duration::from_secs(61))).unwrap();
            let Some(Update::Finished(text)) = job.poll_at(time) else {
                panic!()
            };
            assert_eq!(text, format!("{expected}  ·  1:01 elapsed"));
        } else {
            assert!(cancellable && job.cancel() && !job.cancel());
            rx.try_recv().unwrap();
            assert!(rx.try_recv().is_err());
            assert!(progress.advance(Phase::Building(None)).is_err());
            let Some(Update::Active {
                text,
                cancellable: false,
            }) = job.poll_at(time)
            else {
                panic!()
            };
            assert!(text.starts_with("Stopping build"));
            if i % 2 == 0 {
                tx.send((Err(cancelled()), Duration::from_secs(2))).unwrap();
                let Some(Update::Finished(text)) = job.poll_at(time) else {
                    panic!()
                };
                assert!(text.starts_with("Build cancelled."));
            } else {
                drop(tx);
                let Some(Update::Finished(text)) = job.poll_at(time) else {
                    panic!()
                };
                assert_eq!(text, "Worker stopped unexpectedly.");
            }
        }
    }
}

#[test]
fn scratch_cleanup_keeps_inputs_outputs_and_persistent_cache() {
    use std::os::unix::fs::PermissionsExt;
    let temp = Temp::new();
    let root = &temp.0;
    let keep = root.join("Cache/previous");
    let source = root.join("source");
    fs::create_dir(root.join("Cache")).unwrap();
    fs::write(&source, b"unchanged").unwrap();
    fs::write(&keep, b"existing").unwrap();

    for i in 0..240 {
        let run = root.join(format!("run {i}"));
        fs::create_dir(&run).unwrap();
        let app = run.join("Game.app");
        let log = run.join("build.log");
        fs::write(&log, b"progress").unwrap();
        let result = with_build_storage(root, &run, false, |work| {
            assert_eq!(work, run.join(".build"));
            assert_eq!(work.metadata()?.permissions().mode() & 0o777, 0o700);
            let scratch = work.join(format!("part {i}/shader/cache"));
            fs::create_dir_all(&scratch)?;
            fs::write(scratch.join("compiled"), i.to_string())?;
            symlink(&source, work.join("input"))?;
            symlink(root.join("Cache"), work.join("outside"))?;
            match i % 3 {
                0 => {
                    fs::write(&app, b"output")?;
                    Ok(())
                }
                1 => Err(Error::other("driver failed")),
                _ => Err(cancelled()),
            }
        });
        assert!(!run.join(".build").exists());
        assert_eq!(fs::read(&source).unwrap(), b"unchanged");
        assert_eq!(fs::read(&keep).unwrap(), b"existing");
        assert_eq!(fs::read(&log).unwrap(), b"progress");
        match i % 3 {
            0 => {
                result.unwrap();
                assert_eq!(fs::read(&app).unwrap(), b"output");
            }
            1 => assert_eq!(result.unwrap_err().to_string(), "driver failed"),
            _ => assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted),
        }
    }
}

#[test]
fn scratch_does_not_delete_a_replaced_directory_or_follow_redirects() {
    let temp = Temp::new();
    let root = &temp.0;
    let run = root.join("Game");
    fs::create_dir(&run).unwrap();
    let moved = root.join("moved");
    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("file"), b"preserve").unwrap();
    let result = with_build_storage(root, &run, false, |work| {
        fs::rename(work, &moved)?;
        symlink(&other, work)
    });
    assert!(result.is_err());
    assert!(moved.is_dir());
    assert!(run.join(".build").is_symlink());
    assert_eq!(fs::read(other.join("file")).unwrap(), b"preserve");
    assert!(
        with_build_storage(root, &run, false, |_| -> Result<()> {
            panic!("reused foreign folder")
        })
        .is_err()
    );
    symlink(&other, root.join("Cache")).unwrap();
    assert!(
        with_build_storage(root, &run, true, |_| -> Result<()> {
            panic!("followed redirect")
        })
        .is_err()
    );
}

#[test]
fn cache_requires_an_explicit_choice_and_survives_a_later_build() {
    let temp = Temp::new();
    let root = &temp.0;
    let run = root.join("Game");
    fs::create_dir(&run).unwrap();
    with_build_storage(root, &run, false, |_| Ok(())).unwrap();
    assert!(!root.join("Cache").exists());
    with_build_storage(root, &run, true, |work| {
        assert_eq!(work, root.join("Cache"));
        fs::write(work.join("key"), b"reusable")
    })
    .unwrap();
    with_build_storage(root, &run, false, |work| {
        assert!(!work.join("key").exists());
        Ok(())
    })
    .unwrap();
    let previous = with_build_storage(root, &run, true, |work| fs::read(work.join("key"))).unwrap();
    assert_eq!(previous, b"reusable");
}

#[test]
fn a_second_launcher_reports_the_locked_build_without_raw_log_text() {
    use std::io::Write;
    let temp = Temp::new();
    let root = &temp.0;
    let lock = fs::File::create(root.join("build.lock")).unwrap();
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        - 90_000;
    let run = root.join("Games").join(ms.to_string());
    fs::create_dir_all(&run).unwrap();
    let mut log = fs::File::create(run.join("build.log")).unwrap();
    writeln!(
        log,
        "[10:15:05] [5/7] Mac shaders · compiling: 13%, 37/300 private content"
    )
    .unwrap();
    assert!(Watch::at(root).is_none());
    lock.try_lock().unwrap();
    let mut observer = Watch::at(root).unwrap();
    for i in 0..240 {
        let pct = i % 100;
        writeln!(
            log,
            "[10:15:10] [5/7] Mac shaders · compiling: {pct}%, {i}/300 private content"
        )
        .unwrap();
        let message = observer.status().unwrap();
        assert!(message.contains(&format!("Stage 5 of 7  ·  {pct}% of this step")));
        assert!(message.contains("Compiling Metal shaders"));
        assert!(!message.contains("private"));
    }
    lock.unlock().unwrap();
    assert!(observer.status().is_none());
    assert!(Watch::at(root).is_none());
}

#[test]
fn setup_does_not_replay_old_or_redirected_build_logs() {
    let t = Temp::new();
    let root = &t.0;
    let lock = fs::File::create(root.join("build.lock")).unwrap();
    lock.try_lock().unwrap();
    let run = root.join("Games/1000");
    fs::create_dir_all(&run).unwrap();
    let log = run.join("build.log");
    let file = fs::File::create(&log).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
    assert!(Watch::at(root).is_none());
    file.try_lock().unwrap();
    assert!(Watch::at(root).is_some());
    file.unlock().unwrap();
    assert!(Watch::at(root).is_none());
    fs::remove_file(&log).unwrap();
    symlink(root.join("build.lock"), &log).unwrap();
    assert!(Watch::at(root).is_none());
}
