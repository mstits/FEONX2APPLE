//! Generated IDCL, cumulative RES and multipart Tiger archives. Compare
//! actual worker APIs, including the shader job planner and malformed cases.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, collections, hashlib, io, json, os, random, re, struct, sys, zlib
from pathlib import Path
tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path[:0]=[str(tools),str(tools.parents[1]/'tools')]
script=(tools/'shader_split.py').read_text()
ast.parse(script)
def block(start,end):
    pos=script.index(start)
    exec(script[pos:script.index(end,pos)],globals())
installed=sys.argv[2]=='installed'
if installed:
    import decomp
    dispatch=decomp._scan_data
    calls=set()
    def audit(kind,data,**fields):
        assert kind=='resources'
        calls.add(fields['op'])
        return dispatch(kind,data,**fields)
    decomp._scan_data=audit
    block('def _scan_data(', '\nSTAGES = ')
import idcl, idtech_res as res, tiger
block('def idcl_jobs(', 'def idcl_shaders(')
block('def idtech_res_jobs(', 'def idtech_res_shaders(')

rng=random.Random(260718)
pack=struct.pack
put=struct.pack_into
def digest(v):
    return hashlib.sha256(v).hexdigest()
def attempt(fn,*args):
    try: return fn(*args)
    except (ValueError,struct.error,zlib.error,SystemExit) as e: return type(e).__name__,str(e)
def mounted(name,files,i):
    # The starts of the entries are not page-aligned.
    data=bytearray(35+i%97)
    entries=bytearray(pack('<QQIHBB',1,len(files),0,0,0,0))
    names=bytearray()
    for path,body in sorted(files.items()):
        entries.extend(pack('<QQIHBB',len(data),len(body),len(names),len(path),1,0))
        names.extend(path.encode())
        data.extend(body)
    put('<8sQQQ',data,0,b'DMROMFS1',len(data),len(entries)+len(names),len(files)+1)
    Path(name).write_bytes(data+entries+names)
    return name+'/'

def idcl_trial(i):
    layout=i%3
    header,counts,tables=[(120,40,72),(124,32,64),(136,36,68)][layout]
    count=3+i%8
    extra=(i%4 if layout==2 else 0)
    nids=i%7
    # Interleave non-shader kinds and offset the first pair by one word.
    names=[b'other',idcl.SHADER_TYPES[i//3%3][:-1]]
    names.extend(f'FX-{i}-{j}'.encode()+(b'\xff' if i%2 else b'') for j in range(count))
    pool=bytearray()
    offsets=bytearray()
    for name in names:
        offsets.extend(pack('<Q',len(pool)))
        pool.extend(name+b'\0')
    base=header+144*count
    refs=[200]
    table=pack('<Q',len(names))+offsets+pool
    ids=base+len(table)
    refs_at=ids+16*extra+4*nids
    start=refs_at+(2*count+1)*8
    data=bytearray(start)
    data[:8]=idcl.MAGIC_V13 if layout==2 else idcl.MAGIC
    put('<4I',data,counts,count,0,nids,2*count+1)
    put('<6Q',data,tables,base,ids,header,0,ids,start)
    if layout==2:
        put('<I',data,counts+16,extra)
        put('<Q',data,120,start)
    data[base:ids]=table
    for j in range(count):
        entry=header+144*j
        put('<Q',data,entry+32,len(refs))
        refs.extend([int(j%3!=0),j+2])
        n=10+(j+i)%31
        put('<3Q',data,entry+56,len(data),n,n*(1+(i+j)%2 if i%4 else 1))
        data.extend(rng.randbytes(n))
    put(f'<{len(refs)}Q',data,refs_at,*refs)
    path='fx.resources'
    Path(path).write_bytes(data)
    rows=idcl.shaders(path)
    assert len(rows)==sum(j%3!=0 for j in range(count))
    values=[rows,idcl.needs_oodle(path),idcl_jobs([(path,'fx')],parts=1+i%6)]
    if i%7==0:
        src=mounted('id.img',{path:data},i)+path
        assert idcl.shaders(src)==rows
    # Each bad offset lies in a different layer of the directory.
    where=[tables,base,header+144+32,refs_at+24,base+16,header+144+56,header+144+72]
    put('<Q',data,where[(i//3)%len(where)],2**64-1)
    Path(path).write_bytes(data)
    return values+[attempt(idcl.shaders,path),idcl.needs_oodle(path),idcl_jobs([(path,'fx')])]

def res_index(rows):
    data=bytearray(pack('>I',len(rows)))
    for patch,kind,name,offset,stored,size in rows:
        data+=bytes(4)
        for s in [kind,b'',name]: data+=pack('<I',len(s))+s
        data+=pack('>QII4xB',offset,size,stored,patch)
    return res.MAGIC+pack('>I',len(data))+bytes(24)+data
def res_trial(i):
    kind=b'renderProg'
    blobs={n:bytearray(res.MAGIC) for n in range(3)}
    entries=[(1,b'other',b'generated/nx/ignored.sb',0,0,0)]
    payload=[]
    for j in range(5+i%8):
        patch=(i+j)%3
        name=f'generated/nx/rec-{j}.sb'.encode()
        body=rng.randbytes(i%63+9)*(3+j%5)
        raw=pack('>II',j,len(body))+body
        z=zlib.compressobj(wbits=-15)
        encoded=z.compress(raw)+z.flush(zlib.Z_SYNC_FLUSH if j%2 else zlib.Z_FINISH)
        stored=encoded if j%3 and len(encoded)!=len(raw) else raw
        offset=len(blobs[patch])
        blobs[patch]+=stored
        entries.append((patch,kind,name,offset,len(stored),len(raw)))
        payload.append(res.read_shader(io.BytesIO(blobs[patch]),offset,len(stored),len(raw)))
        assert payload[-1]==body
    table=res_index(entries[::-1])
    files={'test.resources':blobs[0],'test.patch':blobs[1],'test_002.patch':blobs[2],
           'test.index':res_index([]),'test.pindex':res_index(entries[:1]),'test_004.pindex':table,
           'loose.index':table,'bad_000.patch':res.MAGIC,'old_123.pindex':table}
    def jobs(root):
        src=[(root+k,k) for k in files]
        heads={root+k:d[:8] for k,d in files.items()}
        rows,used=idtech_res_jobs(src,heads)
        return rows,sorted(used)
    def read():
        return list(res.shader_entries('test_004.pindex'))
    Path('test_004.pindex').write_bytes(table)
    values=[payload,read(),jobs('')]
    assert len(values[-1][0])==3
    if i%3==0: values.append(jobs(mounted('res.img',files,i)))
    files['test.patch']=b'bad!'
    values.append(jobs(''))
    broken=bytearray(table)
    if i%4==0: put('>I',broken,32,len(entries)+1)
    if i%4==1: put('<I',broken,40,2**32-1)
    if i%4==2: broken=broken[:-1]
    if i%4==3: broken=res_index([(0,kind,b"generated/nx/\xff'.sb",1,2,3)])
    Path('test_004.pindex').write_bytes(broken)
    return values+[attempt(read),attempt(res.read_shader,io.BytesIO(raw[:-1]),0,len(raw),len(raw)),
                   attempt(res.read_shader,io.BytesIO(encoded+b'x'),0,len(encoded)+1,len(raw))]

def library(i):
    version=1+i%2
    table=bytearray(4 if version==1 else 16)
    body=bytearray()
    for j in range(1 if version==1 else 2):
        ctl=b'\x34\x12\x76\x98'+rng.randbytes(48)+bytes(0x760+i%37)
        code=rng.randbytes(56+j+i%21)
        extra=rng.randbytes(i%19) if version==2 else b''
        put('<I',table,j*4,8+len(table)+len(body))
        body.extend(pack('<6I',0xbaadf00d,24+len(extra)+len(code)+len(ctl),0,0,len(code)<<16,len(ctl)|0x2000000))
        body.extend(extra+code+ctl)
    if version==2: put('<II',table,8,0xffffffff,8+len(table))
    return pack('<3I',version,len(table),8+len(table)+len(body))+table+body

def tiger_trial(i):
    raw=library(i)
    a,b=raw[:40+i%99],raw[40+i%99:]
    compressed=zlib.compress(b)
    header=pack('<4s7I',b'CDRM',0,2,0,len(a)<<8|1,len(a),len(b)<<8|2,len(compressed))
    stream=header+a+bytes(-len(a)%16)+compressed
    refs=pack('<4I',0x09000001,0x801,len(stream),0)*2+pack('<4I',0x02000003,0,0,0)
    extra=rng.randbytes(i%13)
    collection=pack('<8I',22,len(extra),0,0,0,0,3,0)+bytes(60)+extra+refs
    index=pack('<4s4I32s',b'TAFS',3,2,3,0,b'nx-dev')
    rows=pack('<4I',0,0,len(collection),0x800)+pack('<4I',0,0,100,0x10)+pack('<4I',0,0,len(collection),0x800)
    files={'a.000.tiger':(index+rows).ljust(2048,b'\0')+collection,'a.001.tiger':bytes(2048)+stream}
    for path,d in files.items(): Path(path).write_bytes(d)
    def read(path='a.000.tiger'):
        return tiger.shader_sections(path,'/a.000.tiger')
    assert tiger.cdrm(stream,'x')==raw
    result=read()
    assert len(result)==1+i%2
    if i%3==0: assert read(mounted('tig.img',files,i)+'a.000.tiger')==result
    values=[result,read('a.001.tiger'),list(tiger.library_sections(raw,'/raw'))]
    bad=bytearray(stream)
    put('<I',bad,24,[258,3,len(b)<<8|4][i%3])
    badlib=bytearray(raw)
    put('<I',badlib,12,2**32-3)
    broken=bytearray(files['a.000.tiger'])
    if i%2: put('<I',broken,len(broken)-24,len(stream)-1)
    else: put('<I',broken,64,0xfffff800)
    Path('a.000.tiger').write_bytes(broken)
    return values+[attempt(tiger.cdrm,bad,'/bad'),attempt(lambda:list(tiger.library_sections(badlib,'/bad'))),attempt(read)]

for i in range(240):
    print(json.dumps([idcl_trial(i),res_trial(i),tiger_trial(i)],default=digest))
if installed:
    assert calls=={'id.idcl','id.jobs','id.directory','id.shader','tiger.locations','tiger.cdrm','tiger.sections','tiger.library'},calls
"##;

#[test]
#[ignore = "requires installed shader worker and pinned engine"]
fn split_resources() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
        (".feo-shader-idcl", "dm/gfx/tools/idcl.py"),
        (".feo-shader-idtech-res", "dm/gfx/tools/idtech_res.py"),
        (".feo-shader-tiger", "dm/gfx/tools/tiger.py"),
    ])?;
    let probe = |mode| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 240, "Incomplete {mode} cases");
        Ok(rows)
    };
    let (reference, installed) = (probe("reference")?, probe("installed")?);
    for (round, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        let parse = |line| serde_json::from_str::<Vec<Vec<serde_json::Value>>>(line);
        let (a, b) = (parse(a)?, parse(b)?);
        assert_eq!(a.len(), b.len());
        for (format, (l, r)) in a.iter().zip(&b).enumerate() {
            assert_eq!(l.len(), r.len());
            for (case, (x, y)) in l.iter().zip(r).enumerate() {
                assert_eq!(x, y, "round {round} format {format} case {case}");
            }
        }
    }
    println!("240 cases each matched IDCL, RES and Tiger jobs, payloads and diagnostics");
    Ok(())
}
