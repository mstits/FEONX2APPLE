//! Compare the driver's module inventory and architecture errors without
//! installing, updating or removing anything in the user's interpreter.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import capstone, json, os, sys, textwrap
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1:3] == ['build-scheduler','python']
        calls.append(args[1][3])
sys.addaudithook(audit)

def checked(fn, expected):
    calls.clear()
    try: fn()
    except d.BuildError as e: return str(e)
    finally: assert calls == (expected if installed else []), (calls, expected)
    return 'OK'

if installed:
    def survey(): d.check_capstone(survey=True)
    assert checked(d.check_capstone, ['capstone']) == 'OK'
    with patch.object(capstone._cs, '_name', str(Path.cwd() / 'other.dylib')):
        assert 'Unexpected Capstone installation' in checked(d.check_capstone, ['capstone'])
else:
    # Extract the three pinned survey prerequisite statements, without the
    # profile, input or extraction logic surrounding them in the build.
    code = Path(d.__file__).read_text()
    start = code.index("        missing = [m for m in ('lz4.block', 'capstone') if not _importable(m)]")
    end = code.index('        check_capstone()', start) + len('        check_capstone()')
    block = compile(textwrap.dedent(code[start:end]), '<survey>', 'exec')
    def survey(): exec(block, vars(d))

all_names = ('lz4.block','capstone','fontTools','zbic','compression.zstd','backports.zstd')
env = dict(PATH=str(Path.cwd()/'empty'))
def full(): d.check_prereqs(env, Path('unused'), True)
for i in range(256):
    imports = []
    def available(name):
        imports.append(name)
        return bool(i & (1 << all_names.index(name)))
    d._importable = available
    version = (4,5,6,5)[i//64]
    exe = ['python3', 'two words', "owner\'s bin", 'ü+3.14'][i//64] + '-' + str(i)
    with patch.object(sys, 'executable', exe), patch.object(capstone, '__version__', f'{version}.0.{i}'), \
         patch.object(capstone, 'cs_version', return_value=(version,0,0)):
        a = checked(survey,['survey'])
        assert imports == ['lz4.block','capstone']
        imports.clear()
        b = checked(full,['build'])
        assert imports == list(all_names[:5 if i & 16 else 6])
        assert b != 'OK' and (a=='OK') == (i&3==3 and version==5)
        # Intel hosts are already rejected by apple_silicon() in the main
        # entry. The translated and arm64 paths differ in their diagnostics.
        arch = ('arm64','x86_64','x86_64','arm64')[i%4]
        translated = i%4 == 1
        def sysctl(args, **kw):
            assert args in (['sysctl','-n','sysctl.proc_translated'], ['sysctl','-n','hw.optional.arm64'])
            return SimpleNamespace(stdout='1\n' if translated else '')
        with patch.object(d.os,'uname',return_value=SimpleNamespace(machine=arch)), \
             patch.object(d.subprocess,'run',side_effect=sysctl) as probe:
            c = checked(d.check_native_python,['architecture'] if translated else [])
            if installed and arch == 'arm64': probe.assert_not_called()
        assert (c=='OK') != translated
        print(json.dumps([i,a,b,c]))
"#;

fn probe(h: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = h.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires setup and the pinned engine"]
fn tool_probe() -> Result<()> {
    let h = Harness::load(&[])?;
    let reference = probe(&h, "reference")?;
    let installed = probe(&h, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete probe"
    );
    for (i, (left, right)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(left, right, "Python dependency trial {i}");
    }
    println!("256 survey, full-build and interpreter checks matched, foreign Capstone refused");
    Ok(())
}
