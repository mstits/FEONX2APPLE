//! Exercise the actual Mac pipeline entry with synthetic callback results.
//! No extraction, network access, executable launch or shader compiler.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
import inspect, json, sys
from pathlib import Path
from types import SimpleNamespace as NS
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
import nacp, profile_guess as pg
d.nacp, d.pg = nacp, pg
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event in ('subprocess.Popen','socket.connect'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1].startswith('feo_driver_build'):
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
sys.addaudithook(audit)

operations = set()
if installed:
    original = d._driver_plan
    def trace(stage, **kw):
        result = original(stage, **kw)
        if stage == 'driver_step':
            assert len(result) == 2
            operations.update(result[1])
        return result
    d._driver_plan = trace

def mark(*a):
    log.append(a)

def task(name, value=None):
    def run(*a, **kw):
        mark(name)
        return value
    return run

def say(line):
    if line.startswith(('DLC:', 'offline GLSL', 'only embedded', 'shaderless', 'multi-program', 'no heap check')):
        mark(line)

def profile(tag):
    return NS(id='0000000000000001', dir=work/tag/'game', tag=tag,
              words=lambda k:['main'], get=lambda k,*a:programs if k=='programs' else '',
              builds=lambda:{}, table=lambda k:Path('map' if mapped else 'missing'))

def split(*args, **kw):
    mark('split', args[7].tag, args[8], bool(args[9]), bool(args[11]), bool(args[12]),
         kw['write_tables'], list(map(str,args[2])))
    if args[11] and i%3:
        updated = args[11 if i%3==1 else 12]()
        mark('derived', updated.tag)
    if i%97 == 4: raise d.BuildError('split failure')
    return 'package'

def layer(*args, **kw):
    global tries
    tries += 1
    mark('layer', list(map(str,args[2])), kw.get('fixed'), bool(kw.get('mods')),
         kw.get('from_seed'), kw.get('provisional'), args[6].tag)
    if gfx == 'gl' and variant in (1,2,3,6,7,9,10) and (tries==1 or variant==2):
        raise d.BuildError(f'layer failed {tries}')
    return work/'layer'

def capture(*args, **kw):
    mark('capture', args[7], 'msl' in kw, args[6].tag)
    return work/'captured'

def siblings(*args, **kw):
    mark('siblings', sorted(kw['discovered']), args[1].tag)
    if i%5 == 0: return {}
    return {n:dict(work=work, game=game, patched=work, msl='msl', aoc=None, gfx=gfx, lang='en-US',
                   env={}, logs=work, g=g, env_file=None, partial=False, jit=False, nvn_runtime=None,
                   profile_dir=work, romfs=work) for n in (4,2)}

def app(*a, **kw):
    mark('app', str(a[2]), a[13].tag, sorted(a[23]), a[25])
    if i%19 == 0:
        host = a[2]/'Contents/MacOS/dmhost'
        host.parent.mkdir(parents=True, exist_ok=True)
        host.touch()

def run(*a, **kw):
    mark('run', kw['partial'], bool(kw['nvn_runtime']), kw.get('program_index'), a[11].tag)
    return 'cd work && host'

def persist(*a, **kw):
    mark('persist', a[2].tag, a[3], a[4], a[7], kw['gl_fixed'], kw['from_seed'], bool(a[18]))

def prep(*a, **kw):
    mark('glslc', kw['capture_gl'])
    return None if i%4==0 else set()

def decoder(*a, **kw):
    mark('decoder')
    return {'oodle_packs': (i%4!=2,'first'), 'ue_legacy': (i%4!=1,'second')}

def current(*a, **kw):
    return profile('working')

d.say = say
d.PROG = NS(add=lambda count:mark('add',count), say=lambda cmd:mark('command',cmd))
d.resolve_team_id = lambda *a:None
d.resolve_bundle_id = lambda *a,**kw:'org.test'
d.app_display_version = d.app_version_of = lambda *a,**kw:'1'
d._feo_app_meta = lambda *a,**kw:('1','Game',None,False)
d.mac_app_name = lambda name:'Game'
d.app_icon = lambda *a:(None, False)
d.kept_icon = task("kept")
d.cleanable_build_folder = task('cleanable')
d.say_game = lambda *a:mark('announce',str(a[4]))
d.languages_control = lambda *a:Path('control')
nacp.languages = lambda c:['en-US']
d.game_language = lambda *a:'en-US'
d._feo_languages = lambda *a:(Path('control'),['en-US'],'en-US')
d._maybe_fetch_cheats = lambda *a,**kw:None
d._rewrite_cheat_kwargs = lambda *a,**kw:{}
d.rewrite = lambda *a,**kw:mark('rewrite') or g
d.chain_header = task('chain')
d.provisional_prep = task('prep')
d.rfs.source = lambda folder:Path('missing' if missing else 'map')
pg.heap_check_needed = lambda p:i%3!=2
d.apple_silicon = lambda:variant!=3
d.heap_check = lambda *a:mark('heap') or profile('heap')
d.capture_nro = lambda *a,**kw:mark('nro',a[7].tag) or profile('nro')
d.warn_unmatched_exefs_patches = lambda *a:mark('patches',len(a[1]))
d.captured_nros = lambda p:Path('modules') if i%2 else None
pg.has_va = lambda p:i%3!=1
d.region_checked = lambda *a:i%7==0
d.region_check = lambda *a,**kw:mark('region',a[6].tag) or profile('region')
d.capture_glslc = prep
d.capture_wanted = lambda *a:variant==5
d.glslc_log_saw_gl_shaders = lambda log:i%5!=0
d._dlc_has_ue_archives = lambda *a:i%3==2
d.decode_ue_shaders = lambda *a,**kw:mark('decode',len(a[1]))
d.exefs_patch.split_dirs = lambda spec:['fixture'] if spec else []
d.capture_shaders = capture
d.build_vk_shaders = d.build_gl_shaders = layer
d.gl_table_only_main = lambda path:variant==4
d._seed_hooks = NS(seed_nvn_shaders=lambda *a:(mark('seed',a[-2]) or profile('seed'),work/'msl'),
                   say_no_icon=task('no_icon'), clear_resplit_shader_pkg=task('clear'))
d.dlc_decoder_sources = decoder
d.derive_profile = task('derive')
d.games_dir_first = task('first')
d.split_shaders = split
d.check_glslc_coverage = lambda seen,g:mark('coverage',g.tag)
d.seen_logs = d.seen_lists = lambda *a:[]
d.seen_keys = lambda g,*a,**kw:mark('seen',g.tag) or ['key']
d.build_shaders = lambda *a,**kw:mark('build',a[6].tag, bool(a[9]),kw['from_seed']) or work/'msl'
d.record_gl_capture = lambda *a:mark('record') or i%4!=1
d.uses_jit = lambda *a:False
d.build_env_file = task('env')
d.trinity_refresh_matched = lambda p:i%3!=1
d.packed_romfs = lambda *a,**kw:mark('romfs', bool(kw['trinity_overlay'])) or work/'image'
d.discover_sibling_programs = lambda *a,**kw:mark('discover') or {1:{'tid':1}}
d.other_programs = siblings
d.finalize_provisional_programs = lambda g,*a:mark('finalize',g.tag) or profile('final')
d.merge_games_dir = task('merge')
d.mac_host = task('host', ('host','font'))
d.mac_app, d.mac_run = app, run
d.mac_shader_library = task('library', 'library')
d.rmtree = task('cleanup')
d.save_last_build = lambda *a,**kw:mark('save',kw['program'],kw['prebake'])
d.tree_size = lambda p:(0,0)
d.write_mac_programs = lambda p,c:mark('programs',list(c)) or (Path('my programs') if c else None)
d._persist_build_seed = persist
d.report_profile_status = lambda *a:mark('report',a[0].tag,a[5])

required = dict.fromkeys(k for k,v in inspect.signature(d._run_build_pipeline).parameters.items()
                         if v.default is inspect.Parameter.empty)
Path('map').touch()
completed = 0
for i in range(384):
    log, tries = [], 0
    work, game = Path(f'case {i}'), Path(f'case {i}/game')
    variant = (i//4)%12
    gfx = ['gl','vulkan','nvn','nvn','none','nvn','gl','nvn'][i//48]
    pack, child = bool(i&1), bool(i&2)
    seed = variant in (7,8,9,11)
    missing = variant in (8,10)
    if variant==9 and gfx in ('gl','vulkan'):
        (game/('gl_capture' if gfx=='gl' else 'vk_capture')).mkdir(parents=True)
    provisional = variant in (0,4,5,8) or i%13==0
    derived = 'reason' if not provisional and variant in (2,11) else False
    programs = '1' if i%7==2 else ''
    mapped = i%5!=0
    g = profile('initial')
    args = NS(gpu='', in_programs={} if child else None, bundle_id='org.test', no_heap_check=i%5==3,
              profile_out='', motion=None, env_file='', prebake=bool(i%3), mac_sign=None,
              app_name='', keep_extracted=True)
    d.PROGRAM_INDEX = int(i%11==4)
    d.HEAP_CHECK = True
    d.ALLOW_DAMAGED = i%7==1
    src = dict(gl_fixed=(variant==6,''), oodle_packs=(i%5==0,''), ue_legacy=(i%7==0,''))
    kw = required.copy()
    kw.update(args=args, repo=Path('repo'), mac=True, mac_pack=pack, seen_shaders=gfx=='nvn' and i%3==0,
              from_seed_arg='seed' if seed else None, seed_meta={}, resplit_unkeyed_seed_pkg=variant==11,
              gamemod=NS(load=current), env={}, app=1, fam={}, g=g, reg=g, provisional=provisional, derived=derived,
              pkg_ver='v1', work=work, logs=work, picks={'v1':(None,None)}, heapck=True, dirs={'v1':game},
              sv=['v1'], game=game, src=src, gfx=gfx, glslc=gfx=='nvn' and variant in (0,2,4,5,8),
              vkcap=variant==1, glcap=variant==7, nvn_gl=gfx=='nvn' and variant==3, uedec=gfx=='nvn' and variant==6,
              dlc_roms=[Path('dlc')] if i%3 else [], base=game, app_name='Game', exefs_spec='test' if i%3 else '',
              raw_input='source' if i%7 else None, use_nvn_runtime=i%3==1, overlay_spec='mods' if i%5 else '',
              want_lang='en-US', gl_want=variant==3, explicit_program=d.PROGRAM_INDEX)
    try:
        result = d._run_build_pipeline(**kw)
        if result: mark('child',sorted(result),result.get('partial'),bool(result.get('nvn_runtime')))
        completed += 1
    except d.BuildError as e:
        mark('error',str(e))
    print(json.dumps(log))
assert completed >= 280, completed
if installed:
    expected = {'prepare','heap','region','record','derive_hooks','working_profile','clear_seed','decoder',
                'capture_hybrid','runtime','save','siblings','discover','app_child','run_child','retry_gl',
                'raise_gl','only_main','offline_failed','seed_layer','capture_layer','seed','shaderless'}
    assert not expected-operations, expected-operations
"#;

#[test]
#[ignore = "requires installed Mac pipeline and module"]
fn driver_stages() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode: &str| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let log = String::from_utf8(result.stdout)?;
        ensure!(log.lines().count() == 384, "Missing {mode} build traces");
        Ok(log)
    };
    let before = run("reference")?;
    let after = run("installed")?;
    for (index, (a, b)) in before.lines().zip(after.lines()).enumerate() {
        ensure!(a == b, "Pipeline case {index} changed\n{a}\n{b}");
    }
    println!("384 synthetic Mac pipeline callback traces matched");
    Ok(())
}
