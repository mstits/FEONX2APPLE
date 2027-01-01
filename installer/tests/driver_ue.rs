//! Differential UE cache planning with synthetic metadata and inert archive
//! and host callbacks. Both interpreters see the same file identities.
mod support;
use anyhow::{Result, ensure};

const CASES: usize = 256;
const PROBE: &str = r#"
from pathlib import Path
from types import SimpleNamespace
import json, shutil, sys

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
def audit(event, args):
    if event in ('subprocess.Popen', 'os.system', 'socket.connect'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1] == 'feo_driver_build':
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
sys.addaudithook(audit)
if installed:
    calls = set()
    original = d._driver_plan
    def observe(stage, **facts):
        if stage == 'ue': calls.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = observe

def put(path, raw):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(raw)
    return path

def sources(folder, j):
    for name in ('v9','v0'):
        version = folder/name
        if j%5 or name == 'v9': put(version/'ExeFS/main', bytes([j]))
        src = version/'RomFS'
        put(src/f'a.z/{j}.pak', b'archive')
        put(src/'a/café🎨.utoc', b'toc')
        put(src/'a/café🎨.ucas', b'part')
        put(src/'a/Manifest_nested.txt', b'ignored')
        put(src/'a/chunk.bin', b'linked')
        put(src/'Manifest_\x7f.txt', b'root')
        put(src/'ignored.PAK', b'ignored')
        if name == 'v9' and j%3==1:
            d.romfs_image.pack(src, version/'RomFS.img')
        (src/'alias').symlink_to('a')
        (src/'broken.pak').symlink_to('missing')
        (src/'alias.pak').symlink_to('a.z')
        (src/'linked.ucas').symlink_to('a/chunk.bin')
    put(folder/'dlc/one.img/demo.utoc', b'dlc')
    put(folder/'dlc/two/demo.pak', b'other')
    put(folder/'dlc/skip/only.ucas', b'no candidate')
    put(folder/'dlc/empty/none.pak', b'not selected')
    d.romfs_image.pack(folder/'dlc/two', folder/'dlc/03.img')
    put(folder/'repo/dm/gfx/tools/uepak.py', b'import extra\n')
    put(folder/'repo/dm/tools/extra.py', f'index = {j}\n'.encode())
    if j%2: put(folder/'repo'/d.DECODER, b'fixture')

def mark(*event): events.append(event)
class Progress:
    def stage(self, name): mark('stage', name)
    def set(self, **fields): mark('set',fields)
    def say(self, text): mark('detail',text)
    def end(self, *args, **fields): mark('end',args,fields)

def tocs(path):
    return Path(path).name in ('one.img','RomFS.img') or (j%4 == 1 and path.endswith('RomFS'))

def paks(path, **kw):
    return Path(path).name != 'empty'

def parts(toc):
    return [toc.with_suffix('.ucas'), toc.with_name('chunk.bin'), toc.with_name('missing.part'), toc.with_suffix('.ucas')]

class Reader:
    def __init__(self,*args): mark('reader')
    def close(self): mark('close')

def job(source, main, directory, decode):
    global last
    last = Path(directory)
    mark('job',source,main,last,decode is not None)
    if mode==7: raise ValueError('synthetic archive failure')
    put(last/'created', b'fixture')
    extra = 'ue_job_aoc_' in last.name
    if (mode==5 and not extra) or (mode==6 and extra): return (None if j%2 else []), 0
    entries = [dict(name=f'archive-{n}',shaders=i+1000012*n) for n in range(1+j%3)]
    if j%2: entries[0]['compression'] = 'test'
    return entries, 1002+i if mode in (12,13) or j%4==3 else 0

def finish(directory,out):
    mark('finish',directory,out)
    put(Path(out)/'item', str(i).encode())
    extra = 'ue_job_aoc_' in Path(directory).name
    if mode==8: raise ValueError('synthetic publication failure')
    if mode==3 and not extra:
        put(folder/'v0/RomFS/new.ucas',b'changed')
    if mode==4 and extra:
        put(folder/'dlc/one.img/missing.part',b'changed')

def host(*unused):
    mark('host')
    return Path('fixture-host')

def completed(_, __, ___, rd, log, timeout):
    mark('result',rd,log,timeout)
    put(log,b'test output\n')
    if mode != 13: put(last/'oodle.job.out',b'fixture')
    return 7 if mode==12 else 0

# No decoder, host build or process ever runs.
sys.modules['uepak'] = SimpleNamespace(toc_ucas_paths=parts, io_shader_tocs=tocs, unreal_paks=paks,
    pak_archives_need_decoder=lambda *a:j%4==0, OodleHost=Reader, job=job, finish=finish)
d.build_mac_host, d.boot_mac = host, completed
d.PROG, d.hms, d.say = Progress(), lambda seconds:'fixture', lambda line:mark('say',line)

for i in range(int(sys.argv[3])):
    mode, j = divmod(i,16)
    events = [i]
    folder = Path(f'case {j} 漢')
    if not folder.exists(): sources(folder,j)
    repo, work, logs = folder/'repo',folder/'work',folder/'logs'
    dlc = [folder/'dlc'/name for name in ('skip','one.img','empty','03.img','two')]
    if mode==11 or (mode not in (4,6,10) and j%5==2): dlc = []
    if j%2: dlc.reverse()
    main = folder/'v0/ExeFS/main'
    dirs = {v:folder/v for v in (('v9','v0') if j%2 else ('v0','v9'))}
    if mode==10: dirs = {}
    if mode==3: dirs = {'v0':folder/'v0'}
    def clear():
        for v in ('v0','v9'):
            for name in ('ue_shaders','ue_shaders.partial'):
                shutil.rmtree(folder/v/name, ignore_errors=True)
        for path in (work,logs): shutil.rmtree(path,ignore_errors=True)
        for path in (folder/'v0/RomFS/new.ucas',folder/'dlc/one.img/missing.part'): path.unlink(missing_ok=True)
    clear()
    stamps = {v:d.ue_stamp(src,repo) for v,src in dirs.items()}
    addon = d.ue_aoc_stamp(dlc,main,repo)
    mark('inputs',stamps,addon)
    for v,src in dirs.items():
        warm = mode in (1,9) or mode==2 and v=='v9'
        data = stamps[v] if warm else 'old'
        if mode==9: data = data.replace('\n','\r\n')
        put(src/'ue_shaders/stamp',data.encode())
        put(src/'ue_shaders/item',b'prior')
    put(work/'aoc_ue_shaders/stamp',(addon if mode in (1,2,9) else 'stale').encode())
    put(work/'aoc_ue_shaders/item',b'prior')
    extra = dict(main_nso=main,base_romfs=folder/'v0/RomFS') if mode==10 or j%3 else {}
    for turn in range(2):
        try:
            d.decode_ue_shaders(repo,dirs,'v0',Path('patched'),work,{},logs,None,dlc,**extra)
        except (d.BuildError,ValueError) as error:
            mark('error',type(error).__name__,str(error))
            break
        if turn==0 and mode==14:
            # Link a fixed source so both processes observe the same inode and timestamps.
            (folder/'v0/RomFS/new.ucas').symlink_to('a/chunk.bin')
        if turn==0 and mode==15:
            (folder/'dlc/one.img/missing.part').symlink_to('demo.utoc')
    errors = [row for row in events[1:] if row[0]=='error']
    assert bool(errors) == (mode in (3,4,5,7,8,12,13)), (i,errors)
    if mode in (3,4): assert 'changed while decoding' in errors[0][2], (i, errors)
    if mode in (1,9): assert not any(row[0]=='job' for row in events[1:])
    for out in (folder/'v0/ue_shaders',folder/'v9/ue_shaders',work/'aoc_ue_shaders'):
        mark('out',out,out.exists(),out.with_name(out.name+'.partial').exists(),
             [(p.relative_to(out),p.read_text()) for p in sorted(out.rglob('*')) if p.is_file()])
    mark('temp', sorted(p.relative_to(work) for p in (work/'tmp').glob('*')))
    clear()
    print(json.dumps(events,sort_keys=True,default=str))
if installed:
    assert {'scan','references','stamp','schedule','listing','summary','validate'} <= calls, calls
"#;

#[test]
#[ignore = "requires the pinned engine and installed Mac driver and packer module"]
fn driver_ue() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let work = tempfile::tempdir()?;
    let run = |mode| -> Result<String> {
        let output = harness
            .command(work.path(), PROBE, mode)?
            .arg(CASES.to_string())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        ensure!(
            text.lines().count() == CASES,
            "Incomplete {mode} UE cache traces"
        );
        Ok(text)
    };
    let before = run("reference")?;
    let after = run("installed")?;
    for (i, (want, got)) in before.lines().zip(after.lines()).enumerate() {
        ensure!(want == got, "UE cache trace {i} differs\n{want}\n{got}");
    }
    println!("{CASES} synthetic UE stamp, reuse and publication traces matched");
    Ok(())
}
