//! Compare the installed language adapter with the pinned build driver.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

// The packed version takes priority, even if only the base lists the
// requested language. A missing or short control file has no known bits.
fn fixtures(work: &Path) -> Result<usize> {
    const FULL: usize = 0x4000;
    const FLAG_END: usize = 0x3030;
    let mut count = 0;
    for lang in 0..18 {
        let own = 1u32 << lang;
        let other = 1u32 << ((lang + 5) % 18);
        let unknown = !0x3ffff;
        let mixed = 0x4524_2fa7u32.rotate_left(lang);
        for (update, base, size) in [
            (Some(own), Some(other), FULL),
            (Some(other), Some(own), FULL),
            (None, Some(own | other), 0),
            (Some(0), Some(other), FULL),
            (Some(unknown), Some(own), FULL),
            (Some(u32::MAX), None, FLAG_END),
            (Some(!own), Some(own), FULL),
            (Some(mixed), Some(!mixed), FLAG_END),
            (None, None, 0),
            (Some(0), Some(unknown), FULL),
            (Some(unknown), None, FULL),
            (Some(0), Some(0), FULL),
            (Some(own), Some(other), FLAG_END - 1),
            (Some(other), Some(own), 0),
        ] {
            let dir = work.join(count.to_string());
            for (name, flags, len) in [("update ü", update, size), ("base copy", base, FULL)] {
                let folder = dir.join(name);
                fs::create_dir_all(&folder)?;
                if let Some(flags) = flags {
                    let mut bytes = [0; FULL];
                    bytes[0x302c..FLAG_END].copy_from_slice(&flags.to_le_bytes());
                    fs::write(folder.join("control.nacp"), &bytes[..len])?;
                }
            }
            count += 1;
        }
    }
    Ok(count)
}

// Import the two drivers in separate interpreters. Only the reference side
// reconstructs the original three calls that the installed adapter batches.
const PROBE: &str = r#"
import json, sys
from pathlib import Path
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(root / 'scripts'), str(root / 'dm/tools')]
import build_ipa_from_nsp as driver, nacp
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'
assert Path(nacp.__file__).samefile(root / 'dm/tools/nacp.py')
driver.nacp = nacp
calls = []
def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    native = driver._driver_plan
    def trace(stage, **facts):
        if stage == 'language': calls.append(facts['op'])
        return native(stage, **facts)
    driver._driver_plan = trace

codes = [code for code, name in nacp.LANGUAGES]
assert len(codes) == 18
aliases = ['en', 'ENGLISH', ' zh_cn ', 'ZH-TW', 'pl-PL', 'zh', 'x-private', '???', '']
for code, name in nacp.LANGUAGES:
    aliases.extend([code, code.swapcase().replace('-', '_'), name, '  ' + name.upper() + '\t'])
for typed in aliases:
    print(json.dumps([typed, driver.language_code(typed)]))

def result(fn, *args):
    try: return ['ok', fn(*args)]
    except driver.BuildError as error: return ['error', str(error)]

for i in range(int(sys.argv[3])):
    index, variant = divmod(i, 14)
    want = codes[index]
    asked = variant not in (3, 7, 10, 13)
    dirs = [Path(str(i)) / name for name in ('update ü', 'base copy')]
    seed = {8: [], 9: [want], 10: ['ja', 'en-GB'], 11: ['th', 'pl']}.get(variant, ['de'])
    def select():
        if installed: return driver._feo_languages(want, asked, seed, *dirs)
        path = driver.languages_control(*dirs)
        have = nacp.languages(path) or seed
        return path, have, driver.game_language(want, asked, have)
    calls.clear()
    choice = result(select)
    if installed: assert calls == ['select'], (i, calls)
    row = [i, want, asked, choice]
    if variant in (1, 4, 7, 10, 12):
        path = driver.languages_control(*dirs)
        available = nacp.languages(path)
        row.extend([path, driver.language_list(available),
                    result(driver.game_language, want, asked, available)])
    print(json.dumps(row, default=str))
"#;

fn probe(python: &Path, root: &Path, work: &Path, count: usize, mode: &str) -> Result<String> {
    let out = Command::new(python)
        .current_dir(work)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", work)
        .env("TMPDIR", work)
        .args(["-I", "-B", "-c", PROBE])
        .arg(root)
        .arg(mode)
        .arg(count.to_string())
        .output()?;
    ensure!(
        out.status.success(),
        "{mode} language probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust language selector"]
fn languages() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    let runtime = base.join("runtime").canonicalize()?;
    for (marker, name) in [
        (".feo-script", "scripts/build_ipa_from_nsp.py"),
        (".feo-pack", "dm/mac/feo-pack"),
    ] {
        let path = runtime.join(name);
        ensure!(path.symlink_metadata()?.is_file(), "Invalid {name}");
        let mut hash = String::with_capacity(64);
        for byte in Sha256::digest(fs::read(path)?) {
            write!(hash, "{byte:02x}")?;
        }
        ensure!(
            fs::read_to_string(runtime.join(marker))?.trim() == hash,
            "Changed {name}"
        );
    }
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine")
        .canonicalize()?;
    let python = base.join("python/bin/python3");
    let work = tempfile::tempdir()?;
    let count = fixtures(work.path())?;
    let expected = probe(&python, &engine, work.path(), count, "reference")?;
    let actual = probe(&python, &runtime, work.path(), count, "installed")?;
    assert_eq!(expected.lines().count(), count + 81);
    assert_eq!(actual.lines().count(), expected.lines().count());
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "Language choice differs from pinned driver");
    }
    println!("{count} control choices and 81 language spellings matched the pinned driver");
    Ok(())
}
