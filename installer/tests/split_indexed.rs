//! Synthetic CC4, MDB1 and LSPK indices. Run both actual workers in isolated
//! directories, comparing the jobs as well as all decoded bytes and errors.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, collections, hashlib, io, json, random, struct, sys, zlib
from pathlib import Path
from lz4.block import compress
dm = Path(sys.argv[1])/'dm'
tools = dm/'gfx/tools'
sys.path[:0] = [str(tools), str(dm/'tools')]
installed = sys.argv[2]=='installed'
if installed:
    import decomp
    native, calls = decomp._scan_data, set()
    def audit(kind, data, **fields):
        assert kind=='indexed'
        calls.add(fields['op'])
        return native(kind, data, **fields)
    decomp._scan_data = audit
import ttdat, mvgl, lspk
script = (tools/'shader_split.py').read_text()
ast.parse(script)
for begin, end in [('MDB1 = ', 'def mvgl_shaders('), ('TTDAT = ', 'def ttdat_shaders('), ('LSPK = ', 'def bshd_shaders(')]:
    start = script.index(begin)
    exec(script[start:script.index(end,start)], globals())

pack = struct.pack
rng = random.Random(0xc0441)
def block(d):
    return compress(d, store_size=False)
def attempt(f,*args):
    try: return f(*args)
    except (ValueError,IndexError,struct.error) as e: return type(e).__name__, str(e)
def jobs(f, path, i):
    rows, consumed = f([(path,'rel')], 1+i%7)
    return rows, sorted(consumed)
def digest(v):
    if isinstance(v, bytes): return hashlib.sha256(v).hexdigest()
    raise TypeError(type(v))

def tt(i):
    tag = 'tt.dat'
    kind = -11-i%3
    name = f'path-{i}/shadÉr.NNX_shaders'
    label = name.replace('/','\\')
    # Two independent chunks. Fixed and dynamic Huffman alternate.
    plain = bytes(range(64))*(128+i) if i%2 else rng.randbytes(12+i%103)
    enc = zlib.compressobj(wbits=-15, strategy=zlib.Z_DEFAULT_STRATEGY if i%2 else zlib.Z_FIXED)
    coded = enc.compress(plain)+enc.flush()
    if coded[0]&7==1:
        plain = b'abcd'+plain[:8]
        enc = zlib.compressobj(wbits=-15)
        coded = enc.compress(plain)+enc.flush()
    assert coded[0]&7 in (3,5)
    coded = bytes([coded[0]&~4])+coded[1:]
    assert ttdat._inflate_dflt(coded,len(plain),label)==plain
    def chunk(codec, data, size):
        return pack('<4sII',codec,len(data),size)+data
    dflt=chunk(b'DFLT', coded,len(plain))+chunk(b'DFLT',b'end',3)
    # Seed an overlapping match in each command family.
    seed=rng.randbytes(4)
    seq=bytes([0xe0])+seed+bytes([0x20,3,0x83,0,2,0xc0,0,0,i%32,0xff])+b'xyz'
    total=4+5+7+5+i%32+3
    rfpk=chunk(b'RFPK',seq,total)
    payload,raw = [(dflt,len(plain)+3),(rfpk,total),(seed,4),(chunk(b'OODL',seed,4),4)][i//3%4]
    name_hash=ttdat.name_hash(name,kind)
    strings=name.replace('/','\0').encode()+b'\0'
    rows=pack('>I4H',0xffffffff,0,0,0,0)+pack('>I4H',0,0,0,0,0)+pack('>I4H',strings.index(0)+1,1,0,0,1)
    file_at=32+i%49
    encoded=file_at | ((i+1)<<56 if kind==-13 else 0)
    files=pack('>QIIQII',8,4,4,encoded,len(payload),raw|0x80000000)
    hashes=pack('>II' if kind==-11 else '>QQ',3,name_hash)
    body=strings+bytes(4)+rows+pack('>iI',kind,2)+files+hashes
    table=pack('>I8si4I',len(body)+28,ttdat.MAGIC,kind,2,2,3,len(strings))+body
    at=(file_at+len(payload)+255)&~255
    pointer=at if i%2==0 else (-at//256)&0xffffffff
    archive=pack('<II',pointer,len(table)).ljust(file_at,b'\0')+payload
    archive=archive.ljust(at,b'\0')+table
    Path(tag).write_bytes(archive)
    entries=ttdat.entries(tag)
    assert entries==[(name,file_at,len(payload),raw)]
    actual=ttdat.read(io.BytesIO(archive),entries[0],None)
    values=[entries,actual,jobs(ttdat_jobs,tag,i),
            ttdat.needs_oodle(tag),name_hash,ttdat._inflate_rfpk(seq,total,name)]
    def read(d,n):
        return ttdat.read(io.BytesIO(d),(name,0,len(d),n),None)
    values += [read(dflt,len(plain)+3),read(rfpk,total),attempt(read,rfpk[:-1],total),
               attempt(read,dflt,len(plain)+4),attempt(ttdat._inflate_rfpk,b'\x00\x02',3,name),
               attempt(ttdat._inflate_rfpk,seq,total-1,name)]
    bad=bytearray(archive)
    if i%3==0: bad[-1]^=1
    if i%3==1: struct.pack_into('>I',bad,at+20,9999)
    if i%3==2: bad[-len(hashes):-len(hashes)//2]=hashes[len(hashes)//2:]
    Path(tag).write_bytes(bad)
    return values+[attempt(ttdat.entries,tag),jobs(ttdat_jobs,tag,i)]

def mv(i):
    path='fx.mvgl'
    wide=i%2
    header,tree,name,record = (32,16,128,16) if wide else (20,8,64,12)
    count=3+i%5
    start=header+(count+1)*(tree+name)+count*record
    rows=bytearray(start)
    raw=bytes([65+i%26])*40+rng.randbytes(8)
    data=pack('<I',0x8000fff0)+raw[:4]+bytes([4])*12+raw[-8:]
    width=1+i%8
    legacy=bytes([(width-1)<<3])+len(raw).to_bytes(width,'little')+len(data).to_bytes(width,'little')+data
    assert mvgl.doboz(legacy)==raw
    body=bytearray()
    for k in range(count+1):
        struct.pack_into('<4I' if wide else '<4H',rows,header+k*tree,0,k-1 if k else (0xffffffff if wide else 0xffff),0,0)
        if not k: continue
        base=header+(count+1)*tree
        ext = [b'Shad',b'shad',b'TX  '][k%3]
        stem=f'lit-{i}-é-{k//3}'+('_vp' if k%3==0 else '_fp')
        struct.pack_into(f'{name}s',rows,base+k*name,ext+stem.encode('latin1'))
        stored=raw if k%3==2 else block(raw) if wide else legacy
        struct.pack_into('<QII' if wide else '<III',rows,base+(count+1)*name+(k-1)*record,len(body),len(raw),len(stored))
        body.extend(stored)
    struct.pack_into('<4sIIIQQ' if wide else '<4sHHIII',rows,0,b'MDB1',count+1,count+1,count,start,start+len(body))
    def read(source=path):
        with mvgl.Archive(source) as a:
            return a.wide, a.size, a.start, a.files,[a.read(n) for n in a.files]
    Path(path).write_bytes(rows+body)
    values=[read(),jobs(mvgl_jobs,path,i),attempt(mvgl.doboz,legacy[:1]),attempt(mvgl.doboz,bytes([1+i%7]))]
    # Map the same archive at a non-page-aligned RomFS offset. The reader
    # must neither start at the image header nor include the trailing index.
    image=f'mounted-{i}.img'
    name=path.encode()
    at=33+i%113
    index=pack('<QQIHBB',1,1,0,0,0,0)+pack('<QQIHBB',at,len(rows)+len(body),0,len(name),1,0)+name
    head=pack('<8sQQQ',b'DMROMFS1',at+len(rows)+len(body),len(index),2)
    Path(image).write_bytes(head.ljust(at,b'x')+rows+body+index)
    assert read(f'{image}/{path}')==values[0]
    if i%3==0: rows[:4]=b'junk'
    if i%3==1: struct.pack_into('<I' if wide else '<H',rows,header+tree+tree//4,count)
    if i%3==2: rows[-4:]=bytes([255])*4
    Path(path).write_bytes(rows+body)
    return values+[attempt(read),jobs(mvgl_jobs,path,i)]

def ls(i):
    path='a.pak'
    count=1+i%6
    spans=bytearray()
    code=bytearray()
    for j in range(count):
        payload=rng.randbytes(7+(i+j)%30)
        spans.extend(pack('<BII',1+j,6+9*count+len(code),len(payload)))
        code.extend(payload)
    body=bytes([255]*4+[1,count])+spans+code
    record=pack('>I',len(body)|((i%2)<<31))+(zlib.compress(body) if i%2 else body)
    index=bytearray()
    parts=[bytearray() for _ in range(1+i%3)]
    for k in range(1+i%9):
        name=f'fx/été-{i}-{k}.'+('Bshd' if k%4!=3 else 'txt')
        part=k%len(parts)
        method=(i+k)%3
        data=[record,zlib.compress(record),block(record)][method]
        index.extend(pack('<256s6I',name.encode(),len(parts[part]),len(data),len(record),part,0x10|method,0))
        parts[part].extend(data)
    packed=pack('<I',len(index)//280)+block(index)
    footer=pack('<IIIHBB16sI4s',13,len(parts[0]),len(packed),len(parts),0,0,bytes(16),40,b'LSPK')
    for j,p in enumerate(parts[1:],1): Path(f'a_{j}.pak').write_bytes(p)
    archive=parts[0]+packed+footer
    Path(path).write_bytes(archive)
    paths, entries=lspk.package(path)
    values=[paths,entries,[lspk.read(e) for e in entries],jobs(lspk_jobs,path,i),lspk.bshd_sections(record,path)]
    bad=bytearray(body)
    struct.pack_into('<I',bad,7,0 if i%2 else len(body))
    values += [attempt(lspk.bshd_sections,pack('>I',len(bad))+bad,path),
               attempt(lspk._decode,zlib.compress(record)+b'x',len(record),1,path),
               attempt(lspk._decode,block(record),len(record)+1,2,path),
               attempt(lspk._decode,b'\x10',1+i%128,2,path),
               attempt(lspk._decode,b'\x10A\x01\0\x50abcde',10,2,path),
               attempt(lspk._decode,b'\x18A\x01\0\x50abcde',17,2,path)]
    expanded = bytes(range(1+i%171))*(3+i%87)+rng.randbytes(1+i%39)
    assert lspk._decode(block(expanded),len(expanded),2,path)==expanded
    struct.pack_into('<I',archive,len(archive)-40+[0,4,8,32][i%4],0xfffffff0+i%12)
    Path(path).write_bytes(archive)
    return values+[attempt(lspk.package,path),jobs(lspk_jobs,path,i)]

for i in range(240):
    print(json.dumps([tt(i),mv(i),ls(i)],default=digest,sort_keys=True))
if installed:
    assert calls==set('mv.doboz mv.index mv.lz4 ls.decode ls.table ls.footer ls.bshd tt.hash tt.index tt.read tt.rfpk tt.dflt'.split()), calls
"##;

#[test]
#[ignore = "requires the installed worker and the pinned engine"]
fn split_indexed() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
        (".feo-shader-lspk", "dm/gfx/tools/lspk.py"),
        (".feo-shader-mvgl", "dm/gfx/tools/mvgl.py"),
        (".feo-shader-ttdat", "dm/gfx/tools/ttdat.py"),
    ])?;
    let compare = |mode| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout)?;
        ensure!(text.lines().count() == 240, "Incomplete {mode} trials");
        Ok(text)
    };
    let expected = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (left, right)) in expected.lines().zip(actual.lines()).enumerate() {
        let parse = |line| serde_json::from_str::<Vec<Vec<serde_json::Value>>>(line);
        let (left, right) = (parse(left)?, parse(right)?);
        assert_eq!(left.len(), right.len());
        for (format, (a, b)) in left.iter().zip(right.iter()).enumerate() {
            assert_eq!(a.len(), b.len());
            for (case, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                assert_eq!(x, y, "round {i}, format {format}, case {case}");
            }
        }
    }
    println!("240 rounds each of TT DAT, MVGL and LSPK jobs, records and malformed inputs matched");
    Ok(())
}
