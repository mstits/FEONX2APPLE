//! Compare the installed shader cache commands with the pinned Python tools.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const TRIALS: &str = r#"
import hashlib, subprocess, sys
from pathlib import Path
from types import SimpleNamespace

root, packer = map(Path, sys.argv[1:3])
reference = sys.argv[3] == 'reference'

def check(seed, mode, expected, *args):
    result = subprocess.run([packer, 'shader-key', mode, *args], capture_output=True, text=True)
    assert result.returncode == 0, (seed, mode, result.stderr)
    got = result.stdout.splitlines()
    assert got == expected, (seed, mode, got, expected)

def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path

def digest(path):
    try: raw = path.read_bytes()
    except OSError: return 'missing'
    return hashlib.sha256(raw).hexdigest()

# The package key includes Python's repr of the sorted relative names.
# Vary escaping, printable Unicode, and parent-vs-child sort order.
names = ["one'quote", 'two"quotes', "both'\"", 'back\\slash', 'a\tb\nc',
         'space here', 'é漢字', 'x\xa0y', 'x\u200by', 'x\x0by', '👁', '.hidden']

def package(folder, seed):
    pkg = folder / 'shader package'
    if seed == 0: return pkg
    if seed == 1: return write(pkg, b'single file')
    pkg.mkdir()
    (pkg / 'empty' / 'folder').mkdir(parents=True)
    if seed == 2: return pkg
    for i in reversed(range(1 + seed % 9)):
        part = names[(seed + i) % len(names)]
        size = (0, 1, 63, 64, 65, 4095, 4096, 4097)[(seed + i) % 8]
        write(pkg / ('dir/' * (i % 4)) / f'{part} {i}.bin', bytes([seed]) * size)
    first = write(pkg / 'a/shared.bin', bytes([seed, 0, 255]))
    write(pkg / 'a.d/shared.bin', b'same name, different bytes')
    if seed % 3 == 0:
        (pkg / 'link').symlink_to(first.relative_to(pkg))
        (pkg / 'missing link').symlink_to('absent')
        (pkg / 'linked folder').symlink_to('a')
    if seed in (10, 11, 12):
        write(pkg / 'large', b'x' * ((1 << 20) + seed - 11))
    return pkg

def trial(seed):
    folder = Path(f'case {seed}')
    folder.mkdir()
    pkg = package(folder, seed)
    key = ref.package_key(pkg)
    check(seed, 'package', [key], pkg)

    profile = folder / 'profile'
    g = SimpleNamespace(dir=profile, table=profile.joinpath)
    for i, name in enumerate(ref.SPLIT_GENERATED_TABLES):
        if seed & (1 << i): write(profile / name, bytes([seed, i]))
        if (seed + i) % 3: write(folder / name, name.encode())
    write_tables = seed % 2 == 0
    override = folder if seed % 5 == 0 else None
    options = dict(write_tables=write_tables, tables_dir=override)
    tables = ref.split_output_tables(pkg, g, **options)
    if seed % 4 == 3: key = names[(seed // 4) % len(names)]
    expected = ref.split_output_key(pkg, g, key, **options)
    check(seed, 'output', [expected], key, *tables)

    # Preserve each supplied file's position, even with duplicate names,
    # unreadable entries and repeated paths in one batch.
    files = [*tables, pkg, folder / 'absent', pkg / 'link', pkg / 'missing link',
             pkg / 'linked folder', pkg / 'a/shared.bin', pkg / 'a.d/shared.bin',
             pkg / 'large', *reversed(tables)]
    check(seed, 'files', list(map(digest, files)), *files)

if reference:
    sys.path.insert(0, str(root / 'dm/tools'))
    import tool_inputs as ref
    assert Path(ref.__file__) == root / 'dm/tools/tool_inputs.py'
    for seed in range(200):
        trial(seed)
    api = ref
else:
    sys.path.insert(0, str(root / 'scripts'))
    import build_ipa_from_nsp as api
    assert Path(api.__file__) == root / 'scripts/build_ipa_from_nsp.py'
    modes = []
    plan = api._driver_plan
    def trace(stage, **facts):
        result = plan(stage, **facts)
        if stage == 'fingerprint':
            op = facts['op']
            modes.append((op, result is not None) if op == 'cache' else op)
        return result
    api._driver_plan = trace
    def audit(event, args):
        if event == 'subprocess.Popen': raise AssertionError(args[1])
    sys.addaudithook(audit)

# Reuse the same files in an independent interpreter for the staged driver.
# Include automatic package keys and ordinary stage fingerprints that mix
# batches of file paths with other types of input.
for seed in (0, 1, 2, 3, 5, 6, 10, 11, 12, 31, 32, 63):
    folder = Path(f'case {seed}')
    pkg, profile = folder / 'shader package', folder / 'profile'
    g = SimpleNamespace(dir=profile, table=profile.joinpath)
    key = api.package_key(pkg)
    generated = api.split_output_key(pkg, g, key)
    side = api.split_output_key(pkg, g, write_tables=False)
    translator = pkg / 'a/shared.bin'
    tool = ('files', [translator]) if reference else api.translator_key(translator)
    files = [profile / 'shader_map.tsv', pkg / 'a.d/shared.bin', folder / 'absent']
    stage = api.fingerprint('stage', ('files', files), ('tree', pkg), False, tool)
    print(seed, key, generated, side, stage)
if not reference:
    assert set(modes) == {'package', 'output', 'items'}, modes

# A warm split reads the original Python stamps. Exercise generated tables
# and both possible sources of side tables, including a profile that already
# has both and leaves no side-table files to hash beside the package.
for kind in ('generated', 'side', 'registered'):
    folder = Path(f'warm {kind}')
    pkg, profile = folder / 'package', folder / 'profile'
    g = SimpleNamespace(dir=profile, table=profile.joinpath)
    kf, out = folder / 'inputs.key', folder / 'outputs.key'
    opts = dict(write_tables=kind == 'generated', key_file=kf, output_key_file=out)
    if reference:
        write(pkg / 'shader.bin', b'original')
        for name in ref.SPLIT_GENERATED_TABLES:
            dest = folder if kind == 'side' and name == 'geo_pairs.tsv' else profile
            write(dest / name, name.encode())
        kf.write_text('input\n  cached split  \n')
        out.write_text(api.split_output_key(pkg, g, write_tables=opts['write_tables']) + '\n')
    expected_key = api.package_key(pkg)
    def cache(key, hit, hashed):
        if not reference: modes.clear()
        value = api.split_cache_valid(pkg, g, key, **opts)
        expected = ('cached split', expected_key) if hit else (None, None)
        assert value == expected, (kind, key, value, expected)
        if not reference:
            assert modes == [('cache', hashed)], (kind, key, modes)
    cache('input', True, True)
    cache('different', False, False)
    cache(None, False, False)
    for path in (pkg / 'shader.bin', folder / 'geo_pairs.tsv' if kind == 'side' else profile / 'geo_pairs.tsv'):
        before = path.read_bytes()
        path.write_bytes(b'x' * len(before))
        # Registered side tables are covered by the input key, not outputs.
        cache('input', kind == 'registered' and path.parent == profile, True)
        path.write_bytes(before)
    required = profile / 'shader_map.tsv' if opts['write_tables'] else profile / 'pso_pairs.tsv'
    before = required.read_bytes()
    required.unlink()
    cache('input', False, False)
    required.write_bytes(before)
    cache('input', True, True)
"#;

#[test]
#[ignore = "requires the pinned engine and installed Rust shader cache commands"]
fn shader_keys() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    let runtime = base.join("runtime").canonicalize()?;
    let packer = runtime.join("dm/mac/feo-pack");
    for (marker, name) in [
        (".feo-pack", "dm/mac/feo-pack"),
        (".feo-module", "dm/mac/libfeo_module.dylib"),
        (".feo-script", "scripts/build_ipa_from_nsp.py"),
    ] {
        let path = runtime.join(name);
        ensure!(path.symlink_metadata()?.is_file(), "Invalid {name}");
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(fs::read(path)?) {
            write!(digest, "{byte:02x}")?;
        }
        ensure!(
            fs::read_to_string(runtime.join(marker))?.trim() == digest,
            "Changed {name}"
        );
    }
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine")
        .canonicalize()?;
    let work = tempfile::tempdir()?;
    let run = |tree: &Path, mode: &str| -> Result<String> {
        let out = Command::new(base.join("python/bin/python3"))
            .current_dir(work.path())
            .env_clear()
            .env("HOME", work.path())
            .env("TMPDIR", work.path())
            .env("PATH", "/usr/bin:/bin")
            .args(["-I", "-B", "-c", TRIALS])
            .arg(tree)
            .arg(&packer)
            .arg(mode)
            .output()?;
        ensure!(
            out.status.success(),
            "{mode} shader key comparison failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let expected = run(&engine, "reference")?;
    let installed = run(&runtime, "installed")?;
    ensure!(
        expected.lines().count() == 12,
        "Incomplete shader key trials"
    );
    assert_eq!(expected, installed, "Staged shader cache keys differ");
    println!("200 synthetic packages matched Python for package, split output and file digests");
    println!(
        "Verified warm split cache hits, invalidation and early exits across three table layouts"
    );
    Ok(())
}
