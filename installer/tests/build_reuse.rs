//! Synthetic ExeFS header and registered-profile comparisons. The probe never
//! invokes the extraction, executable rewriting, host or shader tools.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, sys
from pathlib import Path
from types import SimpleNamespace
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as driver
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'

calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen' and args[1][1:2] == ['build-reuse']:
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        calls += 1
sys.addaudithook(audit)

def profile(title, builds):
    return SimpleNamespace(id=f'{title:016X}', title_id=title, builds=lambda: builds,
        dir=Path('profiles') / f'{title:016X}', words=lambda _: ['main', 'sdk'])

def header(path, bid):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b'NSO0' + bytes(60) + bytes.fromhex(bid))

said = []
driver.say = said.append
patched = Path('reports 雪')
patched.mkdir()
dirs = {v: Path('versions') / v for v in ('v0', 'v1', 'v2', 'v3')}

for i in range(256):
    def bid(n): return f'{i * 16 + n:032x}'
    older = dict(display='first', main=bid(0), sdk=bid(1))
    newer = dict(display='second', main=bid(2), sdk=bid(3), extra=bid(4))
    builds = {'v0':older, 'v1':newer, 'v2':dict(newer, display='same code')}
    if i & 64: builds = dict(reversed(builds.items()))
    reg = profile(0x100, builds)
    for tag, row in builds.items():
        for name, value in row.items():
            if name == 'display': continue
            if name == 'main' and i & 1: value = bid(5)
            if name == 'sdk' and i & 2: value = bid(6)
            if name == 'extra' and i & 4: value = value[:8]
            header(dirs[tag] / 'ExeFS' / name, value)
    before = calls
    if installed:
        bad = driver.build_mismatch(dirs, list(dirs), reg, batch=True)
        assert calls == before + 1
    else:
        bad = [f'{v}: {x}' for v in dirs for x in driver.build_mismatch(dirs[v], v, reg)]
    assert bad[-1] == 'v3: v3 has no build row'
    single = driver.build_mismatch(dirs['v1'], 'v1', reg)
    assert all('v1: ' + msg in bad for msg in single)

    got = dict(newer)
    # Cover unloaded imports, extra or missing dependencies, mixtures of
    # individually registered modules, empty rows and entirely unknown builds.
    if i & 1: del got['extra']
    if i & 2: got['main'] = older['main']
    if i & 4: got['sdk'] = bid(8)
    if i & 8: got['extra'] = bid(9)
    if i % 9 == 0: got.pop('sdk', None)
    if i % 11 == 0: got = dict(display='label only')
    if i % 13 == 0: got = dict(older)
    tag = ('v0','v1','v2','v3')[(i // 16) % 4]
    packed = profile(0x101 if i & 32 else 0x100, {} if i % 17 == 0 else {tag:got})
    matches = driver.build_modules_match(got, newer, ['main', 'sdk'])

    rows = ['# ignored', '', 'patch\ttoo\tshort', 'patch\ttoo\tmany\tfields\tx']
    if i & 1: rows.append(f'registered\t{bid(4)}\tfirst\t{i}')
    if i & 2: rows.append('patch\tname with \'quote\t-\tno candidate')
    if i & 4: rows.append('patch\tother\t0x10\tverified')
    if i & 8: rows.append('sdk\told\t-\tmissing')
    if i & 16: rows.append('sdk\tnew\t0x20\tverified')
    if i & 32: rows.append('registered\tshort\tsecond\t42')
    (patched / 'sdk.match.tsv').write_bytes(('\r', '\n','\r\n','\u2028')[i % 4].join(rows).encode())
    (patched / 'extra.match.tsv').write_text('patch\tother\t-\tno candidate\n')
    said.clear()
    before = calls
    driver.report_profile_status(packed, reg, tag, 'synthetic reason', bool(i & 128),
                                 'Mac app', patched)
    assert calls == before + int(installed)
    profile_log = said.copy()
    said.clear()
    driver.report_fix_coverage(patched, ['sdk','main','extra'], reg)
    print(json.dumps([i, bad, single, matches, profile_log, said]))

# Invalid input must never be classified as a reusable extraction.
(dirs['v1'] / 'ExeFS/main').unlink()
try: driver.build_mismatch(dirs['v1'], 'v1', reg)
except (OSError, driver.BuildError): pass
else: raise AssertionError('missing registered module was accepted')
if installed:
    for name in ('../outside', '/absolute', '.', 'a/b'):
        try: driver.report_fix_coverage(patched, [name], reg)
        except driver.BuildError: pass
        else: raise AssertionError('unsafe report path')
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} build profile comparison failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned checkout and installed build-reuse adapter"]
fn build_reuse() -> Result<()> {
    let harness = Harness::load(&[])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete profile comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Module comparison differs at case {i}");
    }
    println!("256 ordered build checks, alias decisions and module coverage reports matched");
    Ok(())
}
