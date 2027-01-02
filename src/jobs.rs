use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Error, Result},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod nup;
mod progress;
mod watch;
use progress::{BuildLog, Phase, elapsed};
pub use watch::Watch;
const ENGINE: &str = include_str!("../native/engine-id");
pub fn root() -> Result<PathBuf> {
    Ok(std::env::home_dir()
        .ok_or_else(|| Error::other("Home folder unavailable"))?
        .join("Library/Application Support/NX2AppleRust"))
}
fn check_dir(path: &Path) -> Result<()> {
    if !path.symlink_metadata()?.is_dir() {
        return Err(Error::other("Choose a folder, without a symbolic link"));
    }
    Ok(())
}
fn dump(path: &Path) -> Result<()> {
    check_dir(path)?;
    let base = if path.join("base").exists() {
        path.join("base")
    } else {
        path.to_owned()
    };
    for p in [&base, &base.join("exefs"), &base.join("romfs")] {
        check_dir(p)
            .map_err(|_| Error::other("Choose an extracted game with exefs and romfs folders"))?;
    }
    for file in ["main", "main.npdm"] {
        if !base
            .join("exefs")
            .join(file)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            return Err(Error::other(format!("Missing or invalid exefs/{file}")));
        }
    }
    Ok(())
}
fn is_nup(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("nup"))
}

// A single selected file goes to the build driver as a literal path. Passing
// its parent could silently include unrelated archives from the same folder.
pub fn input(path: &Path) -> Result<PathBuf> {
    let meta = path.symlink_metadata()?;
    if meta.is_file() && is_nup(path) {
        nup::open(path)?;
        return Ok(path.to_owned());
    }
    if !meta.is_dir() {
        return Err(Error::other(
            "Choose a regular .nup file or an extracted game folder.",
        ));
    }
    let mut package = None;
    for item in path.read_dir()? {
        let item = item?;
        let file = item.path();
        if is_nup(&file) && !item.file_name().as_encoded_bytes().starts_with(b"._") {
            if !item.file_type()?.is_file() {
                return Err(Error::other("A .nup input must be a regular file."));
            }
            if package.replace(file).is_some() {
                return Err(Error::other(
                    "Select one complete .nup file. This folder contains several.",
                ));
            }
        }
    }
    if let Some(file) = package {
        if path.join("exefs").exists() || path.join("base/exefs").exists() {
            return Err(Error::other(
                "Both a NUP and an extracted game are present. Select the .nup file directly or a separate extracted folder.",
            ));
        }
        nup::open(&file)?;
        Ok(file)
    } else {
        dump(path)?;
        Ok(path.to_owned())
    }
}

fn output_name(source: &Path) -> &str {
    let leaf = if is_nup(source) && source.is_file() {
        source.file_stem()
    } else {
        source.file_name()
    };
    leaf.and_then(|n| n.to_str())
        .filter(|n| !n.starts_with('.') && n.len() <= 120 && !n.contains([':', '\n', '\r']))
        .unwrap_or("Game")
}
fn installed(root: &Path) -> Result<PathBuf> {
    let error = || Error::other("Install the matching engine with setup.sh");
    let root = root.canonicalize().map_err(|_| error())?;
    let engine = root.join("runtime").canonicalize().map_err(|_| error())?;
    if engine.parent() != Some(root.as_path())
        || !engine
            .file_name()
            .is_some_and(|s| s.as_encoded_bytes().starts_with(b"host-"))
        || fs::read_to_string(engine.join(".engine-id"))
            .unwrap_or_default()
            .trim()
            != ENGINE.trim()
        || fs::read_to_string(engine.join(".feo-revision"))
            .unwrap_or_default()
            .trim()
            != env!("FEO_REVISION")
        || !engine
            .join("dm/host/gen/dmhost")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        return Err(error());
    }
    Ok(engine)
}

pub fn runtime_label() -> &'static str {
    let cpu = root()
        .and_then(|root| installed(&root))
        .and_then(|p| fs::read_to_string(p.join(".feo-cpu")))
        .unwrap_or_default();
    match cpu.trim() {
        "apple-m4" => "Game host  ·  M4 Max",
        "apple-m1" => "Game host  ·  Apple silicon",
        _ => "Setup required for builds",
    }
}

// Check these in the build worker. The UI only reads small version markers.
mod components;
use components::COMPONENTS;

fn digest(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::other("Invalid host component"));
    }
    let mut hash = Sha256::new();
    use std::io::Read;
    let mut buf = [0u8; 32768];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let mut text = String::with_capacity(64);
    for b in hash.finalize() {
        write!(text, "{b:02x}").unwrap();
    }
    Ok(text)
}
fn verify_components(engine: &Path) -> Result<()> {
    for (marker, name) in COMPONENTS {
        let path = engine.join(name);
        let expected = engine.join(marker);
        let meta = expected.symlink_metadata()?;
        if !meta.is_file()
            || meta.len() > 65
            || path.canonicalize()? != path
            || digest(&path)? != fs::read_to_string(expected)?.trim()
        {
            return Err(Error::other(
                "Installed build tools changed. Run setup.sh again.",
            ));
        }
    }
    Ok(())
}
// A normal build owns a new private working directory alongside its output.
// Never sweep Games, the shared cache, or a path left by a previous build.
fn with_build_storage<T>(
    root: &Path,
    run: &Path,
    keep_cache: bool,
    action: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    use std::os::unix::fs::MetadataExt;

    if keep_cache {
        let cache = root.join("Cache");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&cache)?;
        check_dir(&cache)?;
        return action(&cache);
    }

    check_dir(run)?;
    let work = run.join(".build");
    DirBuilder::new().mode(0o700).create(&work)?;
    let owned = work.symlink_metadata()?;
    let result = action(&work);
    // Wait until the driver exits (including cancellation) before removing
    // scratch. A user may have moved a build folder while it was running.
    let cleanup = match work.symlink_metadata() {
        Ok(now) if now.is_dir() && (now.dev(), now.ino()) == (owned.dev(), owned.ino()) => {
            fs::remove_dir_all(&work)
        }
        Ok(_) => Err(Error::other("The build folder changed")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    };
    match (result, cleanup) {
        (outcome, Ok(())) => outcome,
        (Err(e), Err(_)) => Err(Error::new(
            e.kind(),
            format!("{e} Check Games for leftover build files."),
        )),
        (Ok(_), Err(_)) => Err(Error::other(
            "Unable to clean up temporary files. Check the build folder in Games.",
        )),
    }
}

fn build_command(
    root: &Path,
    source: &Path,
    out: &Path,
    work: &Path,
    prebake: bool,
) -> Result<Command> {
    let engine = installed(root)?;
    verify_components(&engine)?;
    check_dir(work)?;
    let bin = root.join("python/bin");
    let mut cmd = Command::new(bin.join("python3"));
    cmd.env_clear()
        .env(
            "HOME",
            std::env::home_dir().ok_or_else(|| Error::other("Missing home"))?,
        )
        .env(
            "PATH",
            std::env::join_paths([
                bin,
                PathBuf::from("/opt/homebrew/bin"),
                "/usr/local/bin".into(),
                "/usr/bin".into(),
                "/bin".into(),
                "/usr/sbin".into(),
                "/sbin".into(),
            ])
            .map_err(Error::other)?,
        )
        .env("LANG", "en_US.UTF-8")
        .current_dir(&engine)
        .args(["-I", "-u", "scripts/build_ipa_from_nsp.py"])
        .arg(source)
        .args(["--platform", "mac-app", "--out"])
        .arg(out)
        .arg("--build-root")
        .arg(work)
        .args(["--progress", "lines"])
        .arg(if prebake { "--prebake" } else { "--no-prebake" });
    Ok(cmd)
}
fn cancelled() -> Error {
    Error::new(
        io::ErrorKind::Interrupted,
        "Build cancelled. Any partial files remain in Games.",
    )
}
fn build(
    source: &Path,
    prebake: bool,
    keep_cache: bool,
    cancel: Receiver<()>,
    progress: &Progress,
) -> Result<String> {
    let source = input(source)?;
    progress.advance(Phase::Tools)?;
    let root = root()?;
    check_dir(&root)?;
    let games = root.join("Games");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&games)?;
    check_dir(&games)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("build.lock"))?;
    lock.try_lock().map_err(|_| {
        Error::other("Another build or setup is running. Open Games to see the build folders.")
    })?;
    let run = games.join(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(Error::other)?
            .as_millis()
            .to_string(),
    );
    DirBuilder::new().mode(0o700).create(&run)?;
    let name = output_name(&source);
    let out = run.join(format!("{name}.app"));
    let log = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(run.join("build.log"))?;
    // Keep this run identifiable during long gaps in driver output. The
    // root lock owns exclusion. This marker is only a hint to observers.
    let _ = log.try_lock();
    with_build_storage(&root, &run, keep_cache, |work| {
        let mut cmd = build_command(&root, &source, &out, work, prebake)?;
        cmd.stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .stdin(Stdio::null());
        progress.advance(Phase::Building(None))?;
        let mut monitor = BuildLog::default();
        if let Err(error) = run_build(cmd, cancel, || {
            // Cancellation goes through run_build so the process group is
            // stopped and reaped before we release the build lock.
            let _ = progress.advance(Phase::Building(monitor.sample(&log, Instant::now())));
        }) {
            if error.kind() != io::ErrorKind::Interrupted
                && let Ok(reason) = failure_reason(&log)
            {
                return Err(Error::other(format!("{reason}. See build.log in Games.")));
            }
            return Err(error);
        }
        Ok(())
    })?;
    progress.advance(Phase::Verifying)?;
    verify(&out)?;
    Ok("Build complete. Choose Play and select the app in Games.".into())
}
fn run_build(mut cmd: Command, cancel: Receiver<()>, mut sample: impl FnMut()) -> Result<()> {
    let mut child = cmd.process_group(0).spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(Error::other(format!(
                    "Build failed ({status}). See build.log in Games."
                )))
            };
        }
        if !matches!(
            cancel.recv_timeout(Duration::from_millis(500)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            // The child leads a new process group. Keep it unreaped until signaling is done so the PID cannot be reused.
            let group = -(child.id() as i32);
            unsafe {
                libc::kill(group, libc::SIGTERM);
            }
            thread::sleep(Duration::from_secs(2));
            unsafe {
                libc::kill(group, libc::SIGKILL);
            }
            child.wait()?;
            return Err(cancelled());
        }
        sample();
    }
}
fn verify(app: &Path) -> Result<()> {
    check_dir(app)?;
    if app.extension().is_none_or(|s| s != "app")
        || !app
            .join("Contents/MacOS/nxnative")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        return Err(Error::other("Choose a Mac app built by nxnative"));
    }
    check_dir(&app.join("Contents"))?;
    check_dir(&app.join("Contents/MacOS"))?;
    let plist = app.join("Contents/Info.plist");
    if !plist.symlink_metadata()?.is_file() {
        return Err(Error::other("Invalid bundle metadata"));
    }
    let exe = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleExecutable", "raw", "-o", "-"])
        .arg(plist)
        .output()?;
    if !exe.status.success() || exe.stdout.strip_suffix(b"\n").unwrap_or(&exe.stdout) != b"nxnative"
    {
        return Err(Error::other("Unexpected app executable"));
    }
    if !Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "--deep"])
        .arg(app)
        .status()?
        .success()
    {
        return Err(Error::other(
            "Signature verification failed. Rebuild the app.",
        ));
    }
    Ok(())
}
const LAUNCH_ACCEPTED: &str = "Launch request accepted by macOS.";
#[derive(Clone, Copy)]
pub struct PlayOptions {
    pub hud: bool,
    pub mute: bool,
    pub host_cap: bool,
}

fn play_command(app: &Path, options: PlayOptions) -> Command {
    let PlayOptions {
        hud,
        mute,
        host_cap,
    } = options;
    let mut cmd = Command::new("/usr/bin/open");
    for setting in [
        "DM_LAUNCHER=0",
        "DM_AUDIO=1",
        if mute {
            "DM_AUDIO_MUTE=1"
        } else {
            "DM_AUDIO_MUTE=0"
        },
        if hud {
            "MTL_HUD_ENABLED=1"
        } else {
            "MTL_HUD_ENABLED=0"
        },
        if hud {
            "DM_METAL_HUD=1"
        } else {
            "DM_METAL_HUD=0"
        },
    ] {
        cmd.arg("--env").arg(setting);
    }
    // Leave the configured target alone when enabled. Zero returns timing
    // to the game. It does not ask the host for an unsupported higher rate.
    if !host_cap {
        cmd.args(["--env", "DM_FPS_TARGET=0"]);
    }
    cmd.arg(app);
    cmd
}

fn play(app: &Path, options: PlayOptions, progress: &Progress) -> Result<String> {
    verify(app)?;
    progress.advance(Phase::Opening)?;
    if !play_command(app, options).status()?.success() {
        return Err(Error::other("macOS declined the launch"));
    }
    Ok(LAUNCH_ACCEPTED.into())
}

pub enum Job {
    Build {
        source: PathBuf,
        prebake: bool,
        keep_cache: bool,
    },
    Play(PathBuf, PlayOptions),
}
// One replaceable snapshot per job. No queue of log updates can accumulate
// while the UI is paused, and the mutex never covers I/O or an AppKit call.
#[derive(Clone)]
struct Progress(Arc<Mutex<Phase>>);
impl Progress {
    fn advance(&self, phase: Phase) -> Result<()> {
        let mut current = self.0.lock().unwrap();
        if *current == Phase::Stopping {
            return Err(cancelled());
        }
        *current = phase;
        Ok(())
    }
}
pub enum Update {
    Active { text: String, cancellable: bool },
    Finished(String),
}
pub struct Running {
    cancel: Sender<()>,
    result: Receiver<(Result<String>, Duration)>,
    progress: Progress,
    started: Instant,
    displayed: Option<(Phase, u64)>,
}
impl Running {
    pub fn cancel(&self) -> bool {
        let mut phase = self.progress.0.lock().unwrap();
        if !phase.cancellable() || self.cancel.send(()).is_err() {
            return false;
        }
        *phase = Phase::Stopping;
        true
    }

    pub fn poll(&mut self) -> Option<Update> {
        self.poll_at(Instant::now())
    }
    fn poll_at(&mut self, now: Instant) -> Option<Update> {
        match self.result.try_recv() {
            Ok((result, duration)) => {
                let text = result.unwrap_or_else(|error| error.to_string());
                return Some(Update::Finished(format!(
                    "{text}  ·  {} elapsed",
                    elapsed(duration.as_secs())
                )));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                return Some(Update::Finished("Worker stopped unexpectedly.".into()));
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let phase = *self.progress.0.lock().unwrap();
        let seconds = now.saturating_duration_since(self.started).as_secs();
        if self.displayed == Some((phase, seconds)) {
            return None;
        }
        self.displayed = Some((phase, seconds));
        Some(Update::Active {
            text: phase.message(seconds),
            cancellable: phase.cancellable(),
        })
    }
}
impl Job {
    pub fn start(self) -> Result<Running> {
        let (cancel, rx) = mpsc::channel();
        let (tx, result) = mpsc::channel();
        let progress = Progress(Arc::new(Mutex::new(match self {
            Self::Build { .. } => Phase::Input,
            Self::Play(..) => Phase::Verifying,
        })));
        let worker = progress.clone();
        let started = Instant::now();
        thread::Builder::new()
            .name("nx-worker".into())
            .spawn(move || {
                let outcome = match self {
                    Self::Build {
                        source,
                        prebake,
                        keep_cache,
                    } => build(&source, prebake, keep_cache, rx, &worker),
                    Self::Play(path, options) => play(&path, options, &worker),
                };
                let _ = tx.send((outcome, started.elapsed()));
            })?;
        Ok(Running {
            cancel,
            result,
            progress,
            started,
            displayed: None,
        })
    }
}

fn failure_reason(log: &fs::File) -> Result<&'static str> {
    use std::os::unix::fs::FileExt;
    let size = log.metadata()?.len();
    let offset = size.saturating_sub(16384);
    let mut bytes = vec![0; (size - offset) as usize];
    log.read_exact_at(&mut bytes, offset)?;
    let text = String::from_utf8_lossy(&bytes);
    include_str!("failures.txt")
        .lines()
        .find(|s| text.contains(s))
        .ok_or_else(|| Error::other("Unclassified failure"))
}
#[cfg(test)]
mod tests;
