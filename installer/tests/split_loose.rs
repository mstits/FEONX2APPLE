//! Verify DBX, GLSLCOBJ and YCD programs, including malformed spans and strings.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import hashlib,json,struct,sys
from pathlib import Path
tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC,CS_MAGIC,GFX_MAGIC,check,red,nvn2_ctl,nvn2_stage,sph_stage,span,field
__file__=str(tools/'shader_split.py')
script=Path(__file__).read_text()
def block(start,end):
    at=script.index(start)
    exec(script[at:script.index(end,at)],globals())
installed=sys.argv[2]=='installed'
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch=_scan_data
    calls=set()
    def _scan_data(kind,data,**fields):
        assert kind=='loose'
        calls.add(fields['op'])
        return dispatch(kind,data,**fields)
block("DBX = b'SHADERS", 'def noire_wad_shaders(')
block('def glslc_stage(', 'HBH1 = ')

def shader(st,i,ampere=False):
    c=bytearray((0x80 if ampere else 0x800)+4*(i%32))
    k=bytearray(0x80+4*(i%24))
    c[:4]=CTL_MAGIC
    if ampere:
        c[4]=0xc9
        struct.pack_into('<I',c,0x44,len(k))
    else:
        struct.pack_into('<I',c,0x20,len(c))
        struct.pack_into('<I',c,0x704,len(k))
        k[:4]=GFX_MAGIC
    struct.pack_into('<I',k,0 if ampere else 0x30,(1+st*4)<<10)
    k[-1]=i%256
    return bytes(c),bytes(k)

def dbx(i):
    names,table,data=b'',b'',b''
    count=1+i%5
    for j in range(count):
        st=(i+j)%2
        c,k=shader(st,i+j)
        name=f'prog.{j}.Ω{i}'.encode()+bytes(1)
        entry=f'main{j}'.encode()+bytes(1)
        u=(i+j)%3
        blob=struct.pack('<5I',len(k),len(c),u,0,0)+bytes(u*127)+k+c
        record=struct.pack('<6IBI',len(names),len(names)+len(name),j,u,len(data),len(blob),st,0)
        table=record+table if i%3==0 else table+record
        names+=name+entry
        data+=blob
    return DBX+struct.pack('<BI',1,len(names))+names+struct.pack('<I',count+2)+bytes((count+2)*127)+struct.pack('<I',len(data))+data+struct.pack('<I',count)+table

def ycd(i):
    names,data=b'',b''
    records=[]
    index=192+i%13
    count=1+i%4
    head=bytearray(index+16+32*count)
    for j in range(count):
        st=(i+j)%2
        name=f'{j}.{i}.Ω'.encode()+(b'.vert.bin',b'.frag.bin')[st]
        c,k=shader(st,i+j,i%3==0)
        block=struct.pack('<II',len(c),len(k))+c+k
        records.append((len(name),len(names),len(block),len(data)))
        names+=name+bytes(1)
        data+=block
    payload=len(head)+len(names)
    struct.pack_into('<3Q',head,0x28,index,payload,payload+len(data))
    struct.pack_into('<4I',head,index,count*16,count*4,16,8)
    for j,(n,at,size,offset) in enumerate(records):
        pos=index+16+32*j
        struct.pack_into('<4xI4xII8xI',head,pos,n,len(head)+at-pos-8,size,payload+offset-pos-24)
    return bytes(head)+names+data

def obj(i):
    name=b'X'*(i%19)+bytes(1)
    data=bytearray(24)+name
    offsets=[]
    for st in [i%2,1-i%2]:
        c,k=shader(st,i+st,i%4==0)
        offsets.append(len(data))
        data+=struct.pack('<4I',st,len(k),len(c),len(data)+16+len(k))+k+c
    struct.pack_into('<IIQQ',data,0,2,len(name),*offsets)
    return bytes(data)

def read(fn,d):
    try: rows=fn(d,'λ')
    except (SystemExit,UnicodeDecodeError) as e: return [type(e).__name__,str(e)]
    return [(label,st,hashlib.sha256(c).hexdigest(),hashlib.sha256(k).hexdigest()) for label,st,c,k in rows]

for i in range(256):
    results=[]
    for build,fn in [(dbx,dbx_shaders),(obj,glslcobj_shaders),(ycd,ycd_shaders)]:
        d=build(i)
        result=read(fn,d)
        assert result and isinstance(result[0],tuple),result
        results.extend([result,read(fn,d[:i*193%len(d)])])
        for at in (i%32,len(d)-1-i%29,i*79%len(d),i%min(420,len(d))):
            corrupted=bytearray(d)
            corrupted[at]^=255
            results.append(read(fn,bytes(corrupted)))
    for value in (b'\t',b'\n',b'\xff'):
        d=dbx(i)
        results.append(read(dbx_shaders,d[:13]+value+d[14:]))
    print(json.dumps(results,separators=(',',':')))
if installed: assert calls=={'dbx','object','ycd'}
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn loose_programs() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} loose shader failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 256, "Incomplete {mode} cases");
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "loose shader round {i}");
    }
    println!("256 synthetic loose shader sets matched the pinned reader");
    Ok(())
}
