//! Compare Mac shader and pipeline preparation to the pinned Python driver.
//! Compiler outputs, host messages and GPU detection are synthetic.
mod support;
use anyhow::{Result, ensure};
use std::{fs, path::Path};

const CASES: usize = 200;
const PROBE: &str = r#"
import json, sys
from pathlib import Path
from types import SimpleNamespace
root = Path(sys.argv[1])
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
starts = []
def audit(event, args):
    if event == 'subprocess.Popen': raise AssertionError(args[:2])
sys.addaudithook(audit)
if sys.argv[2] == 'installed':
    original = d._driver_plan
    def observe_call(stage, **data):
        if stage == 'library': starts.append(data['job']['op'])
        return original(stage, **data)
    d._driver_plan = observe_call

class Progress:
    def __init__(self): self.poll = None
    def watch(self, poll): self.poll = poll
    def add(self, n): events.append(['add', n])
    def stage(self, *a, **kw): events.append(['stage', a, kw])
    def set(self, **kw): events.append(['set', kw])
    def end(self, *a, **kw): events.append(['end', a, kw])

def observe(fn, *args, **kw):
    try: events.append(['result',fn(*args, **kw)])
    except d.BuildError as error: events.append(['error',str(error)])

def record(path):
    events.append([path, path.read_text() if path.is_file() else None])

d.PROG = Progress()
d.say = lambda line: events.append(['say',line])
d.fingerprint = lambda key,*a,**kw:key
d.translator_key = d.shader_profile_key = d.stale_shaders = lambda *args: None
d.chain_files = d.toolchain = lambda *args: []
d.chain_of = lambda repo:chain
d.chain_tables = lambda *args:i%19!=0
d.prune_stale_chains = d.prune_shader_cache = d.pack_libraries = lambda *a:None
d._seed_hooks.seed_shader_reuse_note = lambda *a:a[8]
def regression(*args):
    events.append(['check'])
    if i%17 == 0: raise d.BuildError('regression')
d.shader_regressions = regression

def gpu(*args):
    events.append(['GPU'])
    if i%7==0: raise d.BuildError('no architecture')
    return 'applegpu_g17g'
d.mac_gpu_arch = gpu

def compile_fixture(cmd, log, *, env, cwd=None, on_line=None, fatal=True):
    events.append(['run',list(map(str,cmd)),log,env,cwd,fatal])
    if log.name == 'dmsh_build.log':
        lib = cmd[3] / f'b-{chain}'
        files = {'inputs.tsv': b'inputs\tcurrent\n', 'x_bp.metallib': b'variant'}
        if i%23:
            for k in range(i%9+1): files[f'k{k}_b.metallib']=b'mtlb'
        if i&2:
            lib.parent.mkdir(exist_ok=True)
            d.shader_lib.write(files,str(lib)+'.img')
        else:
            lib.mkdir(parents=True,exist_ok=True)
            for k,v in files.items(): (lib/k).write_bytes(v)
        p = Path(env['DMSH_PROGRESS'])
        events.append(d.PROG.poll())
        p.write_text('{')
        events.append(d.PROG.poll())
        for row in ({'step':'cache check','cached':i*100,'total':i*200,'done':i*120},
                    {'misses':i*5000}, {'step':'compiling','total':i,'done':i//3},
                    {'step':'writing','bytes':(i*12345) << (i%15),'note':'x','unit':'files','done':i},
                    {'step':'merging','note':'synthetic'}):
            p.write_text(json.dumps(row))
            events.append(d.PROG.poll())
        lines = [f'shader cache: hit {i*13}',f'Metal cache: a {i*7} reused, {i} compiled; b {i} reused, 0 compiled',
                 f'Metal cache: m {i} reused, {i*41} compiled','shader cache: hit 42']
        if i%11: lines.append(f'shaders {i*901}: ok {i*901-i%5}')
        if i&4: lines.append("note: built with this Mac's compilers •")
        if i&8: lines.append('[RED] lost without failing: 9')
        log.write_bytes(b'\xff\r\n'+'\r'.join(lines).encode())
    elif log.name in ('vk_shaders.log','gl_shaders.log'):
        assert env['TMPDIR']==env['WORK']
        folder = layer / api
        folder.mkdir(parents=True)
        for idx,ext in enumerate(('tsv','metallib')):
            if i%9 != idx: (folder / f'{api}_shaders.{ext}').write_bytes(b'x')
        log.write_text('other' if i%13==0 else f'prefix macosx: {i*1111} shaders; {i%8} failed\rmacosx: 8; 9 failed')
    elif log.name == 'pso_offline_mac.log':
        assert not fatal
        out = Path(cmd[cmd.index('--out')+1])
        out.mkdir(parents=True)
        for name in ['._junk.mtl4a','notes','._junk']:
            (out/name).write_bytes(b'hello')
        (out/'fake.mtl4a').mkdir()
        if i%5: (out/'prebuilt.tsv').write_bytes(b'stamp')
        if i%3: (out/'archive.mtl4a').write_bytes(bytes(i*125))
        for kind in ('','render ','compute '):
            for n,state in [(1,'busy'),(2,'ready'),(1,'ready'),(3,'busy')]:
                on_line(f'pso_offline: applegpu_g17g: {kind}batch {n}/{i+3}: {state}')
        for line in ('ignored','[RED] warning','pso_offline: prewarm: compiling',
                     f'pso_offline: prewarm: arch: batch 2/{i+4}: ready',
                     f'pso_offline: arch: merging {i*100} batches'): on_line(line)
        return int(i%11==0)
    elif log.name=='pso_prebuild.log':
        assert 'DM_SAVE_SYNC_CHOICE' not in env and env['DM_SAVE_SYNC']=='0'
        assert 'DM_NVN_MISSING_KEYS' not in env
        for line in (f'pipeline prebuild: {i} shader pairs, start',
                     f'pipeline prebuild: {i} of {i+15} pairs of many',
                     f'pipeline prebuild done: {i} pairs, done',
                     f'pipeline prebuild: {i} of {i+3} prewarm lines, pending',
                     f"pipeline prebuild: the prewarm lists' {i} lines in 3s"):
            on_line('[dm] '+line)
    else: raise AssertionError(log)
    return 0
d.run = compile_fixture

for i in range(int(sys.argv[3])):
    events = [i]
    work = Path(f'mock ü {i}')
    sh, layer, profile = work/'shader', work/'layer', work/'profile'
    profile.mkdir(parents=True)
    g = SimpleNamespace(id='0100000000000001', table=profile.joinpath,
                        get=lambda key,default: 'zero' if key=='depth_mode' and i&2 else default)
    chain = f'{i+1:012x}'
    key = None if i%13==0 else f'cold {i}'
    seen = [f'{i:016x}'] if i&1 else None
    d.ALLOW_OTHER_METAL = bool(i&8)
    env = dict(WORK=str(work),IOSOUT='ignored',DM_SAVE_SYNC='1',DM_SAVE_SYNC_CHOICE='other')
    for _ in range(2):
        observe(d.build_shaders,'py',Path('repo'),sh,Path('xlate'),env,work,g,key,True,seen)
        record(sh/'partial/key' if seen else sh/f'mac-b-{chain}.key')
    api = ('vk','gl')[i%2]
    if i%4 in (0,1): (work/'root').mkdir()
    if i%6==0:
        (layer/api).mkdir(parents=True)
        for ext in ('tsv','metallib'): (layer/api/f'{api}_shaders.{ext}').touch()
    for _ in range(2):
        observe(d.layer_shaders,'py',Path('repo'),api,api,[work/'root'],sh,key,work,env,True,
                mac_out=layer,from_seed=i%3==0)
        record(layer/f'{api}.key')
    if i%5: (profile/'shader_pairs.tsv').touch()
    if i&2: (profile/'pso_pairs.tsv').touch()
    if i&4: (sh/'pso_pairs.tsv').touch()
    observe(d.mac_run,work,work,work/'patched',work/'host',work/'font',sh,None,'nvn','en-US',env,work,g,
            partial=bool(seen),romfs=work/'rom',romfs_overlay='first:second')
    gpus = ('','g14s','applegpu_g17g','g17g,g19P','none','g18,','g9','bad','g18p','')[i%10]
    observe(d.mac_pso,'py',Path('repo'),work,sh,g,gpus,env,work,host=work/'host' if i&8 else None)
    events.append((work/'pso/mac').exists())
    print(json.dumps(events, sort_keys=True, default=str))
if sys.argv[2]=='installed':
    # Both cold and reused plans use the dylib. No poll or offline
    # compiler line is sent to a separate helper process.
    n = int(sys.argv[3])
    assert starts.count('nvn') == n*2
    assert starts.count('layer') >= n*2
    assert starts.count('prebuild') == starts.count('gpus') == n
    assert {'pso_line','archive','prebuild_line','watch','nvn_result'} <= set(starts)
else: assert not starts
"#;

fn probe(h: &support::Harness, dir: &Path, mode: &str) -> Result<String> {
    let home = dir.join(mode);
    fs::create_dir(&home)?;
    let output = h
        .command(&home, PROBE, mode)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} shader driver probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    ensure!(
        text.lines().count() == CASES,
        "Incomplete {mode} shader trials"
    );
    Ok(text)
}

#[test]
#[ignore = "requires pinned engine and installed Rust shader driver"]
fn driver_lib() -> Result<()> {
    let h = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let dir = tempfile::tempdir()?;
    let expected = probe(&h, dir.path(), "reference")?;
    let actual = probe(&h, dir.path(), "installed")?;
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Shader driver case {i}");
    }
    println!(
        "{CASES} Mac NVN, Vulkan/GL, prebuild and offline archive rounds matched the pinned driver"
    );
    Ok(())
}
