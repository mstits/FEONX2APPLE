//! Exercise the public worker API against the pinned source, including its
//! rejection paths. These tests transform text without invoking Metal.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, json, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi as abi, dmsh_rewrite as rw
assert Path(rw.__file__) == tools / 'dmsh_rewrite.py'
installed = sys.argv[2] == 'installed'
calls = collections.Counter()
if installed:
    bridge = rw._feo_shader
    def audit(stage, action, **fields):
        assert stage == 'guards', (stage, action)
        calls[action] += 1
        return bridge(stage, action, **fields)
    rw._feo_shader = audit

def bounded(i):
    bank = 3 + i % 14
    stage = ('cp', 'fp', 'vp', 'gp')[i % 4]
    row, lane = divmod(bank - 3, 4)
    size = f'((*spvDescriptorSet0.{stage}_c{abi.CBSIZE_BANK})._m0[{row}].{"xyzw"[lane]} >> 4u)'
    definition = f'    bool _20 = uint(_10) < {size};\n'
    idx = '_10' if i % 17 else '_11'
    slot = bank if i % 19 else bank + 1
    suffix = ('[2]', '.z', '[_11]')[i % 3]
    array = f'(*spvDescriptorSet0.{stage}_c{slot})._m0'
    if i % 11 == 0: array = array.replace(f'.{stage}_', '.wrong_')
    read = f'{array}[_20 ? {idx} : 0]{suffix}'
    zero = ('0', '0u', '0.0')[i % 3]
    selected = f'    float _30 = select({zero}, {read}, _20);\n'
    expr = [f'uint(idx) & {i*11}u', '4095u', '4096u', 'uint(idx)', f'uint(idx) % {1+i}u',
            'uint(idx) >> 22u', 'uint(-1)', 'min(uint(idx), 3000u)', '_11 + 1u',
            'clamp(uint(idx), 8u, 32u)', '0xffffffffu + 1u', '_12', 'ushort(23u)'][i%13]
    write = ['', '_10++;', '_20 = false;', 'consume(_20);', '_11 += 1u;', ''][i % 6]
    def body(expr, changes):
        return ('{\n    uint _11 = 14u;\n    uint _12 = _11;\n    uint _10 = ' + expr + ';\n'
                + definition + selected + f'    {changes}\n' + '}\n')
    # Reuse all temporary IDs across unrelated functions. Bank extents
    # accumulate the maximum of the successful proofs in any order.
    msl = body(expr, write) + '{\n    bool _20 = true;\n}\n' + body(f'{5*i}u', '')
    result = rw.bounded_uniform_reads(msl)
    assert isinstance(result, tuple) and all(type(k) is int for k in result[1])
    if result[0] == msl: assert result[0] is msl
    return result

name = 'dmsh_hmma16816_f16'
def helper(i):
    dtype = ('int', 'uint')[i%2]
    ids = [f'_{40*i+j}' for j in range(21)]
    params = ['uint '+x for x in ids[:19]] + [f'thread {dtype}& {ids[19]}',
              f'threadgroup spvUnsafeArray<uint, {256+i}>& {ids[20]}']
    return f'\n{dtype} {name}(' + ', '.join(params) + ')\n{\n    if (flag) { return 1; }\n    return 0;\n}\n'

def caller(i, index=0):
    mode = i % 16
    shared = ('shared', 'other')[index] if i % 5 == 0 else 'shared'
    lines = [f'kernel void entry{index}()', '{', '    // λ and ア before call positions',
             f'    threadgroup spvUnsafeArray<uint, {256+i}> scratch;']
    if i % 7 != 1: lines.append(f'    threadgroup spvUnsafeArray<uint, {512+i}> {shared};')
    if i % 7 == 2: lines.append('    threadgroup spvUnsafeArray<uint, 65> another;')
    lines += [f'    const uint a = load({i});', '    uint b = load(3);',
              '    uint x = as_type<uint>(a);', '    int y = int(b);',
              '    uint u = 42u;', '    uint v = 21u;', '    uint z = (x);']
    if mode == 1: lines.append('    a += 1;')
    if mode == 2: lines.append('    ++b;')
    if mode == 3: lines.append('    y--;')
    if mode == 4: lines.append('    const uint* ptr = &a;')
    if mode in (5,6): lines.append('    mutate(wrapper(a, arg(1)));')
    if mode == 7: lines.append('    bool equal = a == b;')
    if mode == 8: lines.append('    a >>= 1;')
    if mode == 9: lines.append('    if (flag) {\n        uint local = load(3);')
    if mode == 10: lines.extend(['    uint aa = bb;', '    uint bb = aa;'])
    if mode == 11:
        lines += ['    uint copy0 = x;'] + [f'    uint copy{j} = uint(copy{j-1});' for j in range(1,65)]
    first = {9:'local', 10:'aa', 11:'copy64'}.get(mode, 'z')
    def call(b0, b1, dest='out'):
        args = ['lane', 'blk', 'a0', 'a1', 'a2', 'a3', b0, b1, 'c0', 'c1',
                str(i), 'ptr', 'x0', 'x1', 'x2', 'x3', 'stride', 'p', 'q', dest, 'scratch']
        lines.append('    dst = '+name+'('+', '.join(args)+');')
    if mode == 12: lines.append('    if (flag) {')
    call(first, 'y', 'a' if mode == 13 else 'out')
    if mode in (9,12): lines.append('    }')
    call('u', 'v')
    call('a', 'b')
    lines.append('    if (condition) {')
    call('u', 'v')
    call(first, 'y')
    lines.append('    }')
    if mode != 14: call('a', 'b')
    if mode == 15: call('x', 'y', 'x')
    lines += ['}', '']
    return '\n'.join(lines)

coverage = collections.Counter()
def matrix(i):
    definition = helper(i)
    mutable = i % 16 != 6
    writer = 'void mutate(thread '+('' if mutable else 'const ')+'uint& arg)\n{\n}\n'
    text = caller(i)
    begin = text.index('{')
    end = text.rindex('}')
    fcalls = [(m, m[1].split(', ')) for m in rw.HMMA_CALL.finditer(text)]
    slots = rw.hmma_bslots(text, begin, end, fcalls, {'mutate'} if mutable else set())
    assert all(type(k) is int and type(v) is int for k,v in slots.items())
    if max(slots.values(),default=-1) >= 3: coverage['multiple'] += 1
    src = writer + definition + text
    if i % 3 == 0: src += caller(i,1)
    value = rw.hmma_msl(src)
    assert 'simdgroup_multiply_accumulate(' in value and '%(' not in value
    coverage['direct' if '& dm_shm' in value else 'scratch'] += 1
    return [list(slots.items()),value]

def rejected(i):
    definition = helper(i)
    body = caller(i)
    malformed = [
        definition.replace('threadgroup ', '') + body,
        definition.replace('thread ', 'device ') + body,
        definition[:definition.rindex('}')] + body,
        definition + name + '(arg);',
        definition + 'kernel void entry()\n{\n    '+name+'(x);\n}\n',
        definition + body[:body.rindex('}')],
        definition + body + name + '(x);',
        definition.replace(f'uint _{40*i},', 'uint *,', 1),
        definition, body,
    ][i%10]
    try:
        result = rw.hmma_msl(malformed)
        assert result is malformed
        return 'unchanged'
    except (ValueError, IndexError) as exc:
        coverage[type(exc).__name__] += 1
        return [type(exc).__name__,str(exc)]

for i in range(256):
    result = [bounded(i), matrix(i), rejected(i)]
    if result[0][1]: coverage['bounded'] += 1
    print(json.dumps(result,sort_keys=True,separators=(',',':')))
assert all(coverage[k] for k in ('multiple','direct','scratch','ValueError','IndexError','bounded')), coverage
if installed:
    assert calls == {'bounded_uniform_reads':256,'hmma_bslots':256,'hmma_msl':512}, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} shader guards failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_guards() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rewrite", "dm/gfx/tools/dmsh_rewrite.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete guard and matrix comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Guard or matrix rewrite differs in case {i}");
    }
    println!("256 uniform proofs, HMMA reuse plans and matrix rewrites matched");
    Ok(())
}
