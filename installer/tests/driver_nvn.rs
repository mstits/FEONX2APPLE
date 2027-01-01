//! Trace complete and partial NVN builds through the installed adapter and
//! pinned driver. No compiler, external process or graphics device is used.
mod support;
use anyhow::{Result, ensure};

const CASES: usize = 256;
const PROBE: &str = r#"
import json, sys
from pathlib import Path
from types import SimpleNamespace as NS
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event in ('subprocess.Popen','socket.connect'): raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    calls, phases = set(), set()
    original_plan = d._driver_plan
    def plan(stage, **facts):
        if stage == 'nvn':
            calls.add(facts['op'])
            if 'phase' in facts: phases.add(facts['phase'])
        return original_plan(stage, **facts)
    d._driver_plan = plan

def mark(*args): events.append(args)
def watch(fn):
    mark('watch', fn is not None)
    if fn is not None and i%19 == 1: raise RuntimeError('watch unavailable')

def fold(path, say):
    def close():
        mark('closed',path)
        path.write_bytes(path.read_bytes()+b'-closed')
    return NS(close=close)

def adopt(src, dest, say):
    legacy = cache/d.shader_cache.LEGACY
    mark('adopt',src,dest,legacy.read_text() if legacy.is_file() else None)

def fingerprint(key,*items,env):
    mark('inputs',key,items)
    return key

def seed(py,repo,sh,env,g,chain,lib,mac,note,folder,from_seed):
    mark('seed',lib,note,folder,from_seed)
    if i%5==1: return 'from seed'
    if i%11==2: return None
    return note

def tables(py,repo,sh,env,logs,g,chain,*extra):
    mark('tables',extra,built)
    return i%13!=3 and (built or i%7!=2)

def stale(*args):
    mark('stale')
    if i%8==2: raise ValueError('diagnostic unavailable')
    if i%8==3: return None
    return ('chain' if i&2 else 'inputs',f'old-{i}',chain,i*10399)

def prefill(sh,ios,env,benv,g,chain,mac,keep,seen,from_seed,folder,sources):
    mark('prefill',mac,keep,seen,from_seed,folder,sources)
    assert not stamp.exists() and not Path(benv['DMSH_PROGRESS']).exists()
    if i%23==5: raise d.BuildError('prefill failed')
    benv['PREFILL'] = 'on'
    if i%4:
        tmp.mkdir()
        return tmp

def remove(lib):
    mark('discard',lib)
    remove_image(lib)

def compile_fixture(cmd,log,*,env):
    global built
    mark('run',cmd,log,env)
    assert cmd[3] == out and not stamp.exists() and 'IOSOUT' not in env
    assert not seen or not marker.exists()
    if i%17==4: raise d.BuildError('compiler failed')
    built = True
    folder.mkdir(parents=True,exist_ok=True)
    (folder/'inputs.tsv').write_text('inputs\ttest\n')
    if i%29!=8: (folder/'fixture_b.metallib').write_bytes(b'fixture')
    log.write_text(f'shader cache: hit {100*i}\nshaders {i*2001}: ok {i*2000}\n' if i%31 else '')

def regress(*args):
    mark('regressions')
    assert not stamp.exists() and not tmp.exists()
    if i%17==0: raise d.BuildError('synthetic regression')

def stamp_text(): return stamp.read_text() if stamp.is_file() else None
def size_counts(): return (i*10007,i*457)
def packer(mode,*args):
    if mode == 'seen-shaders':
        assert args == ('sizes',profile/'shader_map.tsv',profile/'shader_seen.tsv')
        return json.dumps(size_counts())
    assert mode == 'shader-cache' and args == (cleanup, sh, chain, d.BUILD_STARTED or 'fallback')
    if i%19 == 0: raise d.BuildError('fixture warning')
    if i%19 == 1: raise OSError('store unavailable')
    if i%19 == 2: return '{'
    return json.dumps(report)

def check_pruning():
    # The Mac cache worker combines several reports into a single reply.
    # Verify each line in order, independently of the worker's file tests.
    global report, cleanup
    cleanup = 'entries' if i%3 else 'libraries'
    d.BUILD_STARTED = '2026-02-01 000000' if i%7 else None
    size = (i+1) << (i%26)
    report = dict(warnings=['first','second'] if i&1 else [],
                  libraries=['b-a','b-b'] if i&2 else [], library_bytes=size,
                  kept=[[i*3456,'mac','older.db'],[1,'ios','old.db']] if i&4 else [],
                  generations=['a.db','b.db'] if i&8 else [], generation_bytes=i*99999173,
                  removed=i*12345 if i&16 else 0,shader_bytes=size+111)
    lines = []
    old_say,d.say = d.say,lines.append
    try: names,count = prune(cleanup,sh,chain)
    finally: d.say = old_say
    if i%19 < 3:
        if i%19 == 2:
            try: json.loads('{')
            except ValueError as e: detail=str(e)
        else: detail = ('fixture warning','store unavailable')[i%19]
        assert (names,count,lines) == ([],0,[f'[RED] could not clean the shader cache {sh}: {detail}'])
        return
    assert (names,count)==(report['libraries'],report['removed'])
    expected = ['[RED] first','[RED] second'] if i&1 else []
    if i&2: expected.append(f'removed old shader libraries b-a, b-b ({d.amount(size,"B")}) to {d.OBSOLETE}/')
    if i&4:
        expected.extend([f'kept {i*3456:,} mac Metal compiles of older.db: this build compiled none for mac',
                         'kept 1 ios Metal compiles of old.db: this build compiled none for ios'])
    if i&8: expected.append(f'removed old shader compile caches a.db, b.db ({i*99999173/1e9:.2f} GB) to {d.OBSOLETE}/')
    if i&16: expected.append(f'removed old shader cache entries: {i*12345:,} ({d.amount(size+111,"B")})')
    assert lines==expected,(i,lines,expected)

d.PROG = NS(stage=lambda *a:mark('stage',a),set=lambda **kw:mark('step',kw),
            event=lambda name,**kw:mark(name,kw),watch=watch,end=lambda s:mark('end',s))
d.say = lambda s:mark('say',s)
d.shader_cache.Store,d.shader_cache.adopt = fold,adopt
d.chain_of = lambda repo:chain
d.chain_files = lambda repo:[repo/'shader.py']
d.side_table = lambda g,pkg,name:pkg/name
d.translator_key = lambda path:('translator',path)
d.shader_profile_key = lambda *a:('inputs',i)
d.fingerprint = fingerprint
d.toolchain = lambda *a:[('tool','fixture')]
d._seed_hooks.seed_shader_reuse_note = seed
d.chain_tables = tables
d.stale_shaders = stale
d.shader_keys,d.seen_listed = lambda g:range(size_counts()[0]),lambda g:range(size_counts()[1])
d._seed_hooks.prepare_shader_prefill = prefill
remove_image,d.shader_lib.remove_image = d.shader_lib.remove_image,remove
d.run,d.shader_regressions = compile_fixture,regress
d.prune_stale_chains = lambda *a:mark('prune libraries',stamp_text())
d.prune_shader_cache = lambda *a:mark('prune entries')
d.pack_libraries = lambda *a:mark('pack')
d.obsolete_stamp = lambda:'fallback'
if installed:
    prune = d._prune_mac_shaders
    d._feo_pack = packer
    try: d.build_shaders('py',Path('repo'),Path('sh'),Path('translator'),{},Path('.'),None,mac=False)
    except d.BuildError as e: assert str(e)=='Only Mac shader output is supported'
    else: raise AssertionError('unexpected non-Mac shader build')

for i in range(int(sys.argv[3])):
    events = [i]
    work = Path(f'synthetic ü {i}')
    profile, sh, tmp = work/'profile',work/'shader',work/'prefill'
    profile.mkdir(parents=True)
    if i&4: (profile/'shader_seen.tsv').touch()
    g = NS(id=f'{i:016X}',table=profile.joinpath)
    chain = f'{i+1:012x}'
    key = None if i%13==0 else f'fixture {i}'
    seen = [f'{i:016x}',f'{i+1:016x}'] if i&1 else None
    cache,partial = sh/'cache',sh/'partial'
    out = partial if seen else cache
    folder = out/f'b-{chain}'
    stamp = out/'key' if seen else sh/f'mac-b-{chain}.key'
    marker = partial/'previous'
    partial.mkdir(parents=True)
    marker.touch()
    if i%10 in (0,1): cache.write_bytes(b'legacy')
    elif i%10 in (2,3): (sh/'partial-cache.db').write_bytes(b'interrupted')
    if i%10>=4:
        folder.mkdir(parents=True)
        (folder/'old_b.metallib').write_bytes(b'fixture')
        if i%10>=6:
            prior = key if i%10>=8 else 'changed'
            stamp.write_text(f'{prior}\nprior\n')
    d.ALLOW_OTHER_METAL = bool(i&8)
    env = dict(WORK=str(work),IOSOUT='drop',XLATE_DEBUG=str(i%3),DM_ALLOW_OTHER_METAL='old')
    for attempt in range(2):
        built = False
        (sh/'progress.json').write_text('old')
        try:
            result = d.build_shaders('py',Path('repo'),sh,Path('translator'),env,work,g,key,True,seen,
                           seed_dir=Path('optional') if i&16 else None,
                           prefill_sources=['one','two'] if i&32 else None,from_seed=bool(i&2))
            mark('ok',result)
        except d.BuildError as e: mark('error',str(e))
        assert not tmp.exists() and env['IOSOUT']=='drop' and 'PREFILL' not in env
        mark('state',stamp_text(),marker.exists(),(sh/'progress.json').exists())
    if installed: check_pruning()
    print(json.dumps(events,default=str,sort_keys=True))
if installed:
    assert calls == {'start','cache','advance','stale','sizes','prune'},calls
    assert phases == {'inspect','seeded','verified','compiled','publish'},phases
    # Conflicting recoveries must fail before opening either SQLite store,
    # including a legacy database at the cache directory path.
    import sqlite3
    for legacy in (True, False):
        events = []
        sh = Path(f'conflict {legacy}')
        cache = sh/'cache'
        pending = sh/'partial-cache.db'
        active = cache if legacy else cache/'cas.db'
        active.parent.mkdir(parents=True)
        for path, mark_value in [(active,'active'),(pending,'recovered')]:
            db = sqlite3.connect(path)
            try:
                db.execute('create table fixture(value)')
                db.execute('insert into fixture values (?)',(mark_value,))
                db.commit()
            finally: db.close()
        before = [(p.stat().st_ino, p.read_bytes()) for p in (active,pending)]
        try: d.build_shaders('py',Path('repo'),sh,Path('translator'),{},sh,None)
        except d.BuildError as e:
            assert 'Conflicting shader caches' in str(e) and str(active) in str(e) and str(pending) in str(e)
        else: raise AssertionError('accepted conflicting shader databases')
        assert not events, events
        assert before == [(p.stat().st_ino, p.read_bytes()) for p in (active,pending)]
"#;

#[test]
#[ignore = "requires the installed Mac build driver and library planner"]
fn driver_nvn() -> Result<()> {
    let h = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = h
            .command(work.path(), PROBE, mode)?
            .arg(CASES.to_string())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let trace = String::from_utf8(output.stdout)?;
        ensure!(
            trace.lines().count() == CASES,
            "Incomplete {mode} NVN trace"
        );
        Ok(trace)
    };
    let expected = run("reference")?;
    let actual = run("installed")?;
    for (i, (before, after)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(
            before == after,
            "NVN driver case {i} changed\n{before}\n{after}"
        );
    }
    println!("{CASES} paired NVN runs and cache report trials passed");
    Ok(())
}
