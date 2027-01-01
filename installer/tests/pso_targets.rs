// SPDX-License-Identifier: MIT
//! Compare complete pair-archive builds against the upstream driver with a
//! synthetic planner and compiler. Exercise actual scripts, identities,
//! publication markers, failure lists and sparse-specialization sidecars.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, io, json, os, re, shutil, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'
os.environ['DM_PSO_ARCH_TRIM'] = '0'
calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] == 'pso-targets', args[1]
        calls.append('target')
sys.addaudithook(audit)

def digest(b): return hashlib.sha256(b).hexdigest()
def encode(obj): return json.dumps(obj,sort_keys=True).encode()
lib, out, work = map(Path, ('b-fixture λ', 'out', 'work'))
def trial(n):
    mode = n%12
    events = []
    skip = mode in (4, 5)
    script = mode == 6
    broken = mode == 11
    for d in (work,out,lib): d.mkdir()
    pairs = work/'pairs'
    extra = work/'extra'
    pairs.write_text('# header\n' if skip else f'v{n}\tf{n}\n# cover\nignored\tignored\n')
    extra.write_text('' if skip else 'vv\tff\n')
    manifest = work/'manifest'
    manifest.write_text('R\ttest\nC\tshader_b\nM\tmesh\nR\ttest\n')
    for f in ('applegpu_a-part-02-of-07.mtl4a','applegpu_a-part-02-of-07.keys',
              'applegpu_a.mtl4a','applegpu_b-prewarm-01.keys','applegpu_a.keys','old.keys'):
        (out/f).write_text('stale')
    (work/'applegpu_a-part-01-of-02.mtl4a.partial').write_bytes(b'stale')
    options = SimpleNamespace(msl=lib, gpu=' b,applegpu_a,a, ' if n&4 else 'a, a', script_only=script,
        pairs=[str(pairs),'missing',str(extra)], shader_map=[], manifest=[str(manifest)],
        no_compute=False, prewarm_host='mock', depth='zero' if n&8 else 'gl',
        platform='ios' if mode in (1,6) else 'macos', os_min=None if script else '26.1',
        batch_size=64 if mode in (1,2) else 2 if mode in (3,9) else 0,
        part_pipelines=n%7, jobs=2,base_jobs=1)
    bases = [] if skip or mode in (7,8) else [(f'v{i}_bp',f'v{i}','f_b','f') for i in range(4+n%4)]
    computes = [] if mode in (1,2,5,7,8) else [(f'c{i}_b','c','pool_mark_off') for i in range(1+n%3)]
    rest = [('vπ',str(n))]*2 if mode==7 or mode==0 else []
    fb, fc = bases[:n%3], computes[:n%2]
    sparse = {('b',b) for b in bases[-1:]} | {('c',c) for c in computes[-1:]}
    def plan(source,chain,rows,zero):
        events.append(('plan',chain,rows,zero))
        return bases, rest, {'unknown':n%4}
    def plan_compute(source,chain,shaders,pool_mark_off_shaders):
        events.append(('compute',shaders,sorted(pool_mark_off_shaders)))
        return computes, {'missing':n%3}
    def tool(kind,arch,path):
        events.append((kind,arch,str(path)))
        path.write_bytes(encode([arch,n,kind]))
    def single(source,bs,cs,js,part,directory,arch,*args,**kw):
        tool('single',arch,part)
        kw['sparse_fallbacks'].update(sparse)
        return fb,fc
    def batch(source,bs,folder,arch,*args,**kw):
        folder.mkdir(parents=True,exist_ok=True)
        dst = folder/f'{arch}.mtl4a'
        tool('batch',arch,dst)
        p.failed_file(folder,arch).write_text(p.SPARSE_FALLBACK_TAG+'\n' + ''.join('base\t'+'\t'.join(row)+'\n' for row in fb))
        return dst,False
    def groups(source,bs,folder,part,arch,*args,**kw):
        kw['sparse_fallbacks'].update(sparse)
        paths = [folder / f'{arch}-{i}.tmp' for i in range(1+(n//12)%3)]
        for f in paths: tool('groups',arch,f)
        return fb,fc,paths,[(bs[i::len(paths)],computes[i::len(paths)]) for i in range(len(paths))]
    def keys(source,bs,cs,cmap,tags,declared,sparse_off_false=None):
        return encode([bs,cs,tags,sorted(sparse_off_false or [])])
    def write(path,data):
        nonlocal broken
        events.append(('index',path.name))
        if broken:
            broken=False
            raise OSError('simulated interrupted index')
        path.write_bytes(data)
    def warm(*args, **kw):
        events.append(('warm',args[4]))
        if installed: assert kw['rows']=='R\ttest\nM\tmesh\n'
        return None if n%3 else str(n)
    def scratch(name,*args):
        if n&8:
            where = work/name
            where.mkdir()
            return where
    def snapshot():
        files = []
        for base in (work,out):
            for f in sorted(base.rglob('*')):
                if not f.is_file(): continue
                data = f.read_bytes()
                if f.name.startswith('key.') and installed:
                    assert data.endswith((p._FEO_INDEX+'\n').encode())
                    data = data[:-65]+b'\n'
                files.append((str(f),digest(data)))
        return files
    log = io.StringIO()
    with contextlib.redirect_stdout(log), patch.multiple(p, create=True, plan=plan,plan_compute=plan_compute,
            run_key=lambda *a,**kw:None, save_run=lambda *a:None,
            tool_version=lambda *a:f'compiler {n}',_library_digests=lambda *a:{'f_b':bytes([n])*32},
            library_digest=lambda *a,**kw:digest(encode(n)),compile_isolating=single,compile_batches=groups,
            compile_batch=batch,update_prewarm=warm,bundle_keys3=keys,write_keys3=write,
            _feo_archive_index=lambda path,*a,**kw:write(path,keys(*a,**kw))):
        def run(): return p.build(options,lib,out,work,SimpleNamespace(sub=scratch))
        if broken:
            try: run()
            except OSError as e: assert str(e)=='simulated interrupted index'
            else: raise AssertionError('publication succeeded without an index')
            assert not (work/'key.applegpu_a').exists() and not (work/'single-applegpu_a').exists()
        if mode==8:
            try: run()
            except SystemExit as e: events.append(('exit',str(e)))
            else: raise AssertionError('accepted pair without a base')
        else: assert run()==0
        first = snapshot()
        if mode not in (6,8):
            if mode in (0,1,9): next(out.glob('applegpu_a*.keys')).unlink()
            if mode==10: (work/'failed.applegpu_a.tsv').write_text('legacy\n')
            assert run()==0
    normalized = re.sub(r'\b\d+(?:\.\d+)? s\b','T',log.getvalue())
    return events, first, snapshot(), normalized

for n in range(228):
    calls.clear()
    result = trial(n)
    if installed: assert len(calls)==(1 if n%12 in (6,8) else 3 if n%12==11 else 2)
    print(n,digest(encode(result)),flush=True)
    for d in (lib,out,work): shutil.rmtree(d)
"#;

#[test]
#[ignore = "requires the pinned engine and installed offline Metal builder"]
fn pso_targets() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    let run = |mode| -> Result<String> {
        let out = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} Metal build failed after {} trials: {}",
            out.stdout.iter().filter(|&&b| b == b'\n').count(),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    assert_eq!(reference.lines().count(), 228);
    assert_eq!(installed.lines().count(), 228);
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Mismatched Metal build in trial {i}");
    }
    println!("228 complete Metal target comparisons matched");
    Ok(())
}
