//! Differential checks of vertex pulling, the wide-line wrappers and the
//! entry filter also used by dmsh_pvm. Compare full MSL and reflection order.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, random, subprocess, sys
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(tools))
import dmsh_pull as pull
assert Path(pull.__file__) == tools / 'dmsh_pull.py'
assert (pull.SLOT, pull.WL_LINE) == (16, 15)
assert pull.FETCH == (tools / 'dmsh_pull.metal').read_text()

calls = []
if installed:
    invoke = pull._feo_shader
    def track(stage, action, **fields):
        assert stage == 'pull'
        calls.append(action)
        return invoke(stage, action, **fields)
    pull._feo_shader = track

def variant(msl):
    before = len(calls)
    pair = pull.variant(msl)
    assert isinstance(pair, tuple) and len(pair) == 2
    if installed: assert calls[before:] == ['variant']
    text, info = pair
    if text is None:
        assert isinstance(info, str)
    else:
        assert isinstance(info, dict) and info['slot'] == 16
        assert pull.FETCH in text and '[[stage_in]]' not in text and '[[attribute(' not in text
        assert 'main0_tf(' not in text and 'main0_gs(' not in text
        assert (pull.WL_MSL in text) == ('_wl(' in text)
    print(json.dumps(pair, separators=(',', ':')))
    return text, info

def shader(fields, outs, params, reverse=False, extra=''):
    lines = '\n'.join(f'    {t} {n} [[attribute({l})]];' for t, n, l in fields)
    head = ('#include <metal_stdlib>\nusing namespace metal;\n\nstruct main0_out\n{\n'
            + outs + '\n};\n\nstruct main0_in\n{\n' + lines + '\n};\n')
    entries = []
    for name, tail in zip(('main0', 'main0_z'), params):
        entries.append('\nvertex main0_out ' + name + '(main0_in in [[stage_in]]' + tail + ')\n{\n'
                       '    main0_out out = {};\n    if (in.m_0.x == 0) { return out; }\n'
                       '    out.pos = as_type<float4>(in.m_0);\n    return out;\n}\n')
    if reverse: entries.reverse()
    return head + extra + ''.join(entries)

position = '    float4 pos [[position, invariant]];'
colors = ('    float4 c [[user(locn0)]];\n    float4 flat_c [[user(locn1), flat]];\n'
          '    float dist [[clip_distance]] [2];\n' + position)
mixed = shader([('float4','m_0',0),('int4','m_1_0',16),('uint4','m_1_1',31)], colors,
               ['', ', uint v [[vertex_id]], uint ii [[instance_id]], uint b [[base_instance]]'])
metal, info = variant(mixed)
assert info['inputs'] == [0,16,31] and info['entry_z_wl'] == 'main0_z_wl'
assert 'r.flat_c =' not in metal and 'r.dist[i] = mix(' in metal
if installed:
    Path('pull.metal').write_text(metal)
    subprocess.run(['xcrun','-sdk','macosx','metal','-c','-fpreserve-invariance',
                    'pull.metal','-o','pull.air'], check=True)
    assert Path('pull.air').stat().st_size

rng = random.Random(216)
outputs = [position, colors, position + '\n    half2 h;\n    uint count;',
           position + '\n    float3 q [3];', position + '\n    strange format *p;',
           '    float4 pos;', position + '\n    uint3 a [[user(locn2)]] [7];']
options = ['uint v [[vertex_id]]', 'uint i [[instance_id]]', 'uint b [[base_instance]]',
           'uint base [[base_vertex]]', 'constant float4& u [[buffer(0)]]',
           'array<texture2d<float>, 2> t [[texture(0)]], sampler s [[sampler(0)]]',
           'uint view [[amplification_id]]', 'uint unsupported']
def tail(mask):
    choices = [p for k,p in enumerate(options) if mask & (1<<k)]
    rng.shuffle(choices)
    return ''.join(', ' + p for p in choices)

for i in range(256):
    locs = rng.sample(range(32), 1+i%32)
    fields = [(rng.choice(('float4','uint4','int4')), 'm_0' if j==0 else f'm_{j}_{i}', slot)
              for j,slot in enumerate(locs)]
    params = [tail(i)]
    if i%3: params.append(tail((i*17+3)%256))
    extra = '\nvertex void main0_tf()\n{\n    if (false)\n    {\n    }\n}\n' if i%2 else ''
    sample = shader(fields, outputs[i%len(outputs)], params, i%5 == 0, extra)
    if i%4: sample += '\nvertex void main0_gs()\n{\n    return;\n}\n'
    text, info = variant(sample)
    assert text and info['inputs'] == locs

    # Exercise dmsh_pvm's direct call with varying keep lists, malformed
    # final functions and trailing newline choices.
    keep = rng.sample(['main0','main0_z','main0_tf','main0_gs'], i%5)
    if i%7 == 0: sample += '\nvertex void truncated()\n{\n'
    if i%3 == 0: sample = sample.rstrip()
    before = len(calls)
    result = pull._drop_entries(sample, tuple(keep))
    if installed: assert calls[before:] == ['drop_entries']
    assert isinstance(result, str)
    print(json.dumps(result))

for bad in ('', '[[buffer(16)]]', mixed + '[[buffer(16)]]',
            mixed.replace('attribute(31)', 'attribute(32)'),
            mixed.replace('attribute(16)', 'attribute(99999999999999999999999)'),
            mixed.replace('float4 m_0', '🟡'*80),
            mixed.replace('float4 m_0', 'float2 m_0'),
            mixed.replace('attribute(0)', 'attribute(32)').replace('m_1_0', 'not_an_input'),
            mixed.replace('main0(', 'other('),
            mixed.replace('main0_in in', 'main0_in arg'),
            mixed.replace('main0_out main0(', 'main0_out main0 ('),
            mixed.replace('using namespace metal;', ''),
            mixed.split('    return out;')[0],
            mixed.rstrip(), mixed.replace('struct main0_in', 'struct main1_in'),
            mixed.replace('\n','\r\n')):
    assert variant(bad)[0] is None
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} pulling trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires pinned shader tools, the installed Rust adapter and Xcode Metal"]
fn vertex_pulling() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-pull", "dm/gfx/tools/dmsh_pull.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    for result in [&reference, &actual] {
        ensure!(result.lines().count() == 529, "Incomplete pulling trials");
    }
    for (i, (expected, observed)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(observed, expected, "Vertex pulling case {i}");
    }
    println!("273 vertex pulling variants and 256 entry filters matched, Mac Metal compile passed");
    Ok(())
}
