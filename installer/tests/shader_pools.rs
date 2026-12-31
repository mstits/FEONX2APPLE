//! Compare rewritten MSL, argument-buffer bindings, early-Z choices and
//! rejection messages through both the pinned and the installed reflector.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import hashlib, json, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_reflect as r
assert Path(r.__file__) == tools / 'dmsh_reflect.py'
installed = sys.argv[2] == 'installed'
calls = []
if installed:
    invoke = r._feo_shader
    def audit(stage, action, **fields):
        if stage == 'pools': calls.append(action)
        else: assert (stage, action) == ('ryu_resources', 'reflect')
        return invoke(stage, action, **fields)
    r._feo_shader = audit

accessor = '''    device T& operator [] (size_t pos) device
    {
        return elements[pos];
    }
'''
effects = ('', 'discard_fragment();', 'float d [[depth(any)]];', 'uint m [[sample_mask]];',
           'uint s [[ stencil ]];', 'out.write(p, q);', 'atomic_or_explicit(w, b, order);',
           'device uint* d;', 'const device uint* q;', 'f(reinterpret_cast<device int*>(q));',
           'dm_buffer_write(b, i, v, c);', 'img.atomic_fetch_add(i, 1);', 'keep_discard_fragment();')
def descriptor(rows):
    return 'struct spvDescriptorSetBuffer0\n{\n' + ''.join(
        f'    array<{el}, {n}> {name} [[id({j*1048576})' +
        (', raster_order_group(3)' if j%2 else '') + ']];\n'
        for j,(el,n,name) in enumerate(rows)) + '};\n'

def trial(i):
    calls.clear()
    digest = hashlib.sha256()
    def add(value):
        digest.update(json.dumps(value, separators=(',',':')).encode())
    def good(src):
        out = r.pool_arrays(src)
        add([out, r.fragment_stores(out), r.pool_early_variant(out)])
        return out
    def reject(src):
        try: r.pool_arrays(src)
        except ValueError as ex: add(str(ex))
        else: raise AssertionError(f'Unexpected pool rewrite at {i}: {src}')
    n = (33, 64, 4096, 1048576)[i%4]
    ty = ('float', 'uint', 'int')[(i//4)%3]
    el = f'texture2d<{ty}>'
    idx = f'int(table[k[{i}u]] + {i*3}u)'
    tex, sam = f'fp_t{i}_cb0_40000000', f'fp_s{i}_cb0_40000000'
    if i%3 == 1:
        tex = f'fp_t_cb{3+i%14}_{i:X}'
        sam = tex + 'Smplr'
    if i%3 == 2:
        tex = f'fp_t_cb{196611+i%14}_{(0x10570000+i):X}'
        sam = tex + 'Smplr'
    head = descriptor([(el,n,tex), ('sampler',4096,sam), ('texture2d<float>',i%32+1,'fp_t2d_cb14_0')])
    effect = effects[i%len(effects)]
    entry = ('fragment float4 main0()', 'kernel void main0()', '[[early_fragment_tests]] fragment float4 main0()')[i//3%3]
    body = entry + '\n{\n    ' + f'd.{tex}[{idx}].sample(d.{sam}[k], uv);\n    ' + effect + '\n}\n'
    out = good((accessor if i%2 else '') + head + body)
    add(r.reflect(f'synthetic{i}', 'ps', out, dict(sbufs=[],cbufs=[])))
    add([r.fragment_stores(body), r.pool_early_variant(r.POOL_MARK + accessor + body)])
    short = descriptor([(el,i%33,tex), ('sampler',32,sam)]) + body
    assert good(short) == short
    reject(head + body + f'alias(d.{tex});')
    reject(head + f'd.{tex}[{idx}')
    row = f'cp_t{i}_cb0_40000001'
    img = f'cp_i{i}_cb0_40000000_r32ui'
    buf = f'cp_ib{i}_cb0_40000000_'
    bel = f'texture_buffer<{ty}, access::read_write>'
    mode = ('read','write','read_write')[i%3]
    binding = descriptor([(el,n,row), (f'texture3d<float, access::{mode}>',n,img), (bel,n,buf)])
    fetch = f'd.{row}[{idx}].read(uint2({i}, 3), {i%4})'
    read = f'd.{buf}[{idx}].read(({fetch}).x)'
    op = (f'.write(uint4(1, 2, 3, 4), {read}.x)', '.get_width()', f'.read({i})',
          f'.atomic_fetch_add(coords[{i}], vec(a,b), m)')[i%4]
    kernel = entry + '\n{\n' + f'spvImageFence(d.{buf}[j]); d.{img}[a].read(p); d.{buf}[k]{op}; {read};' + '\n}\n'
    out = good(binding + kernel)
    add(r.reflect(str(i), 'cs', out, dict(sbufs=[], cbufs=[])))
    bad = ('.sample(a,b)', '.write(a)', '.write(a,b,c)', '.atomic_add(i)', '.read(f(x)')[i%5]
    reject(binding + f'd.{buf}[{idx}]' + bad)
    reject(binding + f'd.{row}[0].read(uint2({i}, 1))')
    reject(descriptor([('depth2d<float>', n, row)]))
    add([r.pool_fallback(tex), r.pool_image(img), r.pool_row_fetch(row), r.pool_index_end('p['+idx+']',2,tex),
         r._member_prefix('x = d.a'+str(i)+'.',len('x = d.a'+str(i)+'.')),
         r._buffer_pool_operation('q'+op,1,buf,idx)])
    # Match named references through two calls, even around comments and
    # strings containing misleading punctuation or references to a pool.
    param = f'constant array<{el}, {n}>& {tex}, constant array<sampler, 4096>& {sam}'
    leaf = (f'float4 leaf(uint x, {param})\n{{\n'
            f'    /* {tex} ) ] */ return {tex} [{idx}].sample({sam}[x], uv);\n}}\n')
    relay = (f'float4 relay(uint x, {param})\n{{\n'
             f'    return leaf(x, {tex}, {sam});\n}}\n')
    call = entry + '\n{\n    ' + f'relay({i}, a.b.{tex}, a.b.{sam}); // fake(\n' + '}\n'
    valid = head + leaf + relay + call + f'const char* tag = "{tex}(";\n'
    if i%2:
        valid = valid.replace(f'{sam})\n{{', f'{sam}, constant array<uint, 8>& extra)\n{{')
        valid = valid.replace(f'{sam});', f'{sam}, extra);')
    good(valid)
    alt = (valid.replace('return leaf(', 'return unknown('),
           valid.replace('return leaf(x,', f'auto alias = {tex}; return leaf(x,'),
           valid.replace('return leaf(x,', 'return leaf('),
           valid.replace(f'return {tex} [', f'return &{tex} ['),
           valid.replace('constant array<', 'thread array<'),
           valid.replace(f'{n}>& {tex}', f'{n+1}>& {tex}'),
           valid.replace(f'leaf(x, {tex}, {sam}', f'leaf(x, {sam}, {tex}'),
           leaf + head + relay + call, valid + 'f(0', valid + 'f(])')[i%10]
    reject(alt)
    good(descriptor([(bel,n,buf)]) +
         f'void put(uint j, constant array<{bel}, {n}>& {buf})\n{{\n'
         f'    {buf}[j].write(uint4(1, 2, 3, 4), {idx});\n}}\n'
         + entry + '\n{\n    ' + f'put(0u, d.{buf});' + '\n}\n')
    if installed:
        assert calls.count('arrays') == 11 and calls.count('stores') == 6 and calls.count('early') == 6, calls
    return digest.hexdigest()
for i in range(256):
    print(trial(i))
"#;

#[test]
#[ignore = "requires setup and the pinned shader chain"]
fn shader_pools() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-ryu-resources", "dm/gfx/tools/dmsh_reflect.py"),
    ])?;
    let probe = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), CASES, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let result = String::from_utf8(out.stdout)?;
        ensure!(result.lines().count() == 256, "Incomplete pool comparison");
        Ok(result)
    };
    let reference = probe("reference")?;
    let installed = probe("installed")?;
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(a == b, "Pool transformation changed at case {i}");
    }
    println!("256 rounds matched, covering 1,280 valid pool shaders and 1,536 rejected inputs");
    Ok(())
}
