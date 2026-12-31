//! Exercise the installed coordinator against the pinned build with synthetic
//! Metal compiler callbacks. No SDK, GPU, libraries or game inputs required.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import contextlib, io, json, os, sys, tempfile, threading
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'

calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] in ('pso-build', 'pso-archive', 'pso-pairs', 'pso-compiler', 'pso-worker')
        calls.append(tuple(args[1][1:]))
sys.addaudithook(audit)

arch = 'applegpu_trial'
p.vol_space.free_bytes = lambda work: 1 << 40
p.tool_version = lambda platform: 'test 🚀\t' + platform
# Give both drivers identical source and image metadata, including the inode.
src = Path('mock dm/gfx/tools/compiler.py').resolve()
header = src.parents[1] / 'abi.h'
image = Path('b-test é.img')
if not installed:
    src.parent.mkdir(parents=True)
    src.write_bytes(b'synthetic')
    header.write_bytes(b'header')
    image.write_bytes(b'Image')
    Path('map').write_text('a\t1\tcompute\tz\n')
    Path('list').write_text('C\tb_b\nC\ta_b\n')
p.__file__ = str(src)
p.abi.HEADER = str(header)

def key(i, size):
    args = SimpleNamespace(msl=image, platform='macos', batch_size=size, part_pipelines=i%13,
                           depth='zero' if i & 1 else 'gl', no_compute=bool(i & 2),
                           shader_map=['map'] if i & 4 else [], manifest=['list'] if i & 8 else [])
    data = f'v{i}\tf\n'.encode()
    archs = [arch] if i%3 else [arch,'applegpu_other']
    # The fork's existing pair reader includes individual file lengths to
    # disambiguate # cover sections. Keep that one extension on both sides.
    dumps = json.dumps
    def encode(obj, **kw):
        if not installed and isinstance(obj, dict) and obj.get('format') == 2:
            obj = dict(obj, pairs=[obj['pairs'], [len(data)]])
        return dumps(obj, **kw)
    with patch.object(p.json, 'dumps', encode):
        answer = p.run_key(args, archs, data, f'{25 + i%4}.0')
    assert len(answer) == 64
    return answer

def reuse(i, work):
    work.mkdir()
    key = f'{i:064x}'
    piece = work / f'{arch}.mtl4a'
    record = work / f'key.{arch}'
    failed = work / f'failed.{arch}.tsv'
    case = i % 9
    if case != 1: piece.write_bytes(b'' if case == 2 else b'cached')
    if case != 3: record.write_text(('wrong' if case == 4 else key) + '\n')
    if case == 5: failed.write_text('base\tv\ta\tf\tb\n')
    if case == 6: failed.write_text('')
    if case == 7: failed.write_bytes((p.SPARSE_FALLBACK_TAG + '\r\nbase\tv\ta\tf\tb\r\n').encode())
    if case == 8: failed.write_text(p.SPARSE_FALLBACK_TAG + '-old\n')
    def compile(lib, b, c, js, part, *args, **kwargs):
        part.write_bytes(b'compiled')
        return [], []
    with patch.multiple(p, script=lambda *a: {}, library_digest=lambda *a, **kw: 'test',
                        archive_key=lambda *a: key, compile_isolating=compile):
        dst, reused = p.compile_batch(work, [], work, arch, 'macos', '27.0', 'test')
    assert reused == (case in (0, 6, 7))
    return reused, dst.read_text()

def merge(cmd, **kwargs):
    assert 'metal-pack' in cmd
    output = Path(cmd[cmd.index('-o') + 1])
    output.write_bytes(b''.join(Path(f).read_bytes() for f in cmd if f.endswith('.mtl4a')))
    return SimpleNamespace(returncode=0)

def trial(i, work):
    size, csize = (i//2)%6, (i//11)%5
    workers, jobs = (i%5)-1, (i//7)%4
    bases = [(f'v{j%4}_bp', 'main', f'f{j%7}_b', 'λ') for j in range((i*5)%21)]
    computes = [(f'c{j}_b', 'k') + (('pool_mark_off',) if j%3 else ()) for j in range(1 + (i*7)%11)]
    if i%8 == 0 and bases: computes = []
    expected = p.groups_of(bases, computes, size, csize)
    names = [g[0] for g in expected]
    parent = work / f'batches.{arch}'
    for old in ('99999','c99999','keep'): (parent/old).mkdir(parents=True)
    seen, snapshots, sparse = set(), {}, set()
    lock = threading.Lock()
    def compile(lib, group, folder, target, platform, osmin, tv, kernels, **kw):
        name = folder.name
        with lock:
            assert name not in seen
            if kernels: assert all(k in seen for k in names if not k.startswith('c'))
            seen.add(name)
        folder.mkdir(exist_ok=True)
        piece = folder / f'{arch}.mtl4a'
        piece.write_text(name + ',')
        n = int(name.lstrip('c')) + i
        if group and workers <= 1:
            active = {fn for b in group for fn in p._base_fns(b)}
            snapshots[name] = [sorted(active & kw[k]) for k in ('known_bad','ever_clean','sparse_bad_fns')]
        fb, fc = group[:int(n%3 == 1)], kernels[:int(n%4 == 0)]
        p.write_failed(folder, arch, fb, fc)
        extra = set()
        if n%3 == 2 and group:
            extra.add(('b', group[-1]))
            kw['sparse_bad_fns'].add(group[-1][:2])
        if n%4 == 1 and kernels: extra.add(('c', kernels[-1]))
        p.write_sparse_fallback(folder, arch, extra)
        return piece, n%2 == 0
    def constants(path):
        return {'main': ('dm_sparse_off',), 'λ': ()}
    with contextlib.redirect_stdout(io.StringIO()), patch.object(p, 'compile_batch', compile), \
         patch.object(p.subprocess, 'run', merge), patch.object(p, 'constants', constants), \
         patch.object(p, '_feo_declarations', lambda lib, keys: {k: constants(k) for k in keys}, create=True):
        fb, fc, outs, items = p.compile_batches(work, bases, work, work/'combined.partial', arch, 'macos',
            '27.0', 'test', size, computes, jobs=jobs, compute_size=csize, part_pipelines=i%10,
            sparse_fallbacks=sparse, base_jobs=workers)
    assert seen == set(names)
    assert sorted(f.name for f in parent.iterdir()) == sorted(names + ['keep'])
    assert ''.join(f.read_text() for f in outs) == ''.join(name + ',' for name in names)
    assert len(outs) == len(items)
    return [expected, fb, fc, sorted(sparse), items, snapshots, [[f.name, f.read_text()] for f in outs]]

for i in range(224):
    calls.clear()
    with tempfile.TemporaryDirectory(dir=Path.cwd()) as td:
        d = Path(td)
        row = [i, p._base_jobs_default(i%33, (i%73)<<30), key(i, i%5), reuse(i,d/'pilot'), trial(i,d)]
        print(json.dumps(row, sort_keys=True))
    if installed:
        assert calls.count(('pso-build','schedule')) == 1
        assert calls.count(('pso-compiler',)) == 1
        assert calls.count(('pso-build',)) >= 3

# Require concurrent workers and deterministic failure precedence. The first
# job is cancelled and the second raises. No third or compute job may start.
barrier = threading.Barrier(2, timeout=5)
started = []
def fail(lib, group, folder, *args, **kwargs):
    started.append(folder.name)
    barrier.wait()
    if folder.name == '00001': raise p.concurrent.futures.CancelledError()
    raise SystemExit('worker failure')
with tempfile.TemporaryDirectory() as td, patch.object(p, 'compile_batch', fail), contextlib.redirect_stdout(io.StringIO()):
    try:
        p.compile_batches(Path(td), [('a','b','c','d')]*8, Path(td), Path(td)/'part', arch,
                          'macos', '27.0', 'test', 1, [('k','main')], base_jobs=2)
    except SystemExit as e: assert str(e) == 'worker failure'
    else: raise AssertionError('failure was lost')
assert sorted(started) == ['00001','00002']
"#;

#[test]
#[ignore = "requires the pinned engine and installed Mac Metal build coordinator"]
fn pso_build() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    let run = |mode: &str| -> Result<String> {
        let out = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} Metal scheduler failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    assert_eq!(reference.lines().count(), 224);
    assert_eq!(installed.lines().count(), 224);
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Metal build differs in case {i}");
    }
    println!("224 Metal keys, cache checks, group schedules and merges matched the pinned tool");
    Ok(())
}
