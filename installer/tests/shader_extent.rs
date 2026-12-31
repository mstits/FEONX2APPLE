//! Compare interval proofs, C1 bank eligibility and exact uniform/storage
//! table rows against the pinned tools on synthetic generated MSL.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, random, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import cb_extent as cb, c1_guard as c1, dmsh_abi as abi
assert Path(cb.__file__) == tools / 'cb_extent.py'
assert Path(c1.__file__) == tools / 'c1_guard.py'
installed = sys.argv[2] == 'installed'
calls = []
if installed:
    invoke = cb._feo_shader
    def count(stage, action, **fields):
        assert stage == 'extent'
        calls.append(action)
        return invoke(stage, action, **fields)
    cb._feo_shader = c1._feo_shader = count

rng = random.Random(792463)
kinds = ('int','uint','long','ulong','char','uchar','short','ushort','bool')
atoms = ('0', '1', '-1', '7u', '4094', '4095', '0xffffffffu', '0x80000000',
         '2147483647','18446744073709551615u','0xFFFFFFFFFFFFFFFF','4294967296U',
         'true','false','(in.attr[1]).x','tid','3.5e-7f','_1','_2','_3',
         'as_type<uint>(_4)','as_type<float>(1u)','as_type<uchar>(0)','uint(tid)')
ops = ('+', '-', '*', '/', '%', '<<', '>>', '&', '|', '^', '<', '>', '>=', '<=',
       '&&', '||', '==', '!=')
writes = ('','== 1', '!= 1', '=7', '+=3','-=2','*=2','/=2','%=3','|=7','^=3',
          '&=2','>>=2','<<=3','++','--',' + 1',' && flag')
special = (
    'min(int(short(_1)), 15)', 'min(int(uint(tid)), 15)', 'min(int(tid & 65535u) * 65536, 15)',
    '((uint(tid & 15u) - 1u) >> 1u) + 1u', '(uint(tid) >> 28u) & 15u',
    'uint(1) << 32u', 'ulong(1) << 63', '0xFFFFFFFFFFFFFFFFu * 0xffffffffffffffffu',
    'clamp(x, 2, 1)', 'clamp(unknown, 3u, 15u)', 'max(1, min(int(tid),9))',
    'b ? 9 : x ? 1 : 2', 'b ? 0 : -1', '(~tid) & 3', '+!tid', '1 + 3 * 2 << 4',
    '1 +', '01', '0.0f', 'foo(a,b,c).y', 'ptr[0] & 7u', '(int)tid', '', '1; 2',
    'as_type<short> (x)', 'as_type<int>(tid) >> 29', '_20', '_21', '_22', '_90')
for i in range(512):
    stage = ('vp','fp','cp','gp','tp','mp')[i%6]
    register = i%19
    n = i%32
    c = f'{stage}_c{register+3}'
    s = f'{stage}_s{register}'
    bindings = [dict(kind=abi.KIND_CBUF, msl_name=c, reg=register),
                dict(kind=abi.KIND_CBUF, msl_name=c+'0', reg=37),
                dict(kind=abi.KIND_CBUF, msl_name='unused', reg=45),
                dict(kind=abi.KIND_SBUF, msl_name=s, reg=register),
                dict(kind=abi.KIND_SBUF, msl_name=s+'0', reg=30),
                dict(kind=abi.KIND_SBUF, msl_name=s+'0', reg=30),
                dict(kind=abi.KIND_SBUF), dict(kind='sampler',reg=6)]
    rng.shuffle(bindings)
    a,b = rng.choice(atoms),rng.choice(atoms)
    op = ops[i%len(ops)]
    t = kinds[i%len(kinds)]
    exprs = [f'{a} {op} {b}', f'{t}({a}) {op} {t}({b})', f'({a} & {n}u) + {n}u',
             f'clamp({a}, {t}(0), {t}({n}))',f'flag ? {a} : {b}',f'min({a},{b})',
             f'max({a},{b})',f'as_type<{t}>({a}) >> {n}', special[i%len(special)]]
    intro = [f'uint _1 = tid & {n}u;', f'{t} _2 = {t}(_1 + 1u);',
             'uint _3 = _2 & 7u;', 'int _20 = _21;', 'int _21 = _20;', 'uint _22 = _22;']
    if i%5 == 1: intro += intro[:3]
    if i%7 == 1: intro += ['int _2 = 3;']
    if i%6 == 1: intro += ['_1 '+rng.choice(writes)+';']
    if i%8 == 2: intro += ['++_2; _3--; -- _1;']
    if i%13 == 0: intro += ['uint _50 = 1u;']+[f'uint _{j} = _{j-1} + 1u;' for j in range(51,91)]
    intro += ['a._1 = 9; x_2 = 8; bool _46 = _1 == _3;']
    src = '\n'.join(intro) + '\n'
    src += f'constant block* {c} [[id(0)]]; constant block* {c}0[[id(1)]]; device block* {s} [[id(2)]];\n'
    src += f'// π{c} {c}π _{c} {c}_tail\n'
    src += f'float4 v = (*spvDescriptorSet0.{c})._m0[{exprs[i%9]}];\n'
    src += f'float4 x = (*spvDescriptorSet0.{c}0)._m0[{[0,4094,4095,4096,-1][i%5]}];\n'
    if i%4 == 1: src += f'pass(spvDescriptorSet0.{c});\n'
    if i%3 == 2: src += f'float4 z = (*spvDescriptorSet0.{c})._m0[_3];\n'*2
    if i%11: src += f'float4 d = (*spvDescriptorSet0.{stage}_c1)._m0[{exprs[(i+1)%9]}];\n'
    if i%5: src += f'float4 e = (*spvDescriptorSet0.{stage}_c1)._m0[{i%65}];\n'
    sb = f'(*spvDescriptorSet0.{s})._m0[index[a[i]]].field[2].x'
    src += sb + ' \t' + writes[i%len(writes)] + ';\n'
    if i%9 == 0: src += 'atomic(&' + sb + ');\n'
    if i%10 == 3: src += f'pass(spvDescriptorSet0.{s}0);\n'
    if i%8 == 4: src += f'(*spvDescriptorSet0.{s}0)._other[3];\n'
    if i%7 == 2: src=src.replace('\n','\r\n')
    reflection = json.dumps(dict(c1='00'*((i*13)%776), bindings=bindings)).encode()
    spans = [None,b'{',b'{}',b'{"c1":""}',reflection]
    calls.clear()
    sizes = [c1.c1_span_of(r) for r in spans]
    defs = c1.definitions_of(src)
    lazy = c1.Definitions(src)
    evaluator = c1.Interval(lazy)
    bounds = [evaluator.expression(e) for e in exprs]
    assert all(type(v) is tuple for v in bounds)
    uses = [cb.uses_of(src, name) for name in (c, s, c+'0', 'missing', 'spvDescriptorSet0.'+c, c+')','')]
    uniform = cb.extents(src,bindings)
    storage = cb.unwritten(src,bindings)
    assert uniform[45]==0 and storage==sorted(set(storage))
    if installed:
        assert set(calls) == {'uses', 'definitions', 'expression', 'extents', 'unwritten', 'span'}
    calls.clear()
    row = cb.tokens(reflection,src.encode())
    unproven = [c1.unproven_in(src,r) for r in spans]
    if installed: assert calls == ['tokens'] + ['unproven']*len(spans)
    assert row == ' '.join([f'{k}:{v}' for k,v in sorted(uniform.items())] + [f's{k}' for k in storage])
    assert all(cb.tokens(r,m)=='' for r,m in ((None,b''),(b'{',b''),(b'{}',b''),
        (reflection,None),(reflection,b'\xff'),(b'\xff',src.encode())))
    # Exercise the installed workers with a cold and a warm memo. The
    # second read of identical files must reuse both previously computed rows.
    if i%2 == 0:
        key = '00000000000000ab'
        path = key+'_b.json'
        metal = key+'_b.metal'
        Path(path).write_bytes(reflection)
        Path(metal).write_bytes(src.encode())
        calls.clear()
        c1._memo_start({})
        cold = (cb.memo_row(path), c1.unproven(('.',metal)))
        assert cold[0][2] == key+'\t'+row
        assert cold[1][2] == (key if unproven[-1] else None)
        if installed: assert calls == ['tokens', 'unproven']
        c1._memo_start({digest:answer for digest,answer,_ in cold})
        calls.clear()
        assert (cb.memo_row(path), c1.unproven(('.',metal))) == cold and not calls
        c1._memo_start(None)
    print(json.dumps([i, defs, bounds, uses, uniform, storage, row, sizes, unproven],separators=(',',':'),sort_keys=True))
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn shader_extent_tables() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-extent", "dm/gfx/tools/cb_extent.py"),
        (".feo-shader-guard", "dm/gfx/tools/c1_guard.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} shader extent trials failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 512,
            "Incomplete {mode} shader extent trials"
        );
        Ok(rows)
    };
    let original = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in original.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Shader extent case {i}");
    }
    println!("512 shader table cases with 4,608 expressions matched the pinned tools");
    Ok(())
}
