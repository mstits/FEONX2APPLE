//! Exercise mod scans independently, then follow their stamps into the
//! full shader split. The decoder and shader extractor are synthetic.
mod support;
use anyhow::{Result, ensure};

const CASES: usize = 240;
const PROBE: &str = r#"
import json, os, sys
from pathlib import Path
from types import SimpleNamespace
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event == 'socket.connect': raise AssertionError(event)
    if event == 'subprocess.Popen':
        # Only the existing split worker may start, never the scan itself.
        assert installed and splitting and Path(args[0]) == root/'dm/mac/feo-pack'
        assert args[1][1:] == ['driver-lib'], args[:2]
splitting = False
sys.addaudithook(audit)
if installed:
    calls = set()
    original = d._driver_plan
    def plan(stage, **facts):
        if stage == 'mods': calls.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = plan

def record(*args): events.append(args)
class Progress:
    def set(self, **kw): record('set',kw)
    def stage(self, name, **kw): record('stage',name,kw)
    def end(self, note): record('end',note)
d.PROG = Progress()
d.say = lambda line: record('say',line)
d.ALLOW_DAMAGED = False

def put(path, data, offset=0):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    stamp_ns = 10**18+i*1000+offset
    os.utime(path,ns=(stamp_ns,stamp_ns))
    return path

def decoder():
    record('host',host.read_bytes().hex())
    return dict(DM_OODLE_HOST=str(host),DM_OODLE_MODULES='fixture')

def use_host():
    inputs=[('files',[host])]
    return (iter(inputs) if cycle%2 else inputs),dict(env,**decoder())

measure = d.fingerprint
def fingerprint(*items, **kw):
    if ('mod',0) in items:
        assert all(isinstance(row[1],Path) for row in items if isinstance(row,tuple) and row[0]=='stat')
        record('scan-inputs',items)
        if mode==12: return None
    return measure(*items,**kw)
d.fingerprint = fingerprint
d.tool_inputs.split_base_inputs = lambda *a,**kw:(list(inputs),[],[])
split_key = d.tool_inputs.split_input_key
def split_inputs(items, profile, **kw):
    record('split-inputs',items,kw.get('extra'))
    return split_key(items, profile, **kw)
d.tool_inputs.split_input_key = split_inputs
d.tool_inputs.write_split_meta = lambda pkg,**kw:record('metadata',kw['has_mods'],kw['unreadable'])

def summary():
    unread = ('0','00003','٠','３')[cycle%4]
    if mode==2: unread = '4' if phase<2 else '0'
    if mode==3: unread = '0' if phase<2 else '5'
    note = f'mod shaders: {i}; deferred: {i%3}; unread: {unread}'
    if mode in (0,2) and phase<2: return note
    if mode==4: return note+'; digest: ABC'
    if mode==5: return note+'; digest: 1234  '
    if mode==6: return note+'; digest: '
    if mode==7: return 'mod shaders: '
    if mode==8: return note+'; digest: f; digest: a00'
    if mode==9: return note+'; digest: 0'
    if mode==10: return note+'; digest: aa; trailing'
    if mode==11: return 'mod shaders: unread: 0; unread: 1; digest: b'
    return note+f'; digest: {i+(phase>=2):032x}'

def run(cmd, log, env, fatal=True, on_line=None):
    assert cmd[:2] == [python,repo/'dm/gfx/tools/shader_split.py']
    record('run',cmd,log,env,fatal)
    if '--check-mods' in cmd:
        assert not fatal and not stamp.exists() and pkg.parent.is_dir()
        assert isinstance(cmd[1],Path) and log==logs/'mod_shaders.log'
        if mode==13: return 1
        if mode==14: raise d.BuildError('scan interrupted')
        if mode==15:
            log.write_text('not mod shaders: 1; digest: 00\n mod shaders: 1')
            return 0
        line = summary().encode()
        if mode==16: line = line.replace(b'deferred',b'de\xffferred')
        ending = (b'\n',b'\r',b'\r\n')[cycle%3]
        prefix = b'mod shaders: 99; digest: 1234'+ending+b'noise'+ending
        log.write_bytes(prefix+line+(ending+b'footer' if i%3 else b''))
        if mode==17: g.note='changed during scan'
        return int(mode==18)
    assert fatal and splitting
    tmp = pkg.with_name(pkg.name+'.partial')
    put(tmp/'pkg'/'fixture',bytes([i]))
    for name in d.tool_inputs.SPLIT_GENERATED_TABLES:
        (tmp/'tables'/name).write_text('# synthetic\n')
    log.write_text('shaders: 1 (fixture)\n')
    return 0
d.run = run

def snapshot():
    record('stamp',stamp.read_bytes().hex() if stamp.is_file() else None)

for i in range(int(sys.argv[3])):
    events=[i]
    cycle,mode=divmod(i,20)
    prefix=('','x','_','漢','\u0301','/',':',' ')[i%8]
    count=('0','0001','٠٠','００７','-1','9'*55)[cycle%6]
    record('unread',d._mod_scan_has_unread(f'{prefix}unread: {count}; unread: {i%2}'))
    work=Path(f'case {i}, "é" 🍎')
    repo,python=Path('repo'),Path('bin/python')
    logs,pkg=work/'logs',work/'shader/pkg.v2'
    logs.mkdir(parents=True)
    stamp=pkg.with_name(pkg.name+'.mods.key')
    profile=work/'profile'
    profile.mkdir()
    g=SimpleNamespace(id=f'{i:016x}',dir=profile,table=profile.joinpath,note='initial',
        words=lambda *a:['main'],get=lambda k,v:g.note if k=='shader_note' else v,
        values=lambda k:['group'] if i&1 else [],pairs=lambda k:[('name','value')])
    env={'WORK': str(work)}
    mains=[put(work/'main',bytes([i,1]))]
    host=put(work/'decoder',b'first')
    roms=[work/'base',work/'rom\\a\n\x7f'][:1+i%2]
    dlc=[work/'extra A',work/'extra B'][:cycle%3]
    mods=[work/'mod,one',work/'mod two',work/'absent'][:1+i%3]
    asset=put(mods[0]/'folder'/'asset',b'ABC')
    if len(mods)>1: put(mods[1]/'filter',b'X')
    inputs=[('files',mains),True,True,('fixture',i)]
    if cycle==0:
        put(stamp,b'stale\r\nmod shaders: 1; unread: 1; digest: dead\r\n')
    elif cycle==1:
        put(stamp/'stale',b'broken stamp')
    elif cycle==2:
        stats=[v for j,m in enumerate(mods) for v in (('mod',j),('stat',m))]
        key=measure(*inputs,*stats,*d.split_profile_settings(g))
        put(stamp,(key+'\n'+('' if i&1 else 'warm; digest: 3a')+'\n').encode())
    if cycle%3==0: put(pkg.with_name(pkg.name+'.key'),b'old\n1 file(s) unreadable\n')
    has_host=cycle%3!=1
    for phase in range(3):
        if phase==2:
            put(host,b'other')
            if cycle%4 in (0,1): put(asset,b'XYZ',1)
            if cycle%4==2: mods.reverse()
        try:
            result=d.scan_mod_shaders(python,repo,roms,mains,dlc,mods,pkg,env,logs,inputs,g,
                                      use_host=use_host if has_host else None)
            record('scan',result)
        except d.BuildError as error: record('scan-error',str(error))
        snapshot()
    splitting=True
    try:
        result=d.split_shaders(python,repo,roms,mains,pkg,env,logs,g,provisional=True,
                               oodle=decoder if has_host else None,dlc_roms=dlc,mods=mods if mode!=19 else ())
        record('split',result)
    except d.BuildError as error: record('split-error',str(error))
    splitting=False
    snapshot()
    print(json.dumps(events,sort_keys=True,default=str))
    d.rmtree(work)
if installed:
    assert calls=={'unread','inputs','lookup','prepare','report','publish','split'},calls
"#;

#[test]
#[ignore = "requires pinned engine and installed Mac shader driver"]
fn driver_mods() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let home = tempfile::tempdir()?;
        let output = harness
            .command(home.path(), PROBE, mode)?
            .arg(CASES.to_string())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode} mod scan failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let trace = String::from_utf8(output.stdout)?;
        ensure!(
            trace.lines().count() == CASES,
            "Incomplete {mode} mod trace"
        );
        Ok(trace)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Mod shader trial {i} changed\n{before}\n{after}"
        );
    }
    println!("{CASES} synthetic mod scan and split traces matched");
    Ok(())
}
