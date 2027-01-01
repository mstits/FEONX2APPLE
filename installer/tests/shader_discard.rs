//! Compare fragment control flow, untouched lines and rewrite counts to
//! the pinned worker. These inputs require neither game data nor a GPU.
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
calls = collections.Counter()
changes = collections.Counter()
if installed:
    bridge = rw._feo_shader
    def observe(stage, action, **fields):
        if stage == 'discard': calls[action] += 1
        return bridge(stage, action, **fields)
    rw._feo_shader = observe

discard = 'discard_fragment();'
blend = 'dm_blend0(out, dm_blend);'
ret = 'return out;'
write = 'out.rgba = float4(in.v);'
unsafe_array = '''template<typename T, size_t N>
struct spvUnsafeArray
{
    device T& operator [] (size_t j) device { return data[j]; }
};
'''
pool = '''template<typename P> void dm_pool_mark(P p)
{
    device atomic_uint* q = p;
    atomic_fetch_or_explicit(q, 1, memory_order_relaxed);
}
'''

def block(test, *lines):
    return [test, '{', *('    '+l for l in lines), '}']

def branch(test,*lines):
    return block(f'if ({test})',*lines)

def run(name, source):
    result = getattr(rw,name)(source)
    assert isinstance(result,tuple) and len(result)==2
    text, count = result
    assert isinstance(count,int) and count>=0
    if count:
        changes[name] += 1
        assert source!=text
    else:
        assert source is text
    return result

def trial(i):
    case = i % 32
    t, u, v, w = [f'_{i*4+j}' for j in (10,11,12,13)]
    cond = t if i&32 else '!'+t
    other = u if i&64 else '!'+u
    helper_name = f'shade_{i}'
    prefix = (f'// \u03bc {i} \u2603\nusing namespace metal;\n'
              'struct main0_out\n{\n    float4 rgba [[color(0)]];\n};\n')
    defs = [f'bool {t} = in.v > {i}.0f;',f'bool {u} = in.u > 2.0f;',
            f'bool {v} = {cond} && {other};',f'bool {w} = in.v > {i}.0f;']
    guards = [blend] if i&128 else []
    def shader(body, before='', void=False, end=True):
        ty = 'void' if void else 'main0_out'
        rows = ([] if void else ['main0_out out = {};']) + defs + body
        if end: rows += ([] if void else [write,*guards,ret])
        text = (prefix+before+f'fragment {ty} main0(main0_in in [[stage_in]])\n' +
                '{\n'+''.join(f'    {l}\n' for l in rows)+'}\n// end\n')
        return text

    first, second = branch(cond,discard), branch(other,discard)
    dead = branch(cond,write,*guards,ret)
    # Demand a positive result per round before checking guarded shapes.
    cleaned = run('discard_outputs', shader(first+dead))
    merged = run('discard_unify', shader(first+dead+second+branch(other,ret)))
    delayed = run('discard_late', shader(first+second))
    assert [cleaned[1],merged[1],delayed[1]]==[1,2,2]

    expr = ['float4(in.v)','as_type<float4>(_75)','side_effect()','_80++',
            'static_cast<float>(_7)','(_7 = 1)','float4(a == b)','fabs(_99)'][i%8]
    set_out = 'out.rgba.xy = '+expr+';'
    dirty = branch(cond,set_out,*guards,ret)
    returns = [
        first+dirty, [discard,set_out,ret], first+branch(other,write,ret),
        first+branch(cond,'/* keep */ '+write,ret), first+branch(cond,'if (ok)','    '+write,ret),
        first+[f'{t} = false;']+dead, first+[f'touch(&{t});']+dead,
        first+[f'{t}++;']+dead, ['if (flag)','    '+discard,write,ret],
        branch(v,discard)+branch(other,*branch(cond.replace(t,w),write,ret)),
        block('switch (key)','case 1:',discard,'case 2:',write,ret),
        block('switch (key)','case 1:',discard,write,ret,'default:',write,ret),
        branch(other,*first)+dead, first+['goto skip;','skip:']+dead,
        ['// '+discard]+dirty, first+branch(cond,write,'// break the run',ret)
    ]
    output = shader(returns[i%len(returns)], 'void ref(thread bool& b);\n' if case==16 else '')
    if case==17: output=output.replace('    ', '\t')
    if case==18: output=output.replace('fragment main0_out main0(', 'fragment main0_out main0_alt(')
    if case==19: output=output.replace('main0_in in [[stage_in]]','bad&')
    if case==20: output=output.replace('fragment','static main0_out dm_body_main0() { return {}; }\nfragment',1)
    if case==21: output=output.rsplit('}',1)[0]
    if case==22: output=output.replace('\n','\r\n')
    if case==23: output=output.replace('if (','/* \u03bc */ if (')
    drops = run('discard_outputs',output)

    # Each hard barrier ends one region. Loops divide it again unless quad
    # operations require all lanes to stay together beyond a loop.
    sample = 'tex.sample(smp, float2(in.v, f(a,b)))'
    explicit = 'tex.sample(smp, uv, level(2.0f))'
    ops = [sample,explicit,'tex.sample_compare(smp, uv, depth)',
        'tex.sample(smp, uv, gradient2d(ddx,ddy))','tex.calculate_clamped_lod(smp,uv)',
        'dfdx(in.u)','dfdy(in.u)','fwidth(in.u)','spvQuadSwapHorizontal(v)',
        'quad_shuffle_xor(v,1)',helper_name+'(a)', 'tex.sample(smp, uv, bias(1))',
        'tex.sample(smp, level(1), uv)', 'tex.sample(smp, f(level(1),x))',
        'tex.sample(smp, uv,','tex.sample(smp,uv,level(1)) + '+sample]
    op = 'float4 c = '+ops[i%len(ops)]+';'
    helper = ('static inline __attribute__((always_inline)) float4 '+helper_name+'(float x)\n'
              '{\n    return '+(sample if i&16 else explicit)+';\n}\n')
    void = bool(i&64)
    exit_stmt = 'return;' if void else ret
    early = branch(cond,exit_stmt)
    loop = block('for (int j=0; j<count; ++j)','sum += j;')
    barriers = ['tex.write(value, pos);','atomic_add(p, v);', 'a._m0[i] = 1;',
                'simd_is_helper_thread();','dmsh_raw_load(p);', 'threadgroup_barrier();',
                'a._m0[i] == 1;', 'reinterpret_cast<device uint*>(p);']
    split = first+early+second+branch(other,exit_stmt)
    snippets = [
        first+early+[op],first+early+loop+[op],first+block('while (run)',op),
        split+[op],split+[barriers[(i//32)%8]]+split,first+early+['if (ok)']+second,
        first+early+branch(other,op)+block('else','uint n = 3;'),
        first+early+block('do',op)+['while (run);'],
        first+loop+second+loop+[op], first+early+[write,op],
        first+early+[op]+second,first+early+['bool dm_disc = false;',op],
        first+early+[barriers[(i//32)%8],op],first+early+['/*'+sample+'*/',op],
        first+early+['goto done;',op,'done:'],first+early+loop+branch(other,op),
    ]
    tail = [exit_stmt] if void and i&128 else []
    src = shader(snippets[(i//2)%len(snippets)]+tail,helper,void)
    unified = run('discard_unify',src)
    # Resolve each float4 by its actual color index. Integer outputs and a
    # dual-source blend weight must not enter the rounding mask.
    fields = [f'float4 rgba [[color({i%8})]];', f'uint4 uint_{i} [[color(7)]];',
              f'float4 weight_{i} [[color(0), index(1)]];']
    if i & 1: fields.append(f'float4 alt_{i} [[color({(i+2)%8})]];')
    base = shader(first+dead).replace('    '+blend+'\n','')
    base = base.replace('float4 rgba [[color(0)]];', '\n    '.join(fields))
    if i & 2: base = base.replace('main0_in in [[stage_in]]','')
    if i & 4: base = base.replace('fragment main0_out','[[early_fragment_tests]] fragment main0_out')
    guarded = run('blend_zero',base)
    assert guarded[1]==2 and guarded[0].count(blend)==2
    assert f'dm_o.weight_{i}' not in guarded[0]
    assert run('blend_zero',guarded[0])[1]==0
    bad = [base.replace('float4','half4'),
           base.replace(ret,'if (valid) '+ret,1),
           base.replace(ret,'// return\n        '+ret,1),
           base.replace('main0(',f'main0(constant uint& b [[buffer({abi.BLEND_BUFFER})]], '),
           base.replace('main0(', 'main0_a('),
           base.replace('main0(', 'main0(constant uint& b [[function_constant(1)]], '),
           base.replace('fragment','static main0_out dm_body_main0() { return {}; }\nfragment'),
           base.replace('main0_out main0(', 'other_out main0(')][i%8]
    assert run('blend_zero',bad)[1]==0

    # Compare the same order used by the shader finisher.
    shaded = run('blend_zero',src.replace('    '+blend+'\n',''))
    a = run('discard_outputs',shaded[0])
    b = run('discard_unify',a[0])
    c = run('discard_late',b[0])

    veto = ['simd_all(flag);','quad_any(flag);','spvSubgroupBroadcast(v,0);',
            'tex.atomic_add(pos,v);','device uint* p;', 'const device uint* p;',
            'device const uint* p;', 'coherent uint* p;', 'bool dm_late = true;',
            'goto done;', 'quad_shuffle_xor(v,1);','// device write',
            'float x = dfdx(in.v);','/* atomic_add(p,v); */','tex.write(a,b);',
            'bool helper = simd_is_helper_thread();']
    body = first+[veto[case%16]]
    if i & 32: body += branch(other,*first)
    before = [pool,unsafe_array,'void ref(device uint& x);\n',''][i//64]
    last = shader(body,before)
    if case==16: last=last.replace('    '+ret,'    if (done)\n        '+ret)
    if case==17: last=last.replace(discard,discard+' '+ret)
    if case==18: last=last.replace(discard,discard+'\n        '+ret)
    if case==19: last=last.replace(write,'')
    if case==20: last=last.replace(write,'// ignored\n    '+ret)
    if case==21: last=last.replace(ret,'\n    '+ret)
    if case==22: last=last.replace(discard,'/* '+discard+' */')
    if case==23: last=last.replace('    '+ret, '    '+blend+'\n\n    '+ret)
    late = run('discard_late',last)
    return [cleaned,merged,delayed,drops,unified,guarded,shaded[1],a[1],b[1],c,late]

for i in range(256):
    print(json.dumps(trial(i),separators=(',',':')))
for name in ['discard_outputs','discard_unify','discard_late','blend_zero']:
    assert changes[name]>=256, changes
    if installed: assert calls[name]>=256, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} fragment discard rewrites failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_discard() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rewrite", "dm/gfx/tools/dmsh_rewrite.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete fragment discard comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Fragment discard rewrites differ in case {i}");
    }
    println!(
        "256 rounds of blend guards, discarded outputs, exit unification and late discard passed"
    );
    Ok(())
}
