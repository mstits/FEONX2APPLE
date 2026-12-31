//! Differential tests using only synthetic directory tables and dummy bytes.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import collections, json, struct, sys
from pathlib import Path
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(root / path) for path in ('scripts', 'dm/tools', 'dm/games')]
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = collections.Counter()
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['container-inventory']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls[args[1][2]] += 1
sys.addaudithook(audit)

def directory(kind, entries, omit=False):
    width = 24 if kind == b'PFS0' else 64
    rows, strings, data = bytearray(), bytearray(), bytearray()
    for name, payload in entries:
        rows += struct.pack('<QQI', len(data), len(payload), len(strings)) + bytes(width-20)
        strings += name + b'\0'
        data += payload
    if omit and strings: strings.pop()
    return kind + struct.pack('<III', len(entries), len(strings), 0) + rows + strings + data

def card(offset, entries):
    header = bytearray(offset)
    header[0x100:0x104] = b'HEAD'
    struct.pack_into('<Q', header, 0x130, offset)
    return header + directory(b'HFS0', entries)

def reject(func, *args):
    try: func(*args)
    except d.BuildError as e: return str(e)
    raise AssertionError(func.__name__)

folder = Path.cwd() / 'plain'
folder.mkdir()
for i in range(224):
    p = folder / f'file ü {i:03d}.NsP'
    names = [f'item {i} {j}.bin'.encode() for j in range(i % 19)]
    if i % 7: names += [b'bad\xff', b'', '試験.nca'.encode(), b'1.CNMT.nca', b'bad\xff']
    if i % 3 == 1: names += [b'2.cnmt.NCA']
    if i % 5 == 1: names += [b'test.NcZ']
    entries = [(n, bytes((i+j) % 8)) for j, n in enumerate(names)]
    p.write_bytes(directory(b'PFS0', entries, omit=i % 2))
    found = d.pfs0_names(p)
    assert d.is_package(p) and found == d.package_names(p)
    q = folder / f'card {i:03d}.xci'
    offset = 0x140 + 16 * (i % 17)
    partitions = [(b'other', bytes(i % 9))]
    if i % 9 == 1: partitions.append((b'secure', directory(b'HFS0', [(b'first', b'')])))
    if i % 9: partitions.append((b'secure', directory(b'HFS0', entries)))
    q.write_bytes(card(offset, partitions))
    assert d.is_package(q)
    listed = d.package_names(q)
    with q.open('rb') as f:
        rows = d.hfs0_names(f, offset)
        start = f.tell()
        assert all(type(r) is tuple for r in rows)
    assert listed == (found if i % 9 else [])
    short = folder / f'bad {i:03d}.nsp'
    raw = directory(b'PFS0', [(b'example', b'')])
    if i % 3 == 0: raw = raw[:4+i%12]
    elif i % 3 == 1: raw = raw[:16+i%32]
    else: raw = raw[:32] + struct.pack('<I', 8+i) + raw[36:]
    short.write_bytes(raw)
    assert d.is_package(short)
    error = reject(d.package_names, short)
    short.unlink()
    print(json.dumps([i, found, listed, rows, start, error]))

assert not d.pfs0_names(q)
with q.open('rb') as f:
    q.unlink()
    q.write_bytes(b'PFS0')
    assert d.hfs0_names(f, offset) == rows and f.tell() == start
for name, body in [('broken.nsp', b'wrong'), ('short.xci', bytes(0x100)+b'HEAD'),
                   ('empty.xci', b''), ('._hidden.nsp', b'PFS0')]:
    (folder / name).write_bytes(body)
messages, observed = [], []
d.say = messages.append
def synthetic(paths):
    observed.extend(p.name for p in paths)
    return {p: [('Application', 0x1000, 0)] for p in paths}
before = calls['probe']
d.scan_nsps(folder, synthetic)
assert len(observed) == 449 and len(messages) == 2
print(json.dumps([observed, messages]))
if installed:
    assert calls['probe'] - before == 4
    assert all(calls[mode] >= 224 for mode in ['pfs0', 'hfs0', 'names'])
    bad = Path('invalid')
    bad.symlink_to(q)
    reject(d.package_names, bad)
    bad.unlink()
    reject(d.is_package, folder)
    for kind in (b'PFS0', b'HFS0'):
        for off, size in ((2**64-1, 1), (0, 2**64-1), (1, 0)):
            raw = directory(kind, [(b'a', b'')])
            raw = raw[:16] + struct.pack('<QQ', off, size) + raw[32:]
            bad.write_bytes(raw if kind == b'PFS0' else card(512, [(b'secure', raw)]))
            reject(d.package_names, bad)
    # A nested table cannot borrow bytes from the next partition.
    inner = directory(b'HFS0', [(b'test', b'')])
    bad.write_bytes(card(512, [(b'secure', inner[:-1]), (b'next', inner[-1:])]))
    reject(d.package_names, bad)
    bad.write_bytes(card(512, [(b'secure', directory(b'HFS0', [(b'abc', b'')], omit=True))]))
    reject(d.package_names, bad)
    bad.write_bytes(b'PFS0' + struct.pack('<III', 0xffffffff, 0xffffffff, 0))
    reject(d.package_names, bad)
"#;

fn run(h: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = h.command(work.path(), PROBE, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} inventory probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac build driver"]
fn container_inventory() -> Result<()> {
    let h = Harness::load(&[])?;
    let reference = run(&h, "reference")?;
    let installed = run(&h, "installed")?;
    ensure!(
        reference.lines().count() == 225 && installed.lines().count() == 225,
        "Incomplete container inventory comparison"
    );
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b, "Container inventory comparison diverged");
    }
    println!("224 PFS0 and HFS0 pairs and a 451-file scan matched");
    Ok(())
}
