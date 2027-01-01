//! Exercise the native host worker against the pinned runtime compiler.
//! Substitute the offline compiler only. Validate its package, environment,
//! isolated profile, packed or loose library view and published result.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import os, shutil, struct, subprocess, sys, json
from pathlib import Path
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
tools = root / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_live as worker
profile = Path('synthetic').resolve()
profile.mkdir()
profile.joinpath('game.tsv').write_text('name\tSynthetic\nshader_groups\ts=synthetic\nshader_note\tGenerated\n')
os.environ['DM_GAME'] = str(profile)
import shader_split as split
import shader_lib
scratch = Path('private')
local_tools = scratch / 'dm/gfx/tools'
local_tools.mkdir(parents=True)
if installed:
    pack = scratch / 'dm/mac/feo-pack'
    pack.parent.mkdir(parents=True)
    shutil.copy2(root / 'dm/mac/feo-pack', pack)
worker.__file__ = str((local_tools/'dmsh_live.py').resolve())
chain = 'aabb00112233'
worker.dmsh_chain.version = lambda: chain
os.environ.update(TEST_TOOLS=str(root/'dm/tools'), TEST_PROFILE=str(profile), TEST_VERSION=chain,
                  IOSOUT='other', DMSH_CAS='off', DMSH_PREFILL='off', DMSH_PROGRESS='off',
                  J='13', DMSH_PROCS='7', DMSH_TARGETS='ios')

compiler = r'''
import json, os, struct, sys
from pathlib import Path
env = os.environ
work, libraries = map(Path, sys.argv[1:3])
key = sys.argv[3]
profile = Path(env['DM_GAME'])
original = Path(env['TEST_PROFILE'])
stage, i = env['TEST_STAGE'], int(env['TEST_INDEX'])
tag = env['TEST_VERSION']
source = env['DM_NVN_RUNTIME_SOURCE']=='1'
suffix = '.runtime.metal' if source else '.metallib'
assert env['DMSH_SOURCE_ONLY'] == str(int(source))
assert env['J']=='1' and env['DMSH_TARGETS']=='mac' and env['DMSH_PROCS']=='0'
assert all(k not in env for k in ('IOSOUT','DMSH_CAS','DMSH_PREFILL','DMSH_PROGRESS'))
assert profile.parent.resolve() == work.resolve() and profile.name==original.name
for name in ['game.tsv','shader_facts.tsv','bf_want.tsv']:
    p,q = profile/name, original/name
    assert p.exists()==q.exists()
    if p.exists(): assert p.read_bytes()==q.read_bytes()
assert not (profile/'unrelated').exists()
assert (profile/'shader_pairs.tsv').read_bytes()==b''
file = stage+'_live.bin'
label = 'vertex' if stage=='vs' else 'pixel'
assert (profile/'shader_map.tsv').read_text() == f'{file}\t0\t{label}\t{key}\t/live\n'
ctl, code = [Path('request',f).read_bytes() for f in ('control','code')]
head = struct.pack('<8s8s24xII8x',b'BTCDBTCD',bytes.fromhex(key),len(ctl),len(code))
assert (work/file).read_bytes()==head+code+ctl
Path('runs').open('a').write('r')
mode = i%16
lib = libraries / ('b-'+tag)
lib.mkdir(parents=True)
if mode==3:
    print('ignored stdout')
    print(' long '+('λ'*810)+'   ',file=sys.stderr)
    raise SystemExit(1)
if mode==4: raise SystemExit()
if mode==5:
    (lib/'_b_build.json').write_text(json.dumps([dict(st='fail',err=f'failure {i}')]))
    raise SystemExit(7)
files = {'_b_build.json':b'[{"st":"ok"}]', key+'_b.json':b'{}', key+'_extra.json':b'[]',
         key+'_a'+suffix:b'side', key+'_b.air':b'ignored', 'other_b.json':b'other',
         key+'_b'+('.metallib' if source else '.runtime.metal'):b'excluded'}
if mode!=6: files[key+'_b'+suffix] = ('shader '+str(i)).encode()
if mode in (1,2,7):
    sys.path.insert(0, env['TEST_TOOLS'])
    import shader_lib
    shader_lib.write(files, str(lib)+'.img')
if mode not in (1,7):
    for name, data in files.items(): (lib/name).write_bytes(data)
    if mode==2:
        (lib/'inputs.tsv').write_bytes(b'stamp')
        (lib/(key+'_b'+suffix)).write_bytes(b'folder wins')
if mode==7:
    race=work.parent/key
    race.mkdir()
    (race/(key+'_b.json')).write_bytes(b'{}')
    (race/(key+'_b'+suffix)).write_bytes(b'late winner')
'''
(local_tools/'dmsh_build.py').write_text(compiler)
request = Path('request')
request.mkdir()
cache = Path('cache λ😀')
def call(i, cli=False):
    mode = i%16
    source = bool(i%3)
    split.KEY_SKIP = ((0x30+i%16, 11) if i%2 else (0x880,1))
    skip = '+'.join(map(hex,split.KEY_SKIP))
    (profile/'game.tsv').write_text(f'name\tSynthetic\nshader_groups\ts=synthetic\nshader_note\tGenerated\nshader_key_skip\t{skip}\nnvn_option\t{i}\n')
    (profile/'unrelated').write_text('omit')
    for j,f in enumerate(['shader_facts.tsv','bf_want.tsv']):
        p=profile/f
        if (i+j)%3: p.write_bytes(bytes([i%256,0,255]))
        else: p.unlink(missing_ok=True)
    game=worker.dmsh_chain.load_game()
    ctl=bytearray((i+n)%256 for n in range(0x900))
    code=bytearray([i%256]*(0x80+i))
    struct.pack_into('<II',ctl,0,0x98761234,0xc9 if mode==8 else 1)
    struct.pack_into('<I',ctl,0x20,[0x75f,0x760,0x850,0x87f,0x880,0x930][i%6])
    struct.pack_into('<I',code,0,0x12345678)
    stage=['vs','ps','vs'][i%3]
    struct.pack_into('<I',code,0x30,[1,5<<10,1<<10][i%3])
    struct.pack_into('<I',ctl,0x704,len(code)+(mode==9))
    if mode==10: code[0]=0
    if mode==11: ctl[0]=0
    if mode==12: ctl=ctl[:0x744]
    if mode==13: code=code[:32]
    (request/'control').write_bytes(ctl)
    (request/'code').write_bytes(code)
    key = '0'*16 if mode==14 else split.skey(ctl,code)
    version = '000000000000' if mode==15 else chain
    os.environ.update(TEST_INDEX=str(i),TEST_STAGE=stage,DM_NVN_RUNTIME_SOURCE=str(int(source)))
    if cli:
        runner = '''import sys
sys.path.insert(0,sys.argv.pop(1))
import dmsh_live as worker
worker.__file__=sys.argv.pop(1)
worker.dmsh_chain.version=lambda:'aabb00112233'
worker.main()'''
        result = subprocess.run([sys.executable,'-I','-B','-c',runner,str(tools),worker.__file__,profile,cache,version,request,key],
                                  capture_output=True,text=True)
        assert result.returncode==0, result.stderr
        return (request/'result.json').read_text()
    args = game,cache,version,request,key
    expected = mode in (0,1,2,7)
    try: label,dest = worker.compile_stage(*args)
    except ValueError as e:
        assert not expected, (i,e)
        return ['error',str(e)]
    assert expected and label==('vertex' if stage=='vs' else 'pixel')
    n = Path('runs').stat().st_size
    assert worker.compile_stage(*args)==(label,dest) and Path('runs').stat().st_size==n
    return [label,str(dest),sorted((p.name,p.read_bytes().hex()) for p in dest.iterdir())]
for i in range(256):
    print(json.dumps([i,call(i)]))
    assert not list(cache.rglob('stage-*'))
for i in (256,257,258,263): print(call(i,True))
assert Path('runs').stat().st_size==132
"#;

#[test]
#[ignore = "requires pinned and installed runtime shader tools"]
fn shader_live() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader-live", "dm/gfx/tools/dmsh_live.py"),
        (".feo-shader-chain", "dm/gfx/tools/dmsh_chain.py"),
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
    ])?;
    let run = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let output = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let a = run("reference")?;
    let b = run("installed")?;
    ensure!(
        a.lines().count() == 260 && b.lines().count() == 260,
        "Incomplete live shader probes"
    );
    for (i, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        assert_eq!(x, y, "Live shader record {i}");
    }
    println!(
        "256 live requests and four host CLI results matched, including packed library and cache races"
    );
    Ok(())
}
