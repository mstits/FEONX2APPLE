//! Compare installed dump packing with the pinned engine on synthetic folders.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

// Run the reference in an isolated interpreter, with the installed Rust
// executable as its only link to the staged runtime.
const TRIALS: &str = r#"
import json, subprocess, sys
from pathlib import Path

root, packer = map(Path, sys.argv[1:])
sys.path.insert(0, str(root / 'scripts'))
import pack_dump as dump
r = dump.romfs_image
assert Path(dump.__file__) == root / 'scripts/pack_dump.py'
assert Path(r.__file__) == root / 'dm/tools/romfs_image.py'

def put(base, name, data):
    path = base / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path

def fixture(seed, own, under):
    own.mkdir()
    under.mkdir()
    if seed == 0: return
    (own / 'empty dir').mkdir()
    (under / 'empty dir').mkdir()
    if seed == 1: return
    put(own, 'shared/.listing', b'FTP listing')
    put(own, 'shared/._sidecar', b'AppleDouble')
    put(own, '._folder/inside', b'also skipped in layers')
    put(under, 'shared/._old', b'hidden')
    put(under, 'shared/.listing', b'old listing')
    put(own, '.listing/visible', b'directory')
    put(own, 'shared/changed', bytes([seed]))
    put(under, 'shared/changed', b'replaced')
    put(under, 'shared/kept', b'inherited')
    put(under, 'was dir/child', b'hidden')
    put(own, 'was dir', b'')
    put(under, 'was file', b'hidden')
    put(own, 'was file/child', b'child')
    if seed % 10 == 0:
        put(own, 'Case', b'first')
        alias = put(own, '.dm-case-1', b'second')
        subprocess.run(['xattr', '-w', r.GUEST_NAME, 'case', alias], check=True)
        put(own, '.dm-case-2', b'no attribute')
    sizes = (0, 1, 15, 16, 17, 255, 256, 4097, 16385)
    for i in reversed(range(1 + seed % 17)):
        depth = (seed * 3 + i) % 9
        name = 'shared/' + '深/' * depth + f'{i:02d} ü {seed}.bin'
        size = sizes[(seed + i) % len(sizes)]
        data = (bytes([i, seed]) * ((size + 1) // 2))[:size]
        put(under if (seed + i) % 3 == 0 else own, name, data)

def run(*args):
    result = subprocess.run([packer, *args], capture_output=True, text=True)
    assert result.returncode == 0, (args, result.stderr)
    return result.stdout

def check(seed, folder, own, under):
    stem = 'layered' if under else 'flat'
    ref, out = (folder / (stem + ext) for ext in (' reference.img', ' actual.img'))
    layers = [under] if under else []
    if under:
        dump.pack_layered(under, own, ref, say=lambda line: None)
    else:
        r.pack(own, ref)
    expected = ref.read_bytes()
    _, offset, _, count = r.HEAD.unpack_from(expected)
    size = offset - r.HEAD.size
    if under:
        assert size == dump.layered_size(under, own)
    if seed and seed % 10 == 0:
        names = r.read_index(ref)
        assert {'Case', 'case', '.dm-case-2'} <= names.keys()
        assert ('shared/._sidecar' in names) == (under is None)
        assert 'shared/.listing' not in names and '.listing/visible' in names

    actual = int(run('dump-size', own, *layers))
    assert actual == size, (folder, stem, actual, size)
    cmd = ('dump-image', own, out, *layers)
    for reused in (False, True):
        report = json.loads(run(*cmd))
        assert report == {'entries': count, 'reused': reused}, (folder, stem, report)
        assert out.read_bytes() == expected, (folder, stem, 'image differs')
        if reused:
            assert r.file_identity(out) == identity, (folder, stem, 'image rewritten')
        else:
            identity = r.file_identity(out)

for seed in range(100):
    folder = Path(f'case {seed}')
    folder.mkdir()
    own, under = folder / 'own romfs', folder / 'base romfs'
    fixture(seed, own, under)
    check(seed, folder, own, None)
    check(seed, folder, own, under)
"#;

#[test]
#[ignore = "requires the pinned engine and installed Rust dump packer"]
fn dump_image() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    let runtime = base.join("runtime").canonicalize()?;
    let packer = runtime.join("dm/mac/feo-pack");
    ensure!(packer.symlink_metadata()?.is_file(), "Invalid feo-pack");
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(fs::read(&packer)?) {
        write!(digest, "{byte:02x}")?;
    }
    ensure!(
        fs::read_to_string(runtime.join(".feo-pack"))?.trim() == digest,
        "Changed feo-pack"
    );
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine")
        .canonicalize()?;
    let work = tempfile::tempdir()?;
    let out = Command::new(base.join("python/bin/python3"))
        .current_dir(work.path())
        .env_clear()
        .env("HOME", work.path())
        .env("TMPDIR", work.path())
        .env("PATH", "/usr/bin:/bin")
        .args(["-I", "-B", "-c", TRIALS])
        .arg(engine)
        .arg(packer)
        .output()?;
    ensure!(
        out.status.success(),
        "Dump comparison failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    println!(
        "100 flat and 100 layered images matched the pinned engine, including sizes and reuse"
    );
    Ok(())
}
