//! Exercise the installed NUP adapter and the pinned reference in separate
//! interpreters, so neither can import the other's copy of the build tools.
mod support;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command};
use support::Harness;

// Use the engine's synthetic writer so both paths open actual NUPs, including
// compressed NPDMs. Compare references to the original Package objects, not
// just their title IDs, which can repeat across files and update versions.
const TRIALS: &str = r#"
import itertools, json, sys
from pathlib import Path

root = Path(sys.argv[1])
sys.path.insert(0, str(Path.cwd()))
import test_nsp_nup as f
assert Path(f.__file__) == Path.cwd() / 'test_nsp_nup.py'
assert Path(f.nsp.__file__) == root / 'scripts/build_ipa_from_nsp.py'
p = f.pack_nup
assert Path(p.__file__) == root / 'scripts/pack_nup.py'

commands = set()
def audit(event, args):
    if event == 'subprocess.Popen' and len(args[1]) > 1 and args[1][1] in ('nup-scan', 'nup-control', 'nup-verify'):
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        commands.add(args[1][1])
sys.addaudithook(audit)

def snapshot(game, program):
    app, base, updates, dlc = p.scan(game, program)
    def index(k):
        return game.packages.index(k) if k is not None else None
    def mapping(items):
        return [(key, index(k)) for key, k in items.items()]
    siblings = [(i, pid, index(b), mapping(v)) for i, (pid, b, v) in game.siblings.items()]
    links = [(k.partial, index(k.under)) for k in game.packages]
    layers = [[(i, list(map(index, ks))) for i, ks in p.sibling_romfs(game, k).items()]
              for k in [base, *updates.values()] if k is not None]
    return (app, index(base), mapping(updates), mapping(dlc), game.application,
            game.aoc_base, game.multi_program, siblings, links, layers)

def check(name, packages, *, split=False, programs=(None,), flags=0, invalid=False):
    paths = []
    groups = [[k] for k in packages] if split else [packages]
    for i, group in enumerate(groups):
        path = Path(f'part {i}.nup')
        f.write_nup(path, group, update_flags=flags)
        paths.append(path)
    with p.Game(*paths) as game:
        for program in programs:
            try:
                result = snapshot(game, program)
            except p.Error as error:
                if not invalid:
                    raise
                result = str(error)
            else:
                assert not invalid, (name, 'unexpectedly accepted')
            print(json.dumps([name, program, result]))

def pkg(pid, version=0, *, rom=True, diff=False, meta=b''):
    tree = f.version(tid=pid)
    if not rom:
        del tree['romfs']
    if diff:
        tree['REMOVED-FILES.txt'] = b'old'
    return (int(version != 0), pid, version, tree, meta)

def addon(i):
    return (2, f.S1 + 0x1000 + i, 0, {'romfs': {'data': b'addon'}}, b'')

# Re-select on the same Game object, as the driver does for program_of.
# Every order of the update chain must skip the code-only update as a
# predecessor, retain a removal-only layer and respect a full replacement.
for sibling in (f.S1 + 1, f.S2):
    base = [pkg(sibling, meta=f.program_nacp()), pkg(f.S1), pkg(f.S1, 11)]
    updates = [pkg(sibling, 10), pkg(sibling, 13, rom=False),
               pkg(sibling, 15, rom=False, diff=True), pkg(sibling, 0xffffffff, diff=True)]
    for order in itertools.permutations(updates):
        for split in (False, True):
            name = f'{sibling:x} {[k[2] for k in order]} split={split}'
            check(name, [addon(2000), *order, *base, addon(1)], split=split, programs=(None, 0, 1))

check('standalone with cross-generation DLC', [pkg(f.S2, 9), addon(1)], flags=p.STANDALONE)
check('loose base', [(0, f.S1, 0, {'romfs': {'a': b'a'}}, b''), pkg(f.S1, 4, rom=False)])
check('empty base', [(0, 0, 0, {}, b''), pkg(f.S1, 9)])
check('artifact-only base', [(0, 0, 0, {'romfs': {'.listing': b'nonempty', 'empty': b''}}, b''),
                             pkg(f.S1, 9)])
check('sparse family', [pkg(f.S1 + i) for i in (4095, 42, 3)], programs=(None, 42, 4095))
check('newest NACP wins', [pkg(f.S1), pkg(f.S1, 9, meta=f.program_nacp(aoc=f.S1 + 0x4000)),
                           pkg(f.S1, 2, meta=f.program_nacp())])
check('shifted NACP', [pkg(f.S1), pkg(f.S2, meta=f.shifted([(p.T_NACP, f.program_nacp()[8:])]))])
check('loose NACP', [pkg(f.S1), (0, f.S2, 0, {**f.version(tid=f.S2),
                                              'control.nacp': f.program_nacp()[8:]}, b'')])
check('sibling AOC precedence', [pkg(f.S1), pkg(f.S1 + 1, meta=f.program_nacp()),
                                 pkg(f.S1 + 1, 5, meta=f.program_nacp(aoc=f.S1 + 0x5000)),
                                 pkg(f.S1 + 1, 7, meta=f.program_nacp(aoc=f.S1 + 0x7000))],
      programs=(0, 1))
check('no such program', f.edition(), programs=(2, 4096), invalid=True)
for name, parts in [
    ('no base', [pkg(f.S1, 4)]),
    ('partial alone', [pkg(f.S1, 4, diff=True)]),
    ('missing code', [(0, f.S1, 0, {'romfs': {'x': b'x'}}, b'')]),
    ('ambiguous base', [(0, f.S1, 0, {'romfs': {'x': b'x'}}, b''), pkg(f.S1), pkg(f.S1 + 1)]),
    ('invalid NPDM', [(0, f.S1, 0, {'exefs': {'main.npdm': b'bad'}}, b'')]),
    ('foreign owner', [pkg(f.S1), pkg(f.S2)]),
    ('index collision', [pkg(f.S1), pkg(f.S2 - 1, meta=f.program_nacp())]),
    ('two bases', [pkg(f.S1), pkg(f.S1)]),
    ('repeated version', [pkg(f.S1), pkg(f.S1, 3), pkg(f.S1, 3)]),
    ('zero update', [pkg(f.S1), (1, f.S1, 0, f.version(tid=f.S1), b'')]),
    ('low DLC', [pkg(f.S1), addon(0)]),
    ('high DLC', [pkg(f.S1), addon(2001)]),
    ('duplicate DLC', [pkg(f.S1), addon(1), addon(1)]),
    ('no DLC data', [pkg(f.S1), (2, f.S1 + 0x1001, 0, {}, b'')]),
]:
    check(name, parts, split=True, invalid=True)

# An S2 standalone update with no NACP may take the application's icon,
# but its display name must never come from the S1 program. Supply the
# sibling explicitly because the absent NACP also omits its owner ID.
edition = Path('standalone edition.nup')
f.write_nup(edition, [pkg(f.S1, meta=f.META), pkg(f.S2, f.VER)], update_flags=p.STANDALONE)
with p.Nup(edition) as n:
    n.siblings = {1: (f.S2, None, {f.VER: n.packages[1]})}
    profile = {'programs': f'1={f.S2:016X}'}
    assert f.nsp.edition_control(Path('build'), f.S1, {'nup': n}, g=profile) is None
    out = Path('build/edition_control')
    assert not (out / 'control.nacp').exists()
    assert (out / 'icon.jpg').read_bytes() == b'\xff\xd8 icon'

# A sibling update missing its NACP can borrow the application's metadata
# only when its first base is empty. A full base contributes only its icon.
# Exercise the installed scan and edition selection together, with no
# second Python tree walk. Split inputs change the package numbering.
import tempfile
def no_walk(*args):
    raise AssertionError('repeated the base tree walk after selection')

for i in range(256):
    empty, split, reverse, rescan = (bool(i & bit) for bit in (1, 2, 4, 8))
    depth = i // 16 + 1
    nested = 'sub/' * depth
    contents = {'romfs': {nested + 'zero': b'', nested + '.listing': b'ignored'}}
    base = pkg(f.S1, meta=f.META)
    if empty:
        base = (p.BASE, 0, 0, contents, f.META)
        primary = pkg(f.S1, i + 1)
    else:
        base[3]['romfs'].update(contents['romfs'])
        primary = pkg(f.S1, i + 1, rom=False)
    group = [base, primary, pkg(f.S2, i + 2, meta=f.program_nacp()), pkg(f.S2, i + 3)]
    if reverse: group.reverse()
    paths = []
    for j, part in enumerate([[k] for k in group] if split else [group]):
        path = Path(f'edition {j}.nup')
        f.write_nup(path, part, update_flags=p.STANDALONE)
        paths.append(path)
    with p.Game(*paths) as game, tempfile.TemporaryDirectory(dir='.') as work:
        if rescan: p.scan(game, 1)
        app, *_ = p.scan(game, 0)
        if sys.argv[2] == 'installed':
            assert p.app_package(game)._feo_base_empty is empty
            for source in game.nups: source.tree_bytes = no_walk
        folder = f.nsp.edition_control(Path(work), app, {'nup': game}, g=profile)
        out = Path(work) / 'edition_control'
        assert (folder == out) == empty
        assert (out / 'icon.jpg').read_bytes() == b'\xff\xd8 icon'
        assert (out / 'control.nacp').is_file() == empty
        print(json.dumps(['edition fallback', i, bool(folder)]))

# No base means app_package chooses an update, whose nonempty status is
# deliberately not inferred from the selector's base-only classification.
f.write_nup(edition, [pkg(f.S1, 1, meta=f.META), pkg(f.S2, 1, meta=f.program_nacp()),
                      pkg(f.S2, 2)], update_flags=p.STANDALONE)
with p.Game(edition) as game, tempfile.TemporaryDirectory(dir='.') as work:
    app, *_ = p.scan(game, 0)
    assert not hasattr(p.app_package(game), '_feo_base_empty')
    assert f.nsp.edition_control(Path(work), app, {'nup': game}, g=profile) is None
    assert (Path(work) / 'edition_control/icon.jpg').read_bytes() == b'\xff\xd8 icon'

# Generate both fixtures before disabling the Python decoder. Rust checks
# compressed and raw records directly even when Python lacks zstd.
raw = Path('raw.nup')
f.write_nup(raw, [(0, f.S1, 0, {'romfs': {'a': b'raw'}}, b'')])
if sys.argv[2] == 'installed':
    p.zstd = None
for path, compressed in [(edition, True), (raw, False)]:
    with p.Nup(path) as n:
        assert any(entry[5] == 1 for entry in n.files) == compressed
        messages = []
        assert p.verify(n, say=messages.append) == 0 and not messages, messages
if sys.argv[2] == 'installed':
    assert commands == {'nup-scan', 'nup-control', 'nup-verify'}, commands
"#;

// Read the writer from the verified Git tree, independent of either
// runtime's installed file list and of edits to the engine worktree.
fn fixture() -> Result<String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let export = fs::read_to_string(manifest.join("src/export.rs"))?;
    let tree = export
        .lines()
        .find_map(|s| s.strip_prefix("const TREE: &str = \"")?.strip_suffix("\";"))
        .context("Missing engine tree pin")?;
    ensure!(
        tree.len() == 40 && tree.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid engine tree pin"
    );
    let blob = Command::new("/usr/bin/git")
        .current_dir(manifest.join("../engine"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args(["--no-replace-objects", "cat-file", "blob"])
        .arg(format!("{tree}:dm/tools/tests/test_nsp_nup.py"))
        .output()?;
    ensure!(blob.status.success(), "Cannot read pinned NUP fixture");
    let writer = String::from_utf8(blob.stdout)?;
    let anchor = "REPO = Path(__file__).resolve().parents[3]";
    ensure!(
        writer.matches(anchor).count() == 1,
        "Unexpected NUP fixture"
    );
    Ok(writer.replace(anchor, "REPO = Path(sys.argv[1])"))
}

fn trials(harness: &Harness, writer: &str, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    fs::write(work.path().join("test_nsp_nup.py"), writer)?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} NUP checks failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust NUP adapter"]
fn selection() -> Result<()> {
    let harness = Harness::load(&[(".feo-nup", "scripts/pack_nup.py")])?;
    let writer = fixture()?;
    let expected = trials(&harness, &writer, "reference")?;
    let actual = trials(&harness, &writer, "installed")?;
    let count = expected.lines().count();
    ensure!(
        count >= 200 && actual.lines().count() == count,
        "Incomplete selection trials"
    );
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "NUP selection differs from pinned engine");
    }
    println!("{count} NUP selection trials matched the pinned engine");
    println!(
        "Checked S2 metadata fallback and verified compressed and raw NUPs without Python zstd"
    );
    Ok(())
}
