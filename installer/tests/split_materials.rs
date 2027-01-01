//! Exercise the remaining two groups of material and archive readers on
//! synthetic buffers. Compare callback payloads, offsets and errors.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import hashlib, json, random, re, struct, sys, zlib
from pathlib import Path
from lz4.block import compress
tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import (GFX_MAGIC, CTL_MAGIC, CS_MAGIC, check, field, span, red, nvn2_ctl,
                           nvn2_stage, sph_stage, zstd_mod)
from decomp import ZSTD_MAGIC, lz4_block
script=(tools/'shader_split.py').read_text()
def block(start,stop):
    a=script.index(start)
    exec(script[a:script.index(stop,a)],globals())
installed=sys.argv[2]=='installed'
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch=_scan_data
    calls=set()
    def _scan_data(kind,d,**f):
        calls.add(f.get('op',f.get('mode')))
        return dispatch(kind,d,**f)
else:
    block('def glslc_stage(', 'def ycd_shaders(')
    block('def retro_lzss8(', 'def retro_main_forms(')
    block('def rfrm_order(', 'def rfrm_chunks(')
block('def noire_wad_shaders(', 'def glslc_stage(')
block('def parc_shaders(', 'def bl_shader_archive(')
block('def retro_main_forms(', 'NLG_DICT = ')
RFRM=b'RFRM'
rng=random.Random(617386)
def u(*a): return struct.pack('<'+'I'*len(a),*a)
def digest(b): return hashlib.sha256(b).hexdigest()
def snvn_shaders(d,label): return [(label,digest(d))]
def glslc_shaders(d,label): return [(label, 'vs' if d[:1]==b'v' else 'ps',b'',d)]
def observed(fn,d):
    try:
        if fn==gfpak_members: return [(n,digest(b)) for n,b in fn(d,label)]
        rows=fn(d,label)
        if fn in (retro_main_forms,rfrm_shaders): return rows
        return [(n,s,digest(c),digest(k)) for n,s,c,k in rows]
    except (SystemExit,struct.error,ValueError,zlib.error) as e:
        return [type(e).__name__,str(e)]
def section(stage):
    n=0x760+i%113
    c=bytearray(n)
    c[:4]=CTL_MAGIC
    c[32:36]=u(n)
    k=GFX_MAGIC+bytes(44)+u(stage<<10)+rng.randbytes(76+i%21)
    c[0x704:0x708]=u(len(k))
    return bytes(c),k
def vfp(entries):
    headers,controls,codes=b'',b'',b''
    for c,k in entries:
        h=bytearray(0x120)
        h[:4]=bytes.fromhex('91688619')
        h[0xc0:0xd0]=u(len(controls),len(codes),len(k),len(c))
        headers+=h
        controls+=c
        codes+=k
    return struct.pack('<4Q',0,len(headers),len(controls),len(codes))+headers+controls+codes
def bgfx(stage):
    c,k=stage
    tag=b'V' if k[49]==4 else b'F'
    body=tag+b'SH\x05'+u(i)+bytes(10+i%18)+u(len(c),len(k))+c+k
    return u(len(body))+body

for i in range(224):
    label=f'/Ω/material{i}'
    out=[]
    v,p=section(1),section(5)
    data=vfp([v,p]*(1+i%3))
    name=f'{i}.vfp.nx'.encode()
    wad=b'WAD1'+u(1,0,20,len(data))+data+struct.pack('<H',len(name))+name
    mat=RENDERDRAGON_MATERIAL+(bgfx(v)+bgfx(p))*(1+i%4)
    a,b=b'v'+rng.randbytes(i%41),b'p'+rng.randbytes(i%31)
    effect=(b'GSFX4' if i%2 else b'GSFX5')+bytes(7)+u(80+len(a)+len(b))+bytes(32)+u(80,len(a),80+len(a),len(b),0,0,0,0)+a+b
    for fn,d in ((noire_wad_shaders,wad),(noire_vfp_shaders,data),(renderdragon_nvn_material,mat),(parc_shaders,effect)):
        accepted=observed(fn,d)
        assert accepted and type(accepted[0]) is tuple, (fn.__name__,accepted)
        out.append(accepted)
        out.append(observed(fn,d[:-1]))
    out.append(observed(renderdragon_nvn_material,RENDERDRAGON_MATERIAL+bgfx(v)))
    out.append(observed(parc_shaders,b'v'+a))
    body=rng.randbytes(21+i)
    order='>' if i%2 else '<'
    form=b'RFRM'+struct.pack(order+'Q',len(body))+bytes(8)+b'MTRL'+bytes(8)+body
    literal=u(1)+b''.join(b'\0'+form[k:k+8] for k in range(0,len(form),8))
    prefix=rng.randbytes(i%15)
    assert observed(retro_main_forms,prefix+literal)==[(f'{label}@{len(prefix):#x}',digest(form))]
    out.append(observed(retro_main_forms,prefix+literal[:-1]))
    compressed=(form,bytes(32)+zlib.compress(form),bytes(32)+zstd_mod().compress(form))[i%3]
    item=b'RFRM'+compressed[4:]
    stride=(36,52,60)[i%3]
    record=b'MTRL'+rng.randbytes(16)+(bytes(8) if stride>36 else b'')
    record+=struct.pack(order+'QQ',60+stride,len(item))
    if stride>36: record+=struct.pack(order+'Q',len(item))
    adir=b'ADIR'+struct.pack(order+'Q',stride+4)+bytes(12)+struct.pack(order+'I',1)
    pack=b'RFRM'+bytes(16)+b'PACK'+bytes(8)+adir+record.ljust(stride,b'\0')+item
    out.append(observed(rfrm_shaders,pack))
    out.append(observed(rfrm_shaders,pack[:32]))
    layers=[body,zlib.compress(body),compress(body,store_size=False)]
    table=bytearray(b'GFLXPACK'+u(0x1000,0,len(layers),0,32,0))
    start=32+24*len(layers)
    for codec,data in enumerate(layers):
        table.extend(struct.pack('<2xHII4xQ',codec,len(body),len(data),start))
        start+=len(data)
    gfp=bytes(table)+b''.join(layers)
    assert observed(gfpak_members,gfp)==[(f'#{n}',digest(body)) for n in range(3)]
    out.append(observed(gfpak_members,gfp[:8]+bytes(4)+gfp[12:]))
    out.append(observed(gfpak_members,gfp[:34]+b'\x05\0'+gfp[36:]))
    if installed:
        assert calls=={'forms','pack','gfpak','wad','vfp','bgfx','parc'}
        calls.clear()
    print(json.dumps(out,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_materials() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
    ])?;
    let compare = |mode| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        ensure!(
            text.lines().count() == 224,
            "Missing {mode} material rounds"
        );
        Ok(text)
    };
    let expected = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (left, right)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(left, right, "material round {i}");
    }
    println!("224 rounds matched WAD, VFP, bgfx, GSFX, RFRM and GFPAK");
    Ok(())
}
