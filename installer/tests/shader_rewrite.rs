//! Synthetic worker comparisons cover early Metal rewrites and refusals,
//! including direct, guarded and sparse floating-point atomic reductions.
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
        assert port == ('guards' if action == 'bounded_uniform_reads' else 'rewrite')
        calls[action] += 1
        return bridge(port, action, **fields)
    rw._feo_shader = audit

head = 'using namespace metal;\n'
mul = ('template<typename T, typename U, typename V>\n'
       '[[clang::optnone]] T spvMulExtended(V l, V r)\n'
       '{\n    return T{U(l * r), U(mulhi(l, r))};\n}\n')

def reduction(i, kind):
    n = 20 + 19*i
    flag, old, total, want, seen, found, a, b, result, new, pointer, temp, seen2 = (
        f'_{j}' for j in range(n, n+13))
    cond = f'uint(idx) < {1+i}u'
    buf = f'(*spvDescriptorSet0.cp_s{i%6})._m0'
    value = f'float({i}u)'
    idx = f'int(_{n+13})'
    page = f'_table, _{n+14}'
    def addr(g):
        expr = f'int({g})' if i & 8 else f'{g} ? {idx} : 0'
        return f'{buf}[{expr}]'
    load = f'{buf}[{idx}]'
    dest = '&'+load
    if kind:
        load = f'{a} ? {addr(a)} : 0u'
        dest = '&'+addr(b)
        if kind==2:
            if i & 4 and not i & 8: load = f'select(0u, {addr(a)}, {a})'
            load = f'dmsh_sparse_storage_load({a}, {page}, {load})'
    add = f'spvFAdd({old}, {value})' if i & 1 else f'{old} + {value}'
    rows = [f'bool {flag};','do','{']
    if kind: rows.append(f'    bool {a} = {cond};')
    rows += [f'    float {old} = as_type<float>({load});',f'    float {total} = {add};']
    if kind: rows.append(f'    bool {b} = {cond};')
    rows.append(f'    uint {want} = as_type<uint>({old});')
    if kind==2: rows.append(f'    uint {new} = as_type<uint>({total});')
    else: new = f'as_type<uint>({total})'
    def exchange(target, s):
        return [f'uint {s};','do','{',f'    {s} = {want};',
            f'}} while (!atomic_compare_exchange_weak_explicit((device atomic_uint*){target}, &{s}, {new}, memory_order_relaxed, memory_order_relaxed) && {s} == {want});']
    if kind:
        rows += [f'    uint {result};',f'    if ({b})','    {']
        rows += ['        '+r for r in exchange(dest,seen)]
        rows += [f'        {result} = {seen};','    }','    else','    {']
        if kind==2:
            rows += [f'        ulong {pointer} = dmsh_sparse_storage_address({page});',
                     f'        uint {temp};',f'        if ({pointer} != 0ul)','        {']
            rows += ['            '+r for r in exchange(f'(reinterpret_cast<device uint*>({pointer}))',seen2)]
            rows += [f'            {temp} = {seen2};','        }','        else','        {',
                     f'            {temp} = 0u;','        }',f'        {result} = {temp};']
        else: rows.append(f'        {result} = 0u;')
        rows.append('    }')
    else:
        rows += ['    '+r for r in exchange(dest,seen)]
        result = seen
    rows += [f'    uint {found} = {result};',f'    {flag} = int({found}) != as_type<int>({old});',f'}} while ({flag});']
    src = ''.join(' ' * (i%5) + row + '\n' for row in rows)
    mode = (i//16)%8
    if mode==1: src=src.replace(dest,dest.replace('cp_s','vp_s'))
    if mode==2: src=src.replace(f'&{seen},', '&_9999,')
    if mode==3 and kind: src=src.replace(cond,'false',1)
    if mode==4 and kind==2: src=src.replace(f'address({page})','address(_table, other)')
    if mode==5: src=src.replace('memory_order_relaxed','memory_order_acquire',1)
    if mode==6: return src
    return head + ('#define DM_ATOMIC_ADD_F32\n' if mode==7 else '') + src

def trial(i):
    out = {}
    def check(name, text):
        try:
            value = getattr(rw,name)(text)
            if name in ('per_vertex_prim','bounded_uniform_reads'): assert isinstance(value,tuple)
            if name=='bounded_uniform_reads': assert all(type(k)==int for k in value[1])
            if name=='bit0_mask' and text==value: assert text is value
        except ValueError as e:
            value=['ValueError', str(e)]
        out.setdefault(name,[]).append(value)
    case=i%16
    slot=i%23
    v=i%3
    loc=rw.PER_VERTEX_BASE+3*slot+v+(case==1)
    pv=f'\n    float4 dm_pv{slot}_{v} [[user(locn{loc}), flat]];'
    if i&16: pv+=f'\n    float4 dm_pv{slot}_0 [[user(locn{rw.PER_VERTEX_BASE+3*slot})]];'
    if i&32: pv+='\n    float4 dm_pv1_1 [[user(locn68), flat]];'
    if case==2: pv+=f'\n    float4 other [[user(locn{slot})]];'
    text=head+('\nstruct main0_in\n{' if case!=3 else '')+pv+'\n};\n'+f'in.dm_pv{slot}_{v}.z'
    check('per_vertex_locs', text)
    check('per_vertex', text)
    prim=f'\n    vertex_value<float4> dm_pv{slot} [[user(locn{slot+(case==4)})]];'
    prim+=f'\n    in.dm_pv{slot}.get(vertex_index::{("first","second","third")[v]})'
    if case==5: prim+='\nvertex_value<int> other;'
    check('per_vertex_prim',prim)
    check('precise',f'fast::max(x,{i}) + fast::clamp(x,0,1) + _fast::min() + fast::min(a,b);')
    operand=['a | b','(a | b)','(x ? y : z)','x && y','x & y','x ^ y','x','fn(a,b)'][case%8]
    check('bit0_operand',operand)
    ty='uint' if i&8 else 'int'
    more=['','    _3 += 2;\n','    foo(&_4);\n','    _4++;\n','    if (_3 == 0) return;\n'][(i//16)%5]
    body=f'{{\n    {ty} _3 = {operand} & 1;\n    bool _4 = _3 != 0;\n{more}    _{100+i} = _4 ? (-1) : 0;\n}}\n'
    check('bit0_mask',body+body.replace('_3 = ', '_7 = '))
    fence='void dmsh_tg_fence()\n{\n    if (x) { x++; }\n'+('' if case==7 else '}\n')
    check('tg_fence',f'// {i}\n'+('s' if case==6 else '')+fence)
    check('ldsm_barriers',f'// {i}\n'+(rw.LDSM_BARRIER+';\n')*(1+v)+rw.LDSM_BARRIER_DEVICE)
    check('mul_extended',f'// {i}\n'+(mul.replace('mulhi','other') if case==0 else mul*(1+(case==1))))
    for kind in range(3): check('float_add_msl',reduction(i,kind))
    bank=3+i%14
    row,component=divmod(bank-3,4)
    c='xyzw'[component]
    size=f'((*spvDescriptorSet0.cp_c{abi.CBSIZE_BANK})._m0[{row}].{c} >> 4u)'
    table=f'(*spvDescriptorSet0.cp_c{abi.SBLEN_BANK})._m0[{i%32}]'
    if i&64: table=table.replace('(*spvDescriptorSet0.', '').replace(')','')
    cond=f'    bool _20 = uint(_10) < {size};\n'
    read=f'(*spvDescriptorSet0.cp_c{bank})._m0[_20 ? _10 : 0].x'
    stored='(*spvDescriptorSet0.cp_s0)._m0[_22 ? _10 : 0]'
    sc=f'bool _22 = (uint(_10) + {table}.x) < {table}.{"w" if i&4 else "y"};\n'
    choice=f'_20 ? {read} : 0.0'
    if case==1: choice=choice.replace('[_20','[_21')
    if case==2: choice=f'({size}) ? 1 : 0'
    if case==3: choice='('+choice+')'
    if case==4: choice='f('+choice+')'
    # A rejected keyword prefix must leave the next guard visible.
    noise = 'xbool _7 = x ' if case==6 else ''
    check('select_guards',noise+cond+sc+choice+f';\nuint _1 = _22 ? {stored} : 0u;')
    comp=sc if i&1 else sc.replace('(uint(_10) + ','_10 + ').replace(') < ',' < ')
    if case==3: comp=comp.replace('uint(_10)','uint(f(_10))')
    check('sb_fits',('' if case==5 else head)+comp)
    definition=f'    int _10 = int(tid) & {i*19};\n'
    if case==1: definition='    int _10 = int(tid);\n'
    if case==2: read=read.replace('cp_c','fp_c')
    if case==3: read=read.replace('_10','_11')
    if case==4: read=read.replace('.x','[_55]')
    extra='    foo(_20);\n' if i&32 else ''
    shader='{\n'+definition+cond+f'    float _30 = select(0.0, {read}, _20);\n'+extra+'}\n'
    check('bounded_uniform_reads',shader+shader.replace(f'& {i*19};','& 7;'))
    cast=f'as_type<{ty}>((*spvDescriptorSet0.fp_c{bank})._m0[{i}].{c})'
    suffix=[' == 1',' != -2u',' == 2.0',' != 3x',' >= 4',' == _5',' & 5u',' & 10'][case%8]
    prefix=['2 == ', 'x2 == ', '-5u != ', '5 & ', '10u & ', '12345678901234567890 == '][(i//8)%6]
    source=cast+suffix+';\n'+prefix+cast+';\n'
    if i&128: source+=cast+' & 5;\n'+cast+' & 10;\n'
    check('uniform_tests',('' if case==7 else head)+source)
    return out

for i in range(256):
    values = trial(i)
    print(json.dumps(values,sort_keys=True,separators=(',',':')))
if installed:
    assert len(values)==14 and all(calls[name]>=256 for name in values), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} shader rewrites failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed shader library"]
fn shader_rewrite() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-rewrite", "dm/gfx/tools/dmsh_rewrite.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete shader rewrite comparison"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Early shader rewrites differ in case {i}");
    }
    println!("256 rounds across 14 shader rewrites passed, including 768 atomic reductions");
    Ok(())
}
