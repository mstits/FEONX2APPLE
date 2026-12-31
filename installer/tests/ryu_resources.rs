//! Exercise the Ryujinx descriptor to Metal argument mapping through the
//! installed bridge. Include field ordering because the builder writes JSON.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
from pathlib import Path
import sys, json, hashlib
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_reflect as r, dmsh_abi as a
assert Path(r.__file__) == tools / 'dmsh_reflect.py'
installed = sys.argv[2] == 'installed'
calls = []
if installed:
    bridge = r._feo_shader
    def audit(port, action, **fields):
        assert port == 'ryu_resources'
        if action == 'reflect': calls.append(fields['key'])
        return bridge(port, action, **fields)
    r._feo_shader = audit

def descriptor(rows,extra=''):
    return ('struct spvDescriptorSetBuffer0\n{\n'+''.join(
        f'    {typ} {nm} [[id({pos*3})' + (', raster_order_group(0)' if pos%4==0 else '') + ']];\n'
        for pos, (typ,nm) in enumerate(rows))+'};\n'+extra)

def trial(i):
    key=f'synthetic_{i}'
    stage=['vs','ps','gs','cs','hs','ds','ts','ms'][i%8]
    b=r.SSBO.get(stage,a.C0_SSBO_VS)
    word=(b+a.C0_ROW*(i%16))//4
    location=(i%127)*2
    c2tex=a.C2_TEX//4+location%80
    c2samp=a.C2_SAMP//4+location
    c2img=a.C2_IMG//4+(i%8)*2
    paired=3+i%14
    packed=paired+((3 if i%3==0 else 4+i%14)<<16)
    cb=paired+((4+i%14)<<16)
    mixed=2+((4+i%14)<<16)
    h=location+((c2samp if i%3==0 else i+2)<<14)+(1<<28)
    raw=location+((i*11)<<14)+(2<<28)
    constant=c2tex+((i*7)<<14)+(3<<28)
    push=i*2
    sb=[(0,word), (a.PUSH_BANK,i), (paired,i+2),
        (0,a.C0_CS_UBO//4+(i%16)*4), (a.GMEM_MAP_CB_SLOT, 0),
        (a.GMEM_MAP_CB_SLOT, a.GMEM_LOG_CB_OFFSET), (1,i), (0,word+1)]
    rows=[('constant uint*',f'fp_c{n}') for n in (1,2,paired,23,25,26,27)]
    rows += [('device uint*',f'fp_s{k}') for k in range(len(sb)+1)]
    rows += [('constant uint*','support_buffer'),('uint','vertex_output'),('uint','geometry_vb_output'),
             ('uint',a.BORDER_MEMBER),('uint',a.TEX_QUERY_MEMBER),('uint',a.TEX_META_PREFIX+str(i)),
             ('uint',f'fp_as_{i}'), ('uint','unknown')]
    tex=f'fp_t_cb2_{c2tex:X}'
    img=f'fp_i_cb2_{c2img:X}_r32ui'
    img_u=f'cp_i_cb{paired}_{location:X}_r32ui'
    img_p=f'cp_i_cb24_{push:X}_r32ui'
    names=[tex,f'fp_t_cb{packed}_{h:X}',f'fp_t_cb{cb}_{raw:X}',f'fp_t_cb{mixed}_{raw:X}',
           f'fp_t_cb2_{constant:X}',f'fp_t_cb{paired}_{constant:X}',f'fp_t_cb2_{c2samp:X}',
           f'vp_t_tcb_{a.C2_SEPTEX//4+location:X}']
    for j,n in enumerate(names):
        rows += [(('texture2d<float>' if (j+i)%3 else 'texture_buffer<float>'),n),
                 ('sampler',n+'Smplr')]
    rows += [('sampler',tex+'Smplr'+a.BORDER_TWIN),('sampler',names[1]+'Smplr'+a.BORDER_TWIN)]
    rows += [('texture2d<uint, access::read_write>',n) for n in (img,img_u,img_p)]
    rows += [('array<texture_buffer<float>, 32>','fp_tb_cb0_40000000'),
             ('array<sampler, 32>','fp_s_cb0_40000000'),
             ('array<sampler, 8>',tex+'Smplr'),
             ('array<texture_buffer<float>, 8>',f'fp_t_cb196610_{(1<<28)+(c2samp<<14):X}')]
    extra=f'{tex}.get_width(); {img}.atomic_load(); {img_p}.atomic_or(); not_{img_u}.atomic_add();'
    pools=[('texture2d<uint>','cp_i_cb0_40000000_'),('texture2d<float>','fp_t_cb0_40000001'),
           ('sampler','fp_s_cb0_40000000_'),('sampler',names[1]+'Smplr'),('texture2d<float>', names[1])]
    for el,n in pools:
        prefix='spvPoolRows' if n.endswith('000001') else 'spvPool'
        rows += [(f'constant spvPool_{n}*', n)]
        extra+=f'\nstruct {prefix}_{n} {{ uint n; uint bias; ulong seen; array<{el}, 128> e; }};'
    extra+='\n(&cp_i_cb0_40000000_->e[0])[idx[n[k]]].atomic_or();'
    res=dict(sbufs=[dict(binding=21+k*4,slot=(i+k)%32,cb_slot=bank,cb_offset=off,flags=(i+k)%4)
                     for k,(bank,off) in reversed(list(enumerate(sb)))],
             cbufs=[dict(slot=paired,fixed=i*16)],
             textures=[dict(cbuf_slot=2,handle=c2tex,tbx=3,array=1,row_bias=True),
                       dict(cbuf_slot=cb,handle=raw,tbx=0),
                       dict(cbuf_slot=0,handle=0x40000000,tbx=5,array=32,type=2,c2_slots=True),
                       dict(cbuf_slot=0,handle=0x40000000,array=32,type=0,c2_slots=True)],
             images=[dict(cbuf_slot=bank,handle=k,tbx=10+j) for j,(bank,k) in enumerate(((2,c2img),(paired,location),(24,push)))],
             fetch1d=[location%80//2],
             notes=[f'translator: gptr site 1: c2[5] +{i}',f'translator: gptr site 0: c0[{word}] +{i+4}',
                    'operation "AtomicAdd" traced to no storage buffer' if i%2 else 'load'])
    src=descriptor(rows,extra)
    digest=hashlib.sha256()
    def add(value):
        digest.update(json.dumps(value,ensure_ascii=False,separators=(',',':')).encode())
    add(r.reflect(key,stage,src,res))
    add(r.gptr_sites(stage,res))
    for name in names+[img,img_u,img_p]:
        add((r.decode_tex(name),r.const_sampler(name),r.decode_ubo_tex(name),r.decode_ubo_samp_id(name),
             r.decode_ubo_img(name),r.decode_push_img(name),r.c2_array(name,'array<float, 8>'),
             r.buffer_image_bias(name,res)))
    add(r.buffer_bias_entries(res))
    add(r.c2_slot_array('fp_tb_cb0_40000000','array<texture_buffer<float>, 32>',res))
    for source, fields in [
        (descriptor([('device uint*','fp_s0')]),dict(sbufs=[dict(binding=5,cb_slot=0,cb_offset=word,flags=2,slot=33)])),
        (descriptor([('device uint*','fp_s0')]),dict(sbufs=[dict(binding=5,cb_slot=0,cb_offset=word,flags=2,slot=3)])),
        (src.replace('[[id(0)', '[[id(x)'),res),
        (src,dict(res,notes=[f'translator: gptr site 3: c0[{word}] +8'])),
        (src.replace('[idx[n[k]]]', '[idx[n[k]]'),res)]:
        try: r.reflect(key,stage,source,fields)
        except ValueError as ex: add(str(ex))
        else: raise AssertionError(f'{key}: malformed resource accepted')
    return digest.hexdigest()

for i in range(256):
    print(trial(i))
if installed: assert len(calls)==256*6
"#;

#[test]
#[ignore = "requires setup and the pinned shader chain"]
fn ryujinx_resources() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-ryu-resources", "dm/gfx/tools/dmsh_reflect.py"),
    ])?;
    let probe = |mode: &str| -> Result<Vec<u8>> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), CASES, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        ensure!(
            out.stdout.iter().filter(|&&c| c == b'\n').count() == 256,
            "Incomplete resource pass"
        );
        Ok(out.stdout)
    };
    let a = probe("reference")?;
    let b = probe("installed")?;
    for (i, (x, y)) in a
        .split(|&c| c == b'\n')
        .zip(b.split(|&c| c == b'\n'))
        .enumerate()
    {
        ensure!(x == y, "Resource reflection changed at case {i}");
    }
    println!("256 Ryujinx resource sets and 1,280 malformed argument buffers matched");
    Ok(())
}
