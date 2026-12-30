//! Direct entry point of a packaged game. No compiler or scripting runtime is
//! needed to start it. Replace this process so signals reach the host directly.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("Apple silicon macOS only");
mod profile;
mod settings;
use anyhow::{Context, Result, bail, ensure};
use objc2_foundation::{NSArray, NSBundle, NSString};
use std::{
    env, fs,
    io::{self, Read},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::Command,
};
fn optional(path: &Path) -> Result<Option<String>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(file.metadata()?.is_file(), "Expected a regular file");
    let mut text = String::new();
    file.take(1_048_577).read_to_string(&mut text)?;
    ensure!(text.len() <= 1_048_576, "Configuration exceeds 1 MiB");
    Ok(Some(text))
}
fn directory(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    ensure!(path.symlink_metadata()?.is_dir(), "Invalid data directory");
    Ok(())
}
fn asset(contents: &Path, bundle: &str, name: &str) -> PathBuf {
    let path = contents.join(format!("PlugIns/{bundle}.bundle/Contents/Resources/{name}"));
    if path.exists() {
        path
    } else {
        contents.join("Resources").join(name)
    }
}
fn safe_relative(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\0')
        && Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}
fn info(name: &str) -> Option<String> {
    let value = NSBundle::mainBundle().objectForInfoDictionaryKey(&NSString::from_str(name))?;
    Some(value.downcast_ref::<NSString>()?.to_string())
}
fn modules(dm: &Path) -> Result<()> {
    let value = NSBundle::mainBundle()
        .objectForInfoDictionaryKey(&NSString::from_str("DMModuleFiles"))
        .context("Missing module inventory")?;
    let files = value
        .downcast_ref::<NSArray>()
        .context("Invalid inventory")?;
    ensure!((1..=4096).contains(&files.count()), "Bad inventory size");
    for i in 0..files.count() {
        let file = files.objectAtIndex(i);
        let name = file
            .downcast_ref::<NSString>()
            .context("Invalid module")?
            .to_string();
        ensure!(
            safe_relative(&name)
                && !name.contains('/')
                && dm.join(name).symlink_metadata()?.is_file(),
            "Invalid module path"
        );
    }
    Ok(())
}
fn verify_save_volume(save: &Path) -> Result<()> {
    // A first run has no save folder yet. Check its nearest existing ancestor
    // before creating anything. The host relies on APFS clone and swap.
    let mut parent = save;
    while !parent.try_exists()? {
        parent = parent.parent().context("No parent volume for saves")?;
    }
    let name = std::ffi::CString::new(parent.as_os_str().as_encoded_bytes())?;
    let mut out = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: Darwin fills one statfs on success. The path is NUL terminated
    // and the output buffer remains uniquely borrowed during the call.
    if unsafe { libc::statfs(name.as_ptr(), out.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: the call above returned success.
    let stat = unsafe { out.assume_init() };
    ensure!(
        stat.f_fstypename.starts_with(&[97, 112, 102, 115, 0])
            && stat.f_flags & libc::MNT_RDONLY as u32 == 0,
        "Game saves require a writable APFS volume"
    );
    Ok(())
}

fn save_folder(sup: &Path, library: &Path, id: &str, choice: Option<&String>) -> Result<PathBuf> {
    if let Some(raw) = choice.filter(|s| !s.is_empty()) {
        return Ok(sup.join(raw));
    }
    if let Some(record) = optional(&sup.join("save-location"))? {
        let saved = PathBuf::from(record.lines().next().context("Empty save location")?);
        ensure!(
            saved.is_absolute() && saved.is_dir(),
            "Existing save location unavailable. Reconnect the save volume before playing."
        );
        return Ok(saved);
    }
    let current = sup.join("save");
    let library_save = library.join("save").join(id);
    if library.join(".nx2apple-library").is_file() && library_save.is_dir() {
        ensure!(
            !current.is_dir(),
            "Multiple save locations. Set DM_SAVE explicitly."
        );
        return Ok(library_save);
    }
    Ok(current)
}

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {}
fn consent() -> bool {
    use objc2::{class, msg_send, runtime::Bool};
    use objc2_foundation::{NSDate, NSRunLoop};
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();
    let reply = block2::RcBlock::new(move |allowed: Bool| {
        let _ = tx.send(allowed.as_bool());
    });
    // SAFETY: called on the main thread after explicit opt-in. AVAudioApplication
    // copies this block for async delivery. Only the sender crosses threads.
    unsafe {
        let _: () = msg_send![class!(AVAudioApplication),requestRecordPermissionWithCompletionHandler:&*reply];
    }
    let event_loop = NSRunLoop::currentRunLoop();
    loop {
        match rx.try_recv() {
            Ok(ok) => return ok,
            Err(mpsc::TryRecvError::Disconnected) => return false,
            Err(mpsc::TryRecvError::Empty) => {
                event_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05))
            }
        }
    }
}
fn main() -> Result<()> {
    if env::var_os("DM_PREFLIGHT").is_some() {
        return Ok(());
    }
    let check = env::args_os().nth(1).is_some_and(|s| s == "--check-launch");
    if env::args_os().any(|s| s == "--update-prewarm") {
        println!(r#"{{"result":"unavailable"}}"#);
        std::process::exit(2)
    }
    let exe = env::current_exe()?;
    let contents = exe
        .ancestors()
        .nth(2)
        .context("Missing Contents directory")?;
    let library = contents.ancestors().nth(2).context("Missing app parent")?;
    let res = contents.join("Resources");
    let host = contents.join("MacOS/dmhost");
    let dm = res.join("dm");
    let stat = host.symlink_metadata()?;
    ensure!(
        stat.is_file() && stat.permissions().mode() & 0o111 != 0,
        "Invalid game host"
    );
    let id = info("DMTitleID").context("Missing title ID")?;
    ensure!(
        id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid title ID"
    );
    modules(&dm)?;
    profile::validate(&res, &id)?;
    let mut rom = asset(contents, "GameData", "romfs.img");
    if !rom.is_file() {
        rom = asset(contents, "GameData", "romfs");
        ensure!(rom.is_dir(), "Missing game content");
        if let Some(marker) = info("DMRomfsMarker").filter(|s| !s.is_empty()) {
            ensure!(
                safe_relative(&marker) && rom.join(marker).exists(),
                "Missing game marker"
            );
        }
    } else {
        ensure!(
            rom.symlink_metadata()?.is_file() && rom.metadata()?.len() >= 32,
            "Incomplete game image"
        );
    }
    let home = env::home_dir().context("No home directory")?;
    let sup = home.join("Library/Application Support/nxnative").join(&id);
    let temp = sup.join("temp");
    let logs = home.join("Library/Logs/nxnative");
    let mut vars = settings::load(&dm, &sup)?;
    for name in ["DM_GAME_PROFILE", "DM_PROFILE"] {
        ensure!(
            vars.remove(name).is_none_or(|v| v.is_empty()),
            "Custom game profiles are disabled for packaged apps"
        );
    }
    let save = save_folder(&sup, library, &id, vars.get("DM_SAVE"))?;
    verify_save_volume(&save)?;
    if vars
        .remove("DM_SAVE_SYNC")
        .or_else(|| settings::saved("cloudSaves.folder"))
        .is_some_and(|s| !s.is_empty() && s != "0")
    {
        bail!("This runner supports local saves only. Use the original app for synced saves.")
    }
    if let Some(lang) = info("DMLanguage").filter(|s| !s.is_empty()) {
        vars.entry("DM_LANG".into()).or_insert(lang);
    }
    for key in ["DM_WINDOW", "DM_AUDIO"] {
        vars.entry(key.into()).or_insert_with(|| "1".into());
    }
    let mut cmd = Command::new(&host);
    cmd.arg(&dm).current_dir(&sup);
    // Supply validated overrides to the child only. Do not mutate the global
    // environment while native framework threads may be running.
    for (k, _) in env::vars_os() {
        if k.as_encoded_bytes().starts_with(b"DM_") {
            cmd.env_remove(k);
        }
    }
    let mut overlays = vec![];
    if let Some(extra) = vars.remove("DM_ROMFS_OVERLAY") {
        overlays.extend(env::split_paths(&extra).filter(|p| !p.as_os_str().is_empty()))
    }
    let mods = asset(contents, "Mods", "mods");
    if mods.is_dir() {
        let mut parts = vec![];
        for item in fs::read_dir(mods)? {
            let item = item?;
            if item.file_type()?.is_dir() && !item.file_name().as_encoded_bytes().starts_with(b".")
            {
                parts.push(item.path())
            }
        }
        parts.sort();
        overlays.extend(parts);
    }
    if !overlays.is_empty() {
        cmd.env("DM_ROMFS_OVERLAY", env::join_paths(overlays)?);
    }
    let mut paths = vec![
        ("DM_ROOT", sup.clone()),
        ("DM_SAVE", save.clone()),
        ("DM_TEMP", temp.clone()),
        ("DM_ROMFS", rom),
        ("DM_ALBUM_DIR", home.join("Pictures/nxnative").join(&id)),
        ("DM_SYSTEM_DIR", sup.with_file_name("system")),
        ("DM_MSL_DIR", asset(contents, "ShaderLibraries", "msl")),
        ("DM_FONT_DIR", dm.join("font")),
        ("DM_NVN_MISSING_KEYS", sup.join("shader_missing.txt")),
    ];
    for (k, p) in [
        ("DM_NVN_SHMAP", dm.join("shader_map.tsv")),
        ("DM_CONTROL_NACP", res.join("control.nacp")),
        ("DM_HTML", res.join("html")),
        ("DM_AOC_DIR", asset(contents, "AddOnContent", "aoc")),
        ("DM_PSO_BUNDLE", asset(contents, "PipelineArchive", "pso")),
        (
            "DM_ROMFS_PROGRAMS",
            asset(contents, "GameDataPrograms", "romfs_programs"),
        ),
    ] {
        if p.exists() {
            paths.push((k, p));
        }
    }
    let programs = optional(&dm.join("programs.tsv"))?;
    if check {
        println!("FEONX2APPLE launch plan verified");
        return Ok(());
    }
    for p in [&sup, &temp, &logs, &save] {
        directory(p)?;
    }
    verify_save_volume(&save)?;
    // One active session per title. Inherit the lock across exec so it lasts
    // exactly as long as the game, even if the desktop launcher closes.
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(sup.join("feo.lock"))?;
    lock.try_lock()
        .context("Another game session is using these saves")?;
    use std::os::fd::AsRawFd;
    // SAFETY: lock owns the valid descriptor until exec replaces our image.
    if unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_SETFD, 0) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if let Some(programs) = programs {
        let path = sup.join("programs.tsv");
        let mut text = programs;
        for (token, p) in [
            ("@R@", res.as_path()),
            ("@C@", contents),
            ("@S@", sup.as_path()),
        ] {
            let s = p.to_str().context("Program paths must be UTF-8")?;
            ensure!(
                !s.contains(['\t', '\r', '\n']),
                "Invalid path in program table"
            );
            text = text.replace(token, s);
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&sup)?;
        use std::io::Write;
        tmp.write_all(text.as_bytes())?;
        tmp.persist(&path)?;
        paths.push(("DM_PROGRAMS", path));
    }
    if vars.get("DM_MIC").is_some_and(|s| s == "1")
        && (info("NSMicrophoneUsageDescription").is_none() || !consent())
    {
        vars.insert("DM_MIC".into(), "0".into());
    }
    let log = logs.join(format!("{id}.log"));
    if log.try_exists()? {
        fs::rename(&log, logs.join(format!("{id}.prev.log")))?;
    }
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(log)?;
    cmd.stdout(file.try_clone()?).stderr(file);
    Err(cmd.envs(vars).envs(paths).exec().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protect_saves_and_reject_escapes() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        for i in 0..200 {
            let save = root.join(format!("save-{i}"));
            fs::write(
                root.join("save-location"),
                save.as_os_str().as_encoded_bytes(),
            )
            .unwrap();
            assert!(save_folder(root, root, "id", None).is_err());
            fs::create_dir(&save).unwrap();
            assert_eq!(save_folder(root, root, "id", None).unwrap(), save);
            assert!(!safe_relative(&format!("../file-{i}")));
            assert!(safe_relative(&format!("data/file-{i}")));
        }
    }
}
