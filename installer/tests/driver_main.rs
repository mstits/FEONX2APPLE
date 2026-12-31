//! Trace the path into the build pipeline. All packages, profiles and
//! callbacks are synthetic. The script stops at the seed handoff.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
from pathlib import Path
from types import SimpleNamespace as NS
import contextlib, json, os, sys
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
import game, nacp, profile_guess
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
template = d.parse_args(['input', '--platform', 'mac'])
def audit(event, args):
    if event in ('subprocess.Popen','socket.connect'): raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    calls = set()
    original = d._driver_plan
    def plan(stage, **facts):
        if stage == 'main': calls.add(facts['op'])
        return original(stage, **facts)
    d._driver_plan = plan

def mark(*items):
    events.append(items)

def say(msg):
    if msg.startswith(('a NUP:', '2 NUPs:', 'program ', 'no base game in this NUP:', 'a dump folder:',
                       'an existing build folder:', 'no game profile', 'game profile:', 'derived game profile')):
        mark(msg)

def scan(path, want, *args):
    mark('scan', kind, want, args)
    return app, family

def get_profile(*args, provider=None, **kw):
    return set(), registered if provider else None, None

def alias(*args, **kw):
    mark('alias', kw.get('home'))
    if style == 'alias': return profile, 'v1', 'fixture'

def survey(*args, **kw):
    mark('survey', kw.get('home'), kw.get('requested'))
    return {}

def write(dest, app, facts, **kw):
    mark('write', dest, facts, kw)

@contextlib.contextmanager
def scratch(path, *args):
    mark('scratch', path)
    try: yield path
    finally: mark('release', path)

def image_bytes(*unused):
    if args.parent_romfs is not None:
        assert (work/'tmp'/'programs.tsv').read_text() == f'0\tDM_ROMFS={args.parent_romfs}\n'
    return 100+i

def extract(ex, version, path, *args, **kw):
    mark('extract', version, path, kw['total'], sorted(kw))
    return ex / version

def sources(*args, **kw):
    mark('sources', kw['captured_gl'], kw['graphics'])
    return {name:(False,'') for name in ('ue_decode','ue_legacy','oodle_packs','glslc_capture','gl_capture','vk_capture')} | {'graphics':('nvn','fixture')}

def upgrade(game, app, files):
    mark('dlc', [p.name for p in files])
    return (Path('stub'), i%4 == 1) if i%2 else (None, False)

def finish(fn, scope, extra=None):
    global completed
    assert fn is d._run_build_pipeline
    completed += 1
    mount = scope['env'].get('DM_PROGRAMS')
    mark('handoff', *(scope[k] for k in ('explicit_program','provisional','shadowed','derived','versions',
         'sv','base','game','game_romfs','split_romfs','edition','app_name')), Path(mount).read_text() if mount else None)
    return 'ready'

d.PROG = NS(plan=lambda count: mark('plan',count), add=lambda n:mark('add',n))
d.say = say
d.apple_silicon = lambda: fault != 1
d.check_native_python = lambda: None
d.find_repo = lambda _:root
d.tool_env = lambda **kw:{}
d.icon_file = lambda *args:None
d.work_dir = lambda args: Path('different') if fault==2 else None
d._feo_folders = lambda *args, **kw:(parent,None,None,None)
d.build_root = lambda args:parent
d.out_target = lambda args:(None,None)
d._feo_inputs = lambda _: (nups, kind, existing)
d.nup_files = lambda _:nups
d.dump_folder = lambda _:kind=='folder'
d.existing_build_folder = lambda _:existing
d.pack_dump.programs = lambda path: {1:None}
d.scan_dump = d.scan_nup = d.scan_existing_build = scan
d._feo_profiles = get_profile
d.own_profile_folders = lambda *a:set()
game.by_title = lambda *a:registered
game.load = lambda *a:profile
d.same_build = alias
d._importable = lambda *a:True
d.check_capstone = lambda *a, **kw:mark('capstone')
d.profile_folder = lambda *a:profile.dir.parent
d.games_dir_first = lambda *a:mark('activate')
d.rmtree = lambda p:mark('prune',p.name)
d.survey, d.write_profile = survey, write
d.provisional_version = lambda *a:latest
d.profile_derivation_reason = lambda *a, **kw:derived
d._feo_versions = lambda *a:(latest,derived,[latest] if derived else versions)
d.build_folder = lambda *a:work
d.scratch_environ = lambda *a:{}
d.scratch_work = scratch
d.check_prereqs = lambda *a:mark('tools')
d.pack_nup.display_label = lambda p:''
d.pack_nup.romfs_bytes = image_bytes
d.pack_dump.layered_size = lambda *a:200+i
d.free_gb = lambda *a: 0 if fault == 8 else 99
d.heap_checked = lambda *a:False
d.extract_dump = d.extract_nup = extract
d.check_formats = d.check_versions_aarch64 = lambda *a:None
nacp.name = lambda *a:'fixture'
d.build_mismatch = lambda *a, **kw:[]
d.derive_profile = lambda *a, **kw:'fixture'
d.capture_wanted = lambda g,api: {'x'} if (i & (1 if api=='gl' else 2)) else None
d.build_sources = sources
d.check_metal = lambda *a:mark('metal')
d.stage_external_dlc = d.extract_aoc = lambda *a, **kw:dlc
d.stage_upgrade_split = upgrade
d.rfs.source = lambda game:game/'base'
d.reconcile_provisional_marker = lambda g,rom:mark('reconcile',rom) or g
d.edition_control = lambda *a,**kw:mark('edition',a[3]) or 'name'
d.extracted_app_name = lambda *a: a[5] or a[4]
d._seed_hooks = NS(validate_seed_args=lambda *a:(None,None,[]), call_pipeline=finish)

Path('input').mkdir()
dlc = Path('extras')
dlc.mkdir()
for name in ('z.IMG','a.iMg','._ignore.img','skip','é.img','.img'): (dlc/name).touch()
for name in ('b','._other'): (dlc/name).mkdir()
for name in ('v0','v1','sibling'):
    p=Path(name)/'romfs'
    p.mkdir(parents=True)
    (p/'nested').mkdir()
    (p/'nested'/'data').write_bytes(name.encode())
    (p/'symlink').symlink_to('nested')
Path('map').touch()
completed = 0
for i in range(720):
    events = []
    os.environ.pop('DM_GAMES_FIRST', None)
    app = (1<<63) + 200 + i
    fault = i%37
    kind = ['nup','folder',None][i%3]
    existing = kind is None
    parent = Path('destination') if i%7==0 and not existing else None
    work = Path('scratch')/str(i)
    style = ['registered','alias','unknown','forced','reused','only'][(i//3)%6]
    profile_dir = work/'profiles'/f'{app:016X}'
    if style in ('reused','only'):
        profile_dir.mkdir(parents=True)
        (profile_dir/'game.tsv').touch()
    fields = dict(graphics='bad' if fault==7 else '', name='Synthetic', ipa='fixture.ipa')
    profile = NS(id=f'{app:016X}', dir=profile_dir, get=fields.get, builds=lambda:{}, words=lambda k:versions,
                 table=lambda k: Path('map'), modules_in=lambda p:['main'])
    registered = profile if style in ('registered','forced') else None
    derived = 'alias' if style=='alias' else False
    base = None if existing or (kind=='nup' and i%5==3) else Path('v0')
    versions = ['v0','v1'] if existing or base else ['v1']
    latest='v1'
    updates = [(int(v[1:]),Path(v)) for v in versions if v!='v0' or existing]
    family = dict(base=base,updates=updates,dlc=[1] if not existing and i%5==1 else [], extracted=existing)
    nups = []
    if kind=='nup':
        nups = [Path('fixture.nup'), Path('other.nup')][:1+i%2]
        siblings = {j:(app+j,None,None) for j in (9,2,7) if i%7}
        family['nup'] = NS(name='fixture ü', siblings=siblings, application=app & ~0xfff,
                           multi_program=i%5==0, apart=set(list(siblings)[:i%4]), close=lambda:mark('close'))
    if kind=='folder':
        if i%2: family['under'] = Path('layer')
        if i%4: family['sibling_romfs'] = {2:Path('sibling/romfs')}
    args = NS(**vars(template))
    args.platform = 'mac-app' if i%2 else 'mac'
    args.program = -1 if fault==0 else 2 if fault==3 else 1 if not existing and i%4==1 else 0 if i%2 else None
    d.PROGRAM_INDEX = 0
    args.in_programs = {'program_of':app-1} if i%5==2 else None
    args.parent_romfs = Path('shared ü.img') if i%5==2 else None
    args.expect_title_id = f'{app + (fault==4):016X}'
    args.title_id = f'{app:016X}'
    args.package = latest if i%2 else ''
    args.provisional = style=='forced'
    args.survey_only = style=='only'
    args.aoc_dir = 'extras' if fault in (5,6) else None
    try: mark('return', d.main(args))
    except d.BuildError as e: mark('error', str(e))
    print(json.dumps(events,default=str,sort_keys=True).replace(str(Path.cwd()),'ROOT'))
assert completed >= 400, completed
if installed:
    assert {'program','host','input','scan','overview','lookup','survey','workspace','schedule','sources','dlc','finish'} <= calls, calls
"#;

#[test]
#[ignore = "requires the installed Mac build driver and packer module"]
fn driver_main() -> Result<()> {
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
        ensure!(out.lines().count() == 720, "Incomplete {mode} trace");
        Ok(out)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Preparation trial {i} changed\n{before}\n{after}"
        );
    }
    println!("720 synthetic preparation traces matched through the pipeline handoff");
    Ok(())
}
