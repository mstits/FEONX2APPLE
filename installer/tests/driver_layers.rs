//! Compare shader fingerprints, mod selection, compiler invocation, reuse
//! and failure paths. All files and compiler reports are synthetic.
mod support;
use anyhow::{Result, ensure};

const CASES: usize = 512;
const PROBE: &str = r#"
from pathlib import Path
import hashlib, json, os, struct, sys, zipfile
repo = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(repo / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == repo / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event in ('subprocess.Popen','socket.connect'): raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    calls = set()
    original = d._driver_plan
    def plan(stage, **facts):
        if stage == 'layers': calls.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = plan

class Progress:
    def stage(self, *args, **kw): events.append(['stage',args,kw])
    def set(self, **kw): events.append(['set',kw])
    def end(self, line): events.append(['end',line])

def fingerprint(*items,env):
    assert all(isinstance(item, tuple) for item in items)
    events.append(['key',items,env])
    return hashlib.sha256(json.dumps(items,default=str).encode()).hexdigest()

def which(name, path):
    events.append(['which',name,path])
    return 'synthetic' if i%13 else None

def products():
    directory = out/api
    directory.mkdir(parents=True)
    for n,ext in enumerate(('tsv','metallib')):
        if i%17!=n: (directory/f'{api}_shaders.{ext}').write_bytes(b'fixture')

def compile_mock(cmd,log,env):
    assert cmd[1] == repo/f'dm/gfx/tools/{api}_shaders.py'
    assert env['TMPDIR'] == env['WORK']
    events.append(['compile',cmd[0],cmd[1].name,*cmd[2:],log,env])
    if i%29==0: raise d.BuildError('translation failed')
    products()
    log.write_text(f'macosx: {i*777} ready; {i%4} failed\n' if i%23 else 'empty')

def u32(n): return struct.pack('<I', n)
def chunk(tag,data): return tag+u32(len(data))+data+bytes(-len(data)%4)

def crab(rows):
    data = bytearray(b'CRAB'+u32(1))
    toc = bytearray(u32(len(rows) + (i%11==0)))
    for name,payload,flags in rows:
        toc += struct.pack('<IIBH', len(data),len(payload),flags,len(name)+1) + name + bytes(5)
        data += payload
    return data+toc+u32(len(data))+b'CAOE'

def samples(folder):
    spv = struct.pack('<6I',0x07230203,0x10000,i,3,0,(1<<16)+i)
    gl = f'/*{i}*/void main(void){{}}'.encode()
    (folder/'pack.BAR').write_bytes(crab([
        (b'one.FSH',gl+b'\0ignored',0),(b'x.vsh',gl,1),(b'pass.glsl',gl,0),
        (b'json.vert',b'//void main(){}',0),(b'x.SpV',spv,0),(b'two.spv',spv[:-1],0)]))
    if i%2==0:
        (folder/'source').mkdir()
        (folder/'source'/'a').write_bytes(b'@FSL'+spv)
        (folder/'source-alt').write_bytes(struct.pack('<Q',0x0A11DA1A)+spv)
        (folder/'extra.DTZ').write_bytes(u32(i))
        obj = chunk(b'PS__',u32(len(spv))+spv)
        (folder/'level').write_bytes(chunk(b'ucfb',chunk(b'BIN_',obj)+chunk(b'SHDR',obj)+chunk(b'noop',gl)))
        if i%4==0:
            with zipfile.ZipFile(folder/'effects.GRO','w') as z:
                z.writestr(zipfile.ZipInfo('ShaderCache/VLK-SPV/test.shc'),(b'LOMS' if i%8 else b'x')+u32(i))
    else:
        (folder/'source').mkdir()
        (folder/'source'/'a.vs').write_bytes(gl)
        (folder/'source-alt.FS').write_bytes(u32(i))
        (folder/'long.FRAG').write_bytes(gl+(bytes(66000) if i%41==0 else b''))
        (folder/'options.ini').write_bytes(b'[LLVM-Switch]' if i%3 else b'')
        # GEN8 starts at 8, SHDR at 16, record at 32 and STRG data at 56.
        body=chunk(b'GEN8',b'')+chunk(b'SHDR',struct.pack('<6I',1,32,0,0,60,60))
        body+=chunk(b'STRG',u32(len(gl))+gl+b'\0')
        (folder/'game.win').write_bytes(b'FORM'+u32(len(body))+body)
        (folder/'sound.mvgl').write_bytes(b'AFS2')
        header=struct.pack('<4sHHIII',b'MDB1',1,1,1,104,104+len(gl))
        (folder/'archive.MVGL').write_bytes(header+bytes(8)+b'shad'+b'pass'.ljust(60,b'\0')+
                                            struct.pack('<III',0,len(gl),len(gl))+gl)
    if i%5==0: (folder/'unreadable.glsl').symlink_to('nonexistent')

d.PROG=Progress()
d.run=compile_mock
d.fingerprint=fingerprint
d.toolchain=lambda repo,env:[('tool',['synthetic','version'])]
d.layer_tool_files=lambda repo,api:[Path(f'{api}_helper.py')]
d.shutil.which=which
isdir=d.rfs.isdir
d.rfs.isdir=lambda path: path==image or isdir(path)
for i in range(int(sys.argv[3])):
    api=('vk','gl')[i%2]
    events=[i]
    work=Path(f'case ü {i}')
    base,mod,empty,image=[work/name for name in ('base','mod','empty','packed.img')]
    for folder in [base,mod,empty]: folder.mkdir(parents=True)
    samples(base)
    (empty/'asset').write_bytes(b'junk')
    (mod/('f.vert' if api=='gl' else 'f.bin')).write_bytes(b'\x03\x02\x23\x07'+u32(i))
    events.append(d.layer_shader_content(base,api,repo))
    events.append(d.layer_shader_content(base,api))
    events.append(d.layer_mod_roots([empty,mod],api,repo))
    image.write_bytes(bytes(i))
    os.utime(image,ns=(10**18,10**18+i))
    events.append(d.layer_root_inputs([base,image],[],bool(i&4)))
    sh=work/'shader'
    out=work/'mac override' if api=='gl' and i&8 else sh
    roots=[work/'absent' if i%7==0 else base,work/'main']
    if i&16: roots.append(image)
    kwargs=dict(mac=True,provisional=bool(i&4),reuse=i%9!=1,from_seed=i%7==0,
                mods=[empty,mod] if i&32 else [],dlc_roms=[image] if i&64 else [])
    if api=='gl': kwargs.update(fixed=bool(i&2),mac_out=out if out!=sh else None)
    if i%7==0 and i&128: products()
    env=dict(PATH='fixture',WORK=str(work))
    for attempt in range(2):
        try:
            path=getattr(d,f'build_{api}_shaders')('py',repo,roots,sh,env,work,None,**kwargs)
            events.append(['result',path])
        except d.BuildError as e: events.append(['error',str(e)])
        stamp=out/f'{api}.key'
        events.append(stamp.read_text() if stamp.exists() else None)
    print(json.dumps(events,default=str,sort_keys=True))
    d.rmtree(work)
if installed:
    assert calls=={'content','roots','mods','build','validator','translate','publish'},calls
    try: d.layer_shaders('py',repo,'vk','Vulkan',[],sh,None,work,env,False)
    except d.BuildError as e: assert str(e)=='Only Mac shader output is supported'
    else: raise AssertionError('Non-Mac output accepted')
"#;

#[test]
#[ignore = "requires the pinned engine and installed Mac shader planner"]
fn driver_layers() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode| -> Result<String> {
        let home = tempfile::tempdir()?;
        let output = harness
            .command(home.path(), PROBE, mode)?
            .arg(CASES.to_string())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode} layer probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let trace = String::from_utf8(output.stdout)?;
        ensure!(
            trace.lines().count() == CASES,
            "Incomplete {mode} layer trace"
        );
        Ok(trace)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Layer shader trial {i} changed\n{before}\n{after}"
        );
    }
    println!("{CASES} synthetic Vulkan and OpenGL shader traces matched");
    Ok(())
}
