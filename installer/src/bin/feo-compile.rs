//! Build-time generators for the native macOS host, run from dm/host.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("The host compiler targets Apple silicon macOS");
#[path = "compile/arm32.rs"]
mod arm32;
#[path = "compile/gpu.rs"]
mod gpu;
#[path = "compile/metal.rs"]
mod metal;
#[path = "compile/profile.rs"]
mod profile;
use anyhow::{Result, bail, ensure};
use std::{env, fs, path::Path};

fn save(path: &Path, text: &str) -> Result<()> {
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(meta.is_file(), "Invalid generated header path");
        if fs::read(path)? == text.as_bytes() {
            return Ok(());
        }
    }
    fs::create_dir_all(path.parent().unwrap())?;
    feo_tools::atomic(path, text.as_bytes())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [mode, name, path] if matches!(mode.as_str(), "link" | "profile") => {
            profile::run(mode, name, Path::new(path))
        }
        [mode, path] if mode == "arm32" => arm32::generate(Path::new(path)),
        [mode] if mode == "gpu-architecture" => gpu::run(),
        [mode, rest @ ..] if mode == "metal" => metal::generate(rest),
        _ => bail!(
            "Expected link/profile GAME OUTPUT, arm32 HEADER, gpu-architecture or metal --sdk macosx [--min VERSION] HEADER SOURCES..."
        ),
    }
}
