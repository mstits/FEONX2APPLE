//! Compare recursive program plans and edition fallback with the pinned
//! driver. Child builds and open packages are synthetic callbacks.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
import json, os, shutil, sys
from collections import Counter
from pathlib import Path
from types import SimpleNamespace as NS
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = Counter()
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1:] in (['mac-manifest','targets'], ['nacp-meta','edition'], ['dump-pack'])
    if event == 'socket.connect': raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    plan = d._driver_plan
    def trace(stage, **facts):
        if stage == 'siblings': calls[facts['op']] += 1
        return plan(stage, **facts)
    d._driver_plan = trace
else:
    d.pack_dump.clone = shutil.copyfile

def record(*items): events.append(items)
d.say = lambda text: record('say',text)
def child(sub):
    assert sub is not args and sub.parent_romfs is parent
    assert sub.in_programs is not first and sub.in_programs['handle'] is handle
    assert sub.glslc_play is sub.romfs_overlay is sub.expect_title_id is None
    assert sub.extra is handle
    n = d.PROGRAM_INDEX = sub.program
    record('child', n, sub.package, sub.profile_out, sub.in_programs['program_of'], sub.parent_romfs)
    sub.program = 0
    if n == 7 and i%5 == 0: raise d.Arm32Error('unsupported')
    if n == 3 and i%11 == 1: raise d.BuildError('stopped')
    if n == 3 and i%13 == 1: raise KeyboardInterrupt()
    return n
d.main = child

def run(declared, provisional, fam):
    profile = NS(title_id=primary, dir=work/'profiles'/'child', get=lambda *_: declared,
                 pairs=lambda k:[token.split('=') for token in declared.split()])
    saved = d.PROGRAM_INDEX = i%17
    try:
        got = d.other_programs(args, profile, first, provisional=provisional,
                               discovered=discovered, app=app, base_version=i*257,
                               parent_romfs=parent, fam=fam, nsp_dir=dump)
        record('r',list(got.items()))
    except (d.BuildError,KeyboardInterrupt) as error:
        record(type(error).__name__, str(error))
    assert d.PROGRAM_INDEX == saved and vars(args) == original and first['program_of'] == 42

def synthetic_dump(name, pid):
    folder = dump/name
    (folder/'exefs').mkdir(parents=True)
    (folder/'romfs').mkdir()
    data = bytearray(0x98)
    data[:4] = b'META'
    data[0x70:0x78] = bytes([0x80,0,0,0,24,0,0,0])
    data[0x80:0x84] = b'ACI0'
    data[0x90:] = pid.to_bytes(8,'little')
    (folder/'exefs/main.npdm').write_bytes(data)
    return folder

def tree_bytes(path):
    assert path == 'app'
    assert not installed or not hasattr(application,'_feo_base_empty')
    assert sibling is None
    return 0 if empty else 7+i

def packages(n,idx):
    record('selected',idx)
    return selected, sibling

def control(chosen, out, fallback, base, *, say):
    assert chosen is selected and base is application
    record('copy',out, fallback.label if fallback else None)
    if i%5: (out/'control.nacp').write_text('fixture')
    if i%3: (out/'icon.jpg').touch()

d.pack_nup.sibling_package = packages
d.pack_nup.app_package = lambda n: application
d.pack_nup.control = control
d.profile_programs = lambda _: {primary,secondary+2,secondary}

Path('name:with colon').mkdir()
for i in range(320):
    events = []
    work = Path('work')/str(i)
    primary = (1<<56)+(i<<12)
    secondary = primary+(3<<56)+5
    app = [primary,None,secondary,(1<<63)+i][i%4]
    paths = ['', 'a::b:a', '[broken:path', 'name:with colon',
             json.dumps(['x:y','a','é','a']), 'a/b/.:./top', '[1,2]', '[folder']
    dirs = [None,'','[start','α:β','name 🚀','"name"','normal','a','x:y']
    os.environ['DM_GAMES_DIR'] = paths[i%len(paths)]
    os.environ['DM_GAMES_FIRST'] = ['','0','1'][i%3]
    env = {'DM_GAMES_DIR':paths[(i//8)%len(paths)],'DM_GAMES_FIRST':'unchanged'}
    extras = [dirs[i%len(dirs)], None, Path('a'), dirs[(i//9)%len(dirs)]]
    for prepend in (bool(i%2), not i%2):
        if prepend: d.games_dir_first(env, extras[0])
        else: d.merge_games_dir(env, iter(extras))
        record('paths', os.environ['DM_GAMES_DIR'], env.copy())

    dump = work/'source'
    synthetic_dump('game_switch1', primary)
    second = synthetic_dump('game_switch2', secondary)
    if i%4: (second/'control.nacp').write_text(str(i))
    if i%3: (second/'icon.jpg').write_text('icon')
    nup = NS(siblings={12:(secondary,None,{}), 4:(secondary+2,None,{}), 5:(secondary,None,{})})
    fam = [None,{}, {'nup':nup}, {'nup':NS(siblings={})}, {'dump':True}, {'extracted':True}][(i//4)%6]
    record('present', d._sibling_present(5,secondary,fam,dump),
           d._sibling_present(5,secondary+i%2,{'dump':True},dump),
           d._sibling_present(5,secondary+i%3,{'nup':nup,'dump':True},dump))
    handle = object()
    first = {'program_of':42,'handle':handle}
    parent = Path('root.img') if i%3 else None
    args = NS(package='v85', expect_title_id='parent', glslc_play='capture', romfs_overlay='overlay',
              profile_out='own', program=0, extra=handle, in_programs={} if i%23==2 else None)
    original = vars(args).copy()
    discovered = {7:{'in_base':True},3:None,2:{'in_base':bool(i&1),'in_update':bool(i&2)}}
    run(f'7=alias 5={secondary:016x} 3={primary+3:016X}', bool(i%2), fam)
    run('', True, fam)
    run('', False, fam)

    empty = bool(i & 1)
    application = NS(label='app', root='app', nup=NS(tree_bytes=tree_bytes))
    if i%3: application._feo_base_empty = empty
    selected = NS(label='update')
    sibling = NS(label='sibling') if i%4==1 else None
    nup.packages = [application, selected] + ([sibling] if sibling else [])
    record('edition',d.edition_control(work/'nup',primary,{'nup':nup},dump))
    record('dump',d.edition_control(work/'dump',primary,{},dump))
    assert d.edition_control(work/'wrong',secondary,{'nup':nup}) is None
    assert d.edition_control(work/'absent',primary,{}) is None
    if installed:
        nup.packages = [application] if i%2 else [application,selected]
        if not i%2: sibling = NS(label='detached')
        before = len(events)
        assert d.edition_control(work/'detached',primary,{'nup':nup}) is None
        assert events[before:] == [('selected',5)] and not (work/'detached').exists()
        del events[before:]
    print(json.dumps(events,default=str,sort_keys=True))
if installed:
    assert all(calls[op]>=200 for op in ('roots','present','children','edition','packages','fallback')), calls
"#;

#[test]
#[ignore = "requires the installed Mac build driver and packer module"]
fn driver_siblings() -> Result<()> {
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
        ensure!(out.lines().count() == 320, "Incomplete {mode} traces");
        Ok(out)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Sibling trial {i} changed\n{before}\n{after}"
        );
    }
    println!("320 synthetic sibling plans, profile paths and edition controls matched");
    Ok(())
}
