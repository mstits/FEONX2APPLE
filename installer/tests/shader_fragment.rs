// SPDX-License-Identifier: MIT
//! Check reflected argument IDs, nested sample rewrites and depth correction
//! against the pinned shader worker. No Metal compiler or GPU is needed.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, json, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0,str(tools))
import dmsh_rewrite as rw
assert Path(rw.__file__) == tools / 'dmsh_rewrite.py'
installed = sys.argv[2] == 'installed'
calls = collections.Counter()
if installed:
    original = rw._feo_shader
    def audit(stage, action, **fields):
        assert stage == 'fragment'
        calls[action] += 1
        return original(stage,action,**fields)
    rw._feo_shader = audit

def border(i):
    size = 35 if i % 23 == 0 else 1 + i % 5
    names = [f's_{i}_{k}' for k in range(size)]
    kind = ('texture2d<float>', 'texture2d<float, access::sample>', 'texture3d<int>',
            'depth2d<float>', 'texturecube<float>', 'texture2d<uint>')[i % 6]
    members = [f'    {kind} source [[id(0)]];', '    texture2d<float> nested [[id(1)]];']
    members += [f'    sampler {name} [[id({k + 3})]];' for k,name in enumerate(names)]
    members.append(f'    array<texture2d<float>, {i+2}> bank [[id({size+4}), raster_order_group({i})]];')
    rows = '\n'.join(members)
    src = ('// λ generated\nusing namespace metal;\nstruct spvDescriptorSetBuffer0\n{\n' +
           rows + ('\n' if i%2 else '') + '};\n')
    def sample(tex, name, coord):
        return f'spvDescriptorSet0.{tex}.sample(spvDescriptorSet0.{name}, {coord}, level(1.0))'
    arg = 'float2(0.0)'
    if i%3 == 0: arg = sample('nested', names[-1], arg) + '.xy'
    for name in reversed(names):
        src += sample('source',name,arg)+';\n'
    src += sample('nested','nonexistent',arg)+';\n'
    src += 'spvDescriptorSet0.source.sample_compare(spvDescriptorSet0.s0, a, b);\n'
    if i%7 == 0: src = src.replace('using namespace metal;\n','')
    if i%11 == 0: src = src.replace('spvDescriptorSetBuffer0','other')
    return rw.border_emu(src)

def depth(i):
    a = 100 + i*11
    r = [f'_{a+k}' for k in range(9)]
    pos = 'float4 gl_FragCoord [[position]]'
    if i%9 == 0: pos = 'float4 other [[position]]'
    if i%2 == 0:
        header = 'fragment main0_out main0(' + pos + ')'
    else:
        header = 'static __attribute__((always_inline)) main0_out dm_body_main0(' + pos.replace(' [[position]]','') + ')'
    op = ('>','<=','==','!=','<','>=')[i%6]
    read = ('read', 'sample', 'sample_compare', 'gather')[i%4]
    x = f'    const float {r[0]} = t.{read}(coord).x;'
    z = f'    float {r[1]} = gl_FragCoord.z;'
    y = f'    float {r[2]} = another.read(p).y;'
    k = f'    float {r[3]} = gl_FragCoord.z;'
    parts = ([x, y, z, k], [z, x, y, k], ['    {', x, '    }', y, z, k],
             [x, '    {', y, z, '    }', k], [x, z, k, y])[i%5]
    lhs, rhs = (r[4],r[5]) if i%3 else (r[5],r[4])
    parts += [f'    float {r[4]} = {r[0]} + {r[2]};', f'    float {r[5]} = {r[1]} + {r[3]};',
              f'    bool {r[6]} = {lhs} {op} {rhs};',
              f'    float {r[7]} = {r[4]} + {r[5]};', f'    bool {r[8]} = {r[7]} < {r[5]};']
    src = '// μ\nusing namespace metal;\n'+header+'\n{\n'+'\n'.join(parts)+'\n}\n'
    if i%13 == 0: src = src.replace('main0(', 'other(')
    return rw.frag_z_snap(src)

for i in range(320):
    print(json.dumps([border(i),depth(i)],separators=(',',':')))
assert rw.border_emu('float x;') == 'float x;'
assert rw.frag_z_snap('float x;') == ('float x;',0)
if installed: assert calls == {'border_emu':320,'frag_z_snap':320},calls
"#;

fn run(h: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let output = h.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} fragment passes failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_fragment() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rewrite", "dm/gfx/tools/dmsh_rewrite.py"),
    ])?;
    let expected = run(&h, "reference")?;
    let actual = run(&h, "installed")?;
    ensure!(
        expected.lines().count() == 320 && actual.lines().count() == 320,
        "Missing fragment cases"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(a, b, "Fragment rewrite differs in round {i}");
    }
    println!("320 border colour and 320 fragment depth rewrites matched");
    Ok(())
}
