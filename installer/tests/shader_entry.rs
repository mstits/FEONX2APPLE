//! Compare complete generated Metal entries and diagnostics, with no title,
//! GPU or external shader compiler. Also audit calls into the installed pass.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, hashlib, json, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi as abi, dmsh_entry as e
assert Path(e.__file__) == tools / 'dmsh_entry.py'
installed = sys.argv[2] == 'installed'
if installed:
    calls = collections.Counter()
    bridge = e._feo_shader
    def audit(stage, action, **fields):
        assert stage == 'entry'
        calls[action] += 1
        return bridge(stage, action, **fields)
    e._feo_shader = audit

def digest(value):
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode()).hexdigest()

def outcome(fn, *args):
    try: return fn(*args)
    except (ValueError, SystemExit) as error: return [type(error).__name__, str(error)]

def vertex(i):
    attr = f'a{i}'
    temp = f'_{i}'
    name = f'm_{i}'
    comp = 'xyzw'[i % 4]
    access = ['write', 'read_write', 'read', 'write_extra'][i % 4]
    params = ['main0_in in [[stage_in]]', 'uint gl_InstanceIndex [[instance_id]]',
              'constant C& c [[buffer(2)]]']
    if i & 8: params.append('uint gl_BaseInstance [[base_instance]]')
    outputs = ['float4 gl_Position [[position]];', 'float gl_PointSize [[point_size]];',
               f'float4 {name} [[user(locn{i % 14})]];', 'float4 other [[user(locn15)]];']
    if i % 5 == 0: outputs.append('uint gl_Layer [[render_target_array_index]];')
    lines = [f'struct C {{ texture2d<float, access::{access}> image [[id(1)]]; }};',
             'struct main0_in', '{', f'    float4 {attr} [[attribute({i % 8})]];',
             f'    float4 {attr}x [[attribute(09)]];', '};',
             'struct main0_out', '{', *['    ' + x for x in outputs], '};',
             'vertex main0_out main0(' + ', '.join(params) + ')', '{',
             '    main0_out out = {};', '    out.gl_PointSize = 1.0;',
             f'    uint n = as_type<uint>(in.{attr}x.y);',
             f'    float {temp} = in.{attr}.{comp};']
    if i & 1: lines.append(f'    out.other.x = {temp};')
    if i & 2: lines.append(f'    int index = as_type<int>({temp});')
    if i & 4: lines.append(f'    n += as_type<uint>(in.{attr}.x);')
    if i & 8: lines.append(f'    out.other.y = {temp} + 1.0;')
    if i & 16: lines.append('    adjust(out.gl_Position, out.gl_PointSize);')
    if i & 32: lines.append('    if (n) { return out; }')
    if i & 64: lines.append('    out.other.z = ' + e.VP_BASE_INSTANCE + ';')
    if i & 128: lines.append(f'    out.{name}.{comp} = as_type<float>(gl_InstanceIndex);')
    lines.extend(['    return out;', '}', ''])
    src = '\n'.join(lines)
    initialized = e.vs_init(src)
    layered = e.vs_layer(initialized)
    base = e.vs_base_instance(layered)
    pair = e.vs_depth(base)
    assert isinstance(pair, tuple)
    single, full = pair
    expanded = e.vs_layer_entry(full)
    assert isinstance(expanded, tuple)
    binds = [{'rw': False}, {}, {'rw': i % 7 == 0}]
    return [e.vs_writes(src, binds), e.int_inputs(src), initialized, layered, base,
            e.layer_out(single), e.layer_out(expanded[0]), pair, expanded, e.vs_discard(base),
            e.drop_point_size(full), e.vs_layer_entry('prefix', full),
            e.vs_layer_entry(single), outcome(e.vs_depth, 'kernel void main0() {}'),
            outcome(e.drop_point_size, 'f(out.gl_PointSize)'), outcome(e.vs_discard, '')]

def viewport(i):
    case = i % 32
    length = i // 32 + 3
    index = length if case == 10 else length - 1
    word = f'(*d.data).cells[0x{index:x}u].' + 'xyzw'[(i // 3) % 4]
    values = ['1', '-1u', '0XffU', 'int(uint(63))', 'as_type<int>(mask)', word,
              'as_type<uint>(' + word + ')', 'vid', 'mask + 1u', 'int(in.a.x)',
              word, word, word, word.replace('0x', 'vid + 0x'), 'mask', '0 /* λ */']
    value = values[case] if case < len(values) else 'uint(mask)'
    pointer = 'device' if case == 11 else 'constant'
    space = 'device' if case == 12 else 'constant'
    scalar = 'device' if case == 14 else 'constant'
    params = f'{space} D& d [[buffer(0)]], {scalar} uint& mask [[buffer(1)]], uint vid [[vertex_id]]'
    pos = 'position, invariant' if i & 32 else 'position'
    prefix = f'''struct Words {{ float4 cells[{length}]; }};
struct D {{ {pointer} Words* data [[id(1)]]; }};
struct main0_out {{ float4 pos{i} [[{pos}]]; }};
// gl_ViewportMask[0] = bad; λ
vertex main0_out main0({params}) {{
    main0_out out = {{}};
    /* }} "return out;" */
'''
    store = 'gl_ViewportMask[0u] = ' + value + ';'
    after = '    if (vid == 0u) { return out; }\n    return out;\n}'
    if case == 16: store = ''
    if case == 17: store += '\n' + store
    if case == 18: store = 'if (vid) { ' + store + ' }'
    if case == 19: store = 'if (vid) /* ; */\n    ' + store
    if case == 20: store = 'if (vid) return out;\n    ' + store
    if case == 21: store = store.replace('0u', '1')
    if case == 22: after = '}'
    if case == 23: after = after[:-1]
    if case == 24: prefix = prefix.replace('position', 'other')
    if case == 25: prefix += 'int dm_vertex_viewport_mask;\n'
    if case == 26: store = 'if (vid) { f(); }\n    ' + store
    if case == 27: store = 'char *s = "gl_ViewportMask";\n    ' + store
    if case == 28: store = store.replace('[0u]', '[ 0 ]')
    if case == 29: store = '/* gl_ViewportMask */ ' + store
    if case == 30: after = '    // return out;\n' + after
    if case == 31: prefix = prefix.replace('main0(', 'main1(')
    src = prefix + '    ' + store + '\n' + after
    result = outcome(e.vs_viewport_mask, src)
    assert isinstance(result, tuple) or result[0] == 'ValueError'
    return [e._viewport_uniform(src, params, value), result, e.vs_viewport_mask('no mask')]

def fragment(i):
    case = i % 16
    width = ['4', '3', '2', ''][(i // 16) % 4]
    kind = ['float', 'int', 'uint'][i % 3]
    params = ['main0_in in [[stage_in]]', 'uint id [[sample_id]]'][:(i // 2) % 3]
    members = [f'{kind}{width} c{i} [[color(0)]];', f'float{width} second [[color(1)]];']
    if i & 16: members += ['uint2 high [[color(7)]];', 'int fourth [[color(3)]];']
    if i & 32: members.append('uint coverage [[sample_mask]];')
    if i & 64: members.append('float z [[depth(' + ['any','less','greater'][i % 3] + ')]];')
    if case == 1: members[0] = 'half4 first [[color(0)]];'
    if case == 2: members[1] = 'half2 second [[color(1)]];'
    if case == 3: members[1] = 'int2 second [[color(1)]];'
    if case == 4: members.append('half4 extra [[color(2)]];')
    if case == 5: members[0] = 'float4 first [[color(0), index(1)]];'
    if case == 6: members = ['float z [[depth(any)]];']
    if case == 7: members = ['uint coverage [[sample_mask]];']
    if case == 8: members.append('float untagged;')
    if case == 9: params.append(f'constant uint& a [[buffer({abi.ALPHA_BUFFER})]]')
    if case == 10: params.append(f'constant uint& a [[buffer({abi.LOGIC_BUFFER})]]')
    if case == 11: params.append('float4 src [[color(7)]]')
    if case == 12: params.append('float4 missing [[function_constant(foo)]]')
    if case == 13: members = [f'float4 c{i} [[color(0)]];']
    name = 'other' if case == 14 else 'main0'
    ret = 'void' if case == 15 else 'main0_out'
    attr = '[[early_fragment_tests]] ' if i & 128 else ''
    src = '\n'.join(['struct main0_out', '{', *['    ' + m for m in members], '};',
                     f'{attr}fragment {ret} {name}(' + ', '.join(params) + ')',
                     '{ main0_out out = {}; return out; }', ''])
    entry = e.fs_uint(src)
    return [entry, list(e.typed_ops(entry or src).items())]

for i in range(256):
    print(digest(vertex(i)), digest(viewport(i)), digest(fragment(i)))
if installed:
    actions = ('vs_writes vs_discard int_inputs vs_init vs_base_instance drop_point_size vs_layer '
               'layer_out vs_layer_entry _viewport_uniform vs_viewport_mask vs_depth fs_uint typed_ops').split()
    assert all(calls[k] >= 256 for k in actions), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} shader entries failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = String::from_utf8(out.stdout)?;
    ensure!(
        rows.lines().count() == 256,
        "Incomplete {mode} entry comparison"
    );
    Ok(rows)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_entry() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-entry", "dm/gfx/tools/dmsh_entry.py"),
        (".feo-shader-alpha", "dm/gfx/tools/dmsh_alpha.py"),
        (".feo-shader-logic", "dm/gfx/tools/dmsh_logic.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(
            a, b,
            "Shader entry output differs in case {i} (vertex, viewport, fragment)"
        );
    }
    println!("256 vertex, viewport and fragment entry comparisons each matched the pinned worker");
    Ok(())
}
