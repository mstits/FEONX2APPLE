//! Probe the Mac prerequisites with synthetic command-line tools. No Xcode,
//! developer downloads, translator binaries or user environment are required.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, os, sys
from pathlib import Path
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0,str(root/'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root/'scripts/build_ipa_from_nsp.py'

calls = 0
def audit(event,args):
    global calls
    if event == 'subprocess.Popen' and args[1][1:2] == ['build-scheduler']:
        assert installed and Path(args[0]) == root/'dm/mac/feo-pack'
        calls += 1
sys.addaudithook(audit)
def checked(f,*args):
    before = calls
    try: f(*args)
    except d.BuildError as exc:
        return str(exc).replace(str(Path.cwd()), '<scratch>')
    finally:
        assert calls == before + int(installed), f.__name__
    return 'OK'

def executable(path, body):
    path.write_text('#!/bin/sh\n' + body + '\n')
    path.chmod(0o755)

d._importable = lambda _: True
d.check_capstone = lambda: None
d.own_compilers.MIN_SDK_VERSION = '27.0'
d.own_compilers.MIN_XCODE_VERSION = '27.2'
d.own_compilers.XCODE_VERSION = '27.3'
fake = Path.cwd()/'fake tools'
fake.mkdir()
executable(fake/'xcrun', '''
echo "$*" >>"$TRACE"
case "$*" in
    "--sdk macosx --show-sdk-version") echo "$SDK"; exit "$SDK_RESULT" ;;
    "-sdk macosx metal --version") [ "$METAL" = 0 ] && exit 0 ;;
    "--kill-cache -sdk macosx metal --version") [ "$METAL" = 1 ] && exit 0 ;;
    *) exit 99 ;;
esac
echo "first" >&2
echo "no compiler" >&2
exit 12
''')
xlate = fake/'dmsh_xlate'
executable(xlate, '''
echo "$* $MARK" >>"$TRACE"
case "$XLATE" in
    0) echo fixture ;;
    1) echo "first diagnostic" >&2; echo ignored >&2; exit 2 ;;
    2) echo '  ' ;;
    3) echo 'output only'; exit 1 ;;
    4) exec /bin/sleep 1 ;;
esac
''')
cross = fake.parent/'spirv_cross_bin'/'spirv-cross'
cross.parent.mkdir()
executable(cross, 'exit 0')
for name in ('xcodebuild','make','zstd','glslangValidator','custom-cross'):
    (fake/name).symlink_to(cross)

trace = Path.cwd()/'trace'
for i in range(224):
    source = {'DM_SAVE_SYNC':'/cloud', 'DM_SAVE_SYNC_CHOICE':'cloud','OTHER':str(i)}
    if i & 1: source['PATH'] = 'caller name' if i & 2 else ''
    if i & 4: source['J'] = '' if i & 8 else str(i+1)
    d.TOOL_PATHS = ['first space', 'last'] if i & 16 else []
    original = source.copy()
    env = d.tool_env(source)
    assert source == original and env['DM_SAVE_SYNC'] == '0' and 'DM_SAVE_SYNC_CHOICE' not in env
    if installed:
        scheduled = d.tool_env(source, schedule=True)
        assert (scheduled['J'] == source['J'] if 'J' in source else int(scheduled['J']) > 0)
        assert scheduled == dict(env,J=scheduled['J'])
    actual = dict(PATH=str(fake), HOME=str(Path.cwd()), TRACE=str(trace), MARK=str(i),
                  SDK='27.'+str(i%9), SDK_RESULT='0', METAL='0', XLATE='0')
    choice = i % 14
    if choice == 1: actual['SDK'] = ' 26.3.8 beta'
    if choice == 2: actual.update(SDK_RESULT='2',SDK='23.0')
    if choice == 3: actual.update(SDK='unreadable',METAL='1')
    if choice == 4: actual['METAL'] = '2'
    if choice in (5,6,7): actual['XLATE'] = str(choice-4)
    if choice == 8: actual['SPIRV_CROSS'] = 'custom-cross'
    if choice == 9: actual['SPIRV_CROSS'] = 'missing-cross'
    if choice == 10: actual['SPIRV_CROSS'] = str(fake)
    if choice == 11: actual['PATH'] = str(Path.cwd()/'absent')
    if choice == 12: actual['METAL'] = '1'
    sdk = [f'{i}.2.3', f' {i%30}beta', '', '27.', '26.003', 'unknown', None][i%7]
    result = checked(d.check_sdk_version,actual,'macosx',sdk)
    trace.write_text('')
    status = checked(d.check_prereqs,actual,xlate if choice!=13 else fake/'absent',True)
    assert (status=='OK') == (choice in (0,2,3,8,12)), (i,status)
    print(json.dumps([i,env,result,status,trace.read_text().splitlines()],sort_keys=True))

d.FIRST_START_S = .05
actual['XLATE'] = '4'
assert 'does not start' in checked(d.check_translator,xlate,actual)
"#;

fn probe(h: &Harness, mode: &str) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    let out = h.command(scratch.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} preflight failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned checkout and installed Mac driver"]
fn build_scheduler() -> Result<()> {
    let h = Harness::load(&[])?;
    let reference = probe(&h, "reference")?;
    let installed = probe(&h, "installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Incomplete preflight comparison"
    );
    for (n, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Preflight case {n}");
    }
    println!(
        "224 Mac tool environments, worker defaults, prerequisite checks and probe orders matched"
    );
    Ok(())
}
