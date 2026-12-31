//! Differential checks for build selection without opening a game package.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import collections, json, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(root / path) for path in ('scripts', 'dm/tools', 'dm/games')]
import build_ipa_from_nsp as d
import profile_guess
d.pg = profile_guess
d.PROG = Mock()
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = collections.Counter()
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['build-inputs']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls[args[1][2]] += 1
sys.addaudithook(audit)

def check(fn, *args):
    try: fn(*args)
    except d.Arm32Error as e: return str(e)
    return None

for i in range(224):
    folder = Path.cwd() / f'input ü {i}'
    logs = folder / 'logs'
    logs.mkdir(parents=True)
    versions = {}
    for j in range(3):
        ver = f'v{j}'
        v = versions[ver] = folder / ver
        code = v / 'ExeFS'
        code.mkdir(parents=True)
        a = (i + j) % 8
        if a:
            header = (b'BAD!' if a == 1 else b'META') + bytes(8) + bytes([(i + j) & 255])
            (code / 'main.npdm').write_bytes(header[:12] if a == 2 else header)
        if i % 5:
            text = [b'display version \r', b'display version  \t\n', b'line\nabc display version one\rmore',
                    b'display version \xff\r\ndisplay version second', b'display version  12.34  '][(i+j)%5]
            (logs / f'extract_{ver}.log').write_bytes(text)
    if i % 2: versions = dict(reversed(versions.items()))
    builds = {f'v{v}': {'display': f'1.{v}'} for v in range((i // 5) % 5)}
    arm32 = i % 9 == 0
    profile = SimpleNamespace(id='test', builds=lambda: builds,
                              get=lambda k, default: '32' if arm32 else default)
    before = calls['check']
    msg = check(d.check_versions_aarch64, versions, logs, profile, 'Synthetic game')
    if installed: assert calls['check'] == before + int(not arm32)
    one = check(d.check_aarch64, versions['v1'] / 'ExeFS', f'single {i}', ' (hint)')
    raw = folder / 'raw'
    raw.write_bytes(bytes(0x40) + bytes(range(i % 20)))
    if i % 13 == 0: raw.write_bytes(b'tiny')
    raw_id = d.build_id(raw)
    assert raw_id == raw.read_bytes()[0x40:0x50].hex()

    # A dump's newest update can have no code or an unregistered main.
    # Existing builds instead have all the extracted versions in updates.
    extracted = bool(i & 1)
    base, update = folder / 'base', folder / 'update'
    base_id, update_id = (i + 1).to_bytes(16, 'little').hex(), (i + 300).to_bytes(16, 'little').hex()
    for version, ident in ((base, base_id), (update, update_id)):
        code = version / ('ExeFS' if extracted else 'exefs')
        code.mkdir(parents=True)
        if version == base or i % 3: (code / 'main.npdm').write_bytes(b'META')
        if version == base or i % 3 or not extracted:
            (code / 'main').write_bytes(bytes(0x40) + bytes.fromhex(ident))
        (code / '.hidden').write_bytes(b'ignore')
        (code / 'nested').mkdir()
        (code / 'sdk').write_bytes(b'fixture')
    wanted = (base_id, update_id, 'absent')[(i // 3) % 3]
    profile.builds = lambda: {'v9': {'main':wanted}}
    seen = []
    def lookup(bid, skip):
        seen.append(bid)
        return profile if bid == wanted else None
    sys.modules['game'] = SimpleNamespace(by_build=lookup)
    fam = dict(base=None if extracted else base, dump=not extracted, extracted=extracted,
               updates=[(1, update)] + ([(0, base)] if extracted else []))
    before = calls['candidates']
    found = d.same_build(folder, 123, fam, None, root, {})
    if installed:
        assert calls['candidates'] == before + 1
        assert not (folder / '000000000000007B_survey').exists()
    if found: assert found[0] is profile
    src = folder / 'source'
    ex = src / 'exefs'
    ex.mkdir(parents=True)
    (ex / 'main').write_bytes(raw.read_bytes())
    (ex / 'sdk').write_bytes(b'synthetic')
    (ex / '.hidden').touch()
    (ex / 'nested').mkdir()
    if i % 4: (ex / 'main.npdm').write_bytes(b'META')
    dst = folder / 'staged' / 'ExeFS'
    d.code_modules({'dump':True}, src, dst)
    if i % 4:
        assert sorted(f.name for f in dst.iterdir()) == ['main', 'main.npdm', 'sdk']
        before = (dst / 'main').stat().st_ino
        d.code_modules({'dump':True}, src, dst)
        assert before == (dst / 'main').stat().st_ino
        (ex / 'sdk').write_bytes(b'new')
        d.code_modules({'dump':True}, src, dst)
        assert (dst / 'sdk').read_bytes() == b'new'
    else: assert not dst.exists()
    print(json.dumps([i, msg, one, raw_id, seen, found and found[1:]]))

if installed:
    assert calls['id'] == 224 and calls['modules'] >= 224
"#;

fn run(h: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = h.command(work.path(), PROBE, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} build input probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac build driver"]
fn build_inputs() -> Result<()> {
    let h = Harness::load(&[(".feo-dump", "scripts/pack_dump.py")])?;
    let reference = run(&h, "reference")?;
    let installed = run(&h, "installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Incomplete build input comparison"
    );
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b, "Build input comparison diverged");
    }
    println!("224 build ID, version architecture, alias lookup and ExeFS staging trials matched");
    Ok(())
}
