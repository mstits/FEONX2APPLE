//! Compare the installed geometry passes with the pinned translator. No title,
//! prebuilt libraries or device required. All shaders are synthetic.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CHECKS: &str = r#"
from pathlib import Path
import hashlib, json, struct, sys
root = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(root))
import dmsh_geometry as g
assert Path(g.__file__) == root / 'dmsh_geometry.py'
installed = sys.argv[2] == 'installed'
if installed: assert callable(g._feo_shader)

def check(fn, *args):
    try: value = fn(*args)
    except ValueError as e: return ['error', str(e)]
    if isinstance(value, dict): return list(value.items())
    if isinstance(value, str): return hashlib.sha256(value.encode()).hexdigest()
    return value

def kernel(i):
    # The output mask depends on one component of the input. A scalar array
    # and a second word supply an otherwise dead store. Atomics must survive.
    stride = 128 + i % 41
    lines = ['device Input* vertex_output [[id(0)]];',
             'device Output* geometry_vb_output [[id(1)]];',
             'kernel void main0(uint _1) {',
             '    spvUnsafeArray<float, 144> _2;',
             '    int _3 = _1 * 144;',
             '    int _4 = _3 + %d;' % ((i * 17) % 144),
             '    float _5 = (*spvDescriptorSet0.vertex_output)._m0[_4];',
             '    int _6 = _1 * 144;',
             '    float _7 = (*spvDescriptorSet0.vertex_output)._m0[_6];',
             '    _2[1] = _7;', '    _2[5] = _5;',
             '    int _8 = _1 * %d;' % stride, '    int _9 = _8 + 5;',
             '    float _10 = _2[5];', '    float _11 = _2[1];',
             '    (*spvDescriptorSet0.geometry_vb_output)._m0[_9] = _10;',
             '    (*spvDescriptorSet0.geometry_vb_output)._m0[_8] = _11;',
             '    uint _12 = atomic_load(_20);',
             '    uint _13 = _12;', '}']
    if i & 1: lines.insert(-1, '    consume(_7);')
    if i & 2: lines.insert(-1, '    consume(_2[_1]);')
    if i & 4: lines.insert(-1, '    consume(_2[1]);')
    if i & 8: lines.insert(-1, '    float _14 = simd_sum(_7);')
    return '\n'.join(lines), stride

def flatten(i):
    words = [0x07230203, 0x10000, 0, i + 20, 0]
    for k in range(1, 1 + i % 8):
        bindings = [[0x40047, k, 33, i * k], [0x40047, k, 34, (k+i) % 3]]
        if k & 1: bindings.reverse()
        for b in bindings: words.extend(b)
        words.extend([0x20001, k])
    if i % 11 == 0: words.extend([0x40047, 12, 34, 2])
    if i % 11 == 1: words.extend([0x40047, 1, 34, 3])
    if i % 11 == 2: words.append(0)
    if i % 11 == 3: words.extend([0x50000, 9])
    data = struct.pack('<%dI' % len(words), *words)
    dst = Path('working ü.spv')
    dst.write_bytes(data)
    status = check(g.flatten_sets, dst)
    if status is not None: assert dst.read_bytes() == data
    return status, dst.read_bytes().hex()

for i in range(256):
    fields = ['float4 p%d [[position%s]];' % (i, ', invariant' if i & 1 else ''),
              '%s4 color%d [[user(locn%d)]];' % (['int','uint','float'][i % 3], i, i % 32)]
    if i & 2: fields.append('float size [[point_size]];')
    if i & 4: fields.append('int layer [[render_target_array_index]];')
    if i & 8: fields.append('uint viewport [[viewport_array_index]];')
    if i & 16: fields.append('float distances[%d] [[clip_distance]];' % (1 + i % 8))
    if i & 32: fields.append('float clips [[clip_distance]] [%d];' % (1 + i % 8))
    if i & 64: fields.append('float clip [[user(clip2)]];')
    ids = ['', 'uint v [[vertex_id]]', 'uint dm_vid [[vertex_id]]',
           'uint inst [[instance_id]], uint vid [[vertex_id]]'][i % 4]
    shader = 'struct main0_out {\n%s\n};\nvertex main0_out main0(%s) {\nmain0_out out = {};\n' % ('\n'.join(fields), ids)
    store = 'spvArrayCopyFromStackToStack(gl_ViewportMask, as_type<int>(bits%d)%s);' % (i, '.elements' if i & 8 else '')
    tail = ('if (cond) { return out; }\n' if i & 128 else '') + 'return out;\n}\n'
    mask = shader + store + '\n' + tail
    table = 'texture_buffer<float> trb_data [[id(4)]]; float f(texture_buffer<float> trb_data) {\n'
    table += 'return trb_data.read(uint(idx(%d))).x + spvDescriptorSet0.trb_data.read(0).x; }' % i
    hdr = struct.pack('<5I', (i & 1) << 24, 0, (i % 17) << 24, [1,6,7,8][(i//2) % 4] << 24, (9*i) % 4096)
    src, stride = kernel(i)
    result = [i, check(g.output_layout, hdr, i % 6), check(g.passthrough, hdr[:i % 21]),
              check(g.reader, mask), check(g.output_words, shader), check(g.capture, shader+tail),
              check(g.capture_input, src), check(g.topology_pointer, table),
              check(g.lean, src, stride), flatten(i)]
    if i % 4 == 0:
        for bad in [mask.replace('as_type<int>', 'int'), mask.replace('return out;', 'return;'),
                    mask[:-3], mask + store, mask.replace('position', 'foo')]:
            result.append(check(g.reader, bad))
        for bad in [shader, shader+tail.replace('return out;', 'return;'),
                    shader.replace('locn0', 'locn32')+tail, shader.replace('position','unknown')+tail]:
            result.append(check(g.capture, bad))
        result.extend([check(g.topology_pointer, table.replace('.x', '.y')),
                       check(g.capture_input, src+src),
                       check(g.lean, src.replace('_3 + ', '_3 - '), stride),
                       check(g.lean, src.replace('_3 + ', '_3 + +'), stride),
                       check(g.lean, src.replace('_8 + 5', '_8 + 6'), stride),
                       check(g.lean, src.replace('_3 + ', '_3 + _1 + '), stride),
                       check(g.lean, src.replace('_5;', '_3;'), stride)])
    print(json.dumps(result, separators=(',', ':'), ensure_ascii=True))
if installed:
    link = Path('redirect.spv')
    target = Path('working ü.spv')
    data = target.read_bytes()
    link.symlink_to(target)
    try: g.flatten_sets(link)
    except ValueError: pass
    else: raise AssertionError('accepted redirected SPIR-V file')
    assert link.is_symlink() and target.read_bytes() == data
"#;

#[test]
#[ignore = "requires the pinned checkout and installed Rust geometry translator"]
fn geometry() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-geometry", "dm/gfx/tools/dmsh_geometry.py"),
    ])?;
    let run = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let output = harness.command(dir.path(), CHECKS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} geometry check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete geometry trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Different geometry translation at trial {i}");
    }
    println!("256 geometry shader transformations, capture maps and SPIR-V binding sets matched");
    Ok(())
}
