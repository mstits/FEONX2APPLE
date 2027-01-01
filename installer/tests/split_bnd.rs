//! Compare the archive and shader readers with the original pin, without
//! importing a game profile or invoking an external decoder.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, struct, sys, zlib
from pathlib import Path
from struct import pack
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import CTL_MAGIC, check, nvn2_ctl, nvn2_stage, red, span
from romfs import open, os
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
ast.parse(script)
def block(start, stop):
    i = script.index(start)
    exec(compile(script[i:script.index(stop, i)], __file__, 'exec'), globals())
installed = sys.argv[2] == 'installed'
calls = set()
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    def _scan_data(kind, data, **options):
        assert kind == 'bnd'
        calls.add(options['mode'])
        return dispatch(kind, data, **options)
block('BHD5, DCX,', 'class LzxError')
GLSLC_MAGIC = bytes.fromhex('91688619')
rng = random.Random(0x1ab23)
def digest(d): return hashlib.sha256(d).hexdigest()
def replace(d, at, b): return d[:at]+b+d[at+len(b):]
def u(n): return pack('<I',n)
def q(n): return pack('<Q',n)
def reject(fn,*args):
    try: fn(*args)
    except (SystemExit,zlib.error) as e:
        if isinstance(e,SystemExit): assert str(e).startswith('[RED] ')
        result.append((type(e).__name__, str(e)))
    else: raise AssertionError((i,fn.__name__,'expected rejection'))
def rows(found):
    assert all(type(row) is tuple for row in found)
    result.append([(name,st,digest(ctl),digest(code)) for name,st,ctl,code in found])

def index():
    # Bucket order differs from file order. Include empty buckets, repeated
    # offsets, and sizes which straddle the threshold of each job.
    buckets = 1+i%6
    data = BHD5+b'\xff'+bytes(11)+pack('<I4xQ',buckets,32)
    base = 32+16*buckets
    entries = b''
    for j in range(buckets):
        n = rng.randrange(10)
        data += pack('<IIQ',n,0,base+len(entries))
        for k in range(n):
            off = (1<<63)+rng.randrange(5) if i%3 else rng.randrange(4)
            entries += pack('<IIQ',rng.getrandbits(32),rng.getrandbits(32) if i%9 else 0,off)
    path = Path('archive.bhd5')
    path.write_bytes(data+entries)
    records = bhd5_entries('archive.bdt')
    assert all(type(e) is tuple for e in records)
    result.append(records)
    jobs,taken = bdt_jobs([('archive.bdt','a'),('missing.bdt','b'),('file.xyz','c')],1+i%15)
    assert taken == {'archive.bdt'} and all(type(j[2]) is tuple for j in jobs)
    assert [e for _,_,batch in jobs for e in batch] == sorted(records,key=lambda e:e[1])
    result.append(jobs)
    path.write_bytes(b'BAD!'+data[4:]+entries)
    reject(bhd5_entries,'archive.bdt')

def cgsb(st, seed):
    code = u(st<<10 if st<=5 else 0)+rng.randbytes(128+seed%97)
    ctl = bytearray(0x68+seed%71)
    ctl[:8] = CTL_MAGIC+u(0xc9)
    ctl[0x44:0x48] = u(len(code))
    ctl[0x56] = st-1 if st>5 else 0
    control = 0x68 + len(code)
    return (CGSB+u(0x00112233)+bytes(8)+q(0x18)+b'NVN '+bytes(12)+
            pack('<4Q',0x68,len(code),control,len(ctl))+bytes(32)+code+bytes(ctl))
def shader():
    a,b = cgsb(i%8+1,i),cgsb(1+(i+1)%8,i+1)
    rows(cgsb_shader(a,label))
    assert not cgsb_shader(a[:i%0x68],label)
    false_hit = replace(a,40,bytes([255])*8)
    bundle = rng.randbytes(i%29)+false_hit+a+replace(a,16,q(16))+b+a[:i%0x68]
    hits = cgsb_scan(bundle,label)
    assert len(hits)==2
    rows(hits)
    at, = struct.unpack_from('<Q',a,56)
    broken = (replace(a,4,u(0)),replace(a,16,q(2**64-1)),replace(a,24,b'----'),
              false_hit,replace(a,64,q(2**64-1)),replace(a,at,b'bad!'),
              replace(a,at+0x44,u(0)),replace(replace(a,at+0x56,b'\0'),0x68,u(0)))[i%8]
    reject(cgsb_shader,broken,label)
    reject(cgsb_scan,bundle+replace(a,at,b'bad!'),label)
    return a,b

def binder(entries,version,wide=False):
    header, stride = (64,36) if version==4 else (32,28)
    names, starts = b'', []
    for name,_ in entries:
        starts.append(header+stride*len(entries)+len(names))
        names += (name+'\0').encode('utf-16-le' if wide else 'shift-jis')
    first = header+stride*len(entries)+len(names)
    if version==4:
        head = bytearray(64)
        head[:4] = BND4
        struct.pack_into('<IQQQQ',head,12,len(entries),64,0,36,first)
        head[48:50] = bytes([wide,0x54 if i%2 else 0x74])
    else:
        head = bytearray(32)
        head[:4] = BND3
        head[12] = 0x7c if i%2 else 0x5c
        head[16:20] = u(len(entries))
    body = b''
    for j,(_,part) in enumerate(entries):
        n = len(part)
        off = first+len(body)
        if version==4:
            head += pack('<IIQQIII',64,0xffffffff,n,n,off,j,starts[j])
        else:
            head += pack('<B3xiQiIi',64,n,off,j,starts[j],n)
        body += part
    return bytes(head)+names+body
def members(fn,d,bad=False):
    got, error = [], None
    try:
        for name,raw in fn(d,label): got.append((name,digest(raw)))
    except (SystemExit, ValueError) as e:
        error = type(e).__name__, str(e)
    assert (error is not None)==bad, (i,fn.__name__,error)
    result.append([got,error])

def dcx(body,method=b'DFLT',delta=0):
    payload = zlib.compress(body,i%10) if method==b'DFLT' else body
    return (DCX+bytes(20)+b'DCS\0'+pack('>II',len(body)+delta,len(payload))+
            b'DCP\0'+method+bytes(24)+b'DCA\0'+pack('>I',8)+payload)
class External(Exception): pass
def oodle(body,n):
    # Only observe the dispatch boundary. There is no emulated decoder.
    raise External(digest(body),n)
def glslc_shaders(d,label):
    return [(label,'glslc',b'',d)]

def containers(a,b):
    raw = GLSLC_MAGIC+rng.randbytes(8+i)
    name = 'Shader\\描画'+str(i)
    inner = binder([(name,b),('other',raw)],4,i%2)
    outer = binder([('a',a),(name,inner),('test',raw),('unused',b'?')],4,not i%2)
    old = binder([('disk\\Source\\'+name,raw),('other',a)],3)
    members(bnd4_members,inner)
    members(bnd4_members,outer)
    members(bnd3_members,old)
    members(bnd4_members, (replace(outer,49,b'\0'),replace(outer,32,q(52)),
             replace(outer,16,q(2**64-1)),replace(outer,64+36+8,q(1)),outer[:-1])[i%5],True)
    members(bnd3_members,(replace(old,12,b'\0'),replace(old,13,b'\x01'),
            replace(old,32+28+24,u(0xffffffff)),replace(old,32+28+20,u(0xffffffff)))[i%4],True)
    wrapped = dcx(outer)
    assert undcx(wrapped+b'trailing',label)==outer
    reject(undcx,dcx(outer,delta=1 if i%2 else -1),label)
    reject(undcx,replace(wrapped,0x28,bytes([i,0,39,34])),label)
    reject(undcx,wrapped[:-2],label)
    try: undcx(dcx(outer,b'KRAK')+b'ignored',label)
    except External as e:
        assert e.args == (digest(outer),len(outer))
        result.append(e.args)
    else: raise AssertionError('missing KRAK callback')
    out = []
    dcx_bnd4_shaders(wrapped,label,out)
    assert len(out)==4
    rows(out)
    path = Path('archive.bdt')
    data = dcx(old) if i%2 else old
    path.write_bytes(bytes(i)+data)
    out = []
    bdt_shaders(str(path),label,[(i,i,len(data))],out)
    assert len(out)==1
    rows(out)

for i in range(224):
    label = f'fixture/Ω{i:03}'
    result = []
    calls.clear()
    index()
    containers(*shader())
    if installed: assert calls == {'index','bnd3','bnd4','dcx','shader','scan'}, calls
    print(json.dumps(result,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_bnd() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} binder fixtures failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let lines = String::from_utf8(output.stdout)?;
        ensure!(
            lines.lines().count() == 224,
            "Incomplete {mode} binder fixtures"
        );
        Ok(lines)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "BND archive round {i}");
    }
    println!("224 rounds of BHD5, BND3/4, DCX and CGSB matched the pin");
    Ok(())
}
