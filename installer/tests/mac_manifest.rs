//! Compare the pinned and installed drivers in separate interpreters.
//! Both Application Support and all profile and program paths are synthetic.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: usize = 224;
const TRIALS: &str = r#"
import gzip, json, sys
from collections import Counter
from pathlib import Path
from types import SimpleNamespace

root, installed, cases = Path(sys.argv[1]), sys.argv[2] == 'installed', int(sys.argv[3])
sys.path[:0] = [str(root / 'scripts'), str(root / 'dm/games')]
import build_ipa_from_nsp as d
from game import Game
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
assert Path.home().resolve() == Path.cwd().resolve()
calls = Counter()
def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    native = d._driver_plan
    def trace(stage, **facts):
        if stage == 'manifest': calls[facts['action']] += 1
        return native(stage, **facts)
    d._driver_plan = trace
d.say = lambda *args: None

for i in range(cases):
    app = (0x0400FEDCBA000000 if i % 2 else 0x0100ABCDEF000000) + (i << 12)
    title = f'{app:016X}'
    work = Path(f'Build ü {i}')
    def part(n):
        cwd = work / f'run {n}'
        cwd.mkdir(parents=True)
        env = dict(DM_ROOT=work, DM_WINDOW=1, DM_AUDIO=1, DM_TEMP=cwd/'temp')
        if (i+n) % 2: env['DM_PROGRAM'] = n
        if n == 0 or i % 3: env['DM_SAVE'] = cwd/'save'
        env.update(DM_LANG=('ja','en-US','fr')[i%3], DM_ROMFS_OVERLAY=f'one=two:{i}')
        if i % 4: env = dict(reversed(env.items()))
        return dict(host=work/f'host-{n}', arg=cwd/'modules', cwd=cwd, env=env,
                    tid=app+n, profile=f'alias_{i}_{n}' if (i+n)%3 == 0 else '')
    first = part(0)
    ids = [7, 2, 10, 1, 5][:1+i%5] if i else [255, *range(1,15)]
    runs = {n:part(n) for n in ids}
    tsv = work/'programs.tsv'
    assert d.write_mac_programs(first, {}) is None and not tsv.exists()
    assert d.write_mac_programs(first, runs) == tsv
    manifest = tsv.read_bytes().decode()
    rows = manifest.splitlines()
    assert [int(row.split('\t')[0]) for row in rows[1:]] == [0]+ids
    assert all('DM_WINDOW=' not in row and 'DM_AUDIO=' not in row for row in rows[1:])
    assert all(f'DM_SAVE={first["env"]["DM_SAVE"]}' in row for row in rows[1:])

    profile = work/'profiles'/title
    profile.mkdir(parents=True)
    table = profile/'game.tsv'
    table.write_text(f'title_id\t{title}\n# old\nmodules\tmain\n# ---- Keep ----\nremove\t0\n')
    g = Game(profile)
    assert d.finalize_provisional_programs(g, runs, False) is g
    assert d.finalize_provisional_programs(g, {}, True) is g
    g = d.finalize_provisional_programs(g, runs, True)
    assert g.get('programs')
    assert d.finalize_provisional_programs(g, {1:runs[7]}, True) is g
    changes = dict(modules=(f'main subsdk{i%8} sdk', 'new' if i%2 else ''), remove=(None,''))
    g = d.set_keys(g, changes, 'Edited', edit=lambda old: [f'# note {i}', *old])
    assert g.get('modules') == changes['modules'][0] and not g.values('remove')
    # Exercise discovered and registered targets without calling a compiler.
    seen = []
    def record(a):
        seen.append((a.program, a.package, str(Path(a.profile_out).relative_to(Path.cwd()))))
        if a.program == 5 and i % 2: raise d.Arm32Error('fixture')
        return runs[a.program]
    d.main = record
    args = SimpleNamespace(package='v42', profile_out=None)
    # Explicit program order is preserved. Discovered siblings sort by ID.
    # The optional sibling can be absent on a base-only edition.
    declared = ' '.join(f'{n}={app+n:016X}' for n in ids[1:])
    other = 0x0400000000000000 | (app & 0x00FFFFFFFFFFFFFF) | ids[0]
    if not i % 2:
        declared = f'{ids[0]}={other:016X} {declared}'.strip()
    g.get = lambda name, default='': default if i % 2 else declared
    d._sibling_present = lambda index, pid, fam, nsp_dir: i % 4 == 0
    found = {n:dict(in_base=True, in_update=n%2) for n in ids}
    children = d.other_programs(args, g, provisional=True, app=app, discovered=found, base_version=i)
    assert d.PROGRAM_INDEX == 0

    repo = work/'repository'
    seed = repo/'dm/games'/title/'pso_manifest.tsv.gz'
    if i % 4:
        seed.parent.mkdir(parents=True)
        seed.write_bytes(gzip.compress(f'R\t{i:016x}\n'.encode(), mtime=0))
    if i % 5 == 1: (profile/seed.name).write_bytes(b'existing')
    if i % 3: (profile/'pso_manifest.tsv').write_text('  # comment\n' if i%3==1 else 'C\t1\n')
    if i % 7: (profile/'shader_map.tsv').write_text('hand-edited')
    d.provisional_prep(None, repo, {}, work, g)
    tables = {p.name:p.read_bytes().hex() for p in profile.iterdir()}

    dest = Path.home()/'Library/Application Support/nxnative'/title/'last_build.json'
    assert d.last_build_path(app) == dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text('obsolete')
    flags = ('seen_shaders','prebake','motion','keep_extracted','allow_damaged','allow_other_metal','allow_shader_regressions')
    opts = {key:bool(i & (1<<bit)) for bit,key in enumerate(flags)}
    if i % 2: opts.update(build_root_path=work/'Builds', build_folder=work/title)
    else: opts.update(work_dir_path=work/'Custom')
    if i % 3: opts.update(aoc_dir=work/'DLC', keys=work/'unused', icon_path=work/'Icon ü.png')
    if i % 5: opts.update(fallback_icon_path=work/'Default', app_name=f'東京 🚀 {i}', bundle_id=f'example.app{i}')
    opts.update(title_id=title, package_version=f'v{i*65536}', language=first['env']['DM_LANG'],
                exefs_patches='a', romfs_overlay='one:two', program=(None,False,True,0,2,'6')[i%6])
    d.save_last_build(app, work/'Input', **(opts if i else {}))
    state = json.loads(dest.read_bytes())
    assert list(dest.parent.iterdir()) == [dest]
    print(json.dumps([manifest,tables,seen,list(children),state],sort_keys=True))

if installed:
    for action in ('programs','profile','last','keys','prep','targets'):
        assert calls[action] >= cases, (action,calls)
    # Never publish a second row or a duplicate host field via the environment.
    good = tsv.read_bytes()
    for k, v in [('DM_ROOT','x\n1\texe=extra'), ('exe','duplicate')]:
        bad = dict(first, env={**first['env'], k:v})
        try: d.write_mac_programs(bad, runs)
        except d.BuildError: pass
        else: raise AssertionError('malformed row accepted')
        assert tsv.read_bytes() == good

    for siblings in ({0:runs[7]}, {256:runs[7]}, dict.fromkeys(range(1,17), runs[7])):
        try: d.write_mac_programs(first, siblings)
        except d.BuildError: pass
        else: raise AssertionError('invalid program count or index accepted')
        assert tsv.read_bytes() == good

    # A user edit between reading the profile and writing its update wins.
    def conflict(old):
        table.write_text('# other edit\n')
        return old
    try: d.set_keys(g, changes, 'Conflict', edit=conflict)
    except d.BuildError: pass
    else: raise AssertionError('stale profile edit accepted')
    assert table.read_text() == '# other edit\n'

    # Saving is best-effort. A failed write must not alter an unrelated file.
    dest.unlink()
    target = dest.parent/'unrelated'
    target.write_text('preserve')
    dest.symlink_to(target)
    d.save_last_build(app, work)
    assert dest.is_symlink() and target.read_text() == 'preserve'
    dest.unlink()
    target.unlink()
    dest.parent.rmdir()
    dest.parent.write_text('blocked')
    d.save_last_build(app, work)
    assert dest.parent.read_text() == 'blocked'
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let temp = tempfile::tempdir()?;
    let result = harness
        .command(temp.path(), TRIALS, mode)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        result.status.success(),
        "{mode} Mac manifest cases failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let text = String::from_utf8(result.stdout)?;
    ensure!(text.lines().count() == CASES, "Incomplete {mode} results");
    Ok(text)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac manifest writer"]
fn mac_manifest() -> Result<()> {
    let harness = Harness::load(&[])?;
    let reference = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Manifest mismatch in case {i}");
    }
    println!(
        "{CASES} Mac manifests, sibling plans, provisional updates and last-build records matched"
    );
    Ok(())
}
