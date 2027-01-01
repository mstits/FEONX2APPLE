//! Compare the in-process RomFS scanner with the pinned driver's progress,
//! warnings, version ordering and complete sidecar contents.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
import hashlib, json, shutil, struct, sys
from pathlib import Path
from types import SimpleNamespace
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
symbols = set()
def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1].startswith('feo_driver_'):
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
        symbols.add(args[1])
sys.addaudithook(audit)

def image(seed, n):
    data, pool = bytearray(), bytearray()
    rows = bytearray(struct.pack('<QQIHBB', 1, n, 0, 0, 0, 0))
    for i in range(n):
        k = (seed+i) % 8
        ext = ('.zs', '.ZS', '.Zs', '.zS', '.bin')[k % 5]
        name = f'a {i:06d} 雪{ext}'.encode()
        payload = (b'\x28\xb5\x2f\xfd', bytes([0x50+seed%16])+b'\x2aM\x18', b'', b'\x01',
                   b'no', b'123', b'fail', bytes([seed%256])*1234)[k]
        rows.extend(struct.pack('<QQIHBB', 32+len(data), len(payload), len(pool), len(name), 1, i%2))
        pool.extend(name)
        data.extend(payload)
    return struct.pack('<8sQQQ', b'DMROMFS1', 32+len(data), len(rows)+len(pool), n+1)+data+rows+pool

def sidecar(path):
    return path.with_name(path.name+'.formats')

def check():
    try: d.check_formats(dirs)
    except d.BuildError as err: events.append(['error',str(err)])
    for path in sorted(base.rglob('*.img')):
        stamp = sidecar(path)
        if not stamp.exists(): continue
        ident, rows = stamp.read_bytes().split(b'\n',1)
        assert json.loads(ident) == list(d.romfs_image.file_identity(path))
        events.append([str(path),hashlib.sha256(rows).hexdigest()])

def record(name):
    return lambda *a, **kw: events.append([name,a,kw])
d.PROG = SimpleNamespace(**{k:record(k) for k in ('add','stage','set','end')})
d.say = record('say')
base = Path("images 'ß")
for i in range(256):
    events = []
    d.ALLOW_DAMAGED = bool(i%2)
    dirs = {'v9': base/'first'}
    if i%3 == 0: dirs['v1'] = base/'more'
    for j, folder in enumerate(dirs.values()):
        siblings = folder/d.pack_nup.PROGRAMS
        siblings.mkdir(parents=True)
        p = folder/'RomFS.img'
        p.write_bytes(image(i+j, 8193 if i==255 else (i*29+j)%57))
        for k, stem in enumerate(['2', '10', '.hidden'][:i%4]):
            (siblings/(stem+'.img')).write_bytes(image(i+k, k+3))
        (siblings/'ignored.IMG').write_bytes(b'skip')
    check()
    check()
    p = dirs['v9']/'RomFS.img'
    if i%2:
        with sidecar(p).open('ab') as f: f.write(b'invalid row\n')
    else: p.write_bytes(image(i+1, 1+i%19))
    check()
    print(json.dumps(events))
    shutil.rmtree(base)

if installed:
    assert {'feo_driver_formats', 'feo_driver_build_free'} <= symbols
    base.mkdir()
    p, dirs = base/'RomFS.img', {'v1':base}
    p.write_bytes(image(0,1))
    def stop(**kw): raise KeyboardInterrupt('cancel')
    d.PROG.set = stop
    try: d.check_formats(dirs)
    except KeyboardInterrupt as exc: assert str(exc) == 'cancel'
    else: raise AssertionError('lost interrupt')
    assert list(base.iterdir()) == [p]
    def mutate(**kw): p.write_bytes(image(1,1))
    d.PROG.set = mutate
    try: d.check_formats(dirs)
    except d.BuildError as exc: assert 'image changed' in str(exc)
    else: raise AssertionError('accepted changed image')
    assert list(base.iterdir()) == [p]
    assert events[-1] == ['end',(),{'ok':False}]
"#;

#[test]
#[ignore = "requires installed Mac build driver and native packer module"]
fn driver_formats() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let trace = String::from_utf8(output.stdout)?;
        ensure!(trace.lines().count() == 256, "Incomplete {mode} trace");
        Ok(trace)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(a == b, "Format trial {i} changed\n{a}\n{b}");
    }
    println!("256 format scans with cold, cached and stale sidecars matched");
    Ok(())
}
