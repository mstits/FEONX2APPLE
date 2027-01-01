//! Trace the real driver entry points with synthetic package handles, profile
//! rows and stage callbacks. Never extract, translate or boot a program.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import contextlib, ctypes, json, sys
from pathlib import Path
from types import SimpleNamespace as NS
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
import nacp, profile_guess as pg
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1].startswith('feo_driver_build'):
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
sys.addaudithook(audit)

if installed:
    stages = set()
    plan = d._driver_plan
    def trace(stage, **facts):
        stages.add(stage)
        return plan(stage, **facts)
    d._driver_plan = trace

def mark(*items):
    events.append(items)

def step(name, result=None):
    def run(*a, **kw):
        mark(name)
        return result
    return run

def say(msg):
    if msg.startswith(('Vulkan game', 'OpenGL game', 'source-', 'keeping the extracted',
                       'only embedded main', 'offline GLSL', 'DLC:', 'shaderless', 'module build IDs')):
        mark(msg)

def finish(fn, local, extras=None):
    mark('handoff', local['gfx'], local['sv'], local['base'].name, local['glcap'], local['vkcap'],
         local['glslc'], local['nvn_gl'], local['uedec'])
    if seed:
        local.update(from_seed_arg='fixture', seed_meta={'app_version':'seed'}, resplit_unkeyed_seed_pkg=resplit)
    return forward(fn, local, extras)

def mismatch(path, ver, g, *, batch=False):
    if not bad: return []
    if batch: return [v + ': mismatch' for v in ver]
    return ['mismatch']

def capture(*a, **kw):
    mark('capture', a[7], 'msl' in kw)
    return work/'capture'

def layer(*a, **kw):
    global tries
    tries += 1
    mark('layer', len(a[2]), kw.get('fixed'), kw.get('provisional'), bool(kw.get('mods')), kw.get('from_seed'))
    if fail_gl and tries == 1: raise d.BuildError('synthetic compile error')
    return work/'msl'

def split(*a, **kw):
    mark('split', a[8], bool(a[9]), kw['write_tables'], len(a[2]))
    return 'split'

def boot(*a, **kw):
    mark('mac_run', kw['partial'], bool(kw['nvn_runtime']), kw.get('program_index'))
    return 'command'

def siblings(*a, **kw):
    mark('siblings')
    if i%5 != 0: return {}
    return {n: dict(work=work, game=work, patched=work, msl=work, aoc=None, gfx=gfx, lang='en-US',
                    env={}, logs=work, g=g, env_file=None, partial=False, jit=False, nvn_runtime=None,
                    profile_dir=work, romfs=work) for n in (2,1)}

def scan(path, wanted, *a):
    mark('scan', wanted)
    return app, fam

def meta(*a, **kw):
    return ('update' if kw['update'] else 'seed' if kw['seed'] is not None else 'package',
            'Fixture', Path('icon'), False)

def prepare(*a, **kw):
    mark('capture_glslc', kw['capture_gl'])
    return {'seen'}

def tool(*a, **kw):
    return {'DM_BUNDLE_ID': ' fallback ' if i%7==1 else ''}

d.say = say
d.PROG = NS(plan=lambda count: mark('plan', count), add=lambda n:mark('add',n), say=step('command'))
d.find_repo = lambda _:root
d.apple_silicon = lambda:True
d.check_native_python = step('native')
d.tool_env = tool
d.work_dir = d.build_root = d.icon_file = lambda *a:None
d._feo_folders = lambda *a,**kw:(None,None,None,None)
d.out_target = lambda _: (None,None)
d.scratch_environ = lambda _: {}
d.scratch_work = lambda path,*a:contextlib.nullcontext(path)
d.check_prereqs = step('tools')
d._feo_inputs = lambda _: (nups,kind,existing)
d.nup_files = lambda _:nups
d.dump_folder = lambda _:kind=='folder'
d.existing_build_folder = lambda _:existing
d.scan_nup = d.scan_dump = d.scan_existing_build = scan
d.pack_nup.romfs_bytes = lambda *a:(i%9)<<29
d.pack_nup.display_label = lambda *a:''
d.pack_dump.programs = lambda p:{1:None}
d.tree_size = lambda p:(0,0)
d.free_gb = lambda p:5 if i%43<2 else 99
d.heap_checked = lambda p:False
d.extract_nup = d.extract_dump = lambda ex,ver,*a,**kw:ex/ver
d.check_formats = step('formats')
d.check_versions_aarch64 = step('arch')
nacp.name = lambda p:'fixture'
d.own_profile_folders = lambda *a:set()
d._feo_profiles = lambda *a,**kw:(set(), registered, None)
d.gamemod.by_title = lambda *a:registered
d.gamemod.load = lambda *a:g
d.same_build = lambda *a,**kw:None
d.profile_folder = lambda *a:g.dir.parent
d.games_dir_first = d.check_capstone = d.write_profile = lambda *a,**kw:None
d._importable = lambda k:True
d.survey = lambda *a,**kw:{}
d.rmtree = lambda path:mark('clean') if path.name=='tmp' else None
d.profile_derivation_reason = lambda *a,**kw:derived
d._feo_versions = lambda *a:(latest,derived,[latest] if derived or not mapped or latest=='v0' else ['v0','v1'])
d.build_folder = lambda *a:work
d.build_mismatch = mismatch
d.derive_profile = step('derive','1.0')
d.reconcile_provisional_marker = lambda g,*a:g
d.capture_wanted = lambda g,api: {'x'} if api in wants else None
d.build_sources = lambda *a,**kw:src
d.check_metal = step('metal')
d.stage_external_dlc = d.extract_aoc = step('dlc')
d.stage_upgrade_split = lambda *a:(None,False)
d.edition_control = step('edition')
d.extracted_app_name = lambda *a:'' if unnamed else 'Fixture'
forward = d._seed_hooks.call_pipeline
d._seed_hooks = NS(call_pipeline=finish, validate_seed_args=lambda *a:(None,None,[]),
                   seed_nvn_shaders=lambda *a:(mark('seed') or g,work/'msl'),
                   clear_resplit_shader_pkg=step('clear_seed'))
d.app_display_version = lambda g,game,base,update:'update' if update else ''
d.app_version_of = lambda *a,**kw:'package'
d._feo_app_meta = meta
d.app_icon = lambda *a:(Path('icon'),False)
d.mac_app_name = lambda name:'Fixture'
d.cleanable_build_folder = lambda *a,**kw:None
d.say_game = lambda *a:mark('game',a[2],a[3])
d.languages_control = lambda *a:Path('control')
nacp.languages = lambda control:['en-US']
d.game_language = lambda *a:'en-US'
d._feo_languages = lambda *a:(Path('control'),['en-US'],'en-US')
d.rewrite = lambda *a,**kw:mark('rewrite') or g
d.chain_header = step('chain')
d.provisional_prep = step('prep')
d.rfs.source = lambda *a: Path('missing') if missing else Path('.')
pg.heap_check_needed = pg.has_va = lambda p:True
d.heap_check = lambda *a:mark('heap') or g
d.capture_nro = lambda *a,**kw:mark('nro') or g
d.captured_nros = lambda p:None
d.region_checked = lambda *a:False
d.region_check = lambda *a,**kw:mark('region') or g
d.capture_glslc = prepare
d.glslc_log_saw_gl_shaders = lambda p:i%7 == 0
d._dlc_has_ue_archives = lambda *a:i%9==4
d.decode_ue_shaders = lambda *a,**kw:mark('decode',len(a[1]))
d.capture_shaders = capture
d.build_gl_shaders = d.build_vk_shaders = layer
d.gl_table_only_main = lambda *a:i%3==1
d.split_shaders = split
d.check_glslc_coverage = step('coverage')
d.seen_logs = d.seen_lists = lambda *a:[]
d.seen_keys = lambda *a,**kw:['seen']
d.build_shaders = step('metal_build', Path('msl'))
d.record_gl_capture = step('record',True)
d.trinity_refresh_matched = lambda *a:False
d.uses_jit = lambda *a:False
d.build_env_file = step('env')
d.packed_romfs = step('romfs',Path('romfs'))
d.discover_sibling_programs = step('discover',{})
d.other_programs = siblings
d.finalize_provisional_programs = lambda *a: mark('finalize') or g
d.merge_games_dir = step('merge')
d.mac_host = step('host', ('host','font'))
d.mac_shader_library = step('library',Path('msl'))
d.mac_app = lambda *a,**kw:mark('app',a[15],a[16],sorted(a[23]))
d.mac_run = boot
d.write_mac_programs = step('programs')
d._persist_build_seed = lambda *a,**kw:mark('persist',a[8],a[9],kw['from_seed'])
d.report_profile_status = step('report')

completed = 0
for i in range(320):
    events, tries = [], 0
    work = Path(f'fixture {i}')
    app = (1 << 63) + i
    pack, child = bool(i&1), bool(i&2)
    kind = ['nup','folder',None][i%3]
    existing = kind is None
    nups = [Path('one.nup')] if kind=='nup' else []
    fam = dict(base=Path('v0'),updates=[(1,Path('v1'))],dlc=[1] if i%11==0 else [],
               nup=NS(name='one.nup', siblings={}, close=step('close')))
    latest = 'v0' if existing and i%7==1 else 'v1'
    if existing:
        fam.update(base=None, updates=[(0,Path('v0'))] + fam['updates'], extracted=True)
    if i%43==1:
        for v in ('v0','v1'): (work/'extract'/v).mkdir(parents=True)
    seed, resplit = i%7 in (2,5), i%7==5
    missing = seed and i%3==1
    provisional, mapped, bad = i%5==2, i%9!=0, i%19==2
    derived = 'reason' if not provisional and i%5==3 else False
    unnamed = i%31==4
    gfx = ['gl','vulkan','nvn','nvn','gl','nvn','vulkan','nvn'][(i//4)%8]
    wants = set(['gl'] if i%13<3 else ['vk'] if i%17<2 else [])
    fail_gl = gfx=='gl' and i%5==1
    fields = dict(shaderless='on' if i%11==2 else 'off', programs='1' if i%11==8 else '', ipa='Fixture.ipa')
    g = NS(id=f'{app:016X}',dir=work/f'{app:016X}',get=fields.get,
           words=lambda key:['v0'] if key=='shader_versions' else ['main'], builds=lambda:{'v0':{},'v1':{}},
           table=lambda name:Path('map' if mapped or name=='shader_seen.tsv' else 'missing'),modules_in=lambda p:['main'])
    Path('map').touch()
    registered = None if provisional else g
    src = dict(graphics=(gfx,'fixture'))
    for j,key in enumerate(('gl_fixed','vk_capture','gl_capture','glslc_capture','glslc_serve','ue_decode','ue_legacy','oodle_packs')):
        src[key] = (i%(j+3)==j, 'source-'+key)
    args = d.parse_args(['.', '--platform', 'mac-app' if pack else 'mac'])
    args.package = latest
    args.in_programs = {} if child else None
    args.program = 1 if not existing and i%7==3 else 0
    args.keep_extracted = i%6!=1
    args.title_id = 'invalid' if i%53==0 else f'{app:016x}'
    args.expect_title_id = 'bad' if i%53==1 else f'{app+(i%17==3):016X}'
    args.bundle_id = ['','  ',' custom.test ',None][i%4]
    args.seen_shaders = i%13==4
    args.glslc_play = ['x'] if i%23==8 else None
    args.nvn_runtime = i%17==7
    args.no_heap_check = i%3==1
    args.mac_sign = 'test' if i%29==2 else None
    args.prebake = i%31==8
    args.aoc_dir = '.' if kind=='nup' and i%11==0 else None
    d.ALLOW_DAMAGED = i%3==2
    try:
        result = d.main(args)
        if result: mark('return',sorted(result),result.get('partial'),bool(result.get('nvn_runtime')))
        completed += 1
    except d.BuildError as e:
        mark('error',str(e))
    print(json.dumps(events))
assert completed >= 200, completed
if installed:
    assert stages == {'cli','main','selection','target','titles','selected','extraction','profile','graphics','pipeline','driver_step'}, stages
    lib = d._driver_library()
    assert not lib.feo_driver_build(None)
    lib.feo_driver_build_free(None)
    for data in (b'bad', b'{}', b'{"stage":"unknown"}'):
        raw=lib.feo_driver_build(data)
        try: assert raw and not json.loads(ctypes.string_at(raw))[0]
        finally: lib.feo_driver_build_free(raw)
"#;

#[test]
#[ignore = "requires installed Mac driver and packer module"]
fn driver_build() -> Result<()> {
    let h = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode: &str| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = h.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let out = String::from_utf8(result.stdout)?;
        ensure!(out.lines().count() == 320, "Missing {mode} driver rounds");
        Ok(out)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            before == after,
            "Build trial {i} changed\n{before}\n{after}"
        );
    }
    println!("320 synthetic Mac build plans and ordered stage traces matched");
    Ok(())
}
