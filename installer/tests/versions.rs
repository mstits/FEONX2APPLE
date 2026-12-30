//! Compare the installed version planner against the pinned build driver.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const TRIALS: &str = r#"
import json, sys, textwrap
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

calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen' and len(args[1]) > 1 and args[1][1] == 'versions':
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls += 1
sys.addaudithook(audit)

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
    assert calls, 'No installed Rust version planner invoked'
"#;

fn trials(python: &Path, tree: &Path, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = Command::new(python)
        .current_dir(work.path())
        .env_clear()
        .env("HOME", work.path())
        .env("TMPDIR", work.path())
        .env("PATH", "/usr/bin:/bin")
        .args(["-I", "-B", "-c", TRIALS])
        .arg(tree)
        .arg(mode)
        .output()?;
    ensure!(
        out.status.success(),
        "{mode} version trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust version planner"]
fn versions() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    let runtime = base.join("runtime").canonicalize()?;
    for (marker, name) in [
        (".feo-script", "scripts/build_ipa_from_nsp.py"),
        (".feo-pack", "dm/mac/feo-pack"),
    ] {
        let path = runtime.join(name);
        ensure!(path.symlink_metadata()?.is_file(), "Invalid {name}");
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(fs::read(path)?) {
            write!(digest, "{byte:02x}")?;
        }
        ensure!(
            fs::read_to_string(runtime.join(marker))?.trim() == digest,
            "Changed {name}"
        );
    }
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine")
        .canonicalize()?;
    let python = base.join("python/bin/python3");
    let expected = trials(&python, &engine, "reference")?;
    let actual = trials(&python, &runtime, "installed")?;
    let count = expected.lines().count();
    ensure!(
        count >= 200 && actual.lines().count() == count,
        "Incomplete version trials"
    );
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "Version plan differs from the pinned engine");
    }
    println!("{count} version and profile derivation trials matched the pinned engine");
    Ok(())
}
