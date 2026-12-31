// SPDX-License-Identifier: MIT
//! Compare actual batch publication and replay, including failure sidecars,
//! with synthetic callbacks in place of Metal. No SDK or GPU is required.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import hashlib, json, shutil, sys
from pathlib import Path
from unittest.mock import patch

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'

calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        argv = tuple(args[1][1:])
        assert argv in (('pso-worker',), ('pso-worker','compile')), argv
        calls.append(argv)
sys.addaudithook(audit)

def files(root):
    return {str(f): f.read_bytes().hex() for f in sorted(root.rglob('*')) if f.is_file()}

def run(i, root):
    arch = f'applegpu_trial_{i:03}'
    work = root / f'group {i} λ'
    platform = 'ios' if i & 1 else 'macos'
    osmin = f'{24+i%5}.0'
    key = f'{i:064x}'
    piece, stamp = work / (arch+'.mtl4a'), work / ('key.'+arch)
    failed, sparse = p.failed_file(work, arch), p.sparse_fallback_file(work, arch)
    bases = [(f'v{j}_bp', 'main_z', f'f{j%3}_b', 'λ') for j in range(1+i%9)]
    kernels = [(f'k{j}_b', '🚀') + (('pool_mark_off',) if j%2 else ()) for j in range(1+i%6)]
    if i%7 == 3: kernels.clear()
    if i%7 == 6: bases.clear()
    if i%5 == 0: bases += bases[:1]
    traces, leases = [], []
    class Scratch:
        def sub(self, name, need):
            assert not stamp.exists()
            traces.append(('lease', name, need))
            if i%4 == 1: return None
            folder = root / name
            folder.mkdir()
            leases.append(folder)
            return folder
    scratch = Scratch() if i%4 else None
    digests = {'data': bytes([i])}
    state = [set(), set(), set()]
    interrupt = False
    def digest(lib, group, compute, **kw):
        assert (group, compute) == (bases, kernels) and kw['digests'] is digests
        return 'digest'
    def compile(lib, group, compute, js, part, folder, gpu, target, version, **kw):
        assert (group, compute, gpu, target, version) == (bases, kernels, arch, platform, osmin)
        assert not stamp.exists() and folder.is_dir()
        assert [kw[k] is s for k,s in zip(('known_bad','ever_clean','sparse_bad_fns'), state)] == [True]*3
        traces.append(('compile', str(js), str(part), str(folder)))
        js.write_text(f'configuration {i}')
        part.write_bytes(b'incomplete' if interrupt else f'archive {i}'.encode())
        if interrupt: raise InterruptedError('cancelled')
        kw['sparse_fallbacks'].update(('b', b) for b in bases[1::2])
        kw['sparse_fallbacks'].update(('c', c) for c in kernels[1::2])
        if bases: state[0].add(bases[0][:2])
        return bases[::2] if i%3 else [], kernels[::2] if i%4 else []
    def invoke():
        return p.compile_batch(root, bases, work, arch, platform, osmin, 'fixture',
                               kernels, scratch, *state, digests)
    with patch.multiple(p, script=lambda *args: {}, library_digest=digest, archive_key=lambda *args: key,
                        compile_isolating=compile):
        assert invoke() == (piece, False)
        snapshot = files(root)
        n = len(traces)
        assert invoke() == (piece, True)
        assert len(traces) == n and files(root) == snapshot
        result = [snapshot, p.read_failed(work, arch), sorted(p.read_sparse_fallback(work, arch))]
        case = i%10
        if case == 0: stamp.unlink()
        if case == 1: stamp.write_text('another key')
        if case == 2: piece.write_bytes(b'')
        if case == 3: piece.unlink()
        if case == 4: failed.write_text('base\told\n')
        if case == 5: failed.write_text(p.SPARSE_FALLBACK_TAG + '-other\n')
        if case == 6: failed.write_bytes((p.SPARSE_FALLBACK_TAG+'\r\n').encode())
        if case == 7: failed.write_bytes(b'')
        if case == 8: stamp.write_text('  '+key+'\r\n')
        if case == 9: failed.write_text(p.SPARSE_FALLBACK_TAG)
        assert invoke() == (piece, case >= 6)
        result.append(files(root))
        stamp.write_text('outdated')
        interrupt = True
        try: invoke()
        except InterruptedError: pass
        else: raise AssertionError('swallowed compiler interruption')
        assert not stamp.exists() and piece.read_bytes() == f'archive {i}'.encode()
        assert all(not f.exists() for f in leases)
        result.extend([files(root), traces, sorted(state[0])])
    # A failed list preserves repeats and legacy records. A sparse list
    # rejects unknown kinds and invalid lengths, sorts and deduplicates.
    sep = ('\n','\r\n','\r','\u2028')[i%4]
    data = sep.join(['# comment','',f'base\tv{i}\tmain\tf\tλ','compute\tk\t🚀',
                     'compute\tk\t🚀\tpool_mark_off','other\tx\ty','base\tshort',
                     'compute\ttoo\tmany\tfields\there',f'base\tv{i}\tmain\tf\tλ'])
    failed.write_bytes(data.encode())
    sparse.write_bytes(data.encode())
    fb, fc = p.read_failed(work, arch)
    selected = p.read_sparse_fallback(work, arch)
    assert len(fb) == 3 and len(fc) == 4 and len(selected) == 3
    p.write_failed(work, arch, fb, fc)
    p.write_sparse_fallback(work, arch, selected)
    result.extend([fb, fc, sorted(selected), failed.read_bytes().hex(), sparse.read_bytes().hex()])
    p.write_failed(work, arch, [], [])
    p.write_sparse_fallback(work, arch, set())
    assert not failed.exists() and not sparse.exists()
    return result

for i in range(224):
    calls.clear()
    folder = Path('cache')
    try:
        data = run(i, folder)
        if installed:
            assert calls.count(('pso-worker','compile')) == 4
            assert calls.count(('pso-worker',)) == 8
        print(i, hashlib.sha256(json.dumps(data, sort_keys=True).encode()).hexdigest())
    finally:
        shutil.rmtree(folder, ignore_errors=True)
"#;

#[test]
#[ignore = "requires the pinned engine and installed Metal batch worker"]
fn pso_worker() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    let run = |mode| -> Result<String> {
        let out = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} Metal batch worker failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    assert_eq!(reference.lines().count(), 224);
    assert_eq!(installed.lines().count(), 224);
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Metal batch worker differs in case {i}");
    }
    println!(
        "224 Metal batch cache, scratch, interruption and TSV trials matched the pinned builder"
    );
    Ok(())
}
