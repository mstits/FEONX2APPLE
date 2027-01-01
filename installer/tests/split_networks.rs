//! Verify both primitive formats and variable-stride graphics and compute packs.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import hashlib,json,struct,sys
from pathlib import Path
tools=Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC,GFX_MAGIC,check,nvn2_ctl,nvn2_stage,sph_stage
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
        assert kind=='networks'
        calls.add(fields['op'])
        return dispatch(kind,data,**fields)
block('def sead_prim_nvn1(', 'BAHS_VAR = {}')
BAHS_VAR={}

def pair(stage,i,ampere=True):
    ctl=bytearray((0x80 if ampere else 0x800)+4*(i%16))
    code=bytearray(0x80+4*(i%31))
    ctl[:4]=CTL_MAGIC
    if ampere:
        ctl[4]=0xc9
        struct.pack_into('<I',ctl,0x30,len(ctl))
        struct.pack_into('<I',ctl,0x44,len(code))
        if stage=='cs': ctl[0x56]=5
        else: struct.pack_into('<I',code,0,(1 if stage=='vs' else 5)<<10)
    else:
        struct.pack_into('<I',ctl,0x20,len(ctl))
        struct.pack_into('<I',ctl,0x704,len(code))
        code[:4]=GFX_MAGIC
        struct.pack_into('<I',code,0x30,(1 if stage=='vs' else 5)<<10)
    code[-1]=i%256
    return bytes(ctl),bytes(code)

def primitive(i,ampere):
    vc,vk=pair('vs',i,ampere)
    pc,pk=pair('ps',i+1,ampere)
    a=16+len(vc)
    b=a+len(pc)
    return struct.pack('<4I',16,a,b,b+len(vk))+vc+pc+vk+pk

def pack(i):
    data=bytearray(256)
    data[:4]=b'NDSR'
    pos=(16,20)[i%2]
    for j in range(2+i%7):
        if j==1 and i%3==1:
            struct.pack_into('<II',data,pos,1,15)
            pos+=8
        c,k=pair(('vs','ps','cs')[j%3],i+j)
        struct.pack_into('<4I',data,pos,len(data),len(c)<<4,len(data)+len(c),len(k)<<4)
        data+=c+k
        pos+=16
    return bytes(data)

def networks(i):
    count=1+i%6
    size=16*(count+1)
    body=bytearray(struct.pack('<4I',count,1,size,0)+bytes(size-16))
    for j in range(count):
        c,k=pair('cs',i+j)
        struct.pack_into('<4I',body,16+16*j,len(body),len(c),len(k),0)
        body+=c+k
    return bytes(body)

def signature(records):
    return [(label,st,hashlib.sha256(c).hexdigest(),hashlib.sha256(k).hexdigest()) for label,st,c,k in records]

for i in range(256):
    BAHS_VAR.clear()
    a,b=pack(i),pack(i+1)
    net=networks(i)
    extra=bytes(8*(i%5))
    ndve=b'NDVE'+struct.pack('<5I',1,len(a),len(b),len(net),i%5)+extra+a+b+net
    roul=b'ROUL'+struct.pack('<II',1,len(a))+a+net
    bad=bytearray(net)
    bad[16+(i%16)]^=127
    assert roulibr_table(net) and not roulibr_table(bad)
    results=[]
    for fn,data in ((ndsr_shaders,a),(ndve_shaders,ndve),(roul_shaders,roul),
                    (sead_prim_nvn1,primitive(i,False)),(sead_prim_shaders,primitive(i,True)),
                    (sead_prim_shaders,primitive(i,False))):
        label=f'λ{i}{fn.__name__}'
        results.append(signature(fn(data,label)))
        results.append(signature(fn(data[:i*173%len(data)],label)))
        corrupt=bytearray(data)
        corrupt[i%min(300,len(data))]^=255
        results.append(signature(fn(corrupt,label)))
    results.append(signature(roulibr_networks(extra+net,len(extra),'π','RAW')))
    results.append(sorted(BAHS_VAR.items()))
    print(json.dumps(results,separators=(',',':')))
if installed: assert calls=={'nvn1','primitive','pack','ndve','roul','loose','table'}
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn primitive_networks() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} network and primitive shader failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 256, "Incomplete {mode} cases");
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "network and primitive shader round {i}");
    }
    println!("256 synthetic network and primitive shader sets matched the pinned reader");
    Ok(())
}
