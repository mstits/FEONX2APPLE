//! Exercise native IDRK boundaries, probes, and KTGL shader dispatch using
//! only generated RDB, LNK, databin and single-stage GLSLC records.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import hashlib,json,os,random,re,struct,sys,zlib
from pathlib import Path
from lz4.block import compress
tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC,GFX_MAGIC,CS_MAGIC,field,check,red,nvn2_ctl,nvn2_stage,sph_stage
from decomp import lz4_block,LZ4_MAX_RATIO
script=(tools/'shader_split.py').read_text()
def block(start,end):
    i=script.index(start)
    exec(script[i:script.index(end,i)],globals())
installed=sys.argv[2]=='installed'
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    block('def _checked_zlib(', 'def apf_decompress(')
    dispatch=_scan_data
    calls=set()
    def _scan_data(kind,d,**fields):
        if kind=='indexed': calls.add(fields['op'])
        return dispatch(kind,d,**fields)
block('def glslc_stage(', 'def ycd_shaders(')
block('def glslc_layout(', 'def parc_shaders(')
block('IDRK, PDRK = ', 'def idrk_shaders(')
block('G2S, SPKG = ', '\n')
block('KTGL_DATABIN = ', 'SLCT_MAGIC = ')
rng=random.Random(12371)
pack=struct.pack
def attempt(fn,*args):
    try: return fn(*args)
    except (ValueError,zlib.error,SystemExit,struct.error) as e: return type(e).__name__,str(e)
def digest(data):
    return hashlib.sha256(data).hexdigest()

def idrk(i):
    data=bytearray(PDRK+pack('<Q',16) if i%2 else b'')
    offsets=[]
    for j in range(5):
        flags=[0,0x100000,0x400000,0x500000,0x500400][j]
        buf=bytearray()
        for k in range(1+i%4):
            plain=[b'_S2G',b'_DOK',b'text'][(j+i)%3]+rng.randbytes(5+i%34)*(k+2)
            if flags==0: buf.extend(plain); continue
            body=compress(plain,store_size=False) if j>=3 else zlib.compress(plain)
            buf.extend((pack('<I',len(body)) if j==1 else pack('<H8x',len(body)))+body)
        if flags!=0: buf.extend(bytes(4))
        if j==2:
            data.extend(IDRK+pack('<QQ',2**64-1,77)+bytes(24))
        align=[1,16,65536][(i+j)%3]
        data.extend(bytes(-len(data)%align))
        offsets.append(len(data))
        data.extend(IDRK+pack('<QQ20xI',48+len(buf),len(buf),flags)+buf)
    path='mapped.bin'
    Path(path).write_bytes(data)
    data=bytes(data)
    choices=[0,1,offsets[i%5]-1,offsets[i%5],offsets[i%5]+1,len(data)-1,len(data)]
    out=[[_idrk_header_valid(data,x),_idrk_next_boundary(data,max(0,x))] for x in choices]
    out.append(list(idrk_entries(data,choices[1],choices[4]+47)))
    entries=list(idrk_entries(data))
    assert len(entries)==5
    if installed: filtered=list(idrk_entries(data,shaders=True))
    else: filtered=[r for r in entries if idrk_data(data,*r,4) in (b'_S2G',b'_DOK')]
    out.extend([entries,filtered])
    for row in entries:
        out.append([idrk_data(data,*row,k) for k in (None,1,4,50+i)])
    out.append(attempt(idrk_data,b'\x02\0\0\0xx',0,6,0x100000))
    # No 128 MB resident fixture. Place just one genuine record at the
    # target shard boundary in a sparse file with a misaligned prefix.
    with open(path,'wb') as f:
        f.write(data[:16])
        f.seek((128<<20)+i)
        f.write(data[offsets[-1]:])
    jobs,paths=idrk_jobs([(path,'r')],{path:data[:8]},parts=4,min_size=1)
    assert len(jobs)==2
    return out+[jobs,sorted(paths)]

def program(i):
    nc,nk=0x790+4*(i%32),0x80+4*(i%31)
    ctl,code=bytearray(nc),bytearray(nk)
    ctl[:4]=CTL_MAGIC
    struct.pack_into('<I',ctl,0x20,nc)
    struct.pack_into('<I',ctl,0x704,nk)
    code[:4]=GFX_MAGIC
    struct.pack_into('<I',code,0x30,(1 if i%2==0 else 5)<<10)
    code[-4:]=pack('<I',i)
    header=bytearray(0x1b0)
    header[:4]=GLSLC_MAGIC
    struct.pack_into('<I',header,0x44,len(header)+nc+nk)
    struct.pack_into('<I',header,0x4c,2)
    struct.pack_into('<3I',header,0x90,nc+nk,len(header),0)
    struct.pack_into('<4I',header,0xc0,0,nc,nk,nc)
    struct.pack_into('<I',header,0x128,1)
    return bytes(header+ctl+code)

def lnk(i):
    path='program.lnk'
    members=[G2S+program(i),KTGL_TDPACK+program(i+1),b'other!!!'+program(i),KTGL_TDPACK+b'empty']
    rows=[]
    body=bytearray()
    for j,plain in enumerate(members):
        flag=(i+j)%2
        stored=plain
        if flag:
            part=zlib.compress(plain)
            stored=pack('<I',0x8000|len(part))+part
        rows.append(pack('<4Q',192+len(body),len(plain),len(stored),flag))
        body.extend(stored)
    data=bytearray(pack('<8s3Q',b'b123',5,192+len(body),16)+b''.join(rows)+rows[0]+body)
    Path(path).write_bytes(data)
    found=ktgl_lnk_shaders(path,'/lnk')
    assert len(found)==2
    if i%3==0: struct.pack_into('<Q',data,32+24,i+2)
    elif i%3==1: struct.pack_into('<Q',data,16,len(data)+1)
    else: data=data[:16]
    Path(path).write_bytes(data)
    return [found,attempt(ktgl_lnk_shaders,path,'/lnk')]

def databin(i):
    path='program.bin'
    stride=[24,32][i%2]
    start=32+16+5*4
    end=start+5*stride
    data=bytearray(end)
    data[:16]=KTGL_DATABIN
    struct.pack_into('<II',data,16,32,end-32)
    struct.pack_into('<4I',data,32,5,36,5,0)
    for j in range(5): struct.pack_into('<I',data,48+j*4,start+j*stride)
    if i%3==1: data.extend(bytes(65536-end))
    body=bytearray()
    for j in range(1,4):
        plain=(KTGL_TDPACK if j<3 else b'notpack!')+program(i+j)
        stored=zlib.compress(plain) if (i//2+j)%2 else plain
        desc=pack('<QII',len(body),len(plain),len(stored))
        struct.pack_into('16s',data,start+j*stride+(8 if stride==24 else 0),desc)
        body.extend(stored)
    struct.pack_into('16s',data,start+4*stride+(8 if stride==24 else 0),desc)
    data+=body
    Path(path).write_bytes(data)
    found=ktgl_databin_shaders(path,'/data')
    assert len(found)==2
    if i%4==0: struct.pack_into('<I',data,20,2**32-1)
    elif i%4==1: struct.pack_into('<I',data,52,start-1)
    elif i%4==2: struct.pack_into('<I',data,40,1)
    else: struct.pack_into('<Q',data,start+stride+(8 if stride==24 else 0),2**64-1)
    Path(path).write_bytes(data)
    return [found,attempt(ktgl_databin_shaders,path,'/data')]

for i in range(240):
    print(json.dumps([idrk(i),lnk(i),databin(i)],default=digest))
if installed:
    assert calls=={'kt.'+op for op in 'valid boundary shards entries payload lnk databin tdpack'.split()},calls
"##;

#[test]
#[ignore = "requires installed worker and pinned engine"]
fn split_kt() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
    ])?;
    let probe = |mode| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let result = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let rows = String::from_utf8(result.stdout)?;
        ensure!(rows.lines().count() == 240, "Incomplete {mode} KTGL trials");
        Ok(rows)
    };
    let (reference, installed) = (probe("reference")?, probe("installed")?);
    for (round, (l, r)) in reference.lines().zip(installed.lines()).enumerate() {
        let parse = |line| serde_json::from_str::<Vec<Vec<serde_json::Value>>>(line);
        let (l, r) = (parse(l)?, parse(r)?);
        assert_eq!(l.len(), r.len());
        for (kind, (left, right)) in l.iter().zip(&r).enumerate() {
            assert_eq!(left.len(), right.len());
            for (case, (a, b)) in left.iter().zip(right).enumerate() {
                assert_eq!(a, b, "KTGL round {round} format {kind} case {case}");
            }
        }
    }
    println!(
        "240 rounds per format matched IDRK shard cuts, probes and payloads, LNK and databin GLSLC stages"
    );
    Ok(())
}
