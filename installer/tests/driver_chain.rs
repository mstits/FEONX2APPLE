//! Compare shader reuse decisions and callback order with the pinned driver.
//! The Mac header check is intentionally stricter than upstream's writer.
mod support;
use anyhow::{Result, ensure};

const CASES: usize = 256;
const PROBE: &str = r#"
import json, re, subprocess, sys
from pathlib import Path
from types import SimpleNamespace as NS
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event == 'socket.connect': raise AssertionError(event)
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] == 'seen-shaders' and args[1][2] in ('stale','sizes')
        commands.append(args[1][2])
sys.addaudithook(audit)
if installed:
    calls = set()
    original = d._driver_plan
    def plan(stage, **facts):
        if stage == 'chain': calls.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = plan

def probe(cmd, **kw):
    if cmd[0] != 'python':
        return subprocess.run(cmd, **kw)
    assert kw == dict(env=env, capture_output=True, text=True)
    tool = str(repo/'dm/gfx/tools/dmsh_chain.py')
    if cmd[-1] == '--inputs':
        assert cmd == ['python', tool, '--inputs']
        events.append('probe')
        return inputs
    assert installed and cmd == ['python', '-I', '-S', '-B', tool]
    return version

def check_header():
    before = header.read_bytes() if header.exists() else None
    have = d.chain_of(repo)
    events.append(['header',have])
    if not installed: return
    error = None
    tag = version.stdout.strip()
    if version.returncode:
        error = 'Cannot check the installed shader version: ' + version.stderr.strip()[-500:]
    elif not re.fullmatch('[0-9a-f]{12}',tag) or tag != have:
        error = 'Shader options or sources disagree with the installed Mac host. Restore default translation options or rerun setup.'
    try: d.chain_header('python',repo,env,work)
    except d.BuildError as e: assert str(e) == error, (i,e,error)
    else: assert error is None, (i,error)
    assert before == (header.read_bytes() if header.exists() else None)

def library(folder, digest, packed):
    files = {'a_b.metallib': b'fixture'}
    if digest is not None:
        files['inputs.tsv'] = f'game\tfixture\n#inputs\tignored\ninputs\t{digest}\n'.encode()
    if packed:
        d.shader_lib.write(files, str(folder)+'.img')
    else:
        folder.mkdir()
        for name, data in files.items(): (folder/name).write_bytes(data)

def generate(cmd, log, **kw):
    events.append(['run',cmd,log,kw])
    assert cmd[2] == lib and cmd[3].parent == profile
    if i%23 == 1: raise d.BuildError('synthetic generation failure')
    cmd[3].write_text(want+'\ngenerated\n')

def stage(sh,p):
    mirror(sh,p)
    data = (sh/'tables'/p.name).read_bytes()
    events.append(['stage',p,len(data),data[:100].hex()])

def pack(folder, say, *, on_progress, **kw):
    if folder == sh/'ios'/f'b-{chain}':
        assert not installed
        return
    assert folder == lib and say is d.say and not kw
    events.append(['pack',folder])
    ticks = iter([1,1.01,1.499,1.5,1.51,2.1,2.11])
    d.time = NS(monotonic=lambda:next(ticks))
    for done in range(7): on_progress(done,6,(i+1)*done << (i%27))

d.subprocess = NS(run=probe)
d.PROG = NS(set=lambda **kw: events.append(['set',kw]))
d.say = lambda line: events.append(['say',line])
d.run = generate
d.shader_lib.pack = pack
mirror = d._seed_hooks.stage_chain_table
d._seed_hooks.stage_chain_table = stage
results = set()
for i in range(int(sys.argv[3])):
    events, commands = [i], []
    work = Path(f'work ü {i}')
    repo, sh, profile = work/'source', work/'shader', work/'profile'
    profile.mkdir(parents=True)
    chain = f'{0xabc000000000+i:012x}'
    env = dict(ROUND=str(i), DMSH_TABLE_MEMO='outside')
    header = repo/d.CHAIN_H
    header.parent.mkdir(parents=True)
    define = f'#define DMSH_CHAIN "{chain}"'
    content = [None,'','// no tag',define,define+' "extra"',define+'\r'+define,
               'prefix '+define+'\r\n',define[:-1],define[:-1]+'\n'+define,
               '#define DMSH_CHAIN ""\n'+define,define+'\n'][i%11]
    if i%17 == 5: content = define.replace(chain,chain.upper())
    if i%17 == 6: content = define.replace(chain,chain+'f')
    if content is not None: header.write_text(content)
    out = [chain,chain.upper(),chain+'f','',chain+'\nextra','\x1c'+chain+'\u2003',
           chain+'\n',chain,chain][i%9]
    version = NS(returncode=1 if i%7==0 else 0, stdout=out, stderr='  '+('é🚀'*(i+20))+'\n')
    check_header()

    roots = [sh/'cache', sh/'second', sh/'third'][:1+(i//4)%3]
    lib = roots[0]/f'b-{chain}'
    digest = f'current-{i}'
    for n,cache in enumerate(roots):
        cache.mkdir(parents=True)
        state = (i+3*n)%10
        folder = cache/f'b-{chain}'
        if state:
            stamp = [None,None,'','prior','history old',digest,digest,digest,digest,'  '][state]
            library(folder,stamp,bool((i//3+n)%2))
            if state == 7 and not folder.exists(): library(folder,None,False)
        if (i+n)%4 in (0,1):
            for name in ('b-z','b-a'): library(cache/name,'older',name=='b-z')
    want = d.lib_head(lib)
    events.append(['stamp',want,d.lib_head(Path(str(lib)+'.img'))])
    g = NS(id=f'{i:016X}',dir=profile,table=profile.joinpath)
    for name in ('game.tsv','patches.py','empty.tsv'): (profile/name).touch()
    (profile/'ignored').mkdir()
    rows = ''.join(f'p.bin\t0\tvs\t{n//2}\t/x\n' for n in range(i%17))
    if i%13: (profile/'shader_map.tsv').write_text(rows+'short.bin\ttwo\n')
    for n,(name,_,_) in enumerate(d.CHAIN_TABLES):
        h = want or '# chain b-no inputs none'
        top = [None,b'',h.encode(),(h+' suffix').encode(),(h+'X').encode(),(h+'\ttail').encode(),
               b'# chain old inputs abc tail',b'\xff',b'plain',b'# chain ',(h+' '+'x'*9000).encode()][(i+4*n)%11]
        if top is not None:
            (profile/name).write_bytes(top+[b'\r',b'\r\n',b'\n'][i%3]+b'body\xff')
    try: events.append(['tables',d.chain_tables('python',repo,sh,env,work,g,chain)])
    except d.BuildError as e: events.append(['failure',str(e)])

    stdout = ['',' \x1c ','inputs '+digest+'\n','new\u2003'+digest,digest,'input changed','input\n'+digest][i%7]
    stderr = ['', 'first\r\nsecond  ', ' detail\u2028  failed ü', ' \x1d '][i%4]
    inputs = NS(returncode=-9 if i%5==1 else 0,stdout=stdout,stderr=stderr)
    key = d.shader_profile_key('python',repo,env,g)
    assert isinstance(key,tuple)
    events.append(['profile',key])
    stale = d.stale_shaders('python',repo,env,roots,chain,g)
    assert stale is None or isinstance(stale,tuple)
    if installed: assert commands == (['stale','sizes'] if stale else ['stale']), (i,commands)
    events.append(['stale',stale])
    results.add(stale and stale[0])
    d.pack_libraries(sh,chain)
    print(json.dumps(events,sort_keys=True,default=str))
assert results == {None,'chain','inputs'}, results
if installed:
    assert {'version','verify','library','stamp','table','profile','stale','schedule'} <= calls, calls
"#;

#[test]
#[ignore = "requires the installed Mac build driver and packer module"]
fn driver_chain() -> Result<()> {
    let h = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = h
            .command(work.path(), PROBE, mode)?
            .arg(CASES.to_string())
            .output()?;
        ensure!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let out = String::from_utf8(result.stdout)?;
        ensure!(out.lines().count() == CASES, "Incomplete {mode} trace");
        Ok(out)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Shader chain trial {i} changed\n{before}\n{after}"
        );
    }
    println!("{CASES} synthetic shader chain, table, stamp and packing traces matched");
    Ok(())
}
