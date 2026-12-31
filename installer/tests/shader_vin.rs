//! Compare shadow input declarations, both entry points, attribute order
//! and refusal diagnostics against the pinned vertex translator.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, random, subprocess, sys
from pathlib import Path

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
tools = root / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_vin as vin
assert Path(vin.__file__) == tools / 'dmsh_vin.py'
assert (vin.SLOT0, vin.SLOT_END) == (16, 31)

calls = 0
if installed:
    invoke = vin._feo_shader
    def count(*args, **kwargs):
        global calls
        calls += 1
        assert args == ('vin', 'variant')
        return invoke(*args, **kwargs)
    vin._feo_shader = count

def source(members, body, second=True, feedback=False):
    decls = '\n'.join(f'    {t} {name} [[attribute({slot})]];' for t, name, slot in members)
    msl = ('#include <metal_stdlib>\nusing namespace metal;\n'
           'struct main0_out { float4 p [[position]]; };\n'
           'struct main0_in\n{\n' + decls + '\n};\n')
    for entry in (['main0', 'main0_z'] if second else ['main0']):
        msl += ('\nvertex main0_out ' + entry + '(main0_in in [[stage_in]], uint id [[vertex_id]])\n{\n'
                '    main0_out out = {};\n' + body + '    return out;\n}\n')
    if feedback:
        msl += '\nvertex void main0_tf(main0_in in [[stage_in]])\n{\n    int i = as_type<int>(in.m_0.x);\n}\n'
    return msl

def check(msl):
    before = calls
    pair = vin.variant(msl)
    assert isinstance(pair, tuple) and len(pair) == 2 and calls == before + int(installed)
    text, shadows = pair
    if text is not None:
        assert 'main0_tf' not in text and shadows
        slots = [v for row in shadows for k, v in row.items() if k != 'location']
        assert len(set(slots)) == len(slots) and all(0 <= s <= 30 for s in slots)
    else:
        assert isinstance(shadows, str)
    print(json.dumps(pair, separators=(',', ':')))
    return text

# Check a real pair of Mac entry points, with signed, unsigned and bit-cast inputs.
mixed = source([('uint4','m_1',1), ('float4','m_2',2), ('int4','m_3',16)],
               '    uint4 a = as_type<uint4>(in.m_2);\n'
               '    out.p = float4(in.m_1 + a + uint4(in.m_3));\n', True, True)
metal = check(mixed)
if installed:
    Path('shadow.metal').write_text(metal)
    subprocess.run(['xcrun', '-sdk', 'macosx', 'metal', '-c', 'shadow.metal', '-o', 'shadow.air'], check=True)
    assert Path('shadow.air').stat().st_size

rng = random.Random(119)
for i in range(320):
    locs = rng.sample(range(31), 1 + i % 31)
    fields = [(rng.choice(('float4','uint4','int4')),f'm_{j}_{i}',v) for j,v in enumerate(locs)]
    fields[0] = ('float4','m_0',locs[0])
    use = ['    int a = as_type<int>(in.m_0.x);\n',
           '    float t = in.m_0.x;\n    int a = as_type<int>( t);\n',
           '    uint4 a = as_type<uint4>(as_type<int4>(in.m_0));\n',
           '    int a = as_type<int>(in.m_00.x);\n',
           '    float4 t = in.m_0;\n    uint a = as_type<uint>(t.y);\n',
           '    out.p = in.m_0;\n'][i % 6]
    sample = source(fields,use,i % 2,i % 3 == 0)
    check(sample)

# The min/max tie breaker uses signed-zero bit tests. An unrelated predicate
# with otherwise identical syntax must not suppress a real cast.
for i in range(32):
    one = '    int _1 = as_type<int>(in.m_0.x) << 1;\n    bool _2 = _1 == 0;\n'
    two = ('    int _1 = as_type<int>(in.m_0.x) | as_type<int>(in.m_0.y);\n'
           '    int _2 = _1 << 1;\n    bool _3 = _2 == 0;\n')
    if i & 2: two += '    float _4 = precise::min(in.m_0.x, in.m_0.y);\n'
    if i & 4: two += '    int _5 = as_type<int>(in.m_0.x) & as_type<int>(in.m_0.y);\n'
    if i & 8: two += '    int _6 = _3 ? as_type<int>(in.m_0.x) : _5;\n'
    body = one if i & 1 else two
    if i & 16: body = body.replace('== 0;', '== 1;')
    check(source([('float4', 'm_0', 0)], body))

for sample in ('', '[[stage_in]]', mixed.replace('main0(', 'other('),
               mixed.replace('attribute(1)', 'attribute(31)'),
               mixed.replace('uint4 m_1', '🟡' * 80),
               mixed.replace('uint4 m_1', 'uint2 m_1'),
               source([('float4','m_0',0)], '', False, True)):
    check(sample)
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} shadow vertex trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires pinned shader tools, the installed Rust adapter and Xcode Metal"]
fn shadow_vertex_inputs() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-vin", "dm/gfx/tools/dmsh_vin.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    for result in [&reference, &actual] {
        ensure!(
            result.lines().count() == 360,
            "Incomplete vertex comparison"
        );
    }
    for (i, (expected, observed)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(observed, expected, "Shadow vertex case {i}");
    }
    println!("360 shadow vertex input variants matched and a mixed-input library compiled for Mac");
    Ok(())
}
