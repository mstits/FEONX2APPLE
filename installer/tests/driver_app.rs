//! Compare Mac output stages without executing a host, compiler or app packer.
//! The native settings and pack commands have different executable prefixes
//! from the pinned driver. Translate only those prefixes before comparison.
mod support;
use anyhow::{Result, ensure};
use std::{fs, path::Path};

const CASES: usize = 256;
const PROBE: &str = r#"
import contextlib, json, os, sys
from pathlib import Path
from types import SimpleNamespace as NS
root, installed, cases = Path(sys.argv[1]), sys.argv[2]=='installed', int(sys.argv[3])
sys.path.insert(0, str(root/'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root/'scripts/build_ipa_from_nsp.py'
def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
sys.addaudithook(audit)

def mark(*items): events.append(items)
def trace(name):
    return lambda *a, **kw: mark(name,a,kw)
d.PROG = NS(**{name:trace(name) for name in ('add','stage','set','end')})
d.chain_of = lambda _: f'{i:012x}'
d.tree_size = lambda path: (1,i*501)
def fingerprint(*items):
    mark('fingerprint',items)
    return f'key-{i}'
d.fingerprint = fingerprint
def host_build(repo, path, env, logs, g):
    mark('host',repo,path,env,logs,g.id)
    return path
d.build_mac_host = host_build
def capture(path, patched, g):
    mark('capture',path,patched,g.id)
    return path/'version'
d.prepare_jit_capture = capture
def archive(py, repo, work, lib, g, gpus, env, logs, host):
    mark('archive',py,repo,work,lib,g.id,gpus,env,logs,host)
    return work/'archive' if i%7 else None
d.mac_pso = archive

# The existing driver_lib comparison covers the actual Rust prebuild worker.
def ask(op, *, work, pairs, supplemental, zero):
    assert op=='prebuild'
    if not pairs.is_file(): return None
    split = work/'shader/pso_pairs.tsv'
    flags = {'DM_PSO_PREBUILD':'tool'}
    if zero: flags['DM_PSO_PREBUILD_DEPTH']='zero'
    return (split if not supplemental.is_file() and split.is_file() else None, flags)
d._library_stage = lambda:contextlib.nullcontext(ask)

file_check = Path.is_file
def file(path):
    if path==out/'Contents/MacOS/dmhost': return i%17!=0
    return file_check(path)
Path.is_file = file

def run(cmd, log, *, env, cwd=None, on_line=None):
    argv = list(map(str,cmd))
    if not installed and log.name=='mac_settings.log':
        assert argv[:3]==['python',str(repo/'dm/games/settings.py'),g.id]
        argv = [str(repo/'dm/mac/feo-pack'),'settings',str(repo/'dm/games/settings.tsv'),
                str(g.dir/'game.tsv'),str(host.with_name('game_profile.tsv')),*argv[3:]]
    if not installed and log.name=='mac_app.log':
        assert argv[:2]==['python',str(repo/'dm/mac/pack_app.py')]
        argv = [str(repo/'dm/mac/feo-pack'),*argv[2:]]
    mark('run',argv,log,env,cwd)
    if log.name=='make_shared_fonts.log':
        (Path(cmd[2])/'korean.ttf').touch()
    elif log.name=='mac_settings.log':
        assert (work/'app').is_dir()
        if i%23==1: raise d.BuildError('settings failed')
        if i%13==0: (game/'control.nacp').touch()
    elif log.name=='mac_app.log':
        on_line('unrelated')
        on_line('step:   input scan ')
        on_line('step: staging')
        if i&16: on_line('app: fixture, reused (inputs unchanged)')
        if i%29==0: raise d.BuildError('packing failed')
    elif log.name=='pso_prebuild.log':
        assert env['DM_SAVE_SYNC']=='0' and 'DM_SAVE_SYNC_CHOICE' not in env
        if i%19==0: raise d.BuildError('prebuild failed')
    else: raise AssertionError(log)
d.run = run

if installed:
    stages = set()
    plan = d._driver_plan
    def capture_plan(stage, **facts):
        if stage=='mac': stages.add(facts['op'])
        return plan(stage, **facts)
    d._driver_plan = capture_plan

for i in range(cases):
    events = [i]
    work = Path(f"Build '{i} ü $")
    game, profile, extra = work/'game', work/'profile', work/'fallback'
    repo, logs, sh = Path('test repo'), work/'logs', work/'shader'
    out, patched = work/f'Name {i}.app', work/"patches' here"
    for path in (game, profile, sh, extra): path.mkdir(parents=True)
    gfx = ('nvn','none','gl','vulkan')[i%4]
    tid = 0x0400FEDCBA000000 + i
    attrs = dict(depth_mode='zero' if i&32 else 'gl')
    if i%3: attrs['app_category']='category'
    if i%5: attrs['romfs_marker']='data/content'
    if i%7: attrs['program_of']='parent'
    g = NS(id=f'{tid:016X}',dir=profile,get=attrs.get,table=profile.joinpath)
    if i%5: (profile/'shader_pairs.tsv').touch()
    if i&4: (profile/'pso_pairs.tsv').touch()
    if i&8: (sh/'pso_pairs.tsv').touch()
    if i&16: (game/'html').mkdir()
    if i&32: (extra/'html').mkdir()
    if i%3: (game/'control.nacp').touch()
    if i%5: (extra/'control.nacp').touch()
    if i&128: (game/'RomFS.img').touch()
    if i&64: (extra/'RomFS.img').touch()
    control = extra/'control.nacp' if i&8 else None
    aoc = work/'extra' if i&16 else None
    romfs = work/'explicit image' if i%7==0 else None
    overlay = "a::b:c's:" if i%5 else ''
    env = dict(DM_SAVE_SYNC='1', DM_SAVE_SYNC_CHOICE='player', FLAG=str(i))
    lang = ('en-US','fr','ja')[i%3]
    src = work/'font source'
    os.environ['STD_FONT'] = str(src)
    if i&2:
        src.write_bytes(b'abc')
        os.utime(src, (123456,123456))
    for _ in range(2):
        host,font = d.mac_host('python',repo,work,env,logs,g)
        mark(host,font,(work/'font.key').read_text())
    switch = work/'options'
    text = (f"   # comment\r\n  DM_LANG = x=y {i} \nEMPTY=\nA=0\nignored\n=blank\n"
            "DM_ROMFS_OVERLAY=::live:other::\u2028A= 'q $\t=\nDM_MOTION=1\n")
    if i&32: text+='DM_AUDIO=0\nDM_TEMP=custom\nDM_WINDOW=1\nDM_PROGRAM=13\n'
    if i%11==0: text+='DM_NVN_MISSING_KEYS=manual\nDM_PSO_PAIRS=manual\n'
    switch.write_bytes(text.encode()+b'BAD=\xff\n')
    mark('pairs',list(d.env_file_pairs(switch).items()))
    ef = switch if i%3 else ''
    built = d.build_env_file(work, ef, motion=bool(i&8))
    mark('motion',built,Path(built).read_text(errors='replace') if built else '')
    partial = bool(i&64)
    d.PROGRAM_INDEX = i%6
    parts = dict(font=font)
    stamp = work/'run/pso_archive_partial/prebuilt.tsv'
    stamp.parent.mkdir(parents=True)
    stamp.touch()
    try:
        command = d.mac_run(work,game,patched,host,font,sh,aoc,gfx,lang,env,logs,g,
                           env_file=work/'absent' if i%31==0 else built, partial=partial, parts=parts, jit=bool(i&4),
                           nvn_runtime=('python',work/'compiler') if i&16 else None, romfs=romfs,
                           program_index=(0,3,None,None,None)[i%5], romfs_overlay=overlay)
        mark(command,parts,list(parts['env']),[isinstance(v,Path) for v in parts['env'].values()])
    except d.BuildError as e: mark('run error',str(e))
    mark(stamp.exists(),(work/'run/save').is_dir(),(work/'run/temp').is_dir(),(game/'jit_capture/version/play').is_dir())

    programs = {n:dict(gfx='nvn' if n==7 else 'gl',patched=work/f'child {n}',romfs=game,
                       tables=profile,msl=sh if n==7 else '',html=game/'html') for n in [7,1,3][:i%5]}
    mark(d.mac_shader_library(repo,sh,gfx))
    try:
        d.mac_app('python',repo,out,tid,work,game,patched,host,font,sh,aoc,gfx,lang,g,f'Game {i}',
                  '1.0' if i%3 else '',f'org.fixture.{i}',work/'icon' if i&4 else None,
                  'fixture' if i&8 else '',env,logs,built,'g17g',programs,control,bool(i&16),
                  romfs=romfs,romfs_overlay=overlay,package=f'v{i}' if i%3 else '',romfs_dir=extra if i&32 else None)
    except d.BuildError as e: mark('app error',str(e))
    print(json.dumps(events,sort_keys=True,default=str).replace(str(Path.cwd()),'<fixture>'))
if installed: assert stages=={'environment','host','run_paths','launch','settings','library','bundle'},stages
"#;

fn probe(h: &support::Harness, dir: &Path, mode: &str) -> Result<String> {
    let home = dir.join(mode);
    fs::create_dir(&home)?;
    let output = h
        .command(&home, PROBE, mode)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} Mac output probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    ensure!(
        text.lines().count() == CASES,
        "Incomplete {mode} Mac output trials"
    );
    Ok(text)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust Mac output planner"]
fn driver_app() -> Result<()> {
    let h = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let dir = tempfile::tempdir()?;
    let expected = probe(&h, dir.path(), "reference")?;
    let actual = probe(&h, dir.path(), "installed")?;
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Mac driver output case {i}");
    }
    println!("{CASES} mock Mac host, launch and bundle rounds matched the pinned driver");
    Ok(())
}
