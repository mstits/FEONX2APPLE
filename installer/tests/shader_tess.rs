//! Compare complete hull and domain text, ordered metadata and failures
//! against the pinned reflector. All control sections and SPIR-V are synthetic.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
from pathlib import Path
import hashlib, json, struct, sys
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_tess as t
assert Path(t.__file__) == tools / 'dmsh_tess.py'
installed = sys.argv[2] == 'installed'
calls = []
if installed:
    invoke = t._feo_shader
    def audit(stage, action, **fields):
        assert stage == 'tess'
        calls.append(action)
        return invoke(stage, action, **fields)
    t._feo_shader = audit

def control(i, ampere, mask):
    ctl = bytearray(0xe0 if ampere else 0x880)
    struct.pack_into('<2I', ctl, 0, 0x98761234, 0xc9 if ampere else 1)
    fields = [(4,7,0x8e7a)[i%3], (0x202,0x8e7b,0x8e7c)[i//3%3], i//9%2, 0x900+i//18%2]
    if i%7 == 0: fields[(i//7)%4] = 0xffffffff
    if ampere:
        struct.pack_into('<8I', ctl, 0x58, *fields, *(mask & (1 << j) for j in range(4)))
    else:
        struct.pack_into('<4I', ctl, 0x738, *fields)
    return ctl

def binary(i, ids, loc):
    rows=[]
    for j, key in enumerate(ids):
        rows.append((59, 1, key, 1 if j in (0,1,4) else 3))
        rows.append((71, key, 30, loc[j]))
        if j in (1,3): rows.append((71,key,15))
    rows += [(71,91,11,i), (59,1,91,1), (59,1,92,12), (71,93,30,6),
             (71,94), (71,95,11), (59,1,93), (99,i,71)]
    if i%2: rows.reverse()
    if i%3 == 1: rows.extend([(59,1,91,3), (71,91,11,i+1)])
    words = [0x07230203,0x10000,0,max(ids)+1,0]
    for op in rows:
        words.extend([len(op)<<16 | op[0], *op[1:]])
    return struct.pack(f'<{len(words)}I', *words)

def block(name, fields):
    return f'struct main0_{name}\n{{\n' + ''.join(f'    {field};\n' for field in fields) + '};\n\n'

def trial(i):
    calls.clear()
    digest = hashlib.sha256(t.TESS_MSL.encode())
    def add(value):
        digest.update(json.dumps(value,ensure_ascii=False,separators=(',',':')).encode())
    def reject(fn, *args):
        try: fn(*args)
        except (ValueError, KeyError, struct.error, OSError) as exc:
            add([type(exc).__name__,str(exc)])
        else: raise AssertionError(f'case {i}: expected failure from {fn.__name__}')
    hs = control(i, True, i%16)
    ds = control(i+31, True, i//16)
    old = control(i,False,15)
    hm = t.control_mode(hs,'hs')
    dm = t.control_mode(ds)
    add([hm,dm,t.control_mode(old),t.control_mode(old,'hs'),
         t.control_mode(ds[:i%0x79],'hs'),t.control_mode(old[:0x740+i%16])])
    hmask, dmask = t.mode_bits_mask(hm), t.mode_bits_mask(dm)
    assert isinstance(hmask,tuple) and isinstance(dmask,tuple)
    add([hmask,dmask,t.resolve_mode(*dmask,*hmask),t.resolve_mode(*dmask)])
    full = dict(mode=('triangles','quads')[i%2],
                spacing=('equal','fractional_odd','fractional_even')[i//2%3],
                winding=('cw','ccw')[i//6%2],point_mode=False)
    add([t.mode_bits(full),t.mode_bits_mask(full),t.mode_bits(dict(full,mode='isolines'))])
    partial = {key:value for j,(key,value) in enumerate(full.items()) if i & (1<<j)}
    reject(t.mode_bits, dict(full,spacing=f'bad{i}') if i%2 else dict(spacing='equal'))

    ids = [10000+i*5+j for j in range(5)]
    loc = [(i*7+j*5)%32 for j in range(5)]
    a,b,c,d,e = [f'm_{key}' for key in ids]
    spv = Path('patch ü.spv')
    data = binary(i,ids,loc)
    spv.write_bytes(data)
    rows = t.spirv_io(spv)
    assert rows[ids[3]]['patch'] and rows[ids[4]]['location'] == loc[4]
    add(rows)
    ty, other = ('float','int','uint')[i%3], ('uint','int','float')[i//3%3]
    width = ('','1','2','3','4')[i%5]
    inputs = [f'{ty}{width} {a} [[attribute({loc[0]})]]', f'{other}4 {e} [[attribute({loc[4]})]]']
    if i%2: inputs.insert(0,'float4 gl_Position [[attribute(31)]]')
    cp = i%32+1
    output = f'{ty}4 {c}'
    header = block('in',inputs) + block('out',[output,'float4 gl_Position'])
    if i%4: header += block('patchOut',[f'{other}4 {d}'])
    hull = (header + 'kernel void main0(main0_in in [[stage_in]], uint gl_InvocationID, '
            'threadgroup main0_in* gl_in [[threadgroup(0)]])\n{\n'
            f'    device main0_out* gl_out = &spvOut[gl_PrimitiveID * {cp}];\n'
            '    gl_in[gl_InvocationID] = in;\n'
            f'    gl_out[0].{c} = gl_in[_{i}].{e};\n    use(gl_in[_{i+17}], other_gl_in[_3]);\n}}\n')
    result = t.hull(hull, spv, hm if i%3 else None)
    assert isinstance(result, tuple) and result[1]['out_cp'] == cp
    assert result[1]['in_bytes'] == len(inputs)*16 and f'dm_gin(gl_in, _{i},' in result[0]
    add(result)
    bad_hull = (
        hull.replace('kernel void','vertex void'),
        hull.replace('spvOut[','out['),
        hull.replace('struct main0_in','struct other'),
        hull.replace(f'attribute({loc[0]})', 'attribute(99)'),
        hull.replace(f'attribute({loc[0]})', 'user(a)'),
        hull.replace('struct main0_out','struct bad_out'),
        hull.replace(output, f'{ty}2 {c}'),
        hull.replace(output+';',output+';\n    '+output+';'),
        hull.replace(output, f'{ty}4 {a}'),
        hull.replace(output, f'{ty}4 invalid'),
        hull.replace('threadgroup(0)','threadgroup(1)'),
        hull.replace('gl_InvocationID] = in;', 'gl_InvocationID] = x;'),
        hull.replace(')]])\n{\n', ')]])\n{ '),
        hull.replace(output, f'{ty}4 {d}'),
        hull.replace(output, f'half4 {c}'),
        hull.replace(f'attribute({loc[0]})','attribute(bad)'))[i%16]
    reject(t.hull,bad_hull,spv,hm)

    # Procedural, patch-only and per-control-point domains. Integer slots
    # must be reinterpreted while float slots can be read directly.
    header = block('out',['float4 pos [[position'+(', invariant' if i%2 else '')+']]'])
    params = []
    kind = i%4
    if kind:
        patch = []
        if kind != 2: patch.append(f'{other}4 {b} [[attribute({loc[1]})]]')
        if kind >= 2:
            header += block('in',[f'{ty}4 {a} [[attribute({loc[0]})]]','float4 gl_Position [[attribute(0)]]'])
            patch.append('patch_control_point<main0_in> gl_in')
        header += block('patchIn',patch)
        params.append('main0_patchIn patchIn [[stage_in]]')
    if i&4: params.append('uint gl_PrimitiveID [[patch_id]]')
    if i&8: params.append('constant spvDescriptorSetBuffer0& d [[buffer(0)]]')
    params.append('float3 gl_TessCoord [[position_in_patch]]')
    entry = f'[[ patch(triangle, {cp}) ]] vertex main0_out main0('
    domain = (header + entry + ', '.join(params) + ')\n{\n    main0_out out = {};\n'
              '    uint gl_PatchVerticesIn = '+('patchIn' if kind else '_0')+'.gl_in.size();\n'
              f'    if (x) {{ out.pos = float4(gl_TessCoord, {i}.0); }}\n    return out;\n}}\n// suffix\n')
    mode = full if i%3 else partial
    result = t.domain(domain, str(spv), mode)
    assert isinstance(result,tuple) and result[1]['cp_slots'] == 33 and result[0].endswith('// suffix\n')
    assert ('dm_cps<main0_in> gl_in' in result[0]) == (kind >= 2)
    add(result)
    bad_domain = [domain.replace('[[ patch(', '[[ other('),
                  domain.replace('float3 gl_TessCoord [[position_in_patch]]', 'float3 unknown'),
                  domain.replace('[[position', '[[normal'),
                  domain.replace('return out;', 'return x;'),
                  domain.replace('struct main0_patchIn','struct unrelated') if kind else
                  domain.replace(entry,entry+'main0_patchIn patchIn [[stage_in]], ')]
    if kind != 2 and kind:
        bad_domain += [domain.replace(f'{other}4 {b}',f'{other} {b}'),
                       domain.replace(f'{other}4 {b}',f'{other}4 {a}'),
                       domain.replace(f'{other}4 {b}', f'half4 {b}')]
    if kind >= 2:
        bad_domain += [domain.replace(f'{ty}4 {a}',f'{ty}2 {a}'),
                       domain.replace(f'{ty}4 {a}',f'{ty}4 {c}'),
                       domain.replace(f'{ty}4 {a}',f'bool4 {a}')]
    reject(t.domain,bad_domain[i//4%len(bad_domain)],spv,mode)
    missing = Path('absent.spv')
    reject(t.domain,domain,missing,(None,dict(mode='isolines'),dict(point_mode=True),dict(spacing='bad'))[i%4])
    reject(t.spirv_io,missing)
    assert spv.read_bytes() == data
    spv.write_bytes(data + (b'x', b'xx', b'xyz', bytes(4),struct.pack('<I',7<<16|59))[i%5])
    reject(t.spirv_io,spv)
    reject(t.hull,'',spv)
    if installed:
        expected = dict(hull=3,domain=3,io=3,control=6,bits=3,mask=3,resolve=2)
        assert {key:calls.count(key) for key in calls} == expected, calls
    return digest.hexdigest()

for i in range(256):
    print(trial(i))
"#;

#[test]
#[ignore = "requires setup and the pinned shader chain"]
fn shader_tessellation() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-tess", "dm/gfx/tools/dmsh_tess.py"),
    ])?;
    let probe = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), CASES, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 256, "Incomplete tessellation probe");
        Ok(rows)
    };
    let pinned = probe("reference")?;
    let actual = probe("installed")?;
    for (i, (expected, observed)) in pinned.lines().zip(actual.lines()).enumerate() {
        ensure!(expected == observed, "Tessellation differs at case {i}");
    }
    println!(
        "256 hull/domain pairs and 1,792 rejected inputs matched the pinned tessellation pass"
    );
    Ok(())
}
