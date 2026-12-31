//! Differential Metal compiler workaround tests. No GPU or title required.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, json, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_metalwa as wa
assert Path(wa.__file__) == tools / 'dmsh_metalwa.py'
installed = sys.argv[2] == 'installed'
if installed:
    bridge = wa._feo_shader
    calls = collections.Counter()
    def audit(stage, action, **fields):
        assert stage == 'metalwa'
        calls[action] += 1
        return bridge(stage, action, **fields)
    wa._feo_shader = audit

def fn(sig, body):
    return sig + '\n{\n    ' + body + '\n}\n'

header = 'using namespace metal;\n\n' + fn('inline uint4 spvSubgroupBallot(bool value)',
    'return uint4(simd_ballot(value));')

def trial(i):
    mode, kind = divmod(i, 24)
    en = [{3, 9}, {3}, {9}, {3, 9, 27}][mode % 4]
    gate = 'static' if mode & 4 else 'fc'
    attr = ['kernel void', '[[ early_fragment_tests ]] fragment uint',
            '[[mesh]] void', 'kernel\nvoid'][mode // 4]
    args = ['', 'uint lane_%d [[thread_index_in_simdgroup]]' % i,
            'uint gl_SubgroupInvocationID', 'uint v [[thread_position_in_grid]]'][mode % 4]
    sig = f'{attr} main_{i}({args})'
    leaf, middle = f'pick_{i}', f'combine_{i}'
    call = f'spvSubgroupBallot((v & {1 << (i % 16)}u) != 0u).x'
    head = header
    loops = [
        'for (uint x=0; x<4; ++x) { if (x) break; else continue; }',
        'while (p(v)) { switch (v) { case 1: break; }\n        break; // trailing\n    }',
        'do { if (v) { break ; } } while (v);',
        'switch (v) { case 1: for (;;) { break; } default: break; }',
        'while (v) break; // compact',
        'for (;;) { /* \u03a9 }} break;\n while (z) { */\n        break; /* ok */\n    }',
        'while (v) { do { break; } while (z); break; }',
        'switch (v) { default: break; } // while (v) { break; }',
    ]
    loop = loops[(kind + mode) % len(loops)]
    body = f'uint v = {i}u;\n    uint y = {call};\n    {loop}'
    if kind in range(1, 7):
        suffix = '' if kind == 1 else 'uint v'
        qualifier = ['inline', 'static __attribute__((noinline))', 'template <typename T> inline'][mode % 3]
        head += fn(f'{qualifier} uint {leaf}({suffix})', f'return {call};')
        x = f'{leaf}()' if kind == 1 else f'{leaf}  ({leaf}(v))'
        if kind == 2:
            head += fn(f'uint {middle}(uint v)', f'return {x};')
            x = f'{middle}({x})'
        elif kind == 3:
            head += fn(f'uint {middle}(uint v, uint gl_SubgroupInvocationID)', f'return {x};')
            x = f'{middle}(v, 0u)'
        elif kind == 4:
            head += fn(f'uint {middle}(uint v)', f'return {x} + {call};')
            x = f'{middle}({middle}(v))'
        elif kind == 5:
            head += fn(f'uint {middle}(uint v)', f'{loop}\n    return {x};')
            x = f'{leaf}({middle}({x}))'
        elif kind == 6:
            head += fn(f'kernel void second_{i}()', f'uint z = {x};')
        body = f'uint v = {i}u;\n    uint y = {x};\n    {loop}'
    elif kind == 7: body = body.replace(call, 'quad_shuffle(v, 0u)')
    elif kind == 8: body = body.replace(call, 'simd_any(v != 0u)')
    elif kind == 9: body = body.replace(call, f'{call} + {call}')
    elif kind == 10: body = body.replace(call, 'v')
    elif kind == 11: sig = '[[ patch(quad, 4) ]] vertex float4 main0()'
    elif kind == 12: head = wa.MARK + ' already rewritten\n' + head
    elif kind == 13: en = set()
    elif kind == 14: head += fn(sig, 'return;')
    elif kind == 15: sig = 'kernel void main0(uint v,\n                  uint x)'
    elif kind == 16: body = 'uint gl_SubgroupInvocationID = 1u;\n    ' + body
    elif kind == 17: head = ''
    elif kind == 18: body = 'uint x = spvSubgroupBallot((v);'
    elif kind == 19: body = body.replace(call, 'spvSubgroupBallot(' + call + ' > 0).x')
    elif kind == 20: body = body.replace('spvSubgroupBallot(', 'spvSubgroupBallot (')
    elif kind == 21: body = f'uint n = simd_sum({i}u); while ((n) {{ n++; }}'
    elif kind == 22: head += fn('uint spvInternal(uint v)', f'return {call};')
    elif kind == 23: head = ''; body = f'uint x = {i}u; {loop}'
    src = head + fn(sig, body)
    rows = wa.functions(src)
    assert all(isinstance(row, tuple) for row in rows)
    helpers = [wa._helper(row[3]) for row in rows]
    try:
        out, stats = wa.apply(src, en, gate)
    except ValueError as err:
        return [rows, helpers, 'error', str(err)]
    assert set(stats) == en
    assert (out is src) == (not any(stats.values()))
    assert wa.apply(out, en, gate)[0] is out
    return [rows, helpers, out, stats, out is src]

for i in range(384):
    print(json.dumps(trial(i), separators=(',', ':')))
if installed:
    assert all(calls[k] >= 256 for k in ['functions', 'helper', 'apply']), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} Metal workaround probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_metalwa() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-metalwa", "dm/gfx/tools/dmsh_metalwa.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 384 && installed.lines().count() == 384,
        "Incomplete Metal workaround comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Metal workaround output differs in case {i}");
    }
    println!("384 Metal subgroup workaround comparisons passed");
    Ok(())
}
