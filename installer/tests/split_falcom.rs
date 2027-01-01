//! Compare package tables, ordered scanner callbacks, sharding, warnings,
//! and damaged archives without profiles or game assets.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, collections, contextlib, hashlib, io, json, os, random, struct, sys, zlib
from pathlib import Path
import lz4.block

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import red,zstd_mod
from decomp import ZSTD_MAGIC,lz4_block,zstd_block
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
ast.parse(script)
def load(start, stop):
    i = script.index(start)
    exec(compile(script[i:script.index(stop, i)], __file__, 'exec'), globals())
installed = sys.argv[2] == 'installed'
calls = set()
if installed:
    load('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    def audit(kind, d, **options):
        if kind == 'falcom': calls.add(options['mode'])
        return dispatch(kind, d, **options)
    _scan_data = audit
load('FALCOM_PKA = ', 'TFXO = ')
load('def unreadable_why(', 'class DeferredUnity:')
GLSLC_MAGIC = b'\x91\x68\x86\x19'
zstd = zstd_mod()
rng = random.Random(8468)
u = lambda *v: struct.pack('<'+'I'*len(v), *v)
q = lambda n: struct.pack('<Q', n)
def put(d, at, value):
    return d[:at] + value + d[at+len(value):]
def digest(d): return hashlib.sha256(d).hexdigest()
def scan_blob(data, label, out):
    assert type(data) is bytes
    if not data.startswith(GLSLC_MAGIC): out.append((label,digest(data)))
def glslc_shaders(data, label, need=True):
    assert not need
    return [(label, 'program', digest(data))]
def scan(fn, *args, reject=False):
    log, seen = io.StringIO(), []
    with contextlib.redirect_stdout(log):
        try:
            fn(*args,seen)
        except SystemExit as e:
            assert reject and str(e).startswith('[RED] '), (i,fn.__name__,e)
            seen.append(str(e))
        else:
            assert not reject, (i,fn.__name__)
    return (seen,log.getvalue())

def pkg(blobs):
    head = u(0,len(blobs))
    body = b''
    for j, (name, raw, flag, data) in enumerate(blobs):
        head += name.ljust(64,b'\0') + u(len(raw),len(data),8+80*len(blobs)+len(body),flag)
        body += data
    return head+body

def pka(blobs):
    ids = [rng.randbytes(32) for _ in blobs]
    head = FALCOM_PKA+u(2)
    for name, suffix in ((b'\xff.pkg',b''),(b'duplicate',b'.other')):
        head += name.ljust(32,b'\0')+u(len(blobs))
        for j, (key, (item, *_)) in enumerate(zip(ids,blobs)):
            head += (item+suffix).ljust(64,b'\0')+key
    head += u(len(blobs)+1)
    at = len(head)
    start = at + 52*(len(blobs)+1)
    body = b''
    for j,(name,raw,flag,data) in enumerate(blobs):
        head += ids[j]+q(start+len(body))+u(len(data),len(raw),flag)
        body += data
    # An unreferenced blob still needs range validation.
    return head + bytes(32)+q(start)+u(1,1,0)+body,at

def shift(entries):
    head = SHIFT_PKH + struct.pack('>I',len(entries))
    data = b''
    for j,(raw,packed) in enumerate(entries):
        blob = zlib.compress(raw,(i+j)%10) if packed else raw
        head += struct.pack('>IIQII',0xaabb0000+j,0,len(data),len(raw),len(blob) if packed else 0)
        data += blob
    return head,data

def jobs(kind, data, reject=False):
    path = Path('test.pka' if kind == 'pka' else 'test.pkh')
    path.write_bytes(data)
    files = [(str(path),str(path))]
    if kind == 'pka':
        queue, paths = falcom_pka_jobs(files,parts=1+i%8)
    else:
        files += [('test.pk','test.pk'),('test.pfs','test.pfs')]
        queue, paths = shift_pkh_jobs(files,{'test.pkh':SHIFT_PKH},parts=1+i%8)
    assert paths == {p for p,_ in files}
    result = []
    for p,r,(tag,entries,*error) in queue:
        assert bool(error) == reject, (kind,i,error)
        if entries is not None:
            assert type(entries) == tuple and all(type(e) == tuple for e in entries)
            call = falcom_pka_shaders if kind == 'pka' else shift_pkh_shaders
            scan_result = scan(call,p,r,entries)
        else:
            scan_result = None
        result.append((r,tag.hex(),entries,error,scan_result))
    assert result
    return result

for i in range(256):
    calls.clear()
    raw = rng.randbytes(64 + 3*i)
    blobs = [
        (b'texture.DDS.phyre',raw,0,raw),
        (b's\xff.fx',raw,1,lz4.block.compress(raw,store_size=False)),
        (b'under.fx',raw,16,zstd.compress(raw)),
        (b'raw',GLSLC_MAGIC+raw,0,GLSLC_MAGIC+raw),
        (b'other',raw,17+i%17,raw),
        (b'external',raw,9,b''),
    ]
    results = []
    data = pkg(blobs)
    table = falcom_pkg(data)
    assert type(table) is list and all(type(e) is tuple for e in table)
    results.extend([table,scan(falcom_pkg_shaders,data,table,'/pkg')])
    for at in (0,4,80,156,160):
        assert falcom_pkg(put(data,at,u(0xffffffff))) is None
    data,at = pka(blobs)
    results.append(jobs('pka',data))
    bad = (data[:i%12],put(data,4,u(0xffffffff)),put(data,40,u(0xffffffff)),
           put(data,at-4,u(0xffffffff)),put(data,at+32,q(2**64-1)),
           put(data,at+52*len(blobs)+32,q(0)),put(data,0,b'what'))[i%7]
    results.append(jobs('pka',bad,True))
    skip = (b'BNTX',b'@UTF',b'AFS2',b'@EFF',b'<?xm',b'\xff\xfeT\0',b'80AE',b'BLP\0',b'TTBI')[i%9]
    index, payload = shift([(skip+raw,True),(skip+raw,False),(raw,True),(raw,False),(b'',False)])
    pk = Path('test.pk')
    pk.write_bytes(payload)
    results.append(jobs('pkh',index))
    bad = (index[:i%8],put(index,0,b'none'),index[:-1],put(index,12,b'\0\0\0\1'),
           put(index,16,q(2**64-1)),put(index,4,u(0xffffffff)))[i%6]
    results.append(jobs('pkh',bad,True))
    broken = [(2,0xabcd,0,len(payload)+1,0)]
    results.append(scan(shift_pkh_shaders,str(pk),'test.pk',broken,reject=True))
    pk.write_bytes(zlib.compress(raw))
    for n in (pk.stat().st_size,pk.stat().st_size-1):
        results.append(scan(shift_pkh_shaders,str(pk),'test.pk',[(0,0,0,1,n)],reject=True))
    if installed: assert calls == {'pkg','pka','pkh','shift'}, calls
    print(digest(json.dumps(results,ensure_ascii=False).encode()))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_falcom() -> Result<()> {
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
            "{mode} package fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256,
            "Incomplete {mode} package fixtures"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "Falcom and Shift package reader round {i}");
    }
    println!("256 package, virtual package and big-endian archive rounds matched the pin");
    Ok(())
}
