//! Exercise the offline Metal archive lookup index with synthetic headers.
//! No GPU, compiled library or title is needed.
mod support;
use anyhow::{Result, ensure};
use std::fs;
use support::Harness;

const CASES: usize = 256;

const PROBE: &str = r#"
import json, os, struct, subprocess, sys
from pathlib import Path

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as po
assert Path(po.__file__) == root / 'dm/gfx/tools/pso_offline.py'
pack = root / 'dm/mac/feo-pack'
calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen' and args[1][1:2] == ['pso-keys']:
        assert Path(args[0]) == pack
        calls += 1
sys.addaudithook(audit)

def invoke(f, *args):
    before = calls
    result = f(*args)
    assert calls == before + int(installed), (case, f.__name__, before, calls)
    return result

# A synthetic function list and public metadata. No compiled instructions.
def library(entries):
    def block(tag, payload):
        return tag + struct.pack('<H', len(payload)) + payload + b'ENDT'
    names, public = struct.pack('<I', len(entries)), b''
    for fn, decl in entries.items():
        name = block(b'NAME', fn.encode() + b'\0')
        names += struct.pack('<I', len(name) + 4) + name
        constants = struct.pack('<H', len(decl)) + b''.join(
            item.encode() + b'\0\x35\0\0\0' for item in decl)
        record = block(b'CNST', constants) if decl else b'ENDT'
        public += struct.pack('<I', len(record)) + record
    header = bytearray(88)
    header[:4] = b'MTLB'
    struct.pack_into('<4Q', header, 24, 88, len(names), 88 + len(names), len(public))
    return bytes(header) + names + public

lib = Path.cwd() / 'Index inputs'
lib.mkdir()
for case in range(int(sys.argv[3])):
    suffix = f'_{case}_α' if case % 5 == 0 else f'_{case}'
    vertex, pixel, kernel = (name + suffix for name in ('vertex', 'pixel', 'kernel'))
    declared = {
        'v': {vertex: ('dm_sparse_off', 'dm_sb_fits', 'ignored'), 'plain': ()},
        'f': {pixel: ('extra', 'dm_rop_fc', 'dm_bz_fc', 'dm_border_off')},
        'c': {kernel: ('dm_sparse_off', 'dm_pool_mark_off', 'extra'), 'plain': ()},
    }
    tags = {}
    for i, (stem, entries) in enumerate(declared.items()):
        data = library(entries) if (case + i) % 31 else b'incomplete'
        (lib / (stem + '.metallib')).write_bytes(data)
        tags[stem] = f'{case * 3 + i:032x}'
    pair = ('v', vertex, 'f', pixel)
    dispatch = ('c', kernel)
    marked = (*dispatch, 'pool_mark_off')
    bases = [pair, ('v','plain','f', pixel), pair, ('v',vertex,'f','unknown')][:case % 5]
    computes = [dispatch, marked, ('c','plain'), dispatch][:(case // 5) % 5]
    # Keep render and compute rows on both sides of a worker boundary.
    if case >= 250:
        total = [511, 512, 513, 1025, 2049, 4097][case - 250]
        count = (total + 1) // 2
        bases = [pair, ('v','plain','f', pixel)] * count
        computes = [dispatch, marked] * count
        bases, computes = bases[:count], computes[:total-count]
    variants = set()
    if case & 1: variants.add(('b', pair))
    if case & 2: variants.add(('c', marked))
    if case & 4: variants.add(('c', dispatch))
    cmap = po.host_constants('macos', '26.6')
    cmap['extra'] = (17, [False, True, 0, 1, 0x80000000, 0xffffffff][case % 6])
    if case % 13 == 0: cmap.pop('dm_pool_mark_off')
    if case % 19 == 0: cmap['dm_sparse_off'] = (91, True)
    if case % 11 == 0: cmap = None
    elif case % 17 == 0: cmap = {}
    known = [None, {}, {'c': declared['c']}, declared][case % 4]
    args = (lib, bases, computes, cmap, tags if case % 3 else None, known, variants or None)
    values = invoke(po.bundle_keys3, *args)
    assert len(values) == len(bases) + len(computes)
    assert all(0 < value < 2**64 for value in values)
    if known is not None:
        assert all(item[0] in known and item[2] in known for item in bases)
        assert all(item[0] in known for item in computes)
    index = Path(f'archive {case}.keys')
    index.write_bytes(b'old incomplete index')
    invoke(po.write_keys3, index, values)
    expected = b'DMPSOIX3' + struct.pack('<II', 1, len(values)) + b''.join(
        struct.pack('<Q', v) for v in values)
    assert index.read_bytes() == expected
    os.utime(index, (1234567890, 1234567890))
    before = index.stat()
    invoke(po.write_keys3, index, values)
    if installed:
        invoke(po._feo_archive_index, index, *args)
    after = index.stat()
    assert (before.st_ino, before.st_mtime_ns) == (after.st_ino, after.st_mtime_ns)
    assert index.read_bytes() == expected
    if installed:
        index.write_bytes(expected[:-1] + bytes([expected[-1] ^ 1]))
        invoke(po._feo_archive_index, index, *args)
        assert index.read_bytes() == expected
    assert not list(Path.cwd().glob('*.tmp'))

# Publishing to an existing symlink must leave both it and its target alone.
if installed:
    out = Path('redirect.keys')
    out.symlink_to(index)
    result = subprocess.run([pack, 'pso-keys'], input=json.dumps(dict(path=str(out), keys=[1])),
                            capture_output=True, text=True)
    assert result.returncode == 1 and out.is_symlink() and index.read_bytes() == expected
"#;

fn trials(harness: &Harness, mode: &str) -> Result<tempfile::TempDir> {
    let work = tempfile::tempdir()?;
    let out = harness
        .command(work.path(), PROBE, mode)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        out.status.success(),
        "{mode} PSO index trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(work)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust PSO writer"]
fn pso_keys() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let reference = trials(&harness, "reference")?;
    let installed = trials(&harness, "installed")?;
    for case in 0..CASES {
        let name = format!("archive {case}.keys");
        ensure!(
            fs::read(reference.path().join(&name))? == fs::read(installed.path().join(&name))?,
            "PSO lookup index differs at case {case}"
        );
    }
    println!(
        "{CASES} PSO lookup indices matched byte for byte, including fallback variants and unchanged rewrites"
    );
    Ok(())
}
