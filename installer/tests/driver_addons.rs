//! Exercise add-on staging against the pin with synthetic image files,
//! opaque package handles and in-process observers for both packers.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
from pathlib import Path
from types import SimpleNamespace as NS
import hashlib, json, os, shutil, struct, sys
root, mode = Path(sys.argv[1]), sys.argv[2]
installed = mode == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
symbols, calls = set(), set()
def audit(event, args):
    if event in ('socket.connect', 'subprocess.Popen'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1].startswith('feo_driver_build'):
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
        symbols.add(args[1])
sys.addaudithook(audit)
if installed:
    original = d._driver_plan
    def plan(stage, **facts):
        if stage == 'addons': calls.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = plan
    # The pinned reader supplies detailed errors only on native rejection.
    reader = d.rfs.Image
    def diagnostic(path):
        reader(path)
        raise AssertionError(f'Python consulted for a valid image: {path}')
    d.rfs.Image = diagnostic

def mark(*args): events.append(args)

def image(i, fault=0):
    payload = bytes([i])*((i%31)+1)
    name = b'a\\b' if fault == 1 else b'data'
    index = struct.pack('<QQIHBB', 1, 1, 0, 0, 0, 0)
    index += struct.pack('<QQIHBB', 32, len(payload), 0, len(name), 1, i%2) + name
    data = struct.pack('<8sQQQ', b'DMROMFS1', 32+len(payload), len(index), 2) + payload + index
    if fault == 2: return data[:-1]
    if fault == 3: return data + b'bad trailer'
    if fault == 4: return b'bad'
    if fault == 5: return data[:-5] + b'\xffdata'
    if fault == 6: return data[:-4] + b'd/ta'
    if fault in (7,8):
        trailer = struct.pack('<8sIBBHQQQ24s', b'DMMSLTR1', 1, 1+i%3, 0, 1, len(data),
                              16384, 32, b'x' if fault == 7 else b'\xff')
        return data.ljust(16416, b'\0') + trailer
    return data

def tree():
    rows = []
    for p in sorted(work.rglob('*')):
        if p.is_symlink(): value = 'link ' + os.readlink(p)
        elif p.is_dir(): value = 'dir'
        else: value = hashlib.sha256(p.read_bytes()).hexdigest()
        rows.append((str(p.relative_to(work)), value))
    return rows

remove = d.rmtree
def purge(path):
    mark('remove', path)
    if group == 'empty' and case == 7 and path.name == 'aoc.partial':
        raise OSError('cleanup interrupted')
    remove(path)

def begin(label, *, step):
    assert not (work/'aoc.key').exists()
    mark('begin', label, step)
    if group == 'nup' and case == 2: missing.write_bytes(b'completed')
    if group == 'nup' and case == 3: missing.unlink()

def writer(kind, selected, packages, dst, say, base=None):
    assert selected == app and dst == out and say('suppressed') is None
    for obj in packages.values(): assert fam['dlc'][obj.serial][2] is obj
    mark('pack', kind, selected, [(t, obj.serial) for t,obj in packages.items()], dst, base)
    if case == 9:
        raise (d.pack_nup if kind == 'nup' else d.pack_dump).Error(f'writer failure {i}')
    if case == 10: raise OSError('writer I/O')
    dst.mkdir(exist_ok=True)
    (dst/'written').write_text(kind)

def nup(handle, selected, packages, dst, *, say):
    assert handle is fam['nup']
    writer('nup', selected, packages, dst, say)

def dump(selected, packages, dst, **opts):
    global clears
    if not packages:
        # The Mac adapter delegates retirement to the native dump writer.
        # Give its synthetic callback the same effect as the upstream walk.
        assert selected == app and dst == out and opts == {}
        clears += 1
        d.rmtree(dst)
    else:
        assert set(opts) == {'say','aoc_base'}
        writer('dump', selected, packages, dst, opts['say'], opts['aoc_base'])

d.rmtree = purge
d.pack_nup.pack_dlc, d.pack_dump.pack_dlc = nup, dump
d.PROG = NS(stage=begin, end=lambda message: mark('end', message))
for group in ('existing','empty','nup','dump'):
    for i in range(224):
        events, clears, case = [], 0, i%16
        work = Path(f'build {i} ü')
        work.mkdir()
        out = work/'aoc'
        (work/'keep').write_bytes(image(i))
        (work/'aoc.key').write_text('prior')
        app = (1<<63) + i*0x4000 + i%3
        ids = [app+0x1001+((i+7*j)%23) for j in range(1+i%7)]
        if case == 14: app, ids = (1<<64)-1, [0, 1, 2]
        if case == 15: app, ids = 0, [(1<<64)-1, 0, i]
        if i%3: ids.extend([ids[-1], ids[0]])
        fam = {'dlc': [(t, None, NS(serial=j, opaque=object())) for j,t in enumerate(ids)]}
        d._nxb_nups = set()
        if group == 'existing':
            fam.update(extracted=True, dump=True)
            if i%3: del fam['dlc']
            if case != 9:
                out.mkdir()
                (out/'._1.img').touch()
                (out/'.img').touch()
                (out/'...IMG').touch()
                (out/'folder.img').mkdir()
                (out/'broken.img').symlink_to('missing')
                (out/'readme').touch()
                if case != 10:
                    (out/'z.iMg').write_bytes(image(i, case if case <= 8 else 0))
                    (out/'2.ImG').symlink_to('../keep')
                    if case == 11: (out/'1.img').write_bytes(b'bad')
                    if case == 12: (out/'é.img').write_bytes(image(i, 8))
                    if case == 13: (out/'free form.img').write_bytes(image(i, 6))
                    if case == 14: (out/'1.img').write_bytes(image(i, 1))
                    if case == 15: (out/'...ok.IMG').write_bytes(image(i, 4))
        elif group == 'empty':
            fam.update(dlc=[], dump=bool(i%2))
            if case in (6,13): del fam['dlc']
            if i%3: fam['nup'] = NS()
            if case%4 == 1: out.symlink_to('keep')
            if case%4 == 2: out.touch()
            if case%4 == 3:
                out.mkdir()
                (out/'old.img').touch()
            for j,name in enumerate(('aoc.sources','aoc.partial','aoc.old.partial')):
                p = work/name
                if i & (1<<j): p.mkdir()
                else: p.symlink_to('keep')
        elif group == 'dump':
            fam['dump'] = True
            if i%3: fam['aoc_base'] = i * 23
        else:
            path = Path(f'pack {i}.nup')
            fam['nup'] = NS() if case == 6 else NS(path=path)
            if i%7 == 0: fam['dump'] = True
            if case != 5: d._nxb_nups.add(path if case != 4 else Path('other.nup'))
            out.mkdir()
            for tid in ids: (out/f'{tid-app-0x1000}.img').write_bytes(bytes([i]))
            missing = out/f'{ids[-1]-app-0x1000}.img'
            if case in (1,2,7,9,10,11): missing.unlink()
            if case == 7: missing.mkdir()
            if case == 11: missing.symlink_to('absent')
            if case == 8:
                missing.unlink()
                missing.symlink_to('../keep')
            (out/'stale.img').touch()
            (out/'old').mkdir()
            (out/'stale link').symlink_to('../keep')
        try: mark('result', d.extract_aoc(None, None, root, work, app, fam, None))
        except (d.BuildError, OSError) as e: mark('error', type(e).__name__, str(e))
        except KeyError as e:
            assert group == 'empty' and 'dlc' not in fam and not events
            mark('missing', str(e))
        assert clears == int(mode != 'reference' and group == 'empty' and 'dlc' in fam and bool(fam.get('dump')))
        assert (work/'keep').read_bytes() == image(i)
        print(json.dumps((group, i, events, tree()), default=str))
        shutil.rmtree(work)
if installed:
    assert {'prepare','select'} <= calls, calls
    assert {'feo_driver_build','feo_driver_build_free'} <= symbols, symbols
    try: d.extract_aoc(None, None, root, Path('.'), 0, {'dlc': [object()]}, None)
    except d.BuildError as e: assert str(e) == 'Unsupported add-on source'
    else: raise AssertionError('unexpected source accepted')
"#;

#[test]
#[ignore = "requires the installed Mac build driver and packer module"]
fn driver_addons() -> Result<()> {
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
        ensure!(traces.lines().count() == 896, "Incomplete {mode} trace");
        Ok(traces)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Add-on trial {i} changed\n{before}\n{after}"
        );
    }
    println!("896 existing, empty, NUP and dump add-on staging transactions matched");
    Ok(())
}
