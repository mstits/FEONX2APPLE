//! Compare synthetic external DLC transactions and decoder memo lifecycles
//! against the pinned driver. No package readers, game data or processes.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
import hashlib, json, os, shutil, struct, sys
from pathlib import Path
from types import SimpleNamespace
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
symbols, operations = set(), set()
def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1].startswith('feo_driver_build'):
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
        symbols.add(args[1])
sys.addaudithook(audit)
if installed:
    original = d._driver_plan
    def plan(stage, **facts):
        if stage == 'external': operations.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = plan

d.fingerprint = d.tool_inputs.fingerprint
def record(*args, **kw): events.append([args, kw])
def emit():
    print(json.dumps(events, default=str).replace(str(Path.cwd()), 'ROOT'))

def image(i, issue=0):
    payload = bytes([i % 256]) * (1 + i % 37)
    name = b'a\\b' if issue == 1 else b'file'
    index = struct.pack('<QQIHBB', 1, 1, 0, 0, 0, 0)
    index += struct.pack('<QQIHBB', 32, len(payload), 0, len(name), 1, i%2) + name
    data = struct.pack('<8sQQQ', b'DMROMFS1', 32+len(payload), len(index), 2) + payload + index
    if issue == 2: return data[:-1]
    if issue == 3: return data + b'cut short'
    if issue == 4: return b'bad'
    if issue in (5, 6):
        footer = struct.pack('<8sIBBHQQQ24s', b'DMMSLTR1', 1, 1+i%3, 0, 1, len(data),
                             16384, 32, b'x' if issue == 5 else b'\xff')
        return data.ljust(16384 + 32, b'\0') + footer
    return data

def copying(**kw):
    record('set', **kw)
    if mutate: (src / '777.img').write_bytes(image(i+1))

def snapshot(paths):
    return [(p.name, d.romfs_image.file_identity(p)) for p in paths]

def stage(path):
    try: result = d.stage_external_dlc(work, path)
    except d.BuildError as e: record('error', str(e))
    else:
        record('return', result)
        selected = d.files_with_suffix(path, '.img')
        stamp = d.tool_inputs.fingerprint(path, snapshot(selected), snapshot(sorted(out.iterdir())))
        assert (dst / 'inputs.key').read_text() == stamp + '\n'
        assert (result == out) if selected else (result is None)
    record([(p.name, hashlib.sha256(p.read_bytes()).hexdigest() if not p.is_symlink() else 'symlink') for p in sorted(out.iterdir())])
    assert not tmp.exists() and not aside.exists()
    assert (work/'aoc/keep').read_bytes() == b'other cache'

d.PROG = SimpleNamespace(stage=record, set=copying, end=record)
bad = ['0', '01', '2001', '10000', '+1', '-1', ' 1', '1 ', '９', '١', '1.2', '1\n']
work, src = Path('work'), Path("fixtures 'ü")
dst, tmp, aside = (work / ('external-dlc' + s) for s in ('', '.partial', '.old.partial'))
out = dst / 'aoc'
for i in range(256):
    events, mutate = [], False
    src.mkdir()
    (work/'aoc').mkdir(parents=True)
    (work/'aoc/keep').write_bytes(b'other cache')
    (src / '._1.img').write_bytes(b'ignore')
    (src / '.img').touch()
    (src / '...img').touch()
    (src / 'ignored.IMG').mkdir()
    (src / 'gone.img').symlink_to('missing')
    one = src / f'{i+1}.ImG'
    one.write_bytes(image(i))
    if i%3: (src / '2000.IMG').write_bytes(image(i+2, 5))
    stage(src)
    stage(src)
    mode = i%32
    path = src
    if mode < len(bad): (src / (bad[mode]+'.img')).write_bytes(image(i))
    elif mode < 18: (src / '1999.img').write_bytes(image(i+1, mode-11))
    elif mode == 18:
        one.unlink()
        for p in src.glob('2000.*'): p.unlink()
    elif mode == 19:
        before = one.stat()
        one.unlink()
        one.write_bytes(image(i+37))
        os.utime(one, ns=(before.st_atime_ns, before.st_mtime_ns))
    elif mode == 20: (out/'ignored.txt').touch()
    elif mode == 21: (out/f'{i+1}.img').write_bytes(b'changed')
    elif mode == 22:
        mutate = True
        (dst/'inputs.key').unlink()
    elif mode == 23: (src/'888.IMG').symlink_to(one.name)
    elif mode == 24: dst.rename(aside)
    elif mode == 25:
        aside.mkdir()
        tmp.mkdir()
        one.unlink()
    elif mode == 26: path = src / "missing 'folder"
    elif mode == 27: path = one
    elif mode == 28: (out/'dangling').symlink_to('missing')
    else: path = (dst, tmp, aside)[mode-29].resolve() / 'nested'
    stage(path)
    if mode in (18, 19, 20, 21, 22, 23, 24, 25):
        mutate = False
        stage(src)
    emit()
    shutil.rmtree(work)
    shutil.rmtree(src)

def readers(repo, entry, roots):
    record('readers', entry, roots)
    return [reader]

def scan(roots, mains):
    record('scan', roots, mains, type(mains).__name__)
    if fault == 1: return {'other': (b'bytes',)}
    if fault == 2: return {'other': ((1, 2),)}
    if fault == 3: raise ValueError('scan failure')
    return {'oodle_packs': (i%2 == 0, f'fixture {i} ü'), 'ue_legacy': (i%3 == 1, '')}

def decode():
    try: got = d.dlc_decoder_sources(root, work, game, roots)
    except ValueError as e: record('error', str(e))
    else:
        assert all(type(v) is tuple for v in got.values())
        record('result', got)
    if memo.is_file(): record('memo', memo.read_bytes().hex())
    else: record('memo', None)
    assert not list(work.glob('.aoc.sources.*'))

d.python_tool_files, d.pg = readers, SimpleNamespace(decoder_sources=scan)
game, memo = work/'game', work/'aoc.sources'
reader, main = work/'reader', game/'ExeFS/main'
for i in range(256):
    events, fault = [], 0
    main.parent.mkdir(parents=True)
    if i%3: main.write_bytes(b'fixture')
    reader.write_text(f'reader {i}')
    roots = [work/f'{j} ü.img' for j in range(1 + i%4)]
    for j,p in enumerate(roots):
        p.write_bytes(bytes([i])*j)
        os.utime(p, ns=(0, 1600000000000000000+i*100+j))
    if i%13 == 1: roots = []
    elif i%13 == 2: roots.append(game)
    elif i%13 == 3: roots[0].unlink()
    elif i%13 == 4: roots = [game]
    elif i%13 == 5: memo.mkdir()
    decode()
    decode()
    mode = i%16
    if mode < 4 and memo.is_file():
        key = memo.read_bytes().split(b'\n')[0]
        memo.write_bytes(key+b'\n'+[b'bad', b'[]', b'{"oops":0}', b'\xff'][mode])
    elif mode == 4: reader.write_bytes(b'reader updated')
    elif mode == 5: main.write_bytes(b'updated')
    elif mode == 6: main.unlink(missing_ok=True)
    elif mode == 7: roots.reverse()
    elif mode == 8 and roots and roots[0].is_file(): os.utime(roots[0], ns=(0, 1500000000000000031))
    elif mode == 9 and roots: roots = roots[:1]*2
    elif mode == 10: roots.append(game)
    elif mode == 11: roots.clear()
    elif mode == 12 and memo.is_file(): memo.write_bytes(memo.read_bytes().replace(b'\n',b'\r\n'))
    elif mode >= 13:
        reader.write_bytes(b'changed')
        fault = mode-12
    decode()
    fault = 0
    decode()
    emit()
    shutil.rmtree(work)
if installed:
    assert {'inspect','copy','decode','recall','store'} <= operations, operations
    assert {'feo_driver_build','feo_driver_build_free'} <= symbols, symbols
"#;

#[test]
#[ignore = "requires the installed Mac build driver and packer module"]
fn driver_external() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let traces = String::from_utf8(output.stdout)?;
        ensure!(traces.lines().count() == 512, "Incomplete {mode} trace");
        Ok(traces)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "External DLC trial {i} changed\n{before}\n{after}"
        );
    }
    println!("256 external image transactions and 256 decoder memo trials matched");
    Ok(())
}
