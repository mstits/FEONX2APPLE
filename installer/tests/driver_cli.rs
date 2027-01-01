//! Exercise parsing, console modes, validation and cancellation in a private
//! temporary home. The main callback records its arguments and does no work.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
import contextlib, io, json, os, signal, sys, threading
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import patch
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'

def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1] == 'feo_driver_build':
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
sys.addaudithook(audit)

def diagnostic(parse, argv):
    with contextlib.redirect_stderr(io.StringIO()) as err, contextlib.redirect_stdout(io.StringIO()) as out:
        try: return vars(parse(argv))
        except SystemExit as e: return e.code, err.getvalue(), out.getvalue()

if installed:
    native = d._cli
    actions = set()
    def traced(action, **fields):
        actions.add(action)
        result = native(action, **fields)
        if action == 'parse' and result is not None: actions.add('parsed')
        return result
    d._cli = traced
    assert vars(d.parse_args([])) == vars(d._cli_usage([]))
    for flags in (['--help'], ['-h'], ['--platform','ios'], ['--prog','3'], ['-o'],
                  ['--motion=false'], ['--program','1_2'], ['--program','+１２'],
                  ['--program',str(1<<90)], ['--program','0'*5000], ['-1x'], ['--from-seed','--','--foo'],
                  ['one','two'], ['--team-id','x'], ['--no-survey-only']):
        assert diagnostic(d.parse_args, flags) == diagnostic(d._cli_usage, flags), flags

home = Path.cwd()
for name in ('α', 'directory two', '0000AaFf98765432-work', 'not-a-title-work',
             '1000000000000000-work', 'f'*17+'-work', '000000000000000G-work'):
    Path(name).mkdir(exist_ok=True)
Path('file').touch()
if not Path('link').exists(): Path('link').symlink_to('α')
d.empty_obsolete = lambda path: events.append(('empty', path.name))
d.tree_tar.pack_quiet = lambda path, say: events.append(('pack', path.name))
d.obsolete_stamp = lambda: 'fake stamp'
d.NSP_FOLDER = home
os.environ['FEO_CLI_KEEP'] = 'before'
original = dict(os.environ)
handlers = tuple(signal.getsignal(s) for s in d.STOPS)

def main(args):
    assert not d.BUILD_FOLDERS and d.BUILD_STARTED == 'fake stamp'
    assert all(signal.getsignal(s) == d._sigterm for s in d.STOPS)
    os.environ.pop('FEO_CLI_KEEP')
    os.environ['FEO_CLI_REMOVE'] = 'temporary'
    d.BUILD_FOLDERS.update((Path('z'), Path('a')))
    if i%9 == 0: raise d.BuildError(f'case {i} λ')
    if i%9 == 1: raise d.nso.Error(f'module {i}')
    if i%9 == 2: raise d.pack_nup.Error(f'container {i}')
    if i%9 == 3: raise KeyboardInterrupt
    if i%9 == 4: d._sigterm(signal.SIGHUP, None)
    if i%9 == 5: d._sigterm(signal.SIGTERM, None)
    if i%9 == 6: raise ValueError(f'bad {i}')
d.main = main

def record(fn, *args):
    try: events.append(fn(*args))
    except (d.BuildError, ValueError) as err: events.append((type(err).__name__, str(err)))

for i in range(256):
    events = []
    target = ('mac-app','mac')[i%2]
    argv = [f'--platform={target}', '--progress', ('bar','json','lines','off','auto')[i%5],
            f'-pv{i}', '-o', f'out {i}.app', '-l=es-419', '--motion', '--no-motion',
            '--program', str(i-30), '--app-name', f'CLI {i} ü', '--bundle-id=test',
            '--prefill-msl=--input', '--prefill-msl', f'cache-{i}', '--glslc-play', 'dir',
            '--romfs-overlay', 'dir', '--romfs-overlay=dir', '--title-id', f'{i:016x}']
    if i&1: argv += ['--work-dir','a','--env-file','b','--build-root','c','--no-heap-check']
    if i&2: argv += ['--from-seed','--seed-cache-dir','s','--allow-missing-aoc','--aoc-dir','d']
    if i&4: argv += ['--from-seed=x','--nvn-runtime','--seen-shaders','--prebake','--no-prebake']
    if i&8: argv += ['--fallback-icon','i','--icon','j','--romfs-from','img','--exefs-patches=abc']
    if i&16: argv += ['--cheat-dir','d','--fetch-cheats','--no-fetch-cheats','--no-keep-extracted']
    if i&32: argv += ['--expect-title-id=0011','--mac-sign','-','--profile-out','x','--gpu=none']
    if i&64: argv += ['--survey-only','--provisional','--allow-shader-regressions','--allow-other-metal','--allow-damaged']
    if i&128: argv += ['--', f'--input {i}']
    else: argv.insert(i%2, f'input {i}')
    if installed:
        expected = vars(d._cli_usage(argv))
        with patch.object(d, '_cli_usage', side_effect=AssertionError('unexpected parser fallback')):
            assert vars(d.parse_args(argv)) == expected
        invalid = (['--program',f'x{i}'], ['--progress',f'bad{i}'], [f'--unknown-{i}'],
                   ['--platform',f'bad{i}'], [f'--no-motion={i}'])[i%5]
        actual = diagnostic(d.parse_args, invalid)
        assert actual[0] == 2 and actual == diagnostic(d._cli_usage, invalid)
    fields = vars(d.parse_args(argv))
    events.append([fields[k] for k in ('platform','program','motion','package','romfs_overlay',
                  'nsp_dir','app_name','prefill_msl','from_seed','prebake','allow_damaged')])
    d.PROG = NS(mode='json' if i%2 else 'lines',
                close=lambda ok: events.append(('close',ok)), say=lambda msg: events.append(('say',msg)))
    d.in_ipython = lambda: bool(i&4)
    d.input = lambda prompt: f"""  "'~/demo\\ path {i} λ'"  """
    with patch.object(sys,'stdin',NS(isatty=lambda: bool(i&2))), patch.object(sys,'stdout',NS(isatty=lambda: bool(i&8))):
        record(d.progress_mode, ('auto','lines','bar','off','json',f'bad{i}')[i%6])
        record(d.ask, 'input', f'fixture {i}')
    cli = (None, [], [''], [None], ['α::link','~/directory two:α'],
           [f'missing{i}'], ['link','file'], ['.:α'])[i%8]
    setting = 'directory two' if i&8 else ''
    env = 'link' if i&16 else f'missing env {i}'
    record(d.resolve_exefs_patches, cli, setting, env)
    record(d.resolve_romfs_overlays, cli)
    record(d.cli, argv)
    assert original == dict(os.environ)
    assert handlers == tuple(signal.getsignal(s) for s in d.STOPS)
    print(json.dumps(events))

if installed:
    assert actions == {'parse','parsed','grammar','progress','prompt','input','folders','folder','work',
                       'error','stop','interrupt','unexpected'}, actions
    d.main = lambda _: None
    result = []
    worker = threading.Thread(target=lambda:result.append(d.cli([])))
    worker.start()
    worker.join()
    assert result == [0]
    assert handlers == tuple(signal.getsignal(s) for s in d.STOPS)
    assert original == dict(os.environ)
"#;

#[test]
#[ignore = "requires the pinned checkout and installed Mac driver"]
fn driver_cli() -> Result<()> {
    let h = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let scratch = tempfile::tempdir()?;
    let run = |mode: &str| -> Result<String> {
        let result = h.command(scratch.path(), PROBE, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode} CLI probe failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let rows = String::from_utf8(result.stdout)?;
        ensure!(rows.lines().count() == 256, "Incomplete {mode} CLI probe");
        Ok(rows)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (i, (before, after)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(before, after, "Mac CLI case {i}");
    }
    println!("256 CLI, prompt, directory validation and cleanup comparisons passed");
    Ok(())
}
