//! Compare rewritten compute kernels, reflected loop sites, and errors against
//! the pinned scanner, without compiling Metal or submitting any GPU work.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, json, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_rewrite as rw, dmsh_abi as abi
assert Path(rw.__file__) == tools / 'dmsh_rewrite.py'
installed = sys.argv[2] == 'installed'
if installed:
    bridge = rw._feo_shader
    calls = collections.Counter()
    def audit(port, action, **fields):
        assert port == 'loops'
        calls[action] += 1
        return bridge(port, action, **fields)
    rw._feo_shader = audit

def observe(fn, *args):
    try:
        return fn(*args)
    except (ValueError, KeyError, IndexError) as e:
        return [type(e).__name__, str(e)]

def function(name, args, body):
    return f'{name}({args})\n{{\n    {body}\n}}\n'

def kernel(body, args='', helpers=''):
    return '// Δ\nusing namespace metal;\n\n' + helpers + function('kernel void main0', args, body)

def graph(i):
    leaf, middle = f'work{i}', f'route{i}'
    barrier = ['threadgroup_barrier(mem_flags::mem_threadgroup);', 'simdgroup_barrier(mem_flags::mem_none);'][i & 1]
    side = function('void rendezvous', '', barrier)
    cond = f'i++ < {i+11}u'
    inside = ['i++;', 'rendezvous();', barrier, 'if (i) { break; }'][(i >> 1) % 4]
    loop = [f'while ({cond}) {inside}', f'do {{ {inside} }} while ({cond});',
            f'for (;;)\n    {{ {inside} }}', f'for (; {cond}; ++i) {{ {inside} }}'][(i >> 3) % 4]
    suffix = 'rendezvous();' if i & 32 else ''
    work = function(f'static inline bool {leaf}', 'uint i', f'{loop}\n    {suffix} return false;')
    inactive = function('void dead', '', f'while (true) {{ {leaf}(0u); }}')
    call = f'{leaf}<uint>' if i & 64 else leaf
    wrapper = function('bool ' + middle, '', f'return {call}({leaf}(1u));')
    header = f'{middle}()' if i & 128 else f'{call}({leaf}(2u))'
    text = f'// λ while ({middle}()) {leaf}(3u);\n    /* for (;;) */ "{leaf}(4u)";\n'
    text += f'    while ({header}) {{ {middle}(); }}'
    return kernel(text, 'uint tid [[thread_index_in_threadgroup]]', side + work + wrapper + inactive)

def counted(i):
    bound = [0, 1, 16, 64, 511, 1022, 1023, 1024, 2048][i % 9]
    iv = f'index_{i}'
    step = ['++'+iv, iv+'++', iv+' += 0u', iv+' += 2', iv+' += 1024u', iv+' += 1025u'][(i // 9) % 6]
    op = '<=' if i & 2 else '<'
    bound_expr = '_12' if i & 1 else f'{bound}u'
    init = f'uint _11 = input();\n    uint _12 = min(_11, {bound}u);\n'
    start = [0,1,1023,1024][(i // 19) % 4]
    cond = f'uint({iv}) {op} {bound_expr}' if i & 4 else f'{iv}{op}uint({bound_expr})'
    loop = f'for (uint {iv} = {start}u; {cond}; {step})'
    case = (i // 13) % 16
    body = ['x++;', 'continue;', 'goto skip;', iv+'++;', '++'+iv+';', 'touch(&'+iv+');', iv+' *= 2;',
            'x += ('+iv+' == 4u);', 'while (true) { break; }', '/* '+iv+'++ */ x++;',
            'if (x) { break; }', 'x = 0;', iv+' >>= 1;', 'x = '+iv+';', iv+'--;', 'x++;'][case]
    return kernel(init + loop + ' { ' + body + ' }')

def post_test(i):
    limit = [0,1,65,1022,1023,1024,1025,511][i % 8]
    start = [0, 1, 513, 1024][(i >> 3) % 4]
    step = [1, 2, 0, 1025][(i // 11) % 4]
    init = f'uint _1 = {start}u;\n    uint _2 = min(input(), {limit}u);'
    value = '_1' if i & 4 else '_4'
    update = f'uint _4 = _1 + {step}u;'
    if i & 32: update = f'uint _3 = _1; uint _4 = _3 + {step}u;'
    op = ['>=','>','<','<='][(i >> 2) % 4]
    test = f'bool _5 = uint({value}) {op} uint(_2);'
    exit_if = 'if (' + ('!' if op.startswith('<') else '') + '_5)'
    br = '_6 = true; if (_6) { break; }' if i & 16 else 'break;'
    cond = 'true'
    tail = exit_if + ' { ' + br + ' }'
    if i & 64:
        test = f'bool _5 = uint({value}) < {limit}u;'
        cond, tail = ('_5' if i & 8 else f'{value} <= {limit}u'), ''
    pieces = [update, '_1 = _4;', test, tail]
    if i & 128: pieces[1], pieces[2] = pieces[2], pieces[1]
    return kernel(init + '\n    do { ' + ' '.join(pieces) + ' } while (' + cond + ');')

def mixed(i):
    count = 16 + i * 3
    a = f'for (int x = 0; x < {count}; ++x) {{ a += x; }}'
    b = f'for (uint y = 0u; y < {1024-count+(i%3)-1}u; y++) {{ b += y; }}'
    extra = ['','while (busy()) {}', 'do { continue; } while (true);', 'for (;;) break;'][i % 4]
    return kernel('\n'.join([a, b, extra]))

def nested(i):
    # A '<' comparison in a do condition immediately precedes a body with
    # a template call in the scanner's concatenated loop context.
    sync = function('void meet', '', 'threadgroup_barrier(tg);')
    sync += function('void route', '', 'meet();')
    sub = f'do {{ route<uint>(); }} while (item < {2+i}u);'
    if i%3 == 0:
        # A standalone brace in column zero is also a function boundary.
        sub = f'while (active)\n{{\n    for (uint i = 0; i < {i}; ++i) {{ route<uint>(); }}\n}}'
    elif i%3 == 1:
        sub = f'while /* α */ (account < {2+i}u) {{ {sub} }}'
    else:
        sub = f'for /* α */ (;;) {{ {sub} }}'
    return kernel(sub, helpers=sync)

def malformed(i):
    cases = [
        kernel('for (int value : vec) { x++; }'),
        kernel('while (true) {}', f'device int& q [[buffer({abi.LOOP_SLOT})]]'),
        kernel('while (true) {}').replace('using namespace metal;', ''),
        kernel('while (true) '),
        kernel('while (true {}'),
        kernel('if (x) {} while (true);'),
        kernel('while (true) {}')[:-2],
        'kernel void main0() { while (true) {} }',
        kernel('while (true) {}').replace('kernel void', 'fragment void'),
        kernel('x = 1u;'),
        kernel('while (true) {} child(1;', helpers=function('void child','uint x','while (x) {}')),
    ]
    return f'// case {i}\n' + cases[i % len(cases)]

for i in range(256):
    prefix = 'Δ' * (1 + i % 8) + f' worker{i} '
    block = prefix + '{' * (1+i%12) + '🟦' + '}' * (1+i%12)
    params = f' a{i}, spvUnsafeArray<outer<uint, {2+i}>, {i+1}> ,,, b{i} '
    params += [',', ', int x', ', item<open', ', stray>,q', ', (one, two)'][i % 5]
    results = [
        rw.split_params(params),
        rw.block_end(block, len(prefix)),
        observe(rw.block_end, block[:-1], len(prefix)),
        observe(rw.block_end, block, [-1,0,1,len(block),-len(block)-1][i%5]),
    ]
    for shader in (graph, counted, post_test, mixed, nested, malformed):
        results.append(observe(rw.compute_loops, shader(i)))
    print(json.dumps(results,sort_keys=True,separators=(',',':')))
if installed:
    assert calls['compute'] >= 1500 and calls['params'] == 256 and calls['block_end'] >= 512, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} shader loop comparison failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_loops() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rewrite", "dm/gfx/tools/dmsh_rewrite.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete shader loop comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Shader loops differ in round {i}");
    }
    println!("256 loop rounds passed, including 1,536 compute rewrites");
    Ok(())
}
