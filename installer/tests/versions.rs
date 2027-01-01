//! Compare the installed version planner against the pinned build driver.
mod support;
use anyhow::{Result, ensure};

const TRIALS: &str = r#"
import json, subprocess, sys, textwrap
from pathlib import Path

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as driver
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'

# Execute only the original planning block, before the driver makes its
# build directory. This keeps error wording and extraction order in scope.
if not installed:
    source = Path(driver.__file__).read_text()
    begin = source.index('    have, derived = nsp_versions(fam), False')
    end = source.index('    work = build_folder(', begin)
    plan = compile(textwrap.dedent(source[begin:end]), driver.__file__, 'exec')

def select(have, requested, g, provisional, alias, app):
    if installed:
        return driver._feo_versions(have, requested, g, provisional, alias, app)
    # Keep spelling and insertion order for numeric ties such as v01 and v1.
    builds, need = g.builds(), g.words('shader_versions')
    scope = vars(driver) | locals() | {'say': lambda line: None, 'fam': have, 'nsp_versions': dict}
    exec(plan, scope)
    return scope['pkg_ver'], scope['derived'], scope['versions']

def names(values):
    return [f'v{n}' for n in values]

class Profile:
    title_id = 0x010011ABCDEF0000
    id = f'{title_id:016X}'
    dir = Path('survey cache ü') / id

    def __init__(self, registered, need, covers, committed):
        self.rows = {v: {'display': f'1.{i}.0' if i else '?'} for i, v in enumerate(names(registered))}
        self.settings = dict(shader_versions=names(need), shader_covers=names(covers))
        self.dir.mkdir(parents=True, exist_ok=True)
        table = self.table('shader_map.tsv')
        if committed:
            table.touch()
        else:
            table.unlink(missing_ok=True)

    def builds(self): return self.rows
    def words(self, key, default=''): return self.settings.get(key, default.split())
    def table(self, name): return self.dir / name

calls, cli, symbols = 0, False, set()
def audit(event, args):
    if event == 'subprocess.Popen':
        assert cli and Path(args[0]) == root / 'dm/mac/feo-pack' and args[1][1:] == ['versions']
    if event == 'ctypes.dlsym' and args[1].startswith('feo_driver_build'):
        assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
        symbols.add(args[1])
    if event == 'socket.connect': raise AssertionError(event)
sys.addaudithook(audit)

if installed:
    native = driver._driver_plan
    def direct(stage, **facts):
        global calls, cli
        assert stage == 'versions'
        calls += 1
        # Check a varied sample against the CLI. Only the test may start it.
        if calls % 4: return native(stage, **facts)
        cli = True
        try:
            check = subprocess.run([root/'dm/mac/feo-pack','versions'], input=json.dumps(facts),
                                   capture_output=True, encoding='utf-8')
        finally: cli = False
        try: result = native(stage, **facts)
        except driver.BuildError as error:
            assert check.returncode and check.stderr.strip().removeprefix('Error: ') == str(error)
            raise
        assert not check.returncode and result == json.loads(check.stdout), check.stderr
        return result
    driver._driver_plan = direct

def compare(case, func, *args):
    try:
        result = ['ok', func(*args)]
    except driver.BuildError as error:
        result = ['error', str(error)]
    print(json.dumps([case, func.__name__, *result]))

# Registration order, numeric order and shader input order intentionally
# differ. A missing map allows a registered build to split its own shaders.
profiles = [
    ((10, 0, 9), (0,), (10,), True),
    ((0, 9, 10, 65536), (9, 0), (10, 65536), True),
    ((65536, 10, 9), (9, 0), (), False),
    ((4294967295, 0), (), (4294967295,), True),
    ((1, '01', 123), (1,), (123,), True),
    ((), (), (), False),
]
for inputs in [(0,), (9, 10, 0), (10, 9), (65536, 10), (4294967295, 65536, 2, 0),
               ('01', 1), (1, '01'), ('01', 123, 1)]:
    have = dict.fromkeys(names(inputs))
    for index, requested in enumerate((None, '', next(iter(have)), 'v0', 'v42')):
        case = [inputs, requested]
        compare(case, driver.input_version, have, requested)
        for i, spec in enumerate(profiles):
            g = Profile(*spec)
            key = case + [i]
            pkg = requested or max(have, key=driver.vnum)
            alias = (g, pkg, 'synthetic') if index in (1, 3) else None
            app = None if index == 3 else 0x040011ABCDEF0001
            compare(key, driver.provisional_version, have, g.builds(), requested, g.dir.parent)
            compare(key, driver.profile_derivation_reason, g, pkg, have, alias, app)
            compare(key + ['registered'], select, have, requested, g, False, alias, app)
            compare(key + ['provisional'], select, have, requested, g, True, None, app)
if installed:
    assert calls == 1000, calls
    assert {'feo_driver_build', 'feo_driver_build_free'} <= symbols
"#;

#[test]
#[ignore = "requires the pinned engine and installed Rust version planner"]
fn versions() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let trials = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let out = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} version trials failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    };
    let expected = trials("reference")?;
    let actual = trials("installed")?;
    let count = expected.lines().count();
    ensure!(
        count == 1000 && actual.lines().count() == count,
        "Incomplete version trials"
    );
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "Version plan differs from the pinned engine");
    }
    println!("{count} version and profile derivation trials matched the pinned engine");
    Ok(())
}
