//! Shared setup for differential tests against the pinned and installed drivers.
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub struct Harness {
    python: PathBuf,
    engine: PathBuf,
    runtime: PathBuf,
}

impl Harness {
    /// Resolve the runtime symlink once so a concurrent setup cannot switch
    /// versions between checking the markers and launching the installed probe.
    pub fn load(extra: &[(&str, &str)]) -> Result<Self> {
        let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
            .join("Library/Application Support/NX2AppleRust")
            .canonicalize()?;
        let runtime = base.join("runtime").canonicalize()?;
        let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine")
            .canonicalize()?;
        let required = [
            (".feo-pack", "dm/mac/feo-pack"),
            (".feo-script", "scripts/build_ipa_from_nsp.py"),
        ];
        for (marker, name) in required.into_iter().chain(extra.iter().copied()) {
            let path = runtime.join(name);
            ensure!(path.symlink_metadata()?.is_file(), "Invalid {name}");
            let stamp = runtime.join(marker);
            let meta = stamp.symlink_metadata()?;
            ensure!(meta.is_file() && meta.len() <= 4096, "Invalid {marker}");
            let mut digest = String::with_capacity(64);
            for byte in Sha256::digest(fs::read(path)?) {
                write!(digest, "{byte:02x}")?;
            }
            ensure!(
                fs::read_to_string(stamp)?.trim() == digest,
                "Changed {name}"
            );
        }
        // Keep the venv path even when the interpreter is a symlink.
        Ok(Self {
            python: base.join("python/bin/python3"),
            engine,
            runtime,
        })
    }

    #[allow(dead_code)]
    pub fn check_revision(&self) -> Result<()> {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../native/id.sh");
        let revision = Command::new(script).output()?;
        ensure!(
            revision.status.success()
                && revision.stdout == fs::read(self.runtime.join(".feo-revision"))?,
            "The installed runtime does not match this checkout. Run ./setup.sh first."
        );
        Ok(())
    }

    #[allow(dead_code)]
    pub fn graphics_tools(&self, installed: bool) -> PathBuf {
        let root = if installed {
            &self.runtime
        } else {
            &self.engine
        };
        root.join("dm/gfx/tools")
    }

    /// Run the native translator directly, without resolving the runtime link again.
    #[allow(dead_code)]
    pub fn translator(&self, installed: bool) -> PathBuf {
        self.graphics_tools(installed)
            .join("dmsh_xlate_bin/dmsh_xlate")
    }

    #[allow(dead_code)]
    /// The caller owns a temporary work directory and chooses whether the
    /// two probes see the same fixtures (e.g. when comparing timestamps).
    pub fn command(&self, work: &Path, code: &str, mode: &str) -> Result<Command> {
        let root = match mode {
            "reference" => &self.engine,
            "installed" => &self.runtime,
            _ => bail!("Unknown comparison mode {mode}"),
        };
        let home = work.canonicalize()?;
        let mut cmd = Command::new(&self.python);
        cmd.current_dir(&home)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("CFFIXED_USER_HOME", &home)
            .env("TMPDIR", &home)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .args(["-I", "-B", "-c", code])
            .arg(root)
            .arg(mode);
        Ok(cmd)
    }
}
