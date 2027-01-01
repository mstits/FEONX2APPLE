// SPDX-License-Identifier: MIT
//! Compare the exact scripts, compiler calls, output files and diagnostics
//! for synthetic render and compute work. The callbacks never invoke Xcode.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, importlib.util, io, json, shutil, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'

# Only borrow the pinned synthetic function table generator.
spec = importlib.util.spec_from_file_location('fixtures', Path(sys.argv[3]) / 'dm/tools/tests/test_pso_offline.py')
fixtures = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixtures)
sessions = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack', args[0]
        assert args[1][1] in ('pso-compiler','pso-planner','pso-build','pso-archive','pso-identity','pso-worker','pso-libs','pso-digest','pso-tools')
        sessions.append(args[1][1])
sys.addaudithook(audit)

p.vol_space.fs_type = lambda root: 'apfs'
p.vol_space.raw_free_bytes = p.vol_space.free_bytes = lambda work: 1 << 40
work, libs = Path('work λ'), Path('libraries 🚀')
libs.mkdir(exist_ok=True)
def shader(name, constants=()):
    (libs / (name+'.metallib')).write_bytes(fixtures.metallib([('λ', constants)]))
    return name, 'λ'
verts = [shader(f'v_{i}_bp', ('dm_sparse_off',) if i%3 == 2 else ()) for i in range(8)]
pixels = [shader(name+'_b', ('dm_sparse_off',) if name != 'bare' else ())
          for name in ('good', 'crash', 'bare', 'bad', 'other')]
kernels = [shader(name+'_b', ('dm_sparse_off', 'dm_pool_mark_off')) for name in ('cs', 'cscrash', 'csbad')]

def digest(data):
    return hashlib.sha256(data).hexdigest()

def files():
    return {str(f):digest(f.read_bytes()) for f in sorted(work.rglob('*')) if f.is_file()}

def isolate(i):
    case = i%16
    count = 2 + i%7
    bases = [verts[j] + pixels[(j+i)%len(pixels)] for j in range(count)]
    computes = [kernels[j] + (('pool_mark_off',) if i%2 else ()) for j in range(i//2%4)]
    if case in (0,1): bases, computes = [], [kernels[1] + (('pool_mark_off',) if case else ())]
    if case == 2: bases, computes = [], []
    if case == 3: bases, computes = [verts[1]+pixels[1]], []
    if case == 4: bases = [b for b in bases if b[2] == 'good_b'] + [verts[-1]+pixels[1]]
    if case == 5: bases += bases[:1]
    if case == 6: bases = [verts[0]+pixels[3]]*12
    if case == 7: bases = [v+pixels[1] for v in verts]
    if case == 11: bases = [verts[1]+pixels[0], verts[2]+pixels[1]]; computes=[]
    if case == 12: bases = [verts[0]+pixels[0], verts[3]+pixels[1]]; computes=[]
    if case == 15: bases = [v+pixels[0] for v in verts]; computes=[]
    known = {pixels[1]} if i%3 == 1 else set()
    if case==6: known.add(pixels[3])
    clean = None if i%7 == 3 else {verts[2]}
    sparse = {pixels[1]} if i%5 == 4 else set()
    fb = set()
    trace, lines = [], io.StringIO()
    platform = 'macos' if i%3 else 'ios'
    def compiler(cmd, stdout, stderr, env):
        assert stderr == p.subprocess.STDOUT and env['TMPDIR'] == str(work)
        assert cmd[:3] == ['xcrun', '-sdk', p.sdk(platform)]
        dst = Path(cmd[-1])
        trace.append([cmd, str(stdout.name)])
        if 'metal-pack' in cmd:
            assert cmd[4:6] == ['-nthreads','1']
            stdout.write('joining\n')
            dst.write_bytes(b''.join(Path(f).read_bytes() for f in cmd[6:-2]))
            return SimpleNamespace(returncode=int(case==12))
        assert cmd[3]=='metal-tt'
        script = Path(cmd[-3]).read_bytes()
        trace[-1].append(digest(script))
        pd = json.loads(script)['pipeline_descriptors']
        refs = [d['fragment_function_descriptor'] for d in pd['render_pipeline_descriptors']]
        refs.extend(d['compute_function_descriptor'] for d in pd.get('compute_pipeline_descriptors', []))
        failed = any('bad_b' in ref or 'crash_b' in ref and not ref.endswith('.sp') for ref in refs)
        if case == 8: failed = len(refs)>1
        if case == 9: failed = True
        if case == 10 and len(trace)>1: raise InterruptedError('compiler interrupted')
        if case == 11: failed = any('crash' in ref for ref in refs)
        msg = 'error: ' + '🚀'*228 if case%3==0 else f'failure {i}/{len(trace)}'
        stdout.write('lead\nexit (1): '+msg+'\n')
        if failed:
            dst.write_bytes(b'partial')
            return SimpleNamespace(returncode=3)
        dst.write_bytes(json.dumps(refs).encode())
        return SimpleNamespace(returncode=0)
    params = dict(known_bad=known, ever_clean=clean, sparse_bad_fns=sparse, sparse_fallbacks=fb)
    with patch.object(p.subprocess,'run',compiler), contextlib.redirect_stdout(lines):
        try:
            result = p.compile_isolating(libs, bases, computes, work/'job.mtl4-json', work/'p.partial', work,
                                         arch, platform, '27.0', **params)
        except (SystemExit, InterruptedError) as e:
            result = type(e).__name__, str(e)
    assert not (work/f'isolate.{arch}').exists()
    if installed: assert sessions.count('pso-compiler') == 1 and 'pso-batch' not in sessions
    return [result, trace, lines.getvalue(), sorted(known), sorted(clean or ()), sorted(sparse), sorted(fb), files()]

def merge(i):
    case = i%12
    bases = [verts[j] + pixels[0] for j in range(i%6+3)]
    computes = [kernels[0]]*(i%4)
    trace, lines, issued = [], io.StringIO(), []
    platform = 'macos' if i%2 else 'ios'
    class Scratch:
        def sub(self, name, need):
            trace.append(['scratch', name, need])
            if (i+len(issued))%3 == 2: return None
            folder = work / name
            issued.append(folder)
            folder.mkdir()
            return folder
    def batch(lib, group, folder, target, platform, osmin, tv, kernels, **kw):
        folder.mkdir(parents=True)
        piece = folder / (target+'.mtl4a')
        piece.write_text(folder.name + (',' + str(i))*((i%17)+1) + '\n')
        reuse = int(folder.name.lstrip('c'))%2==i%2
        p.write_failed(folder, target, group[:int(i%5==1)], kernels[:int(i%7==3)])
        return piece, reuse
    def pack(cmd, stdout, stderr, env):
        assert stderr==p.subprocess.STDOUT
        assert cmd[:6]==['xcrun','-sdk',p.sdk(platform),'metal-pack','-nthreads','1']
        trace.append([cmd, str(stdout.name), env['TMPDIR']])
        data = b''.join(Path(f).read_bytes() for f in cmd[6:-2])
        dst = Path(cmd[-1])
        stdout.write(f'pack {len(trace)}\n')
        if case == 1 and len(trace)>=3:
            stdout.write('🚀'*2098+'\nfailed\n')
            return SimpleNamespace(returncode=-4)
        if case == 2: return SimpleNamespace(returncode=0)
        if case == 3: data=b''
        if case == 4: raise InterruptedError('pack interrupted')
        dst.write_bytes(data)
        return SimpleNamespace(returncode=0)
    (work / 'combined.partial').write_bytes(b'old')
    (work / f'metal-pack.{arch}.log').write_bytes(b'old')
    free = (3<<29) if case==0 else (1<<40)
    with patch.object(p.vol_space, 'free_bytes', lambda d: free), patch.object(p, 'compile_batch', batch), \
         patch.object(p.subprocess,'run',pack), contextlib.redirect_stdout(lines), \
         patch.object(p, 'ARCHIVE_MAX_BYTES', 2 if case==5 else (1<<32)):
        try:
            result = p.compile_batches(libs, bases, work, work/'combined.partial', arch, platform, '27.0','version',
                            1+i%3, computes, jobs=1, compute_size=1+(i//2)%3,
                            part_pipelines=0 if case==5 else (i//3)%7, scratch=Scratch())
        except (SystemExit, InterruptedError) as e: result = type(e).__name__, str(e)
    if installed: assert sessions.count('pso-compiler') == 1
    assert not any(x.exists() for x in issued)
    return [result, trace, lines.getvalue(), files()]

for i in range(224):
    arch = f'applegpu_trial_{i:03d}'
    for fn in (isolate, merge):
        sessions.clear()
        work.mkdir()
        try:
            data = json.dumps(fn(i), default=str, sort_keys=True).encode()
            print(fn.__name__, i, digest(data), flush=True)
        finally: shutil.rmtree(work)

# Exercise the real batch cache twice, then replace just its failure marker
# with a legacy record. A hit must run no compiler. A stale marker must retry.
for i in range(8):
    sessions.clear()
    arch = f'applegpu_cache_{i}'
    work.mkdir()
    calls = []
    def invoke(cmd, stdout, stderr, env):
        calls.append(cmd)
        dst = Path(cmd[-1])
        if 'metal-tt' in cmd:
            cfg = json.loads(Path(cmd[-3]).read_text())
            rows = cfg['pipeline_descriptors']['render_pipeline_descriptors']
            if any('crash_b' in r['fragment_function_descriptor'] and not r['fragment_function_descriptor'].endswith('.sp') for r in rows):
                stdout.write('error: retry\n')
                return SimpleNamespace(returncode=7)
        dst.write_bytes(b'complete')
        return SimpleNamespace(returncode=0)
    def compile_batch():
        return p.compile_batch(libs, [verts[i]+pixels[1], verts[(i+1)%8]+pixels[0]], work, arch, 'macos', '27.0','test')
    try:
        with patch.object(p.subprocess,'run',invoke), contextlib.redirect_stdout(io.StringIO()):
            dst, reused = compile_batch()
            assert not reused and dst.read_bytes()==b'complete'
            assert p.read_sparse_fallback(work, arch)=={('b',verts[i]+pixels[1])}
            first = list(calls)
            assert compile_batch()==(dst,True) and calls==first
            p.failed_file(work, arch).write_text('base\tlegacy\n')
            assert compile_batch()==(dst,False) and calls==first*2
            assert not p.failed_file(work, arch).exists()
            if installed: assert sessions.count('pso-compiler') == 2
        print('cache', i, digest(json.dumps([calls, files()], sort_keys=True).encode()), flush=True)
    finally: shutil.rmtree(work)
"#;

#[test]
#[ignore = "requires the pinned engine and installed Mac Metal pipeline compiler"]
fn pso_compiler() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    // Script library names are absolute paths. Use the same workspace twice.
    let work = tempfile::tempdir()?;
    let run = |mode| -> Result<String> {
        let out = harness
            .command(work.path(), TRIALS, mode)?
            .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine"))
            .output()?;
        ensure!(
            out.status.success(),
            "{mode} Metal compiler failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 456 && installed.lines().count() == 456,
        "Incomplete Metal compiler comparisons"
    );
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b, "Metal compiler trace differs");
    }
    println!(
        "224 Metal isolation runs, 224 merge runs and 8 batch cache replays matched the pinned builder"
    );
    Ok(())
}
