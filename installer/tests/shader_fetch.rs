//! Synthetic framebuffer fetch comparison with the pinned Python pass.
//! Compare complete Metal sources by digest and reflection in insertion order.
mod support;

use anyhow::{Result, ensure};
use support::Harness;

const CHECKS: &str = r#"
from pathlib import Path
import hashlib, json, sys
root = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(root))
import dmsh_abi as abi, dmsh_fetch as fetch, dmsh_side as side
assert Path(fetch.__file__) == root / 'dmsh_fetch.py'
if sys.argv[2] == 'installed': assert callable(fetch._feo_shader)

def vertex(i):
    head = ('struct main0_out {\n    float4 m_3 [[user(locn%d)]];\n'
            '    float4 m_4 [[user(locn%d)]];\n};\n' % (i % 12, 20 + i % 12))
    x = ['(_1 + _3) / 2', 'fma(0.5f, _1, _3 * 0.5)', '(_3 + _1) * 5.0e-1f',
         '0.5 * (_1 - -_3)', '((_1 + _3) / (4-2))', '_1 * _3', '_1 / 0', '_1 * unknown'][i % 8]
    y = ['(_3 - _2) * 0.5', 'fma(-_2, 0.5, _3 / 2)', '0.5 * (_3 + _2)', '(-_2 + _3) / 2.0f'][(i // 8) % 4]
    pos = '    out.gl_Position = float4(_1, _2, 0, _3);'
    if i & 32:
        pos = '    out.gl_Position.x = _1;\n    out.gl_Position.y = _2;\n    out.gl_Position.w = _3;'
    body = ['    main0_out out = {};', pos, '    float _66 = '+x+';', '    float _77 = '+y+';',
            '    out.m_3 = float4(_66, _77, 0.0, _3);',
            '    out.m_4.x = (out.gl_Position.w + out.gl_Position.x) * 0.5;',
            '    out.m_4.y = fma(-out.gl_Position.y, 0.5f, out.gl_Position.w / 2);',
            '    out.m_4.w = out.gl_Position.w;', '    return out;']
    def entry(name, lines):
        return '\nvertex main0_out '+name+'()\n{\n'+'\n'.join(lines)+'\n}\n'
    source = head + entry('main0', body)
    extra = ['if (test)\n    {\n    out.m_4.w = _3;\n    }', '_66 = _1;', 'return out;',
             'if (test) _77 = _1;', 'out.gl_Position.x = _1;', 'in._66 = 0;', 'out.m_3.x = _99;',
             'out.m_4.x = out.gl_Position.x / 2;', 'out.m_4 = float4(_1);'][i % 9]
    body.insert(-1, '    '+extra)
    return [fetch.screen_varyings(source), fetch.screen_varyings(source+entry('main0_z',body))]

def sample(member, uv, border):
    arg = f'select({uv}, float2(0.0), isnan({uv}))'
    base = f'spvDescriptorSet0.{member}'
    call = f'{base}.sample({base}Smplr, {arg})'
    if border:
        call = f'dm_bs({call}, spvDescriptorSet0.{abi.BORDER_MEMBER}, 7u, {base}, {base}Smplr{abi.BORDER_TWIN}, {arg})'
    return call

def fragment(i):
    count = 34 if i % 23 == 0 else 1 + i % 4
    names = ['sampler_%d' % k for k in range(count)]
    bindings = [dict(kind=abi.KIND_TEX, msl_name=name, reg=5+k) for k, name in enumerate(names)]
    bindings.extend([{}, dict(kind=abi.KIND_TEX, reg=None), dict(kind='other', msl_name=names[0], reg=20)])
    source = '// positions π\nusing namespace metal;\nstruct descriptors {\n'
    source += ''.join('    texture2d<float> %s [[id(%d)]];\n' % (name, k) for k, name in enumerate(names))
    source += '};\nstruct main0_in {\n    float4 m_2 [[user(locn%d)]];\n};\n' % (i % 32)
    source += 'struct main0_out {\n'
    for k in range(1 + i % 8):
        source += '    %s m_%d [[color(%d)]];\n' % (['half4','float4','uint4'][(k+i)%3], k, k)
    source += '};\n'
    params = '' if i & 8 else 'main0_in in [[stage_in]], constant descriptors& spvDescriptorSet0 [[buffer(0)]]'
    if i & 16: source += '[[early_fragment_tests]]\n'
    source += 'fragment main0_out main0('+params+')\n{\n'
    bank = 3 + i % 7
    u = f'(*spvDescriptorSet0.fp_c{bank})._m0[{i}].z'
    v = f'(*spvDescriptorSet0.fp_c{bank+1})._m0[{i+1}].w'
    lines = ['main0_out out = {};', 'float _1 = in.m_2.x;', 'float _2 = in.m_2.y;', 'float _3 = in.m_2.w;',
             'float _4 = 1.0 / _3;', 'float _5 = _4 * _1;', 'float _6 = _2 / _3;',
             'float _7 = gl_FragCoord.x;', 'float _8 = gl_FragCoord.y;',
             'float _9 = (*spvDescriptorSet0.support_buffer)._m5[0].x;', 'float _10 = _7 / _9;',
             f'float _11 = {u} * _10;', f'float _12 = _8 * {v};', 'float _13 = _11 + 0.25;',
             'float2 _20 = float2(_1, _2);', 'float2 _21 = float2(_5, _6);', 'float2 _22 = float2(_11, _12);',
             'float2 _23 = float2(_13, _12);', 'float2 _24 = gl_FragCoord.xy;', 'float2 _25 = float2(1.0);',
             'if (test)', '{', '_25 = saturate(_24);', '}', 'float2 _26 = float2(0.5);',
             'bool _30 = _7 * _8 > 1.0;', 'float2 _27 = _30 ? float2(1.0) : float2(0.0);']
    if i % 11 == 2: lines.append('_5 = 9.0;')
    if i % 13 == 3: lines.append('_25 = float2(1.0);')
    if i % 17 == 4: lines.append('_11 = 0.5;')
    for k,name in enumerate(names):
        uv = '_%d'%(20+(i+k)%8)
        if count > 32: uv = '_20' if k < 31 else ['_23','_22','_21'][k-31]
        call = sample(name,uv,(i+k) & 1)
        lines.append('float4 _%d = %s;' % (200+k,call))
        if i & 4: lines.append('consume('+call+');')
    if i & 32: lines.append('consume(spvDescriptorSet0.sampler_0.read(0));')
    lines.append('return out;')
    body = '{\n' + ''.join('    '+line+'\n' for line in lines) + '}'
    source += body[2:]+'\n'
    if i & 64:
        source = side.shared_body(source)
        source += 'void other() { consume(dm_body_main0(call(x, y))); }\n'
    return source, bindings, sorted(fetch._screen_uv_vars(body))

def result(source, bindings, force):
    out, info = fetch.fold(source, bindings, force)
    if out is None: return [None, info]
    assert 'fragment main0_out_f main0_f(' in out and len(info['calls']) <= 32
    return [hashlib.sha256(out.encode()).hexdigest(),info]

for i in range(256):
    src, bindings, uv = fragment(i)
    trial = [i, vertex(i), uv, result(src, bindings, False), result(src, bindings, True)]
    # Declared textures and matching sampler names, all-or-nothing border
    # corrections, and refusal when output metadata is ambiguous.
    a,b = [('using namespace metal;', ''), ('struct main0_out ', 'struct other '),
           ('[[color(0)]]','[[depth(any)]]'), ('texture2d<float>', 'texture2d<int>'),
           ('sampler_0Smplr','badSmplr'), ('isnan(_', 'isnan(_0'),
           (abi.BORDER_TWIN+', select', '_bad, select'), (' main0(', ' missed(')][(i//3)%8]
    trial.append(result(src.replace(a,b), bindings, True))
    trial.append(fetch._once(['_9 = 0;', 'π_9 = 0;', 'a._9 = 0; _9 = 1;', '_9 = 0; _9 = 1;'][i%4], '_9'))
    print(json.dumps(trial, separators=(',',':')))
"#;

#[test]
#[ignore = "requires the pinned and installed shader chain"]
fn shader_fetch() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-fetch", "dm/gfx/tools/dmsh_fetch.py"),
    ])?;
    let run = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let output = harness.command(dir.path(), CHECKS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} framebuffer fetch failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete framebuffer fetch trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Framebuffer fetch mismatch at trial {i}");
    }
    println!("256 screen proofs and 768 framebuffer fetch variants matched");
    Ok(())
}
