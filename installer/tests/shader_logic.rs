//! Compare synthetic fragment outputs and entry wrappers with the pinned shader tool.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import hashlib, json, sys
from pathlib import Path
root, mode = Path(sys.argv[1]), sys.argv[2]
tools = root / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_logic as logic
import dmsh_side as side
assert Path(logic.__file__) == tools / 'dmsh_logic.py'
seen = set()
if mode == 'installed':
    bridge = logic._feo_shader
    def audited(module, action, **fields):
        assert module == 'logic'
        seen.add(action)
        return bridge(module, action, **fields)
    logic._feo_shader = audited

def normalized(item):
    if item is None: return None
    assert isinstance(item, tuple) and isinstance(item[-1], set)
    return [*item[:-1], sorted(item[-1])]

for i in range(320):
    n = i % 8
    t = ['uint', 'float'][i // 4 % 2] + ['', '2', '3', '4'][i % 4]
    body = [f'    {t} c{i} [[color({n})]];']
    if i & 8:
        body.append(f'    uint3 bits [[color({n}), function_constant(dm_use_{i})]];')
        body.append(f'    int4 signedOut [[color({n})]];')
    if i & 16:
        body.append(f'    float2 first [[color(0), function_constant(dual)]];')
    if i & 32:
        body.extend(['    float4 depth [[depth(any)]];', '    uint4 skipped [[color(4), index(1)]];'])
    if i % 13 == 0: body = ['    half4 skipped [[color(0)]];']
    if i % 17 == 0: body = []
    if i % 19 == 0: body.append('    uint4 extra [[color(03)]];')
    if i % 23 == 0: body.append('    float2 tést [[color(5), function_constant(dm_lfb_ok)]];')
    members = ('\r\n' if i & 64 else '\n').join(body)
    gate = [None, 'dm_lo', '', 'gate2'][i // 8 % 4]
    p = normalized(logic.parts(members, 'r' + str(i), gate))
    c = logic.constants([n, 7 - n, n] if i % 5 else [])
    attr = '[[ early_fragment_tests ]]\n' if i & 128 else ''
    out = f'Output{i}'
    args = ['', 'float4 pos [[position]]',
            'float4 pos [[position]], constant uint& count [[buffer(3)]]'][i % 3]
    src = (f'struct {out}_other {{}};\nstruct {out}\n{{\n{members}\n}};\n'
           f'{attr}fragment {out} main0({args})\n{{\n    return {{}};\n}}\n')
    e = side.entry(src, 'main0')
    wrapped = normalized(logic.entry(src, e))
    assert logic.entry(src, dict(e, name='main0_u')) is None
    assert logic.entry(src, dict(e, ret='absent')) is None
    probes = [src, src + f' [[buffer({logic.dmsh_abi.LOGIC_BUFFER})]]',
              src + f' [[color({n})]] \n,', '[[color(1)]] )', '[[color(1)]];']
    rejected = [logic.refused(s) for s in probes]
    print(json.dumps([i, p, c, wrapped, rejected], ensure_ascii=True))
print(hashlib.sha256(logic.HELPER.encode()).hexdigest())
if mode == 'installed':
    assert seen == {'refused', 'constants', 'parts', 'entry'}, seen
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} logic comparison failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_logic() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-logic", "dm/gfx/tools/dmsh_logic.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 321 && actual.lines().count() == 321,
        "Incomplete logic shader comparison"
    );
    for (case, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(a, b, "Fragment logic differs at case {case}");
    }
    println!("320 fragment logic transformations and the shared Metal helper matched");
    Ok(())
}
