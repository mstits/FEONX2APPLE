//! Synthetic Unity serialized files, type-tree borrowing, subprograms and
//! native stage tables. No player images, installed profiles or GPU needed.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, struct, sys
from pathlib import Path
from lz4.block import compress
tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC, GFX_MAGIC, check, field, nvn2_ctl, nvn2_stage, red
import decomp, unityfs as unity
script=(tools/'shader_split.py').read_text()
ast.parse(script)
def block(start,stop):
    i=script.index(start)
    exec(script[i:script.index(stop,i)],globals())
installed=sys.argv[2]=='installed'
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch=decomp._scan_data
    calls=set()
    def audit(kind,data,**options):
        assert kind=='unity'
        calls.add(options['op'])
        return dispatch(kind,data,**options)
    decomp._scan_data=audit
block('NV_STAGES = ', 'COMMON, TREES = ')
block('def unity_program(', 'def unity_stages(')
rng=random.Random(0xb4227)
def aligned(d):
    return d+bytes(-len(d)%4)
def digest(data):
    return hashlib.sha256(data).hexdigest()
def attempt(f,*args,**kw):
    try: return f(*args,**kw)
    except (SystemExit,ValueError,struct.error,IndexError) as e:
        return type(e).__name__,str(e)
def serialized(i, trees):
    # Header format and metadata endianness vary independently.
    ver=17+i%6
    order=('<','>')[i//6%2]
    pack=lambda fmt,*args: struct.pack(order+fmt,*args)
    d=bytearray(48 if ver==22 else 20)
    d[16]=int(order=='>')
    d.extend(b'2022.3.5f1\0'+pack('i?i',22,trees,3))
    for cid in (114,49,48):
        d.extend(pack('iBh',cid,0,-1))
        if cid==114: d.extend(b'script id'.ljust(16,b'\0'))
        d.extend(bytes([cid])*16)
        if trees:
            strings=b'TextAsset\0Base\0m_Value\0'
            nodes=[(0,0,10,-1),(1,0x80000000,15,4),(1,0x80000000+i+1,15,8)]
            d.extend(pack('ii',len(nodes),len(strings)))
            for j,(level,ty,name,size) in enumerate(nodes):
                d.extend(pack('HBBIIiii',1,level,0,ty,name,size,j,0x4000 if j%2 else 0))
                if ver>=19: d.extend(pack('Q',12345))
            d.extend(strings)
            if ver>=21: d.extend(pack('iii',2,1,2))
    count=2+i%6
    d.extend(pack('i',count))
    bodies=bytearray()
    for j in range(count):
        name=('Ω%d'%j).encode()+(b'\xff' if j%2 else b'')
        source=rng.randbytes(i%59+j)
        item=aligned(pack('i',len(name))+name)+pack('i',len(source))+source
        if j and j%4==0: item=item[:-1]
        d=aligned(d)
        d.extend(pack('qqIi' if ver==22 else 'qIIi',(-1)**j*(i<<32|j),len(bodies),len(item),1 if j%3 else 0))
        bodies.extend(item)
    start=len(d)
    size=start+len(bodies)
    struct.pack_into('>IIII',d,0,start-20,size,ver,start)
    if ver==22: struct.pack_into('>Iqqq',d,20,start-48,size,start,0)
    return bytes(d+bodies)

def node(n):
    return None if n is None else [n.type,n.name,n.size,n.flags,list(map(node,n.kids))]
def table(d,common,cache):
    le,off,types,objs=unity._tables(d,common,{48,49},cache)
    assert type(types) is list and all(type(obj) is tuple for obj in objs)
    return le,off,[(cid,h.hex(),node(r)) for cid,h,r in types],objs
def block_bytes(data):
    return aligned(struct.pack('<i',len(data))+data)
def sub(i):
    version=(201509080,201608170,201806140,202012089,202012090,202303000)[i%6]
    body=struct.pack('<ii',version,i-32)+bytes(16 if version>=201608170 else 12)
    for k in range(2 if 201806140<=version<202012090 else 1):
        body+=struct.pack('<i',i%4)
        for n in range(i%4):
            body+=block_bytes(('KEY_%d_%d'%(k,n)).encode()+bytes([i]))
    return body+block_bytes(rng.randbytes(i%29))+rng.randbytes(i%6)
def blob(i,legacy):
    items=[sub(i+j) for j in range(2+i%3)]
    n=len(items)
    table=struct.pack('<I',n)
    first,second=b'',b''
    for j,item in enumerate(items):
        if j%2 and not legacy:
            table+=struct.pack('<III',len(second),len(item),1)
            second+=item
        else:
            table+=struct.pack('<II',4+(8 if legacy else 12)*n+len(first),len(item))
            if not legacy: table+=bytes(4)
            first+=item
    raw=[table+first] if legacy else [table+first,second]
    blocks=[compress(b,store_size=False) for b in raw]
    arr=lambda values: [values[0] if legacy else values]
    sh=dict(compressedBlob=b''.join(blocks),platforms=[25+i%3],offsets=arr([0,len(blocks[0])]),
            compressedLengths=arr(list(map(len,blocks))),decompressedLengths=arr(list(map(len,raw))))
    mask={0,2} if i%3 else None
    out=[]
    for plat,k,data in unity.shader_programs(sh,mask):
        assert data==items[k]
        ver,ptype,kw,local,code,end=unity.subprogram(data)
        out.append((plat,k,ver,ptype,kw,local,digest(code),end))
    return out
def stage(i,j,amp):
    ctl=bytearray(0x70+i%23 if amp else 0x790+i%175)
    code=bytearray(rng.randbytes(128+i%53))
    ctl[:4]=CTL_MAGIC
    if amp:
        ctl[4]=0xc9
        struct.pack_into('<I',ctl,0x44,len(code))
        if j>=5: ctl[0x56]=j
        else: struct.pack_into('<I',code,0,(1+j)<<10)
    else:
        struct.pack_into('<I',ctl,0x20,len(ctl))
        struct.pack_into('<I',ctl,0x704,len(code))
        code[:4]=GFX_MAGIC if j<5 else bytes(4)
    return bytes(ctl),bytes(code)
def packet(i,amp):
    n=9 if amp else 6
    header=[0]*n+[-1]*n+[0]*(2*n+int(amp))
    payload=b''
    for j in range(n):
        if not j or (i+j)%3==0 or j<8 and i%13==0:
            c,k=stage(i,j,amp)
            header[n+j]=len(payload)
            header[2*n+j]=len(c)
            header[3*n+j]=len(k)
            payload+=c+k
    return struct.pack('<'+'i'*len(header),*header)+payload
def report(data,amp,stage=None):
    return [(st,digest(c),digest(k)) for st,c,k in unity_program(data,label,stage,nvn2=amp)]

for i in range(240):
    out=[]
    label=f'/Ω/asset{i}'
    strings=b'AABB\0AnimationClip\0AnimationCurve\0'+str(i).encode()+b'\0\0'
    common=unity.common_strings(rng.randbytes(i%26)+strings)
    out.extend([common,attempt(unity.common_strings,strings[:-1]),attempt(unity.common_strings,b'none')])
    cache={}
    for trees in [True,False]:
        data=serialized(i,trees)
        assert unity.is_serialized(data) and not unity.is_serialized(data[:-1])
        out.append(table(data,common,cache))
        out.append([(pid,name,digest(body)) for pid,name,body in unity.text_assets(data,common)])
        out.append(attempt(table,data[:i%113],common,{}))
        out.append(blob(i,trees))
        out.append(attempt(report,packet(i,trees),trees))
        valid=packet(i+((2-i)%3),trees)
        # Rows include gaps, truncated bodies, and wrong segment bounds.
        for damaged in (valid[:-1],valid+b'x',valid[:i%90]):
            out.append(attempt(report,damaged,trees))
    ctl,code=stage(i,i%6,False)
    legacy=bytes(8)+struct.pack('<ii',len(ctl),len(code))+ctl+code
    out.append(report(legacy,False,NV_STAGES[i%6]))
    out.append(attempt(report,legacy,False))
    out.append(attempt(report,legacy[:-1],False,'vs'))
    bad=attempt(unity.subprogram,sub(i)[:i%20])
    out.append(bad)
    if installed:
        assert calls=={'common','tables','text','index','serialized','program','subprogram'}
        calls.clear()
    print(json.dumps(out,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_unity() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
        (".feo-shader-unity", "dm/gfx/tools/unityfs.py"),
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
        ensure!(
            text.lines().count() == 240,
            "Incomplete {mode} Unity fixtures"
        );
        Ok(text)
    };
    let expected = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (left, right)) in expected.lines().zip(actual.lines()).enumerate() {
        let parse = |line| serde_json::from_str::<Vec<serde_json::Value>>(line);
        let (left, right) = (parse(left)?, parse(right)?);
        assert_eq!(left.len(), right.len());
        for (j, (a, b)) in left.iter().zip(right.iter()).enumerate() {
            assert_eq!(a, b, "Unity round {i}, case {j}");
        }
    }
    println!(
        "240 Unity rounds matched serialized tables, type trees, text assets, segment indices and shaders"
    );
    Ok(())
}
