// SPDX-License-Identifier: MIT
//! Compare host export reuse and rollback, archive publication and the final
//! app-facing stamps. No Metal, graphics device, game inputs or host executable.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, io, json, os, shutil, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'
os.environ.update(DM_PSO_ARCH_TRIM='0', DM_SAVE='excluded', MTL_TEST='excluded', DM_PSO_PREBUILD_THREADS='4')
calls = []
def audit(event,args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] in ('pso-export', 'pso-archive', 'pso-targets'), args[1]
        calls.append(args[1][1])
sys.addaudithook(audit)

def digest(x): return hashlib.sha256(x).hexdigest()
def tree(root):
    return [(str(f.relative_to(root)), digest(f.read_bytes())) for f in sorted(root.rglob('*')) if f.is_file()]
def export(n, source, work, out):
    host = source / 'stub'
    folder = source / 'b-fixture'
    image = source / 'b-fixture.img'
    if not installed:
        folder.mkdir(parents=True)
        host.write_bytes(f'host-{n}'.encode())
        if n%3: image.write_bytes(bytes(range(n)))
        for i,name in enumerate(('shader_map.tsv', 'c1_full.tsv', 'cb_extent.tsv')):
            if not i or n & i: (source / name).write_text(f'header {n} {i}\n')
        for i,name in enumerate(('f_λ.metallib', 'v_🚀.json', 'unused.metal', 'a.tsv', 'not.json.tmp')):
            if i<=n%5: (folder / name).write_bytes(bytes([n]) * (i + 1))
        if n%3==2: (folder / 'inputs.tsv').write_text(f'inputs {n}')
    lib = p.shader_lib.view(folder)
    rows = f'R\t{n}\nM\t{n} λ\n'
    zero, mwa, rop = bool(n&2), bool(n&4), (None,'1','0')[n%3]
    shader = source / 'shader_map.tsv'
    tables = p.prewarm_tables(shader)
    key = p.prewarm_host_key(host, rows, tables, lib, zero, f'build {n}', mwa, rop)
    result = [str(lib), [f.name for f in tables], key, p.library_stamp(lib).decode()]
    status = 0
    runs = []
    def run(cmd, *, stdout, stderr, env, cwd):
        assert cmd == [str(host.resolve())] and stderr == p.subprocess.STDOUT
        settings = {k:v for k,v in env.items() if k.startswith(('MTL_', 'DM_'))}
        assert 'DM_SAVE' not in env and 'MTL_TEST' not in env and env['DM_PSO_PREBUILD_THREADS']=='4'
        runs.append([cmd, settings, cwd, tree(Path(cwd)/'tables')])
        if status == -1: raise OSError('mock host unavailable')
        stage = Path(settings['DM_PSO_PREBUILD_OUT'])
        print('skip',file=stdout)
        if status:
            print('[RED] fixture ' + '🚀' * (1800 if n%7==0 else 2),file=stdout)
            print('skipped\nprebuild error',file=stdout)
        else:
            (stage / 'prewarm_export.json').write_text(json.dumps(dict(format=1,trial=n)))
            (stage / 'prewarm.tsv').write_text(f'fixture\t{n}\n')
            print(f'[log] pipeline prebuild: exported {n} records', file=stdout)
        return SimpleNamespace(returncode=0 if status==2 else status)
    def invoke(text):
        return p.prewarm_export(host,lib,shader,text,work,zero,mwa,rop)
    output = io.StringIO()
    with patch.object(p.subprocess, 'run', run), contextlib.redirect_stdout(output):
        path, reused = invoke(rows)
        assert not reused and invoke(rows)==(path,True) and len(runs)==1
        before = tree(path)
        status = (1,2,-1)[n%3]
        try: invoke(rows+'R\tother\n')
        except p.PrewarmFailed as e: result.append(str(e))
        else: raise AssertionError('accepted failed host export')
        assert tree(path)==before and not (path.parent/'export.new').exists()
        if n%5==0:
            status = 0
            assert invoke(rows+'M\tchanged\n')==(path,False)
    result.extend((runs, output.getvalue(), tree(work)))
    names = [f'applegpu_fixture-prewarm-{i:02}.{suffix}' for i in range(n%3+1) for suffix in ('keys','mtl4a')]
    sources = {'prewarm.tsv': path / 'prewarm.tsv'}
    for i,name in enumerate(names):
        src = work / name
        src.write_bytes(bytes([i])*(131079 if n%13==0 else 13+n))
        sources[name] = src
        if i%3==0: shutil.copyfile(src,out/name)
        elif i%3==1: (out/name).write_bytes(src.read_bytes()[:-1]+b'x')
    (out/'old-prewarm-97.keys').write_bytes(b'old')
    (out/'keep.tsv').write_bytes(b'keep')
    for _ in range(2):
        before = {f.name:(f.stat().st_ino,f.stat().st_mtime_ns) for f in out.iterdir()}
        p.publish_prewarm(out,sources)
        result.append((tree(out),[(name,before.get(name)==((out/name).stat().st_ino,(out/name).stat().st_mtime_ns),
                           os.path.samefile(out/name,src)) for name,src in sources.items()]))
    p.clear_prewarm(out)
    assert [f.name for f in out.iterdir()]==['keep.tsv']
    return result

def build(n,source,work,out):
    pairs=work/'pairs'
    pairs.write_text('v\tf\n')
    for name in ('old.mtl4a','old.keys','orphan.keys','._old.keys','._old.mtl4a',
                 'applegpu_old-prewarm-01.mtl4a','applegpu_a-prewarm-00.keys','applegpu_a-prewarm-00.mtl4a','rest_pairs.tsv'):
        (out/name).write_text('old')
    a=SimpleNamespace(gpu='b,a' if n%2 else 'a', script_only=False, pairs=[str(pairs)],
        shader_map=[], manifest=[], no_compute=True, prewarm_host=None, depth='zero' if n&4 else 'gl',
        platform='macos', os_min='27.0', batch_size=2, part_pipelines=6, jobs=1, base_jobs=1,msl=source)
    bases = [(f'v_{i}_bp','v',f'f_{i}_b','f') for i in range(3+n%5)]
    kernels = [(f'cs{i}_b','c') for i in range(n%4)]
    rest = [('v_0','f_0'),('v_0','f_0'),('λ',str(n))] if n%3 else []
    def batches(lib,bs,w,part,arch,*args,**kwargs):
        paths = [w/f'{arch}_{i}' for i in range(1+n%3)]
        for i,f in enumerate(paths): f.write_text(f'part {i}')
        return bases[:n%4]*2, kernels[:1]*2, paths, [([],[])]*len(paths)
    def keys(path,*args,**kwargs): path.write_text('index')
    reused=False
    def warm(*args,**kwargs): return f'warm {n}' if reused else (None if n%7==0 else f'first {n}')
    with contextlib.redirect_stdout(io.StringIO()),patch.multiple(p,create=True,
        run_key=lambda *a,**kw:'quick' if reused else None,
        run_reused=lambda *a,**kw:['reused'],save_run=lambda *a:None,
        plan=lambda *a:(bases,rest,{}),plan_compute=lambda *a,**kw:(kernels,{}),
        script=lambda *a:dict(libraries=[]), write_script=lambda *a:None,
        tool_version=lambda *a:f'compiler {n}',groups_of=lambda *a:[1,2],
        _library_digests=lambda *a:{},library_digest=lambda *a,**kw:'digest',
        published_parts=lambda *a,**kw:[],compile_batches=batches,
        bundle_keys3=lambda *a,**kw:[],write_keys3=keys,_feo_archive_index=keys,
        update_prewarm=warm):
        assert p.build(a,source/'b-fixture',out,work,None)==0
        initial = tree(out)
        reused=True
        assert p.build(a,source/'b-fixture',out,work,None)==0
    return initial, tree(out)

for n in range(224):
    calls.clear()
    source=Path(f'case {n} λ 🚀')
    work,out=Path('work'),Path('out')
    work.mkdir();out.mkdir()
    try:
        x=export(n,source,work,out)
        y=build(n,source,work,out)
        assert (calls.count('pso-export') == 11 + 2*(n%5==0) and calls.count('pso-targets') == 2) if installed else not calls
        print(n, digest(json.dumps(x,sort_keys=True).encode()), digest(json.dumps(y).encode()),flush=True)
    finally:
        shutil.rmtree(work);shutil.rmtree(out)
"#;

#[test]
#[ignore = "requires the pinned engine and installed prewarm exporter"]
fn pso_export() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    let run = |mode| -> Result<String> {
        let out = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} Metal export failed after {} cases: {}",
            out.stdout.iter().filter(|&&b| b == b'\n').count(),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let reference = run("reference")?;
    let actual = run("installed")?;
    assert_eq!(reference.lines().count(), 224);
    assert_eq!(actual.lines().count(), 224);
    for (i, (a, b)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(
            a, b,
            "Metal export or archive records diverged in trial {i}"
        );
    }
    println!("224 prewarm exports and 224 archive publication cases matched");
    Ok(())
}
