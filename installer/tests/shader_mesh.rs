//! Compare passthrough mesh composition with the pinned shader tools, from
//! ordinary and batched entries to rejected resource layouts and kernels.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
from collections import Counter
from pathlib import Path
import hashlib, json, random, subprocess, sys

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(tools))
import dmsh_mesh as mesh
assert Path(mesh.__file__) == tools / 'dmsh_mesh.py'
assert (mesh.PRIMS, mesh.MESH_BYTES, mesh.DRAW_SLOT, mesh.GS_SLOT, mesh.RUN_SLOTS) == (32,32768,12,13,31)
calls = Counter()
if installed:
    invoke = mesh._feo_shader
    def observe(stage, action, **fields):
        assert stage == 'mesh'
        calls[action] += 1
        return invoke(stage, action, **fields)
    mesh._feo_shader = observe

header = '#include <metal_stdlib>\nusing namespace metal;\n'
descriptor = 'struct spvDescriptorSetBuffer0 { uint c; };\n'
binding = 'constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]]'
grid = 'uint3 gid [[thread_position_in_grid]]'
lane = 'uint lane [[thread_index_in_simdgroup]]'
mask = '(*spvDescriptorSet0.geometry_vb_output)._m0[j] = value;'

def vertex(fields, resources, z, ids=(), pre=''):
    src = (header + pre + descriptor + 'struct main0_out\n{\n' + fields +
           '    float4 pos [[position, invariant]];\n    float size [[point_size]];\n};\n'
           'struct main0_in\n{\n    float4 m_0 [[attribute(0)]];\n};\n')
    for name in ['main0','main0_z'][:1+int(z)]:
        args = [*resources, *(ids if name=='main0' else reversed(ids))]
        tail = ''.join(', ' + p for p in args)
        src += (f'\nvertex main0_out {name}(main0_in in [[stage_in]]{tail})\n'
                '{\n    main0_out out = {};\n    out.pos = in.m_0;\n'
                '    out.size = 1.0;\n    return out;\n}\n')
    return src

def kernel(index='j', args=(binding,grid,lane), pre=''):
    return (header + pre + descriptor + 'kernel void main0(' + ', '.join(args) + ')\n'
            '{\n    uint j = gid.x * 3u;\n'
            '    uint v = spvDescriptorSet0.trb_data[' + index + '];\n'
            '    float value = (*spvDescriptorSet0.vertex_output)._m0[v];\n'
            '    ' + mask + '\n'
            '    (*spvDescriptorSet0.geometry_ib_output)._m0[j] = v;\n}\n')

def refusal(fn, *args):
    try: fn(*args)
    except ValueError as exc: return str(exc)
    raise AssertionError('expected rejection by ' + fn.__name__)

base, gs = vertex('', [binding], True), kernel()
src = mesh.compose(base, gs, [2])
assert src.count('[[mesh]] void ') == 4
assert src.index('as_type<float>(dm_o.pos.z)') < src.index('fma(dm_o.pos.z') < src.index('dm_m.set_vertex')
assert src.count('dm_o.pos.z = fma(') == 2
assert 'dm_rec[uint(v) - dm_capture_base]' in src and 'uint3(dm_p0 + dm_t, 0u, 0u)' in src
if installed:
    Path('vs.metal').write_text(base)
    Path('gs.metal').write_text(gs)
    Path('gs.json').write_text(json.dumps({'geometry':{'capture_reads':[2]}}))
    subprocess.run([sys.executable,'-B',mesh.__file__,'vs.metal','gs.metal','out.metal'], check=True)
    assert Path('out.metal').read_text() == src
    subprocess.run(['xcrun','-sdk','macosx','metal','-fmodules-cache-path=modules',
                    '-c','out.metal','-o','out.air'], check=True)
    assert Path('out.air').stat().st_size

rng = random.Random(3823)
roles = ['vertex_id','instance_id','base_instance','base_vertex']
for i in range(256):
    n = i % 32
    fields = ''.join(f'    {rng.choice(("float4","int4","uint4"))} q_{j} [[user(locn{j})]];\n' for j in range(n))
    resource = [binding, 'constant array<float4, 3>& table [[buffer(4)]]',
                'device uint* writable [[buffer(8)]]','constant uint& high [[buffer(31)]]',
                'constant ushort& edge [[buffer(30)]]'][i % 5]
    ids = [f'uint j{k} [[{r}]]' for k,r in enumerate(roles) if i & (1 << k)]
    guard = f'  #ifndef M_{i}\n#define M_{i}\n#endif\n'
    macro = guard * 2 + '#ifndef OTHER\n#define OTHER_SUFFIX\n#endif\n'
    fc = f'constant bool flag{i} [[function_constant({i+10})]]; // shared\n'
    pre = macro + fc + 'constant uint rate [[function_constant(3)]];\n'
    has_z = i % 3 != 0
    vs = vertex(fields, [resource], has_z, ids, pre)
    args = rng.sample([binding, grid, lane], 3)
    index = ['j','map[gid.x + 1u]','a[spvDescriptorSet0.trb_data[j]]','p[q[r[j]]]'][i%4]
    lean = kernel(index, args, guard + fc)
    reads = rng.sample(range(5,144), 1 + i%11) + [3,4,143,144]
    if has_z and i%2: reads.append(2)
    output = mesh.compose(vs, lean, reads)
    assert ('[[mesh]] void dm_mesh_run' in output) == (i%5 not in (2,3))
    assert ('[[mesh]] void dm_mesh_z' in output) == has_z
    assert output.count('function_constant(') == 2 and output.count(f'#undef M_{i}\n') == 1
    assert '[[point_size]]' not in output and 'spvDescriptorSet0.trb_data[' not in output
    assert 'dm_mask = as_type<uint>(value);' in output
    assert output.index('function_constant(3)') < output.index(f'function_constant({i+10})')
    assert output.count('[[mesh]] void ') == (1 + int(has_z)) * (1 + int(i%5 not in (2,3)))

    bad = [
        ('', lean, [0]), (vs, lean, []),
        (vertex('',[binding],False), lean, [2]),
        (vs.replace('float size','double size'), lean, [4]),
        (base.replace('buffer(0)','buffer(12)'), lean, [4]),
        (base.replace('buffer(0)','buffer(13)'), lean, [4]),
        (base.replace('buffer(0)','buffer(3)',1), lean, [4]),
        (base.replace('buffer(0)','texture(2)'), lean, [4]),
        (vs, lean.replace('kernel void main0','kernel void other'), [4]),
        (vs, lean.replace(lane,'uint id [[thread_index_in_threadgroup]]'), [4]),
        (vs, lean.replace('uint j =','threadgroup uint j ='), [4]),
        (vs, lean.replace(mask,'threadgroup_barrier(0);'), [4]),
        (vs, lean.replace(mask,''), [4]),
        (vs, lean.replace('._m0[v]','._m0[v+1u]'), [4]),
        (vs, lean.replace(f'flag{i}',f'other{i}'), [4]),
        (vs, lean.replace('geometry_ib_output','bad_geometry_ib_output'), [4]),
    ][i%16]
    reason = refusal(mesh.compose, *bad)
    ty = rng.choice(['float','uint','half','int','short','ushort']) + rng.choice(['','2','3','4'])
    packed = mesh.out_bytes('struct main0_out { ' + ty + f' x [{1+i}] [[user(locn0)]]; half3 a; ' + '};')
    malformed = refusal(mesh.out_bytes, f'struct main0_out {{ float4x4 m{i}; }};')
    limit = (32768 // (1 << (i%6)) - 4) // 3 + (i//6)%3 - 1
    try: prims = mesh.prims_for(limit)
    except ValueError as exc: prims = str(exc)
    split = mesh._params(f'array<float4, {i}> a, b[c,d], f(x,y), {resource}')
    assert len(split) == 4
    print(json.dumps([i, len(output), hashlib.sha256(output.encode()).hexdigest(), reason,
                      packed, malformed, prims, split, mesh.guards(macro)],separators=(',',':')))
if installed:
    assert calls == Counter(compose=513, out_bytes=512, prims_for=256, params=256, guards=256), calls
"#;

#[test]
#[ignore = "requires the pinned and installed shader tools and Xcode Metal"]
fn shader_mesh() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-pull", "dm/gfx/tools/dmsh_pull.py"),
        (".feo-shader-mesh", "dm/gfx/tools/dmsh_mesh.py"),
    ])?;
    let run = |mode: &str| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} passthrough mesh trials failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete passthrough mesh trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Passthrough mesh mismatch in trial {i}");
    }
    println!("256 mesh pairs, 256 rejections and layout checks matched. Mac mesh CLI compiled.");
    Ok(())
}
