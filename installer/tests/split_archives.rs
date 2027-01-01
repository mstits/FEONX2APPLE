//! Exercise the shader archive readers with standalone synthetic data.
//! Load only the container, contiguous shader and GLSLC routines.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, re, struct, sys, zlib
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(tools), str(tools / '../../tools')]
from shader_binary import CTL_MAGIC, CS_MAGIC, GFX_MAGIC, check, field, nvn2_ctl, nvn2_stage, red, span, sph_stage, zstd_mod
from decomp import zstd_block

__file__ = str(tools/'shader_split.py')
script = Path(__file__).read_text()
ast.parse(script)
def load(start, end):
    pos = script.index(start)
    exec(compile(script[pos:script.index(end, pos)], __file__, 'exec'), globals())

if installed:
    load('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    calls = set()
    def _scan_data(kind, data, **fields):
        if kind == 'archives': calls.add(fields['op'])
        return dispatch(kind, data, **fields)
    if 'def _checked_zlib(' in script:
        load('def _checked_zlib(', 'def apf_decompress(')
load('def glslc_stage(', 'def ycd_shaders(')
load('def glslc_layout(', 'def parc_shaders(')
load('def contiguous_shaders(', 'def tfxo_streams(')
load("VFS2 = b'VFS2'", 'def scan_blob(')

rng = random.Random(194057)
def word(n): return struct.pack('<I', n)
def sized(d): return word(len(d)) + d
def encoded(data): return zlib.compress(data, i%10)
def altered(data, pos, value):
    return data[:pos] + word(value) + data[pos+4:]

def stage(vertex):
    ctl = bytearray(CTL_MAGIC + bytes(0x75c + 4*(i%70)))
    code = GFX_MAGIC + bytes(44) + word(0x461 if vertex else 0x1462) + rng.randbytes(80+i%71)
    ctl[32:36] = word(len(ctl))
    ctl[0x704:0x708] = word(len(code))
    return bytes(ctl) + code
def glslc(stage):
    return GLSLC_MAGIC + bytes(0x40) + word(0x48+len(stage)) + stage

def vfs(layout, files, named=True):
    align = (1,16,32)[i%3] if layout else 1
    folders = [b'', 'fxΩ'.encode(), b'\xffsub'][:1+i%3]
    prefix = b'VFS3'+word(align) if layout else VFS2
    index = prefix + word(len(folders))
    for j in range(len(folders)):
        index += struct.pack('<IIiii', j, j, j-1, -1, -1)
    index += word(len(files))
    payload = b''
    for j, (name,flags,body,raw) in enumerate(files):
        directory = (j+i)%len(folders)
        if layout == 2:
            index += struct.pack('<QQQ4I',len(payload),len(body),raw,j,j,flags,directory)
        else:
            index += struct.pack('<6I',j,j,flags,directory,len(payload),len(body))
        payload += body
    ptr = '<Q' if layout == 2 else '<I'
    pad = bytes(-(len(index)+struct.calcsize(ptr))%align)
    table = len(index)+struct.calcsize(ptr)+len(pad)+len(payload) if named else 0
    data = index + struct.pack(ptr,table) + pad + payload
    if named:
        data += word(len(files)) + b''.join(sized(name) for name, *_ in files)
        data += word(len(folders)) + b''.join(map(sized,folders))
    return data

def gdat(members):
    table = b'GDAT' + word(len(members))
    data = b''
    for blob in members:
        table += word(8+8*len(members)+len(data)) + word(len(blob))
        data += blob
    return table + data
def package(tag, body):
    stored = encoded(body)
    return tag + bytes(124) + b'BILZ' + struct.pack('>III',len(body),len(stored),7) + stored

def resource(body, compressed):
    chunk = encoded(body) if compressed else body
    return b'RSC0'+word(len(chunk))+word(len(body))+word(compressed)+bytes(16)+chunk
def pak2(members):
    payload = bytes(24)
    index = b''
    for j,(body,compressed) in enumerate(members):
        chunk = encoded(body) if compressed else body
        padded = chunk+bytes(-len(chunk)%16)
        index += struct.pack('<Q4IQ',j,24+len(payload),len(chunk),len(padded),len(body),int(compressed)<<56)
        payload += padded
    return PAK2+struct.pack('<QQ',len(members),24+len(payload))+payload+index

def probe(fn, data, expected=None):
    try: rows = fn(data,'/Ω.fx')
    except SystemExit as e:
        if expected is not None: raise
        return str(e)
    if expected is not None: assert len(rows)==expected, (fn,i,len(rows))
    return [(name,st,hashlib.sha256(ctl+code).hexdigest()) for name,st,ctl,code in rows]

for i in range(240):
    vs,ps = stage(True),stage(False)
    a,b = glslc(vs),glslc(ps)
    z = word(len(a))+encoded(a)
    files = [(b'a.vs',0,a,0),(b'b.ps',1,b.translate(_VFS2_INV),0),(b'x',2,z,0),
             (b'unrelated',2,word(99)+encoded(bytes(99)),0)]
    rng.shuffle(files)
    normal = vfs(0,files,bool(i%2))
    damaged = [(2,z[:-2]), (2,word(len(a)+1)+z[4:]), (2,word(1<<30)+z[4:]),
               (2,b'bad'),(2,word(3)+b'junk'),(4+i%4,b'bad'),(0,GLSLC_MAGIC+bytes(99))]
    mode, data = damaged[i%len(damaged)]
    bad = vfs(0,[(b'data.vs',mode,data,0)])
    cache = bytes(i%16) + a
    wide = vfs(2,[(b'file.CACHE',3,zstd_mod().compress(cache),len(cache)),
                  (b'a.PS',0,b,len(b)),(b'noise.bin',6,b'',0)])
    pack = vfs(1,[(b'file.pac',0,b'PACK'+a+b,0),(b'note',4,b'ignored',0)])
    result = [i,probe(vfs2_shaders,normal,3),probe(vfs2_shaders,wide,2),probe(vfs2_shaders,pack,2)]
    for malformed in [normal[:-1-i%23],bad,altered(normal,16,0),altered(normal,4,0xffffffff),
                      altered(wide,4,3),wide[:i%79],altered(pack,20,0xfffffffe)]:
        result.append(probe(vfs2_shaders,malformed))
    tag = (b'\0kps',b'\0bsv',b'\0bsp')[i%3]
    packed = package(tag,bytes(i%41)+ps+vs)
    g = gdat([b'',a,packed+bytes(i%19),b'noise'])
    result.append(probe(gdat_shaders,g,3))
    try: gdat_shaders(g[:i%8],'/short')
    except struct.error as e: result.append(str(e))
    else: raise AssertionError('Accepted a truncated GDAT header')
    for malformed in [g[:8+i%23],altered(g,8,0),gdat([a,packed[:i%144]]),
                      gdat([altered(packed,132,0xffffffff)]),gdat([packed[:-1]])]:
        result.append(probe(gdat_shaders,malformed))
    first,second = bool(i&1),bool(i&2)
    r = resource(a,first)
    p = pak2([(b'noise',first),(resource(b'not a shader',False),second),(r,second),(resource(b,second),first)])
    result.append(probe(pak2_shaders,p,2))
    for malformed in [p[:-1],altered(p,4,2),altered(p,len(p)-24,1),altered(p,len(p)-4,13),
                      pak2([(altered(r,8,1<<30),second)]),pak2([(b'RSC0',first)]),
                      pak2([(resource(a+b'junk',first), second)])]:
        result.append(probe(pak2_shaders,malformed))
    stream = encoded(r) if second else r
    result.append(pak2_resource_head(b'!'+stream,1,len(stream),second,'asset').hex())
    print(json.dumps(result,separators=(',',':')))
if installed: assert calls == {'vfs','vfs_z','gdat','pak2','head'}, calls
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn archive_programs() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} archive fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 240,
            "Incomplete {mode} shader archives"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        if want != got {
            let expected: Vec<serde_json::Value> = serde_json::from_str(want)?;
            let actual: Vec<serde_json::Value> = serde_json::from_str(got)?;
            assert_eq!(expected.len(), actual.len());
            for (j, (a, b)) in expected.iter().zip(actual).enumerate() {
                assert_eq!(a, &b, "Shader archive round {i}, result {j}");
            }
        }
    }
    println!("240 rounds each of VFS2, VFS3, GDAT and PAK2 matched the pinned splitter");
    Ok(())
}
