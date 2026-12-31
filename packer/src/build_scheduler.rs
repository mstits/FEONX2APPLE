//! Native preflight for the Mac build. All probes run before extraction and
//! inherit the exact environment the driver will give the build tools.
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::{
    env,
    ffi::CString,
    fs::File,
    io::{Read, Seek},
    os::unix::{ffi::OsStrExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const TOOLS: &[(&str, &str)] = &[
    ("xcodebuild", "Xcode"),
    ("zstd", "brew install zstd"),
    ("make", "Xcode"),
    ("glslangValidator", "brew install glslang"),
];

fn executable(path: &Path) -> bool {
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: name stays NUL-terminated and live for this access check.
    path.is_file() && unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0
}

fn which(name: &Path, dirs: &[PathBuf]) -> bool {
    if name.as_os_str().as_bytes().contains(&b'/') {
        executable(name)
    } else {
        dirs.iter().any(|dir| executable(&dir.join(name)))
    }
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().context("Expected UTF-8 build argument")
}

fn sdk_version(
    sdk: &str,
    floor: &str,
    minimum: &str,
    recommended: &str,
    version: Option<&PathBuf>,
) -> Result<()> {
    let reported;
    let raw = match version {
        Some(value) => text(value)?,
        None => {
            let output = Command::new("xcrun")
                .args(["--sdk", sdk, "--show-sdk-version"])
                .output()?;
            if !output.status.success() {
                return Ok(());
            }
            reported = String::from_utf8_lossy(&output.stdout).into_owned();
            &reported
        }
    };
    let raw = raw.trim();
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let major = digits(raw);
    // The driver allows unknown SDK versions through to the Metal probe.
    if major == 0 {
        return Ok(());
    }
    let minor = raw[major..].strip_prefix('.').map_or(0, digits);
    let end = major + if minor == 0 { 0 } else { minor + 1 };
    let found = &raw[..end];
    let parse = |v: &str| {
        let (a, b) = v.split_once('.').unwrap_or((v, "0"));
        (
            a.parse::<u64>().unwrap_or(u64::MAX),
            b.parse::<u64>().unwrap_or(u64::MAX),
        )
    };
    ensure!(
        parse(found) >= parse(floor),
        "the selected Xcode is too old (its {sdk} SDK is {found}): nxnative needs Xcode {minimum} or later (recommended: {recommended}), from https://developer.apple.com/download/all/. With several installed, select it with sudo xcode-select -s <its .app>"
    );
    Ok(())
}

// File captures cannot deadlock on a full stderr pipe or a descendant holding
// the pipe open after a failed launch. Never leave a timed-out probe running.
fn start(path: &Path, timeout: Duration) -> Result<(ExitStatus, String, String)> {
    let capture = || tempfile::tempfile().or_else(|_| tempfile::tempfile_in("/tmp"));
    let stdout = capture()?;
    let stderr = capture()?;
    let mut child = Command::new(path)
        .arg("--source-sha")
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let now = Instant::now();
    let mut delay = Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let remaining = timeout.saturating_sub(now.elapsed());
        if remaining.is_zero() {
            let _ = child.kill();
            child.wait()?;
            bail!("timed out after {} seconds", timeout.as_secs_f64());
        }
        thread::sleep(delay.min(remaining));
        delay = (2 * delay).min(Duration::from_millis(25));
    };
    let read = |mut file: File| -> Result<String> {
        file.rewind()?;
        let mut bytes = Vec::new();
        file.take(64 * 1024).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
    };
    Ok((status, read(stdout)?, read(stderr)?))
}

fn translator(path: &Path, seconds: &Path) -> Result<()> {
    let timeout = Duration::try_from_secs_f64(text(seconds)?.parse()?)?;
    let (status, out, err) = start(path, timeout).map_err(|e| {
        anyhow::anyhow!(
            "the shader translator does not start ({e}): {}",
            path.display()
        )
    })?;
    if status.success() && !out.is_empty() {
        return Ok(());
    }
    let code = status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(1));
    let why = err
        .lines()
        .chain(out.lines())
        .next()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("exit code {code}"));
    bail!(
        "the shader translator does not run ({why}): {} is the committed native executable; check out the repository again if it is missing or damaged",
        path.display()
    )
}

fn preflight(
    xlate: &Path,
    seconds: &Path,
    floor: &str,
    minimum: &str,
    recommended: &str,
) -> Result<()> {
    let paths = env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<_> = if paths.is_empty() {
        Vec::new()
    } else {
        env::split_paths(&paths).collect()
    };
    let missing: Vec<_> = TOOLS
        .iter()
        .filter(|(tool, _)| !which(Path::new(tool), &dirs))
        .map(|(tool, how)| format!("{tool} ({how})"))
        .collect();
    ensure!(
        missing.is_empty(),
        "tools not found: {}",
        missing.join(", ")
    );
    sdk_version("macosx", floor, minimum, recommended, None)?;
    let args = ["-sdk", "macosx", "metal", "--version"];
    let mut metal = Command::new("xcrun").args(args).output()?;
    if !metal.status.success() {
        metal = Command::new("xcrun")
            .arg("--kill-cache")
            .args(args)
            .output()?;
    }
    let err = String::from_utf8_lossy(&metal.stderr);
    ensure!(
        metal.status.success(),
        "the Metal compiler does not run ({}): install it with xcodebuild -downloadComponent MetalToolchain",
        err.trim().lines().next_back().unwrap_or("no output")
    );
    ensure!(
        xlate.exists(),
        "the shader translator is missing from the repository: {}",
        xlate.display()
    );
    translator(xlate, seconds)?;
    let cross = env::var_os("SPIRV_CROSS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            xlate
                .ancestors()
                .nth(2)
                .unwrap_or_else(|| Path::new("."))
                .join("spirv_cross_bin/spirv-cross")
        });
    ensure!(
        which(&cross, &dirs),
        "spirv-cross is missing or not executable: {}",
        cross.display()
    );
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    match args {
        [op, rest @ ..] if op == Path::new("python") => crate::tool_probe::run(rest),
        [op, path, extra @ ..] if op == Path::new("environment") => {
            let mut path = match text(path)? {
                "" => "/usr/bin:/bin:/usr/sbin:/sbin",
                path => path,
            }
            .to_owned();
            for fallback in extra {
                path.push(':');
                path.push_str(text(fallback)?);
            }
            let workers = thread::available_parallelism().map_or(8, usize::from);
            println!(
                "{}",
                json!({"set":{"PATH":path, "DM_SAVE_SYNC":"0"},"unset":["DM_SAVE_SYNC_CHOICE"],"workers":workers.to_string()})
            );
            Ok(())
        }
        [op, xlate, timeout, floor, minimum, recommended] if op == Path::new("check") => preflight(
            xlate,
            timeout,
            text(floor)?,
            text(minimum)?,
            text(recommended)?,
        ),
        [op, xlate, timeout] if op == Path::new("translator") => translator(xlate, timeout),
        [op, sdk, floor, minimum, recommended, version @ ..]
            if op == Path::new("sdk") && version.len() <= 1 =>
        {
            sdk_version(
                text(sdk)?,
                text(floor)?,
                text(minimum)?,
                text(recommended)?,
                version.first(),
            )
        }
        _ => bail!("Expected environment, python, check, sdk or translator"),
    }
}
