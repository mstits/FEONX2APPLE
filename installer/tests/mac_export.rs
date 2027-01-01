//! Check both the exported inventory and the finished Mac runtime. The host
//! build may create files after the installer has written the inventory.
use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const SHADER_INPUT: &str = "dm/ios/tools/ios_metal.py";

fn unwanted(path: &str) -> bool {
    let file = Path::new(path);
    if file.starts_with("dm/tools/tests")
        || file.starts_with("dm/tools/fuzz")
        || file.starts_with("dm/gfx/tools/ampere_orin")
    {
        return true;
    }
    if path.starts_with("dm/ios/") {
        return path != "dm/ios/tools" && path != SHADER_INPUT;
    }
    matches!(
        path,
        "dm/host/audio_input_ios.m"
            | "dm/host/ios_audio_session.h"
            | "dm/tools/tests/test_ipa_tables.py"
            | "scripts/push_romfs.sh"
            | "docs/images/nier-iphone17-pro-max-bunker-gameplay.png"
    ) || path.split('/').any(|part| {
        let Some((_, ext)) = part.rsplit_once('.') else {
            return false;
        };
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "cs" | "csproj"
                | "swift"
                | "swiftmodule"
                | "ipa"
                | "app"
                | "appex"
                | "framework"
                | "xcframework"
                | "xcodeproj"
                | "xcworkspace"
                | "pbxproj"
        )
    })
}

// The Mac GL and Vulkan tools import the shared module. Its interpreter
// cache may appear after installation, never in the source manifest.
fn shader_cache(name: &str) -> bool {
    const CACHE: &str = "dm/ios/tools/__pycache__";
    name == CACHE
        || name
            .strip_prefix(CACHE)
            .and_then(|file| file.strip_prefix("/ios_metal.cpython-"))
            .is_some_and(|suffix| !suffix.contains('/') && suffix.ends_with(".pyc"))
}

fn check_tree(root: &Path, dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = path.strip_prefix(root)?.to_string_lossy();
        ensure!(
            !unwanted(&name) || shader_cache(&name),
            "Unexpected installed artifact {name}"
        );
        if entry.file_type()?.is_dir() {
            check_tree(root, &path)?;
        }
    }
    Ok(())
}

#[test]
fn reject_mobile_artifacts_inside_other_directories() {
    for ext in [
        "swift",
        "SwiftModule",
        "ipa",
        "app",
        "appex",
        "framework",
        "xcframework",
        "xcodeproj",
        "xcworkspace",
        "pbxproj",
    ] {
        for level in 0..20 {
            let folder = "subdir/".repeat(level);
            let path = format!("{folder}Widget.{ext}");
            assert!(unwanted(&path));
            assert!(unwanted(&format!("{path}/Contents/Info.plist")));
            assert!(!unwanted(&format!("{path}.md")));
        }
    }
    assert!(unwanted("dm/ios/project.yml"));
    assert!(unwanted("dm/ios/tools/build_ipa.sh"));
    assert!(!unwanted(SHADER_INPUT));
    assert!(unwanted("dm/tools/tests/test_uepak_iostore.py"));
    assert!(unwanted("dm/tools/fuzz/known.tsv"));
    assert!(unwanted("dm/gfx/tools/ampere_orin"));
    assert!(unwanted("dm/gfx/tools/ampere_orin/capture.py"));
    assert!(!unwanted("dm/gfx/tools/dmsh_ampere.py"));
    let cache = "dm/ios/tools/__pycache__/ios_metal.cpython-314.pyc";
    assert!(unwanted(cache) && shader_cache(cache));
    assert!(!shader_cache(
        "dm/ios/tools/__pycache__/pack_ipa.cpython-314.pyc"
    ));
}

#[test]
#[ignore = "requires a Mac runtime installed by setup.sh"]
fn mac_export() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    let runtime = base.join("runtime").canonicalize()?;
    let manifest = fs::read_to_string(runtime.join(".engine-files"))?;
    for name in manifest.lines() {
        ensure!(!unwanted(name), "Unexpected Mac manifest entry {name}");
    }
    check_tree(&runtime, &runtime)?;

    // This input is included in the pinned shader translation digest even
    // when compiling exclusively for macOS. Recompute without updating it.
    ensure!(
        manifest.lines().any(|line| line == SHADER_INPUT)
            && runtime.join(SHADER_INPUT).symlink_metadata()?.is_file(),
        "Missing shared Metal input"
    );
    let output = Command::new(base.join("python/bin/python3"))
        .env_clear()
        .args(["-I", "-S", "-B"])
        .arg(runtime.join("dm/gfx/tools/dmsh_chain.py"))
        .output()?;
    ensure!(
        output.status.success(),
        "Shader digest failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let tag = std::str::from_utf8(&output.stdout)?.trim();
    let header = fs::read_to_string(runtime.join("dm/gfx/nvn/dmsh_chain.h"))?;
    let define = format!("#define DMSH_CHAIN \"{tag}\"");
    ensure!(
        tag.len() == 12
            && tag.bytes().all(|byte| byte.is_ascii_hexdigit())
            && header.lines().any(|line| line == define),
        "Installed shader inputs disagree with host header"
    );
    println!("Mac runtime and manifest passed, shader chain {tag} matches the host header");
    Ok(())
}
