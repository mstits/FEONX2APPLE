//! Compare the exact raster metadata emitted by the pinned MSL reflector
//! with the installed in-process Rust passes, including field order.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, random, struct, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_reflect as r
assert Path(r.__file__) == tools / 'dmsh_reflect.py'
installed = sys.argv[2] == 'installed'
calls = []
if installed:
    invoke = r._feo_shader
    def count(stage, action, **fields):
        assert stage == 'reflect'
        calls.append(action)
        return invoke(stage, action, **fields)
    r._feo_shader = count

def emit(*values):
    print(json.dumps(values, separators=(',', ':'), allow_nan=False))

def check(src, c1=b''):
    calls.clear()
    bits = r.fullscreen_tri_info(src, c1)
    assert isinstance(bits, tuple)
    assert r.fullscreen_tri(src, c1) == bits[0]
    pos = r.pos_expr(src)
    facts = r.raster_facts('vs', src, c1)
    assert facts.get('fs_tri', 0) == bits[0] and facts.get('fs_tri_z_ubo') == bits[1]
    assert facts.get('pos_expr') == pos
    if installed: assert calls == ['triangle', 'triangle', 'position', 'vs']
    emit(bits, pos, facts)
    return facts

remap = 'out.gl_Position.z = fma(out.gl_Position.z, 0.5, out.gl_Position.w * 0.5);'
def vs(body, attr='', arg='uint gl_VertexIndex [[vertex_id]]', outputs=''):
    return (attr + '\nstruct main0_out { float4 gl_Position [[position]]; ' + outputs +
            ' };\nvertex main0_out main0(' + arg + ')\n{\n    main0_out out = {};\n' +
            '\n'.join('    ' + s for s in body) + '\n    return out;\n}\n')

def cb(bank, vec, lane):
    return f'(*spvDescriptorSet0.vp_c{bank})._m0[{vec}]{lane}'

rng = random.Random(25153)
assert r.raster_facts('cs', 'discard_fragment()') == {}
for i in range(256):
    # Both winding orders, varying w, depth mappings, missing or invalid table data.
    w = rng.choice((0.25, 0.5, 1., 2., 8.))
    side = 3. if i % 7 else 1.
    pts = [(-1.,-1.),(side,-1.),(-1.,side)]
    if i & 1: pts.reverse()
    raw = [component for x,y in pts for component in (x*w, y*w, w*0.25, w)]
    if i % 17 == 0: raw[i % 12] = float('inf')
    data = struct.pack('<12f', *raw)
    if i % 11 == 0: data = data[:i%48]
    z = [cb(3+i%16, i*13, '.z'), '-0.5', '0.0', '1.0', cb(2,1,'.x'),
         cb(18, 4095, '[3]'), cb(3,4096,'[0]'), 'as_type<float>(0x0)'][i%8]
    table = ['float _v = as_type<float>(int(gl_VertexIndex));',
             'uint _idx = uint(as_type<int>(_v) << 4) >> 4u;',
             'float _depth = ' + z + ';']
    for k,c in enumerate('xyzw'):
        s = '_depth' if c == 'z' else cb(1,'_idx', '.'+c if i%3 else f'[{k}u & 3u]')
        table.append(f'out.gl_Position.{c} = {s};')
    check(vs(table + ([remap] if i & 2 else [])), data)

    # Scalar vertex_id evaluation, arithmetic, bitcasts and branch invalidation.
    index = ['gl_VertexIndex', '~(~gl_VertexIndex)', 'as_type<uint>(as_type<float>(gl_VertexIndex))',
             'gl_VertexIndex - 4294967295u - 1u', 'gl_VertexIndex ^ 3u ^ 3u',
             'gl_VertexIndex | 0u', 'gl_VertexIndex * 4u / 4u', 'uint(int(gl_VertexIndex))'][i%8]
    body = ['uint _id = ' + index + ';',
            'float _x = float((_id << 33u) & 2u);', 'float _y = float(_id & 2u);',
            'out.gl_Position.x = fma(_x, 2.0, -1.0);', 'out.gl_Position.y = (_y * 2.0) - 1.0;',
            'out.gl_Position.z = ' + rng.choice(['-1.0', '0.0', '1.0', '2.0', cb(0,100,'.x')]) + ';',
            'out.gl_Position.w = 1.0;']
    if i & 8: body.append(remap)
    if i & 16: body += ['if (test) {', 'out.gl_Position.x += 1.0;', '}']
    if i % 19 == 0: body.append('out.gl_Position.y = 1.0 / 0.0;')
    if i % 23 == 0: body.append('out.gl_Position.z = as_type<float>(2139095040u);')
    if i % 29 == 0: body.append('out.gl_Position.x = 2.0;')
    if i % 31 == 0: body.append('float clip_distance = 1.0;')
    check(vs(body))

    # Single-attribute RPN, constant folding, stack and instruction bounds.
    loc = rng.randrange(16)
    attr = f'struct main0_in {{ float4 pos [[attribute({loc})]]; float2 uv [[attribute({(loc+1)%16})]]; }};'
    arg = 'main0_in in [[stage_in]]'
    expr = ['in.pos.x', '-(-in.pos.x)', 'in.pos.x * (1.0 + 0.0f)', '0.0 + in.pos.x',
            'fma(in.pos.x, _scale, -0.25f)', 'in.pos.x - in.uv.y', '-(in.pos.x + in.pos.w)',
            'in.pos.x / 2.0', ' + '.join(['in.pos.x']*(i%11+1)),
            'in.pos.x * (0.3f - 0.1f)', 'in.pos.x + ' + cb(4,4095,'[3]')][i%11]
    body = ['const float _scale = ' + cb(3+i%16,i,'.x') + ';', 'float _p = ' + expr + ';']
    if i%17 == 0: body += ['if (test) { _p = 0.0; }']
    body += ['out.gl_Position.x = _p;', 'out.gl_Position.y = in.pos.y;',
             'out.gl_Position.z = 0.5;', 'out.gl_Position.w = 1.0;']
    if i & 1: body += [remap]
    if i % 13 == 0: body += ['out.gl_Position.z = 1.0e39;']
    check(vs(body,attr,arg))

    # Pass-through positions, direct UV and affine UV with distinct uniform operands.
    outputs = 'float2 m_1 [[user(locn12)]]; float2 m_5 [[user(locn3)]];'
    body = [f'float _{c} = in.pos.{c};' for c in 'xyzw']
    body += [f'out.gl_Position.{c} = _{c};' for c in 'xyz']
    body += ['out.gl_Position.w = ' + ('_w;' if i&1 else '1.0;')]
    for c in 'xy':
        scale = cb(2 if i%9==0 else 3+loc, i, '.'+c)
        offset = cb(4, i+7, '.z')
        body += [f'float _u{c} = in.uv.{c};',f'out.m_1.{c} = _u{c};',
                 f'float _a{c} = fma(_u{c}, {scale}, {offset});', f'out.m_5.{c} = _a{c};']
    if i%4 == 1: body += ['out.m_1.y = _ux;']
    if i%7 == 1: body += ['out.gl_Position.y = _x;']
    if i%15 == 1: body += ['if (cond) { _x = _y; }']
    check(vs(body,attr,arg,outputs))

    # Feed the same varying through the raster and framebuffer fetch passes.
    # An overwrite after the projection must invalidate its screen proof.
    output = f'float4 m_9 [[user(locn{loc})]];'
    projected = ['out.gl_Position = float4(_1, _2, 0, _3);',
                 'out.m_9.x = (_1 + _3) * 0.5;',
                 'out.m_9.y = (_3 - _2) * 0.5;',
                 'out.m_9.w = _3;']
    if i & 1: projected.append('out.m_9.w = _2;')
    calls.clear()
    screen = r.raster_facts('vs', vs(projected, outputs=output))['screen']
    assert screen == ([] if i & 1 else [loc])
    if installed: assert calls == ['vs']

    # Depth-bias eligibility requires a single register definition or a nonzero literal.
    name = [f'_{i}', '1.0', '-0.0','0.35e-1'][i%4]
    body = [f'float _{i} = 2.0;', f'out.gl_Position.z = {name};', f'out.gl_Position.w = {name};']
    if i & 4: body += [remap]
    if i & 8: body += [f'_{i} = 4.0;']
    if i & 16: body += ['out.gl_Position.xy = 2.0;']
    if i & 32: body += ['if (a) b = 3;']
    calls.clear()
    far = r.far_plane('\n'.join(body))
    assert type(far) is bool and (not installed or calls == ['far'])
    f = check(vs(body,attr,arg))
    assert far == bool(f.get('far'))

    # Color write classes, dual source outputs and early tests.
    fields = []
    for n in rng.sample(range(8), i % 9):
        ty = rng.choice(('float4','half2','int','uint4','bool'))
        ext = ', index(1)' if (i+n)%5==0 else ''
        fields.append(f'    {ty} c{n} [[color({n}){ext}]];')
    if i&1: fields.append('    uint mask [[sample_mask]];')
    if i&2: fields.append('    float z [[depth(any)]];')
    ps = 'struct main0_out {\n' + '\n'.join(fields) + '\n};\n'
    if i&4: ps += '[[ early_fragment_tests ]] '
    ps += 'fragment main0_out main0(' + ('uint p [[primitive_id]]' if i&8 else '') + ') {\n'
    if i&16: ps += '    discard_fragment();\n'
    calls.clear()
    emit(r.raster_facts('ps',ps+'}\n'))
    if installed: assert calls == ['ps']

    # Driver indices are bounded only for single-assignment integer inputs.
    expr = ['_2','_1 & 3u','_1 | 8u','_1 ^ 23u','_1*_1','_1 << 1',
            '_1 >> 1u','(_1+1568u) >> 4u','0x61 + _1','_1 / 2',
            '_1 - 1','unknown','int(as_type<uint>(_0))','_1 << 33u',
            '_1 + 2147483647','_1 >> _2', '1u + 3u * 2u',
            '(_1 >> 2u) & 3u', 'int(_1) + (4u - 3u)'][i%19]
    source = ('float _0 = as_type<float>(gl_SampleID);\n'
              'uint _1 = as_type<uint>(_0);\n'
              'int _2 = int((_1 + 1568u) >> 4);\n')
    if i%5==1: source += '_1 = 123u;\n'
    if i%7==2: source += 'int _1 = 0;\n'
    if i%11==3: source += '_0 = 1.0;\n'
    if i%13==4: source += 'uint _2 = _2;\n'
    for bank in (0,2):
        for value in (expr, str(i), str((i*17)%153)+'u', '_2'):
            source += f'float4 v = (*spvDescriptorSet0.fp_c{bank})._m0[{value}];\n'
    if i&1: source += 'float4 t = (*spvDescriptorSet0.fp_c0)._m0[99];\n'
    calls.clear()
    bounds = r.index_range(source, expr)
    assert bounds is None or isinstance(bounds,tuple)
    reads = r.drv_reads(source)
    emit(bounds,reads,[r.unfillable(reads,k) for k in ('vs','ps','ts','ms','cs','gs')])
    if installed: assert calls == ['index','driver'] + ['unfillable']*6
"#;

#[test]
#[ignore = "requires setup and the pinned shader chain"]
fn raster_reflection() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-ryu-resources", "dm/gfx/tools/dmsh_reflect.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} raster trials failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256 * 7,
            "Incomplete {mode} raster trials"
        );
        Ok(rows)
    };
    let original = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (expected, observed)) in original.lines().zip(actual.lines()).enumerate() {
        assert_eq!(observed, expected, "Raster reflection case {i}");
    }
    println!("1,792 vertex, fragment and driver cases matched the pinned reflector");
    Ok(())
}
