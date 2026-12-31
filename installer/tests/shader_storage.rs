//! Differential tests for Metal storage, threadgroup and gather rewrites.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, itertools, json, re, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_rewrite as r
assert Path(r.__file__) == tools / 'dmsh_rewrite.py'
if sys.argv[2] == 'installed':
    bridge = r._feo_shader
    actions = set()
    def checked(stage, action, **fields):
        if stage == 'storage': actions.add(action)
        return bridge(stage, action, **fields)
    r._feo_shader = checked

# Read only the synthetic Metal fixture. Compare both variants with the
# same input, even though the packaged build does not ship Python tests.
module = ast.parse(Path(sys.argv[3]).read_text())
fixture = next(ast.literal_eval(n.value) for n in module.body
               if isinstance(n, ast.Assign) and n.targets[0].id == 'HELPER')
head = 'using namespace metal;\n'
types = 'char uchar short ushort half half2 half4 uint int float uint2 int2 float2 uint3 int3 float3 uint4 int4 float4'.split()
orders = list(itertools.permutations(range(4)))
stages = ['cs', 'ms', 'gs', 'ps', 'vs', 'ts', 'rt']
lanes = ['uint(x + int(y))', 'as_type<uint>(x)', 'x == y', '++x', 'f(x)', 'x = y', 'static_cast<int>(x)', 'x--']

def refused(fn, src):
    try: fn(src)
    except ValueError as error: return str(error)
    raise AssertionError((fn, src))

for i in range(256):
    stage = stages[i % len(stages)]
    bits = 8 if i & 1 else 16
    n = [8192, 8193, 4096, 12288, 8188, 8189][i % 6] if i < 96 else 8000 + i
    indent = ['    ', '\t', '  '][i % 3]
    name = f'_{1000+i}'
    space = 'device' if i & 32 else 'threadgroup'
    scalar = 'uint' if i & 8 else 'int'
    params = f'thread const {scalar}& off{i}, thread const int& val{i}, {space} spvUnsafeArray<uint, {n}>& {name}'
    helper = f'void dmsh_shared_store{bits}_{i}({params})\n{{\n    if (ok) {{ run(); }}\n}}\n'
    shared = r.shared_store_msl(head + helper)
    assert 'run();' not in shared
    bad = refused(r.shared_store_msl, head + helper.replace('int& val', 'float& val'))
    pos = f', uint3 gid{i} [[threadgroup_position_in_grid]]' if i & 4 else ''
    extra = f'{indent}threadgroup {types[i%len(types)]} item{i}[{i%11+1}];  \n' if i % 5 else ''
    flags = ('mem_flags::mem_device | ' if i & 2 else '') + 'mem_flags::mem_threadgroup'
    kernel = shared + 'threadgroup T& operator [] (size_t pos) threadgroup;\n' + (
        f'kernel void main0(device int* out [[buffer({i%8})]]{pos})\n{{\n'
        f'{indent}threadgroup spvUnsafeArray<uint, {n}> data{i};\n{extra}'
        f'{indent}threadgroup_barrier({flags});\n}}\n')
    spill = r.tg_spill(kernel)
    assert isinstance(spill, tuple) and bool(spill[1]) == ('dm_tgbase' in spill[0])
    assert 'mem_device | mem_flags::mem_device' not in spill[0]
    unsupported = refused(r.tg_spill, kernel.replace('threadgroup spvUnsafeArray<uint, ', f'threadgroup spvUnsafeArray<Other{i}, '))
    sizes = [[384,1,1],[385,1,1],[1024,1,1],[1025,1,1],None,[8,8],[8.,8,8],[8,8,8],[8,0,8]]
    size = sizes[i] if i < len(sizes) else [i % 17 + 1, i % 11 + 1, i % 13 + 1]
    marked = r.max_threads(spill[0], size)
    assert r.max_threads(marked, size) == marked

    bounded = fixture.replace('16u));', f'{bits}u));').replace('bounds.', f'b{i}.').replace('target.', f't{i}.')
    bounded = re.sub(r'\b_(\d+)\b', lambda m: '_' + str(i*24 + int(m[1])), bounded)
    native = r.storage_subword_msl(bounded)
    assert 'atomic_compare_exchange' not in native
    mutations = [(f'b{i}.start', 'other.start'), (f'b{i}.end', 'other.end'),
                 (f'b{i}.pages', 'other.pages'), (f't{i}._m0', 'other.data'),
                 ('memory_order_relaxed', 'memory_order_acquire'), (' != 0ul', ' == 0ul'),
                 (' & 3;', ' & 1;'), (f'{bits}u));', '32u));')]
    mutated = bounded.replace(*mutations[i % len(mutations)], 1)
    assert mutated != bounded and r.storage_subword_msl(mutated) == mutated

    attr = ' inline __attribute__((always_inline))' if i & 1 else ''
    sparse = head + ''.join(f'static{attr}\n{ret} dmsh_sparse_storage_{kind}(bool ok, uint idx, ulong addr, uint {name})\n{{\n    work();\n}}\n'
                           for kind, ret in [('load','uint'),('store','void'),('address','ulong')])
    gated = r.sparse_storage_inline(sparse, stage)
    assert gated.count('if (!dm_sparse_live)') == 3 and r.sparse_storage_inline(gated, stage) == gated
    count = [10,12,11,9,13][i%5]
    refs = ''.join(f', thread uint& _{i+j}' for j in range(count))
    ret = 'void' if i & 1 else 'uint'
    exit_line = '    return 1;\n' if ret == 'uint' else ('    return;\n' if i & 2 else '')
    raw = head + 'static __attribute__((noinline))\nuint dmsh_raw_find(uint x)\n{\n    return x;\n}\n' + (
        f'{ret} load{i}(const device B& b{refs})\n{{\n'
        f'{indent}bool {name} = b.flag == {i}u;\n{indent}if (!{name})\n{indent}{{\n'
        f'{indent}    x = 0;\n{indent}}}\n{indent}else\n{indent}{{\n'
        f'{indent}    x = dmsh_raw_find({i}u);\n{indent}}}\n{exit_line}}}\n')
    assert 'dm_gmem_wide_live &&' in r._gmem_wide_gate(raw)
    inline = r.raw_noinline(raw, stage)
    assert 'dm_gmem_wide_live &&' in inline and r.raw_noinline(inline, stage) == inline
    cached = r.raw_cache_by_value(inline)
    assert ('thread uint& p_' in cached) == (count in (10,12))
    assert r.raw_cache_by_value(raw.replace(f'load{i}', 'dmsh_raw_base')) == raw.replace(f'load{i}', 'dmsh_raw_base')

    literal = [f'-{i}', f'{i}u', f'{i}.5f', f'-0x{i:x}p-2', 'true', f'(-{i})', f'x{i}'][i%7]
    lane = lanes[i%len(lanes)]
    shuffle = f'v = spvSubgroupBroadcastFirst({literal});\n'
    for variant in ['Shuffle','ShuffleXor','ShuffleUp','ShuffleDown','Broadcast']:
        shuffle += f'v = spvSubgroup{variant}({literal}, {lane});\n'
    pure = r._pure_shuffle_arg(lane)
    folded = r.const_subgroup_shuffle(shuffle)
    assert r.const_subgroup_shuffle(folded) == folded

    x, y = i % 9 - 4, i % 7 - 3
    points = [(x,y),(x+1,y),(x,y+1),(x+1,y+1)]
    if i & 1: points[-1] = (x+2,y)
    offsets = [f'int2({points[k][0]}, {points[k][1]})' for k in orders[i%24]]
    quad = r.gather_quad(offsets)
    assert (isinstance(quad, tuple) if not i & 1 else quad is None)
    array = f'constant spvUnsafeArray<int2, 4> {name} = spvUnsafeArray<int2, 4>({{ ' + ', '.join(offsets) + ' });\n'
    call = f'x = spvGatherConstOffsets(t, s, {name}, component::x, f(u, v), layer);\n'
    call += f'y = spvGatherCompareConstOffsets(z, s, {name}, uv, 0.5);\n'
    gathers = r.gather_offsets(head + array + call)
    assert ('dm_gather4(' in gathers) == bool(i & 1)
    invalid = refused(r.gather_offsets, head + call)
    print(json.dumps([i, bad, marked, spill[1], unsupported, native, gated, cached, pure, folded, quad, gathers, invalid]))

if sys.argv[2] == 'installed':
    expected = {'shared_store_msl', 'storage_subword_msl', 'max_threads', 'tg_spill', 'gather_quad',
                '_gmem_wide_gate', 'raw_noinline', 'raw_cache_by_value', 'sparse_storage_inline',
                '_pure_shuffle_arg', 'const_subgroup_shuffle', 'gather_offsets'}
    assert expected <= actions, expected - actions
"#;

fn probe(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let fixture = harness
        .graphics_tools(false)
        .join("../tests/test_dmsh_storage_subword.py");
    let output = harness
        .command(work.path(), TRIALS, mode)?
        .arg(fixture)
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} storage rewrite trial failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac shader tools"]
fn shader_storage() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rewrite", "dm/gfx/tools/dmsh_rewrite.py"),
    ])?;
    let reference = probe(&harness, "reference")?;
    let installed = probe(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete storage comparison"
    );
    for (i, (pin, mac)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(pin, mac, "Storage mismatch at case {i}");
    }
    println!("256 storage, threadgroup, subgroup and gather rewrite trials matched");
    Ok(())
}
