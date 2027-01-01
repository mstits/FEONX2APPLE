//! Compare the capture planner to the pinned driver using synthetic files,
//! deterministic time and mocked callbacks. No host process is started.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
import json, shutil, struct, sys
from pathlib import Path
from types import SimpleNamespace as NS

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect', 'os.system'):
        raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    operations, original = set(), d._driver_plan
    def plan(stage, **facts):
        if stage == 'capture': operations.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = plan

def mark(*args): events.append(args)
def diagnostic(line):
    # The existing Mac installer changes this one word in the host diagnostic.
    if not installed and line.startswith('[RED] the game stopped after '):
        line = line.replace('and the IPA will not get further;', 'and the app will not get further;', 1)
    mark('diagnostic',line)

d.PROG = NS(stage=lambda s:mark('stage',s), set=lambda **k:mark('step',k),
            end=lambda *a,**k:mark('end',a,k), say=diagnostic)
d.say = lambda line: mark('say',line)
d.time = NS(time=lambda:tick)
d.hms = lambda t:f'{t}s'
d.build_mac_host = lambda repo,host,env,logs,g:mark('build',host) or host
d.rfs.source = lambda folder:folder/'image'
d.shader_keys = lambda g:mark('available') or available
swap, write = d.swap_in, d.atomic_text
def publish(src,dst):
    mark('swap',src,dst)
    if fault == 'swap': raise OSError('interrupted swap')
    swap(src,dst)
def save(p,text):
    mark('write',p,text)
    if fault == 'write': raise OSError('interrupted write')
    write(p,text)
d.swap_in, d.atomic_text = publish, save

def output(folder,name,valid=True):
    folder.mkdir(parents=True,exist_ok=True)
    buf = bytearray(72+i%9)
    buf[:4] = bytes.fromhex('91688619')
    struct.pack_into('<I',buf,68,len(buf))
    (folder/(name+'.glslc')).write_bytes(buf if valid else buf[:-1])

def stages(folder,num):
    folder.mkdir(parents=True,exist_ok=True)
    for name in (y+'.frag',x+'.vert')[:num]:
        (folder/name).write_bytes(b'fixture')
    (folder/(z+'.vert')).touch()
    (folder/(x+'.vert.tmp')).touch()
    (folder/'other').mkdir()
    (folder/'für λ.tmp').touch()

def fake_host(host,patched,env,rd,log,seconds,done):
    global tick, runs
    runs += 1
    cap = Path(env['DM_GLSLC_CAPTURE'])
    assert not cap.exists()
    assert all((rd/name).is_dir() for name in ('save','temp'))
    shmap = Path(env['DM_NVN_SHMAP'])
    mark('run',host,patched,rd,log,shmap,shmap.read_text(),env['DM_ROMFS'],env.get('DM_GL_CAPTURE'))
    mark('initial',done())
    tick += (i%11)+0.5
    if supplemental:
        glcap = Path(env['DM_GL_CAPTURE'])
        assert not list(glcap.iterdir())
        stages(glcap,(i//3)%3)
    if fault == 'host': raise OSError('fixture interruption')
    if case in (4,5,6,7,8,9,10,11):
        output(cap,x,False)
        mark('partial',done())
        if case != 4: output(cap,x)
        mark('first',done())
        if case in (6,7,8,9,10):
            output(cap,y)
            if case in (7,8,9):
                output(cap,z); output(cap,'other')
        if case == 11: (cap/'extra.glslc.tmp').touch()
    if case == 12: (cap/'bad.glslc').mkdir(parents=True)
    if case == 13:
        cap.mkdir()
        (cap/'pending.glslc.tmp').touch()
    mark('final',done())
    if case == 18: return 0  # no log was published
    sep = [b'\n', b'\r\n', b'\r'][i%3]
    lines = [f'λ {j}'.encode()+b'\xff' for j in range(i%58)]
    if case != 14:
        lines += [f'[RED] shader {key} is not in the shader map'.encode() for key in (y,x,x)]
    if case == 15: lines.append(b'[RED] glslc: invalid output')
    log.write_bytes(sep.join(lines) + sep*(i%4))
    if case in (8,10,16,17): return [0,-6,134][i%3]

d.boot_mac = fake_host

def inventory(folder):
    return sorted((p.name,p.stat().st_size if p.is_file() else None) for p in folder.iterdir()) if folder.is_dir() else None

def coverage(want):
    try: d.check_glslc_coverage(want,profile)
    except d.BuildError as e: mark('coverage error',str(e))

runs = 0
for i in range(360):
    events, tick = [], 100
    case = i%20
    required = (i//20)%3
    supplemental = bool((i//60)%2)
    x,y,z = (f'{0x1000000000000000+i*3+j:016x}' for j in range(3))
    base = Path('case ü')
    pdir,folder,work,logs = (base/name for name in ('profile','current','work','logs'))
    for path in (pdir,folder,logs): path.mkdir(parents=True)
    profile = NS(dir=pdir, table=lambda name:pdir/name, get=lambda k,default:default)
    profile.table('shader_map.tsv').write_text(''.join(f'/glslc_capture/{key}.glslc#stage\n' for key in (x,y)[:required]))
    table = profile.table('gl_capture.tsv')
    if i%3: table.write_text('previous\n')
    dirs = {'v2':folder}
    if case in (0,1,2) or i%5 == 3:
        dirs = {'v9':base/'other', **dirs, 'v1':base/'first'}
        if case != 1:
            for path in (dirs['v9'],dirs['v1']):
                for name in (x,y): output(path/'glslc_capture',name)
        if case == 2: (dirs['v9']/'glslc_capture'/(x+'.glslc')).unlink()
    if case in (0,3):
        for name in (x,y): output(folder/'glslc_capture',name)
    if case == 1: output(folder/'glslc_capture',z)
    if i%4 == 1:
        output(folder/'glslc_capture.partial',x)
        stages(folder/'gl_capture.partial',1)
    if i%7 == 2: (folder/'gl_capture').mkdir()
    fault = 'host' if case==19 else 'swap' if case==9 else 'write' if case==10 else ''
    available = ({x,y,z},{x},{z},set())[i%4]
    try:
        seen = d.capture_glslc(root,dirs,'v2',work/'patched',work,{},logs,profile,capture_gl=supplemental)
        mark('return',sorted(seen) if seen is not None else None)
        if seen: coverage(seen)
    except (d.BuildError,OSError) as e:
        mark(type(e).__name__,str(e))
    mark('output',*[inventory(folder/name) for name in ('glslc_capture','glslc_capture.partial','gl_capture','gl_capture.partial')],
         table.read_text() if table.exists() else None,(work/'tmp/glslc_run').exists())
    # Exercise the external profile recorder independently of capture success.
    fault = ''
    sample = base/'supplemental'
    stages(sample,(i//2)%3)
    mark('record',d.record_gl_capture(profile,sample,f'fixture #{i} λ'),table.read_text() if table.exists() else None)
    coverage([set(), {x}, {x,y}, {x,y,z}, {x,z}][i%5])
    print(json.dumps(events,default=str,sort_keys=True))
    shutil.rmtree(base)
assert runs >= 250, runs
if installed:
    assert {'schedule','poll','finish','diagnostic','supplemental','record','coverage'} <= operations, operations
"#;

#[test]
#[ignore = "requires the installed Mac build driver and packer module"]
fn driver_capture() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let out = String::from_utf8(result.stdout)?;
        ensure!(
            out.lines().count() == 360,
            "Incomplete {mode} capture trace"
        );
        Ok(out)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Capture trial {i} changed\n{before}\n{after}"
        );
    }
    println!("360 mock GLSLC, supplemental stage and coverage traces matched");
    Ok(())
}
