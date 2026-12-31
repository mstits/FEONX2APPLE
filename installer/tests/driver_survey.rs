//! Exercise survey preparation against the pinned driver. Use only synthetic
//! package sizes, module facts and tool logs. Compare the whole report.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
from collections import Counter
from pathlib import Path
from types import SimpleNamespace as NS
import inspect, json, sys
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(root / p) for p in ('scripts', 'dm/tools', 'dm/games')]
import build_ipa_from_nsp as d
import profile_guess as pg
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
d.pg = pg
ops = Counter()
if installed:
    original = d._driver_plan
    def plan(stage, **facts):
        if stage == 'survey': ops[facts['op']] += 1
        return original(stage, **facts)
    d._driver_plan = plan

def audit(event, args):
    if event == 'socket.connect': raise AssertionError(event)
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root/'dm/mac/feo-pack', args
        assert args[1][1] in ('build-inputs','versions','build-plan'), args
sys.addaudithook(audit)

def record(*args):
    events.append(args)

def stage(label, **fields):
    record('stage', label, {k:v for k,v in fields.items() if v is not None})
d.PROG = NS(plan=lambda n:record('plan',n), stage=stage,
            set=lambda **fields:record('set',fields), end=lambda:record('end'))
d.say = lambda s: record('say',s)

def extract(src, dest, **kw):
    record('extract', src.name, dest, kw)
    code = dest/'ExeFS'
    code.mkdir(parents=True)
    if i%5: (code/'main.npdm').write_bytes(b'META'+bytes(8)+bytes([i%17 != 1]))
    (dest/'romfs_manifest.tsv').write_text('# manifest\n/example.bin\t3\t616263\n')
    if i%4:
        nro = dest/'romfs_nro'
        for name in ('z/item.nro','a/item.nro','a/tool.nro','a/._tool.nro','b/file.nro/child.nro','skip.nrox'):
            path = nro/name
            path.parent.mkdir(parents=True,exist_ok=True)
            path.touch()
        (nro/'alias').symlink_to('a')
    return i*18217

def nup(reader, src, base, dest):
    assert reader is family['nup']
    return extract(src, dest, base=base and base.name)

def run(args, log, env):
    record('run', args, log, env)
    log.parent.mkdir(parents=True,exist_ok=True)
    log.write_text('synthetic\n' + ('nn::ro test\n' if i%2 else ''))

def modules(code, files, keep):
    record('nros', code, list(files.items()), keep)
    return {name:1 for name in ('subsdk10','subsdk2')[:1+i%2]}

shader_sources = pg.shader_sources
def shaders(*args, **kw):
    values = inspect.signature(shader_sources).bind(*args, **kw).arguments
    record('shader', *(values[k] for k in ('glslc_mods','spirv','unreal_paks','trinity_packs','gl_files','oodle_pkz')))
    return shader_sources(*args, **kw)

def label(src):
    record('label',src.name)
    return f'fallback {i}' if i%3 else ''

d.run = run
d.survey_dump = d.survey_extracted = extract
d.survey_nup = nup
d.nacp = NS(name=lambda path:'fixture ü' if i%3 else '', display_version=lambda p:str(i) if i%2 else '')
d.pack_nup.display_label = label
pg.nro_modules = modules
pg.romfs_nro_imports = lambda path:('glslcCompile',) if i%3==2 else ()
pg.shader_sources = shaders
pg.facts_of = lambda *args:facts
pg.guess = lambda f:{'modules':('main  sdk\tsubsdk2', 'fixture')}

def version(path, arch):
    code = path/'ExeFS'
    code.mkdir(parents=True,exist_ok=True)
    (code/'main.npdm').write_bytes(b'META'+bytes(8)+bytes([arch]))
    (path/'RomFS.img').write_bytes(b'x'*(i+1))
    return path

def package(path, amount):
    if kind == 'nup':
        return NS(name=path.name,root=amount,nup=NS(tree_bytes=lambda n:(1<<33)+n))
    if kind == 'dump':
        for part in ('exefs','romfs/nested'):
            folder = path/part
            folder.mkdir(parents=True,exist_ok=True)
            (folder/'data').write_bytes(bytes(amount))
        (path/'ignored').write_bytes(b'ignore')
        return path
    return version(path, 1)

folder = Path('inputs')/'sample Ω'
folder.mkdir(parents=True)
logs = Path('logs')
logs.mkdir()
loose = folder/'file'
dlc = folder/'extra'
dlc.mkdir()
(dlc/'symlink').symlink_to('.')
(dlc/'broken').symlink_to('missing')
complete = 0
for i in range(256):
    events = []
    app = (1<<63)+i
    kind = ('dump','existing','nup')[(i//2)%3]
    loose.write_bytes(bytes(i))
    (dlc/'asset').write_bytes(bytes(i+2))
    record('size', d.package_size({},loose), d.package_size({'dump':True}, dlc))
    dirs = {f'v{n}':version(Path(f'v{n}'), (n+i)%5 != 1) for n in range((i//3)%4)}
    for v in dirs: (logs/f'extract_{v}.log').write_text(f'display version  1.{i}  \r\n')
    profile = NS(id='fixture',builds=lambda:{v:{'display':f'build {v}'} for v in ('v0','v2','v3')})
    if i%7: profile.get = {'arch':'32' if i%4==0 else '64'}.get
    try: d.check_versions_aarch64(dirs,logs,profile,'test')
    except d.Arm32Error as e: record('versions', str(e))
    base = None if kind=='existing' or (kind=='nup' and i%5==2) else package(folder/'base',i+2)
    update = package(folder/'update',i+3)
    other = package(folder/'other',i+4)
    family = dict(base=base,updates=[(2,other),(2,update),(15,update)],dlc=[])
    if kind=='nup': family['nup'] = NS()
    elif kind=='dump':
        family.update(dump=True,under=Path('under') if i%3 else None,sibling_romfs={2:Path('other')} if i%2 else {})
        if i%5: family['dlc'] = [(0,0,dlc)]
    else: family['extracted'] = True
    for p in (base, update, other):
        if p is not None: record('size',d.package_size(family,p))
    imports = [set(),{'glslcCompile','nvnBootstrapLoader'},{'eglCreateWindowSurface'}, {'vkCreateInstance'}][i%4]
    mods = {m:dict(kind='test',bid=f'{i:032x}',sizes=[i,13,57],bss=i,exports={'glslcCompile'} if (i+j)%3 else set(),
                   imports=imports) for j,m in enumerate(('main','rtld','sdk','subsdk2','subsdk10'))}
    if i%3: del mods['rtld']
    mags = Counter({s:(i+j)%5 for j,s in enumerate(('SPIR-V','FSL shader','RenderDragon material','Trinity pack','PlatinumGames PKZ'))})
    exts = Counter({s:(i+j)%7 for j,s in enumerate((*pg.GL_FILES,'.pak','.nro','.nrr'))})
    rom = dict(n=i,bytes=i*100,tops=Counter({'one':i}),topb=Counter(),mags=mags,magb=Counter(),exts=exts)
    facts = dict(mods=mods,romfs=rom,program=app,sysres=i<<20,sdkver={'16_2'},comps=set(),unity=set(),
                 markers={},glsl_src=i%6,glslc=0,main_markers={'Unreal'} if i%2 else set())
    home = Path('alternate') if i%5 else None
    requested = 'v99' if i%31==0 else 'v0' if base and i%3==0 else 'v2' if i%3==1 else None
    try:
        result = d.survey(folder,app,family,None,Path('repo'),'python',{'test':'1'},home=home,requested=requested)
    except d.BuildError as e:
        record('error',type(e).__name__,str(e))
    else:
        assert result.pop('F') is facts
        report = (folder.parent if kind=='existing' else home or folder)/f'{app:016X}_survey'/'survey.md'
        record('return',result,report.read_text())
        complete += 1
    text = json.dumps(events,default=str,sort_keys=True)
    if not installed:
        text = text.replace('embedded in the iOS app (gen_embed.py)','packaged in the Mac app').replace('extracted into the IPA','extracted into the Mac app')
    print(text)
assert complete > 220, complete
if installed:
    for op in ('versions','package','start','labels','tools','modules','report'):
        assert ops[op] >= 200, (op,ops)
"#;

#[test]
#[ignore = "requires the installed Mac survey driver and packer module"]
fn driver_survey() -> Result<()> {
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
        ensure!(out.lines().count() == 256, "Incomplete {mode} survey trace");
        Ok(out)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(before == after, "Survey {i} changed\n{before}\n{after}");
    }
    println!("256 package sizing, architecture and survey traces matched");
    Ok(())
}
