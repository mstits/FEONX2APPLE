//! Compare Mac destination selection and scratch placement on synthetic folders.
//! Exercise destructive cleanup guards only inside a private temporary home.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import json, os, sys, tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = set()
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['build-space']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.add(json.loads(args[1][2])['action'])
    if event == 'ctypes.dlsym' and args[1] == 'feo_driver_build':
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
        calls.add('driver')
sys.addaudithook(audit)

# Scratch placement now uses the in-process planner. Audit every call and
# keep comparing its result against the pinned selection logic below.
scratch_calls = 0
if installed:
    plan = d._driver_plan
    def trace(stage, **facts):
        global scratch_calls
        if stage == 'process' and facts.get('op') == 'scratch':
            scratch_calls += 1
        return plan(stage, **facts)
    d._driver_plan = trace

home = Path.cwd()
d.say = lambda msg: None
d.WORK_DIR = d.BUILD_ROOT = d.OUT_IPA = ''
def relative(p):
    return str(p.relative_to(home)) if p is not None else None

for i in range(224):
    base = home / f'volume é {i}'
    base.mkdir()
    app = base / 'old.App'
    app.mkdir()
    sub = base / 'sub'
    sub.mkdir()
    arg = SimpleNamespace(
        work_dir=str(base / 'explicit') if i & 1 else '',
        build_root=str(base / 'absent' if i & 1 else sub) if i & 2 else '',
        in_programs={} if i & 4 else None,
        out=['', str(app) + '/', str(base), str(base / 'new.app'), str(sub) + '/'][i % 5])
    gid = f'{i+1:016X}'
    path = d.build_folder(arg, base, gid)
    path.mkdir(parents=True)
    target = d.out_target(arg)
    root_choice = d.build_root(arg)
    if installed:
        assert d._feo_folders(arg, output=True, nsp_dir=base, gid=gid) == (root_choice, *target, path)
    variant = (i // 2) % 10
    opts = dict(explicit_work=d.work_dir(arg), raw_input=base, out_ipa=app)
    if variant == 0: opts['existing'] = True
    if variant == 1: opts['prepare_xcode'] = True
    if variant == 2: opts['romfs_mode'] = 'separate'
    if variant == 3: opts['raw_input'] = path / 'missing'
    if variant == 4: opts['out_ipa'] = path / 'hidden.app'
    if variant == 5: (path / 'run').symlink_to(base / 'missing')
    if variant == 6: (path / 'xcode/DmIOS.xcodeproj').mkdir(parents=True)
    if variant == 7:
        (base / 'alias').symlink_to(path)
        opts['raw_input'] = base / 'alias' / 'hidden'
    cleaned = d.cleanable_build_folder(path, **opts)
    # Simulate the volume probes instead of assuming a particular external drive.
    tmp = path / 'tmp'
    src = ('exfat', 'msdos', 'smbfs', 'nfs', 'apfs')[i % 5]
    dst = 'nfs' if i % 7 == 0 else 'apfs'
    env = {'WORK': 'explicit'} if i % 11 == 0 else {}
    capacity = [0., 3.99, 4., 4.01, 8., 100.][i % 6]
    with patch.object(d.vol_space, 'fs_type', side_effect=lambda p: src if p == tmp else dst), \
         patch.object(d, 'free_gb', return_value=capacity), patch.object(tempfile, 'gettempdir', return_value=str(sub)):
        before = scratch_calls
        selected = d.scratch_environ(tmp, env)
        if installed:
            assert scratch_calls == before + int(not env and src in d.SLOW_SCRATCH_FS), i
    assert selected == env or selected == {'WORK': str(sub)}
    print(json.dumps([relative(p) for p in (path, *target, root_choice, cleaned)] + [selected != env]))
for attr in ('build_root', 'out'):
    args = SimpleNamespace(work_dir='', build_root='', out='')
    setattr(args, attr, str(home / 'missing') + '/')
    try: (d.build_root if attr == 'build_root' else d.out_target)(args)
    except d.BuildError as e: assert 'drive connected' in str(e)
    else: raise AssertionError('offline volume accepted')
assert not (home / 'missing').exists()

tmp, scratch = home / 'local', home / 'shared' / 'nested'
with d.scratch_work(tmp, 'AB', {'WORK':' '}) as default: assert default == tmp and not default.exists()
env = {'WORK': str(scratch)}
try:
    with d.scratch_work(tmp, 'AB', env) as outer:
        assert (outer / 'pid').read_text().strip() == str(os.getpid())
        assert outer.parent == scratch and outer.name.startswith('nxnative-work-AB-')
        marker = outer / 'keep'
        marker.write_text('outer')
        with d.scratch_work(tmp, 'CD', env) as inner:
            assert inner != outer and inner.is_dir()
        assert not inner.exists() and marker.read_text() == 'outer'
        raise InterruptedError
except InterruptedError: pass
assert not outer.exists() and env['WORK'] == str(scratch)

if installed:
    external = home / 'unrelated'
    external.mkdir()
    (external / 'pid').write_text('999999')
    for i in range(224):
        variant = i % 8
        path = scratch / (('other-' if variant == 0 else 'nxnative-work-') + str(i))
        if variant == 1:
            path.symlink_to(external)
            continue
        path.mkdir()
        if variant == 2: (path / 'pid').symlink_to(external / 'pid')
        elif variant == 3: (path / 'pid').write_text(str(os.getpid()))
        elif variant == 4: (path / 'pid').write_text('0')
        elif variant == 5: (path / 'pid').write_text('invalid')
        else:
            (path / 'pid').write_text('999999')
            (path / 'link').symlink_to(external)
    alias = home / 'redirect'
    alias.symlink_to(scratch)
    try:
        with d.scratch_work(tmp, 'AB', {'WORK': str(alias / 'nested')}):
            raise AssertionError('accepted redirected WORK parent')
    except d.BuildError:
        pass
    assert not (scratch / 'nested').exists()
    d.sweep_scratch_work(alias)
    assert len(list(scratch.iterdir())) == 224
    d.sweep_scratch_work(scratch)
    for i in range(224):
        variant = i % 8
        path = scratch / (('other-' if variant == 0 else 'nxnative-work-') + str(i))
        assert path.exists() == (variant < 6), i
    assert (external / 'pid').read_text() == '999999'
    with d.scratch_work(tmp, 'AB', env) as own:
        own.rename(home / 'moved')
        own.mkdir()
        (own / 'pid').write_text(str(os.getpid()))
    assert own.is_dir() and (home / 'moved').is_dir()
    assert scratch_calls > 0
    assert calls == {'folders', 'cleanable', 'driver', 'sweep', 'acquire', 'release'}, calls
"#;

#[test]
#[ignore = "requires the pinned driver and matching Mac installation"]
fn build_space() -> Result<()> {
    let harness = Harness::load(&[])?;
    let run = |mode| -> Result<Vec<u8>> {
        let tmp = tempfile::tempdir()?;
        let output = harness.command(tmp.path(), CASES, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} build-space trial failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        ensure!(
            output.stdout.iter().filter(|&&c| c == b'\n').count() == 224,
            "Incomplete {mode} results"
        );
        Ok(output.stdout)
    };
    ensure!(
        run("reference")? == run("installed")?,
        "Mac build destination decisions differ"
    );
    println!(
        "224 build folder, retention and volume choices matched and 224 scratch cleanup cases passed"
    );
    Ok(())
}
