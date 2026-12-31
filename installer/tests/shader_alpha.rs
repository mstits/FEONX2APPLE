//! Synthetic fragment sources exercise the pinned and installed alpha passes.
//! The comparison does not depend on a title, GPU, or external shader compiler.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, hashlib, json, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi, dmsh_alpha as alpha, dmsh_side
assert Path(alpha.__file__) == tools / 'dmsh_alpha.py'
installed = sys.argv[2] == 'installed'
if installed:
    bridge = alpha._feo_shader
    calls = collections.Counter()
    def audit(port, action, **fields):
        assert port == 'alpha'
        calls[action] += 1
        return bridge(port, action, **fields)
    alpha._feo_shader = audit

def trial(i):
    # Keep both entry signatures and the declaration syntax variable.
    case = i % 16
    slot = dmsh_abi.ALPHA_BUFFER
    field = f'colour_{i}'
    ty = ['float4', 'half4', 'int4', 'uint4'][case % 4]
    attr = '[[early_fragment_tests]] ' if i & 16 else ''
    params = ['float4 pos [[position]]', 'uint id [[sample_id]]'][:(i // 3) % 3]
    index = ', index(0)' if i & 32 else ''
    spec = f', function_constant(emit_{i})' if case in (4, 5, 6, 7, 9) else ''
    tag = f'[[color(0){index}{spec}]]'
    members = [f'{ty} {field} {tag};']
    if case in (4, 5):
        members.append(f'uint4 u [[color(0), function_constant(bits_{i})]];')
        members.append(f'int4 s [[color(0), function_constant(signed_{i})]];')
    elif case == 6:
        members.append('half4 default_c [[color(0)]];')
    elif case == 7:
        members.append('float4 other [[color(1)]];')
    elif case == 8:
        members.append('half4 second [[color(0)]];')
    elif case == 10:
        members = [f'float3 {field} [[color(0)]];']
    elif case == 11:
        members = [f'float4 {field} [[color(0), index(1)]];']
    elif case == 12:
        members = [f'float4 {field} [[color(2)]];']
    elif case == 13:
        members = [f'float4\n \t{field}\n   {tag};']
    elif case == 14:
        members = []
    ret = 'typed_out' if case == 15 else 'main0_out'
    if i & 64: params.append(f'constant float& sample [[buffer({slot})]]')
    if i & 128: params.append(f'constant float& delta [[buffer({slot-1})]]')
    lines = ['struct main0_out_extra { float4 ignored [[color(0)]]; };',
             f'struct {ret} {{', *('    ' + member for member in members), '};',
             f'{attr}fragment {ret} shader_{i}(' + ', '.join(params) + ')',
             '{ return {}; }']
    source = '\n'.join(lines)
    entry, = dmsh_side.entries(source)
    colours = alpha._colour0(source, ret)
    assert all(isinstance(row, tuple) for row in colours)
    return [colours, alpha.refused(source), alpha.test(source, 'result_' + str(i)),
            alpha.entry(source, entry), hashlib.sha256(alpha.HELPER.encode()).hexdigest()]

for i in range(256):
    print(json.dumps(trial(i), separators=(',', ':')))
if installed:
    assert all(calls[op] >= 256 for op in ('colour0', 'refused', 'test', 'entry')), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} alpha translation failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_alpha() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-alpha", "dm/gfx/tools/dmsh_alpha.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete fragment alpha comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Fragment alpha output differs in case {i}");
    }
    println!("256 fragment alpha eligibility, typed test and entry point comparisons passed");
    Ok(())
}
