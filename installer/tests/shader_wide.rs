//! Compare storage-word coalescing and address-space promotion on synthetic MSL.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, subprocess, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_wide as w
import dmsh_abi as abi
assert Path(w.__file__) == tools / 'dmsh_wide.py'
installed = sys.argv[2] == 'installed'
if installed:
    calls = {'wide_loads':0, 'constant_reads':0}
    dispatch = w._feo_shader
    def capture(group, action, **req):
        assert group == 'wide'
        calls[action] += 1
        return dispatch(group, action, **req)
    w._feo_shader = capture

def chunk(stage, slot, offsets, bounded, stop='', fault='', prefix='_a'):
    result = []
    for i,k in enumerate(offsets):
        v = f'{prefix}{i}'
        field = f'(*spvDescriptorSet0.{stage}_s{slot})._m0'
        table = f'(*spvDescriptorSet0.{stage}_c{abi.SBLEN_BANK})._m0[{slot}]'
        if i == 1 and stop: result.append(stop)
        result += [f'int {v} = _base + {k};', f'uint {v}_u = uint(int(uint({v}) >> uint(2)));']
        if bounded and not (fault == 'mixed' and i == 1):
            high = 'z' if fault == 'table' and i == 1 else 'y'
            index = '_other' if fault == 'index' and i == 1 else v + '_i'
            check = '_other' if fault == 'check' and i == 1 else v + '_b'
            result += [f'int {v}_i = int({v}_u);',
                       f'bool {v}_b = (uint({index}) + {table}.x) < {table}.{high};']
            read = f'select(0u, {field}[{v}_b ? {v}_i : 0], {check})'
        else:
            read = f'{field}[int({v}_u)]'
        if fault == 'double' and i == 1: read += ' + ' + read
        if fault == 'sparse': read = 'sample_or_zero(' + read + ')'
        result.append(f'uint {v}_r = {read};')
    return '\n'.join('  ' + line for line in result)

# Multiple roots and offsets, negative bases, holes, repeated lanes, stores
# through aliases, escapes through pointer and reference parameters.
stops = ('', '', '', 'array[i] += 1u;', '_v = 3;', '*p = 0;', '{', '}',
         'atomic_exchange(p, 0);', 'threadgroup_barrier(flags);', 'image.write(v);',
         '_v == 0;', 'array[i] == 2;', 'array[i] <<= 1;')
refs = ('', 'uint f(const device uint& v);', 'void f(device _7& param);',
        'void f(device dm_loop_state& loop);', 'device T& operator [](size_t i);')
for i in range(320):
    stage = ('fp','cp','vp','gp')[i % 4]
    slot = (i * 7) % 19
    name = f'{stage}_s{slot}'
    offsets = [(i % 9 - 4) * 16 + delta for delta in (0,4,8,12)[:2+i%3]]
    if i % 11 == 2: offsets.reverse()
    if i % 11 == 3: offsets[1] += 2
    if i % 11 == 4: offsets.insert(1, offsets[0])
    if i % 11 == 5: offsets[0] += 4
    if i % 11 == 6: offsets = [32,36,0,4,40,44]
    stop = stops[i % len(stops)]
    fault = ('', 'mixed', 'index', 'table', 'double', 'check', 'sparse')[(i//3)%7]
    stage2 = 'fp' if stage != 'fp' else 'vp'
    src = refs[i % len(refs)] + f'\nconst device _7* {name} [[id(0)]];\n'
    src += f'const device _7* {stage2}_s{slot} [[id(1)]];\n'
    src += chunk(stage, slot, offsets, bool(i & 4), stop, fault)
    src += '\n' + chunk(stage2, slot, [-16,-12,-8,-4], bool(i & 8), prefix='_b')
    if i % 8 == 1: src += f'\npass(&((*spvDescriptorSet0.{name})._m0[0]));'
    if i % 8 == 2: src += f'\npass(spvDescriptorSet0.{name});'
    if i % 8 == 3: src += f'\npass(&(*spvDescriptorSet0.{name})._m0[2]);'
    if i % 8 == 4: src += '\n' + src.rsplit('\n',1)[-1]
    if i % 8 == 5: src = src.replace('const device', 'device', 1)
    if i % 8 == 6: src = src.replace('  ', '\t').replace('\n', '\r\n')
    src = '// π\n' + src + '\n'
    out = w.wide_loads(src)
    slots = {slot} if i % 17 else {slot + 1}
    mode = ('all','fp','cp, fp','vp, gp',stage,'0','off','','all')[i%9]
    promoted = w.constant_reads(out, slots, mode)
    print(json.dumps([i, out, promoted]))

# Compile the packed forms as actual MSL. Use the same generated workload for
# scalar and bounded reads, with a nonconstant base and observable output.
for bounded in (False, True):
    source = '''#include <metal_stdlib>
using namespace metal;
struct _7 { uint _m0[128]; };
struct _8 { uint4 _m0[8]; };
struct Arguments {
  const device _7* fp_s0 [[id(0)]];
  constant _8* fp_cBANK [[id(1)]];
};
kernel void sum_words(constant Arguments& spvDescriptorSet0 [[buffer(0)]],
    device uint *dst [[buffer(1)]], uint id [[thread_position_in_grid]]) {
  int _base = int(id) * 16;
'''.replace('BANK', str(abi.SBLEN_BANK))
    source += chunk('fp', 0, [0,4,8,12], bounded)
    source += '\n  dst[id] = _a0_r + _a1_r + _a2_r + _a3_r;\n}\n'
    wide = w.wide_loads(source)
    promoted = w.constant_reads(wide, {0})
    assert 'packed_uint4 _dmw0' in wide and '*(constant packed_uint4*)' in promoted
    assert ('_dmw0_in' in wide) == bounded
    if installed:
        for contents in [source, wide, promoted]:
            Path('words.metal').write_text(contents)
            subprocess.run(['/usr/bin/xcrun','-sdk','macosx','metal','-c','-O1',
                            '-fmodules-cache-path=.', 'words.metal','-o','words.air'], check=True)
    print(json.dumps([bounded, wide, promoted]))
if installed:
    assert all(n >= 200 for n in calls.values()), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let result = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        result.status.success(),
        "{mode} storage translation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine, installed Mac shader tools and Metal compiler"]
fn shader_wide() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-wide", "dm/gfx/tools/dmsh_wide.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 322 && installed.lines().count() == 322,
        "Incomplete storage comparisons"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Storage translation differs at case {i}");
    }
    println!(
        "320 storage rewrites and two kernel variants matched. Six Metal compilations passed."
    );
    Ok(())
}
