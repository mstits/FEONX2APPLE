//! Differential checks for aligned Phyre instance arrays, loose programs,
//! YEBIS effects, and the two Sumo record layouts. No profiles or games.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, re, struct, sys, zlib
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import (CTL_MAGIC, GFX_MAGIC, CS_MAGIC, check,
                           nvn2_ctl, nvn2_stage, red, span, sph_stage)
from romfs import mmap
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
ast.parse(script)
def load(start, stop):
    i = script.index(start)
    exec(compile(script[i:script.index(stop, i)], __file__, 'exec'), globals())
def const(name):
    exec(next(line for line in script.splitlines() if line.startswith(name+' = ')), globals())
installed = sys.argv[2] == 'installed'
calls = set()
if installed:
    load('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    def audit(kind, d, **options):
        if kind == 'phyre': calls.add(options['mode'])
        return dispatch(kind, d, **options)
    _scan_data = audit
else:
    load('def glslc_stage(', 'def ycd_shaders(')
    const('ZLIB_HEAD')
const('STAGES')
load('TFXO = ', 'RFRM, SNVN, NVN2 = ')
load('SUMO_NX, NVNSH, SUMO_MUX = ', "KIT = b'kit!'")
load('ADJACENT_NVN_HEADERS = ', 'def adjacent_shader(')
rng = random.Random(453144)
u = lambda *v: struct.pack('<'+'I'*len(v), *v)
q = lambda *v: struct.pack('<'+'Q'*len(v), *v)
def put(d, at, value):
    return d[:at] + value + d[at+len(value):]
def digest(d): return hashlib.sha256(d).hexdigest()
def trial(fn, *args, reject=False):
    rows = []
    try:
        found = fn(*args)
        if fn is sumo_program: found = [found]
        for row in found:
            assert type(row) is tuple
            if len(row) == 2: rows.append((row[0],digest(row[1])))
            else:
                name,st,ctl,code = row
                rows.append((name,st,digest(ctl),digest(code)))
    except (SystemExit,struct.error,zlib.error) as e:
        assert reject, (i,fn.__name__,e)
        rows.append((type(e).__name__,str(e)))
    else:
        assert not reject, (i,fn.__name__,'invalid data accepted')
    results.setdefault(fn.__name__, []).append(rows)
    return rows

def sections(seed, idx, bare=False):
    ctl = bytearray(0x760 + seed%0x120)
    code = bytearray(rng.randbytes(0x80 + seed%91))
    ctl[:4] = CTL_MAGIC
    ctl[0x20:0x24], ctl[0x704:0x708] = u(len(ctl)), u(len(code))
    if idx == 5:
        code[:4] = u(0) if bare else CS_MAGIC
        ctl[0x748:0x754] = u(2,2,1)
    else:
        code[:4],code[4] = GFX_MAGIC,0
        code[0x30:0x34] = u(1 if idx == 0 and seed%2 else (idx+1)<<10)
    return bytes(ctl),bytes(code)

def aligned(d): return d+bytes(-len(d)%16)
def cluster(idx,count):
    cname = ('Vertex','Hull','Domain','Geometry','Fragment','Compute')[idx]
    cls = f'PShader{cname}Program'.encode()+b'\0'
    stride = 9+i%12
    names = b'x'+cls
    ns = u(0x01020304,0,1,1,1,len(names),0,0)+u(i)
    ns += u(1,stride|0x50000000,1)+bytes(24)+bytes(24)+names
    header = 0x5c+i%17
    d = (b'RYHP'+u(header,len(ns),0x4e564e20,1)).ljust(header,b'\0')+ns
    table,raw = b'',b''
    for j in range(count):
        ctl,code = sections(i+j,idx,bare=True)
        blob = ctl+bytes((i+j)%9)
        table += (u(len(blob))+b'x'+u(len(code))).ljust(stride,b'\0')
        raw += aligned(blob)+aligned(code)
    listing = u(1,count,len(table)+len(raw),len(table),len(raw))+bytes(16)
    return d+listing+table+raw,header+36+4,len(d)+36,len(d)+36+len(table)

def mux(parts):
    streams = [zlib.compress(part,(i+j)%10) for j,part in enumerate(parts)]
    header = bytearray(44+4*len(parts))
    header[:12] = SUMO_MUX+u(len(header))
    header[17:19] = bytes([2,len(parts)])
    for j,part in enumerate(parts):
        header[24+8*j:28+8*j]=u(len(part))
        header[40+4*j:44+4*j]=u(len(streams[j]))
    return bytes(header)+b''.join(streams)

def sumo_pair(c,k,idx):
    r = 0x38 + i%29
    start = r+0x40+i%16
    n = start+len(c)+len(k)
    desc = u(0,1)+q(n)+bytes(r-16)
    desc += q(start,start+len(c))+u(len(c),len(k))+bytes(16)+q(r)+SUMO_NX
    nx = desc.ljust(start,b'\0')+c+k
    size = 0x34+len(c)+len(k)
    nv = NVNSH+b'\1\0'+u(size)+bytes(16)+u(idx,0x34+len(k),0x34,len(k),len(c),0)+k+c
    return nx,nv,r,start

for i in range(256):
    label = f'/\u03a9/fx{i}'
    calls.clear()
    results = {}
    idx = i%6
    ctl,code = sections(i,idx)
    lead = rng.randbytes(i%17)
    nk,nc = len(code),len(ctl)
    loose = u(nc,16+nk,nk,16)+code+ctl if i%2 else u(nc,16,nk,16+nc)+ctl+code
    assert type(nvn_loose_spans(loose)) is tuple
    assert len(trial(nvn_loose,loose,label)) == 1
    assert nvn_loose_spans(put(loose,4,u(12))) is None
    trial(nvn_loose,loose[:-1],label)
    if installed:
        rows,_ = dispatch('mt',loose,mode='object',label=label)
        assert len(rows)==1 and rows[0][0]==label+'#NVN@0x0'

    effect = TFXO + lead + ctl + code + CTL_MAGIC
    trial(tfxo_shaders,effect,label)
    trial(contiguous_shaders,effect,label,'RAW')
    trial(contiguous_shaders,effect[:-8],label,'RAW',reject=True)
    packed = zlib.compress(effect,i%10)
    both = lead+packed+zlib.compress(b'unrelated')+packed
    assert len(trial(tfxo_streams,both,label))==2
    trial(tfxo_streams,zlib.compress(TFXO+ctl),label,reject=True)

    simple = lead + u(nk,nc)+code+ctl
    assert length_prefixed_code(simple) == (idx!=5)
    assert not length_prefixed_code(b'VPAK'+simple)
    assert len(trial(phyre_shaders,simple,label))==1
    trial(phyre_shaders,simple[:-1],label)
    c,k = sections(i,5,True)
    assert len(trial(phyre_shaders,b'RYHP'+k+c,label)) == 1
    assert not trial(phyre_shaders,k+c,label)
    blob,stride,objects,body = cluster(idx,1+i%4)
    other,*_ = cluster((idx+1)%6,2)
    assert len(trial(phyre_cluster_shaders,blob+lead+other,label)) == 3+i%4
    trial(phyre_cluster_shaders,put(blob,stride,u(8)),label,reject=True)
    trial(phyre_cluster_shaders,put(blob,objects+5,u(0xffffffff)),label,reject=True)
    trial(phyre_cluster_shaders,put(blob,body+0x20,u(0)),label,reject=True)
    trial(phyre_cluster_shaders,put(blob,12,u(0))+other,label)
    trial(phyre_cluster_shaders,blob[:i],label)

    nx,nv,r,start = sumo_pair(ctl,code,idx)
    both = lead + nv + nx
    stages = trial(sumo_shaders,both,label)
    assert len(stages)==2
    assert trial(sumo_shaders,both,label,iter([both.find(SUMO_NX)]),iter([both.find(NVNSH)]))==stages
    trial(sumo_shaders,both,label,[],[])
    trial(sumo_program,nx,0,len(nx),start,start+nc,nc,nk,label,STAGES[idx])
    trial(sumo_program,nx,0,len(nx),start,start,nc,nk,label,reject=True)
    for bad in (put(nv,6,b'\2'),put(nv,28,u(9)),put(nv,32,u(0xffffffff)),
                put(nx,4,u(0)),put(nx,r,q(2**64-1))):
        trial(sumo_shaders,bad,label,reject=True)
    trial(sumo_shaders,put(nx,r+40,q(2**64-1)),label)
    trial(sumo_shaders,nv[:-1],label)
    streams = mux([nx,nv] if i%2 else [nx])
    trial(sumo_members,streams,label)
    trial(sumo_members,put(streams,32 if i%2 else 24,u(0)),label,reject=True)
    trial(sumo_members,streams[:-1],label,reject=True)
    trial(sumo_members,streams[:i%44],label,reject=True)
    if i == 0:
        path = Path('mapped.pack')
        path.write_bytes(blob)
        with path.open('rb') as f, mmap.mmap(f.fileno(),0,access=mmap.ACCESS_READ) as view:
            trial(phyre_cluster_shaders,view,label)
    if installed:
        assert calls == {'spans','loose','prefix','contiguous','tfxo','phyre','cluster','mux','sumo','program'},calls
    print(json.dumps({k:digest(json.dumps(v).encode()) for k,v in results.items()},sort_keys=True))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_phyre() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} Phyre fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256,
            "Incomplete {mode} Phyre fixtures"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "Phyre reader round {i}");
    }
    println!("256 rounds of Phyre, Sumo, YEBIS and loose programs matched the pin");
    Ok(())
}
