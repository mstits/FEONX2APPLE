//! Compare complete per-vertex mesh sources, reflection and rejection
//! reasons, then compile two small synthetic variants offline on macOS.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
from collections import Counter
from pathlib import Path
import json, random, subprocess, sys

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi, dmsh_pvm as pvm
assert Path(pvm.__file__) == tools / 'dmsh_pvm.py'
assert pvm.DRAW_SLOT == dmsh_abi.PVM_DRAW_SLOT
assert (pvm.PRIMS, pvm.MESH_BYTES, pvm.MESH_SCALARS, pvm.TG_BUDGET) == (32, 32768, 124, 16384)
installed = sys.argv[2] == 'installed'
if installed:
    invoke, calls = pvm._feo_shader, Counter()
    def audit(stage, action, **fields):
        assert stage == 'pvm'
        calls[action] += 1
        return invoke(stage, action, **fields)
    pvm._feo_shader = audit

def emit(*parts):
    print(json.dumps(parts, separators=(',', ':')))

def outcome(f, *args):
    try: return f(*args)
    except ValueError as e: return ['error', str(e)]

def vertex(fields, params, pull, z=None):
    src = '#include <metal_stdlib>\nusing namespace metal;\n\nstruct main0_out\n{\n'
    src += '\n'.join('    ' + f for f in fields) + '\n};\n'
    if pull:
        src += '\nstruct main0_in\n{\n    float4 m_0 [[attribute(0)]];\n};\n'
    def entry(name, args):
        args = (['main0_in in [[stage_in]]'] if pull else []) + args
        sig = 'vertex main0_out ' + name + '(' + ', '.join(args) + ')'
        pos = 'in.m_0' if pull else 'float4(0.0, 0.0, 0.0, 1.0)'
        return '\n' + sig + '\n{\n    main0_out out = {};\n    out.pos = ' + pos + ';\n    return out;\n}\n'
    src += entry('main0', params)
    if z is not None: src += entry('main0_z', z)
    return src + '\nvertex void main0_tf()\n{\n    return;\n}\n'

def variant(src, locs):
    pair = pvm.variant(src, locs)
    assert isinstance(pair, tuple)
    text, info = pair
    if text is None:
        assert isinstance(info, str)
    else:
        assert list(info) == ['entry', 'entry_z', 'prims', 'locs', 'pull', 'slot']
        assert info['locs'] == sorted(set(locs))
        assert 'main0_tf(' not in text and 'dm_wl_in(' not in text
        assert f'[[buffer({pvm.DRAW_SLOT})]]' in text
    return pair

position = 'float4 pos [[position, invariant]];'
outputs = [position, 'float4 colour [[user(locn0)]];']
for pull in (False, True):
    src = vertex(outputs, [], pull, [])
    text, info = variant(src, [0, 2, 0])
    assert text and info['entry_z'] == 'dm_pvm_z' and info['pull'] == pull
    emit(text, info)
    if installed:
        Path('pvm.metal').write_text(text)
        subprocess.run(['xcrun', '-sdk', 'macosx', 'metal', '-c', '-std=metal3.2',
                        '-fpreserve-invariance', 'pvm.metal', '-o', 'pvm.air'], check=True)
        assert Path('pvm.air').stat().st_size

rng = random.Random(7913)
builtins = ['uint v [[vertex_id]]', 'uint i [[instance_id]]',
            'uint b [[base_vertex]]', 'uint bi [[base_instance]]']
resources = ['constant float4& c [[buffer(0)]]', 'array<texture2d<float>, 3> tex [[texture(3)]]',
             'sampler samp [[sampler(1)]]']
for i in range(384):
    base = ['float', 'int', 'uint', 'half', 'short', 'ushort'][i % 6]
    width = 1 + (i // 6) % 4
    ty = base + (str(width) if width > 1 else '')
    loc = rng.randrange(24)
    name = 'a_' + str(i)
    size = [0, 1, 4, 2][(i // 24) % 4]
    bound = f'[{size}]' if size else ''
    attrs = f'[[user(locn{loc}), flat]]'
    field = f'{ty} {name}{bound} {attrs};' if i % 2 else f'{ty} {name} {attrs}{bound};'
    fields = [position, field, 'uint x [[user(locn27)]];']
    if i & 1: fields.append('uint ly [[render_target_array_index]];')
    if i & 2: fields.append('uint vp [[viewport_array_index]];')
    if i & 4: fields.append('float ps [[point_size]];')
    if i & 8: fields.append('float clip [[clip_distance]] [3];')
    if i % 11 == 0: fields.append(f'int4 over [[user(locn{loc})]];')
    if i % 13 == 0: fields.append('')
    rng.shuffle(fields)
    params = rng.sample(builtins + resources, i % 8)
    pull = bool((i // 7) % 2)
    src = vertex(fields, params, pull, params if i % 3 else None)
    if i % 5 == 0: src = src.replace('[[position, invariant]]', '[[position]] [[invariant]]')
    if i % 19 == 0:
        src += '\nstatic __attribute__((noinline))\nuint dmsh_raw_find(uint x)\n{\n    return x;\n}\n'
    locs = [loc, loc, 27, loc + max(0, size-1), 31]
    text, info = variant(src, locs)
    assert text and info['pull'] == pull, (i, info)
    assert ('dm_layer [[' in text) == bool(i & 1)
    assert ('dm_vp [[' in text) == bool(i & 2)
    assert '[[point_size]]' not in text

    # Vary the scalar budget independently from direct generation. Include
    # pairs narrower than the game-wide set and unwritten fallback locations.
    pad = i % 32
    padded = src.replace('struct main0_out\n{\n', 'struct main0_out\n{\n' +
                         (f'    float4 padding[{pad}] [[user(locn90)]];\n' if pad else ''))
    game = rng.sample(range(32), 1 + i % 32) + [loc] * (i % 3)
    pair = rng.sample(range(32), i % 10) if i % 4 else None
    chosen = pvm.select_locs(padded, iter(game), pair)
    sizes = (i * 31 % 12000, 4 + 48 * (i % 32), i % 32, i % 3)
    emit(text, info, chosen, outcome(pvm._prims_for, *sizes),
         pvm._pack_u4('dm_o.' + name, base, width),
         pvm._params(', '.join(params + ['array<int, 4> v [[attribute(1), flat]]'])))

plain = vertex(outputs, [], False)
pulled = vertex(outputs, [], True)
slot = pvm.DRAW_SLOT
for i in range(96):
    bad = i % 16
    locs = [i % 32]
    src = plain
    if bad == 0: locs = []
    elif bad == 1: locs += [-i]
    elif bad == 2: locs += [32+i]
    elif bad == 3: src = plain.replace('main0_out\n{', 'other\n{')
    elif bad == 4: src = plain.replace('float4 colour', f'bad_type_{i} colour')
    elif bad == 5: src = plain.replace('main0(', 'other(')
    elif bad == 6: src = plain + f'[[buffer({slot})]]'
    elif bad == 7: src = vertex(outputs, [f'uint x{i} [[amplification_id]]'], False)
    elif bad == 8: src = vertex(outputs, [f'uint x{i}'], False)
    elif bad == 9: src = vertex(outputs, [resources[i%3]], False, [])
    elif bad == 10: src = pulled.replace('attribute(0)', f'attribute({32+i})')
    elif bad == 11: src = pulled.replace('float4 m_0', 'float3 m_0')
    elif bad == 12: src = pulled + '[[buffer(16)]]'
    elif bad == 13: locs = list(range(11 + i%6))
    elif bad == 14: src = vertex(outputs + [f'float4 arr[{i+31}] [[user(locn0)]];'], [], False)
    else: src = vertex(outputs, [f'constant int& c [[buffer(0{slot})]]'], False)
    text, reason = variant(src, locs)
    assert text is None, (i, reason)
    emit(reason, outcome(pvm.select_locs, src, locs), pvm.select_locs(src, []))

if installed:
    assert calls == Counter(variant=482, select=576, prims=384, pack=384, params=384), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} per-vertex mesh trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned and installed shader chain and Xcode Metal"]
fn shader_pvm() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-pull", "dm/gfx/tools/dmsh_pull.py"),
        (".feo-shader-rewrite", "dm/gfx/tools/dmsh_rewrite.py"),
        (".feo-shader-pvm", "dm/gfx/tools/dmsh_pvm.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 482 && installed.lines().count() == 482,
        "Incomplete per-vertex mesh comparison"
    );
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            expected == actual,
            "Per-vertex mesh output differs in case {i}"
        );
    }
    println!("386 mesh variants and 96 refusals matched, two Mac Metal compiles passed");
    Ok(())
}
