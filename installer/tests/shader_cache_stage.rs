//! Run the worker's compiler setup, persisted fingerprint, stage identity
//! and atomic reflection writer with synthetic inputs and stand-in tools.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, hashlib, json, os, sys, threading
from pathlib import Path
from types import SimpleNamespace

root = Path(sys.argv[1])
tools = root / 'dm/gfx/tools'
sys.path[:0] = [str(tools), str(root / 'dm/tools')]
installed = sys.argv[2] == 'installed'
if installed:
    import dmsh_mtlcache
    from dmsh_abi import _feo_shader as bridge
    calls = collections.Counter()
    def _feo_shader(stage, action, **fields):
        assert stage == 'cache_stage'
        calls[action] += 1
        return bridge(stage, action, **fields)
    _feo_shader.mtlcache = bridge.mtlcache
else:
    dmsh_mtlcache = SimpleNamespace()

source = (tools / 'dmsh_build.py').read_text()
ast.parse(source)
def block(start, end):
    pos = source.index(start)
    return compile(source[pos:source.index(end, pos)], 'dmsh_build.py', 'exec')
metal = block('def xcrun_out(' if installed else 'MAC_RECORD = ', 'class SourceOutputs:')
identity = block('STAGE = ', 'STAGE_DIR:')
exec(block('def atomic_json(', 'def source_without_rule_bodies('))
exec(block('def tool_fingerprint(', '# The profile keys'))
SPIRV_CROSS = 'fake-cross'
lock = Path('tool.lock')
dmsh_chain = SimpleNamespace(LOCK=lock, options=lambda:f'option {i}\0', xlate_source_sha=lambda:f'sha-{i}')

def run(args, **options):
    trace.append([args, options])
    if args == [SPIRV_CROSS, '--version']:
        return SimpleNamespace(stdout=f'cross {i}\n', stderr='warning λ\n' if i%3 else '')
    assert args[:3] == ['xcrun','-sdk','macosx'] and not SOURCE_ONLY
    value = {'metal':'metal', '--show-sdk-path':'SDK', 'metallib':'linker'}[args[-1]]
    return SimpleNamespace(stdout=f'  /tools λ/{i}/{value} \n')
subprocess = SimpleNamespace(run=run)
dmsh_pch = SimpleNamespace(compile=lambda *args:trace.append(args), spawn_run=lambda args, **kw:trace.append([args,kw]))
def compiler(sdk):
    trace.append(sdk)
    return '' if i%17 == 0 else f'{sdk} {i}\nSDK version\0'
dmsh_mtlcache.compiler_id = compiler

for i in range(256):
    trace = []
    SOURCE_ONLY = i%5 == 0
    IOSOUT = 'phone' if i%2 and not SOURCE_ONLY else None
    ios_metal = SimpleNamespace(RECORD=f'phone flags {i}')
    dmsh_chain.MAC_METAL = ['xcrun', '-sdk', 'macosx', 'metal'] + ['-c', '-O1', f'-DID={i}'][:i%4]
    XC = ['--msl', f'value {i}', "quoted'λ", 'space\\'][:i%5]
    lock.write_bytes(f'lock\r\n{i}\n'.encode())
    exec(metal)
    if not SOURCE_ONLY: mac_compile('input.metal', 'air space/λ', 'out.metallib')
    fingerprint = tool_fingerprint()
    out = f'/synthetic/worker-{i}/./dir/../cache λ/b-{i}'
    exec(identity)
    path = f'reflection space/{i%9}/file-λ.json'
    value = {'shader': i, 'float': (i+1)*1e-9, 'nested':[True, None, 'λ😀\n', 2**(40+i%80)]}
    atomic_json(path, {'replace':i})
    atomic_json(path, value)
    data = Path(path).read_bytes()
    assert json.loads(data) == value and not list(Path(path).parent.glob('*.tmp-*'))
    print(json.dumps([MAC_RECORD, MAC_RUN, MAC_LINK, METAL_DEPTH, METAL_FP, fingerprint, STAGE,
                      trace, data.hex()],separators=(',',':')))
if installed:
    assert calls == dict(metal=256, fingerprint=256, id=256), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let output = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} shader stage probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_cache_stage() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
        (".feo-shader-mtlcache", "dm/gfx/tools/dmsh_mtlcache.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 256 && actual.lines().count() == 256,
        "Incomplete shader staging comparison"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(a == b, "Shader staging mismatch in round {i}");
    }
    Ok(())
}
