//! Synthetic packaged effects and program caches. Use the real GLSLC
//! reader on each side, including the specialization labels used by pairing.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, base64, hashlib, io, json, lzma, random, re, struct, sys, zlib
from contextlib import ExitStack
from pathlib import Path
from struct import pack
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import (CTL_MAGIC, GFX_MAGIC, CS_MAGIC, field, span, check,
    nvn2_ctl, nvn2_stage, sph_stage, red, zstd_mod)
from decomp import ZSTD_MAGIC, zstd_block
from romfs import os, open
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
tree = ast.parse(script)
GLSLC_MAGIC = b'\x91\x68\x86\x19'
helpers = {'glslc_stage','glslc_layout','glslc_section','glslc_program','glslc_shaders','_glslc_rows'}
funcs = [x for x in tree.body if isinstance(x, ast.FunctionDef) and x.name in helpers]
exec(compile(ast.Module(funcs, []), __file__, 'exec'))
def block(start, stop):
    i = script.index(start)
    exec(compile(script[i:script.index(stop, i)], __file__, 'exec'), globals())
installed = sys.argv[2]=='installed'
calls = set()
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    def _scan_data(kind, data, **options):
        if kind=='godot': calls.add(options['mode'])
        return dispatch(kind, data, **options)
block("BND2 = b'bnd2'", "def main_imports(")

rng = random.Random(0x934511)
zs = zstd_mod()
def u(*xs): return pack('<'+'I'*len(xs),*xs)
def q(x): return pack('<Q',x)
def replace(d,at,b): return d[:at]+b+d[at+len(b):]
def digest(d): return hashlib.sha256(d).hexdigest()
def trial(fn, data, reject=False):
    out, error = [], None
    try: out.extend(fn(data,label))
    except SystemExit as e:
        error = str(e)
        assert error.startswith('[RED] '), error
    assert reject == (error is not None), (i,fn.__name__,error)
    assert all(type(r) is tuple for r in out)
    result.append([error,[(name,st,digest(c),digest(k)) for name,st,c,k in out]])
    return out

def shader(s):
    nc = [0x760,0x850,0x880][s%3]
    code = GFX_MAGIC + bytes(44) + u((s%5+1)<<10) + rng.randbytes(80+s%50)
    ctl = bytearray(nc)
    ctl[:4],ctl[32:36],ctl[0x704:0x708] = CTL_MAGIC,u(nc),u(len(code))
    head = GLSLC_MAGIC + bytes(64) + u(80+nc+len(code),0,0)
    return head+ctl+code, bytes(ctl), code

def bundle():
    ver = 2+i%2
    n = ver+1
    stride = 64 if ver == 2 else 80
    compressed = i//2%2
    count = 1+i%4
    entries, areas = b'', [b'']*n
    for j in range(count):
        blocks = [b'extra',binary,bytes()] + ([rng.randbytes(j+i%12)] if n==4 else [])
        sizes, offsets = [], []
        for k,b in enumerate(blocks):
            stored = zlib.compress(b,i%10) if b and compressed else b
            offsets.append(len(areas[k]))
            sizes.append(len(stored) | (k<<28))
            areas[k] += stored
        lengths = [len(b)|0x60000000 for b in blocks]
        row = q(rng.getrandbits(64))+bytes(8)+u(*lengths,*sizes,*offsets,0,8+j)
        entries += row.ljust(stride,b'\0')
    base = 48+len(entries)
    starts = []
    for area in areas:
        starts.append(base)
        base += len(area)
    head = (BND2 + u(ver,1,base,count,48,*starts,compressed)).ljust(48,b'\0')
    data = head + entries + b''.join(areas)
    result.append([(rid,typ,k,digest(d)) for rid,typ,k,d in bnd2_resources(data,label)])
    assert len(trial(bnd2_shaders,data)) == count
    bad = (data[:i%24],replace(data,4,u(5)),replace(data,24,u(0)),replace(data,64,u(999)),
           replace(data,64+4*n,u(0)),data[:-1],replace(data,64+8*n,u(0xffffffff)))[i%7]
    trial(bnd2_shaders,bad,True)

def sharc():
    filters = [dict(id=lzma.FILTER_LZMA1,dict_size=4096,lc=i%4,lp=0,pb=i%5)]
    def compress(data):
        props = bytes([i%4 + 45*(i%5)])+u(4096)
        return props + lzma.compress(data,format=lzma.FORMAT_RAW,filters=filters)
    member = compress(binary+b'end')
    if i%2: member = member[:-1]
    count = 1+i%3
    head = SHARC+u(11,0,0,44,1,count,1,0,0,0)
    meta = pack('<IH18x',i%12,i%5)
    stride = u(len(member),i%4,i%3,0,0,0,0,2)
    index = head + meta + stride*count + bytes(20)
    prefix = index+bytes(i%12+5*(i%5))
    one = member + bytes(5*(i%4)+16*(i%3)) + b'\0\x04name\0\0'
    data = prefix + one*count
    assert len(trial(sharc_shaders,data))==count
    bad = (data[:43],replace(data,4,u(4)),index[:-1],prefix[:-1],prefix+member[:-1],data[:-1],
           replace(data,68,u(5)),replace(data,len(prefix),b'\xff'))[i%8]
    trial(sharc_shaders,bad,True)

def heaps():
    def folder(name, entries):
        raw = name.encode()
        return bytes([len(raw)])+raw+b'\x01'+u(len(entries))+b''.join(entries)
    def file(name,offset,wide):
        raw = name.encode()
        pos = pack('<d',offset+0.75) if wide else pack('<i',offset)
        return bytes([len(raw)])+raw+bytes([2 if wide else 0])+pos+u(i+1,0)
    prefix = b'X'*(64*(i%2))
    tree = folder('',[file('a',-i,False),folder('α',[file(HEAPS_CACHE,2**34+i,True)]),file('z',i,False)])
    h = prefix + tree + b'DATA'
    head = b'PAK'+bytes([i%2])+u(12+len(h),i+3)
    stream = io.BytesIO(head + h + bytes(i+3))
    found = heaps_pak_files(stream)
    assert len(found)==3 and found[1][0]=='/α/'+HEAPS_CACHE and stream.tell()==12+len(h)
    result.append(found)
    for bad in (head[:i%12],head+h[:-1],replace(head,3,b'\x04')+h,head+prefix+b'\x09'):
        assert heaps_pak_files(io.BytesIO(bad)) is None
    comment = b'//BIN='+base64.b64encode(binary)+b'#'
    assert len(trial(heaps_shaders,b'//BIN=###\x00'+(comment+b'\n')*(1+i%3)))==1+i%3
    trial(heaps_shaders,b'//BIN=A===#',True)

def effects():
    path = Path('archive.hvp')
    name = f'fx/{i:03}.zfx'.encode()
    strings = b'ignore\0'+name+b'\0'
    first = 20+len(strings)+84
    code_at = 16+i%12
    body = u(1)+b'SERZ'+bytes(i%12)+u(len(code),len(ctl))+code+ctl+CTL_MAGIC
    header = HVP6+u(3,0,len(strings))+strings
    head = header + u(0,4,0,0,999,0,0)+bytes(28)
    entry = u(0,0,0,len(body),7,first,len(body))
    data = head+entry+body
    path.write_bytes(data)
    found = trial(hvp_shaders,str(path))
    assert len(found)==1 and found[0][2:]==(ctl,code)
    bad = (replace(data,8,u(99)),replace(data,len(head)+16,u(999)),replace(data,len(head)+20,u(0)),
           replace(data,len(head)+4,u(2)),replace(data,first+4,b'BAD!'),replace(data,first+code_at-4,u(1)),
           replace(data,first+code_at+48,u(0x3c00)))[i%7]
    path.write_bytes(bad)
    trial(hvp_shaders,str(path),True)

def godot():
    def frame(key,data,codec=1):
        blob = zs.compress(data)
        return u(key,len(blob),codec,len(data))+blob+bytes(-len(blob)%4)
    key = rng.getrandbits(32)
    body = GODOT_NVN_VARIANT + frame(0,b'unused',2)+frame(1,b'IR')+frame(key,binary)+frame(key,shader(i+1)[0])
    cache = b'GDSC'+u(4,3,0,len(body))+body+u(0)
    rows = trial(godot_cache_shaders,cache)
    assert len(rows)==2 and rows[0][0]==rows[1][0]
    trial(godot_cache_shaders,(cache[:i%12],cache[:-1],cache+b'x',replace(cache,20,b'?'))[i%4],True)
    base = 48+i%41
    name = (b'res://' if i%2 else b'') + f'.godot/shader_cache/α{i}.nvn.cache'.encode()+bytes(i%6)
    data = GODOT_PCK3+u(4,6,1,2)+q(base)+q(base+len(cache))
    directory = u(2,3)+b'abc'+bytes(36)+u(len(name))+name+q(0)+q(len(cache))+bytes(20)
    data = data.ljust(base,b'\0')+cache+directory
    path = Path('archive.pck')
    path.write_bytes(data)
    assert len(trial(godot_pck_shaders,str(path)))==2
    bad = (data[:i%40],replace(data,20,u(9)),replace(data,24,q(10)),replace(data,base+len(cache),u(999)),
           replace(data,base+len(cache)+4,u(0)),replace(data,len(data)-4,u(1)),replace(data,len(data)-36,q(2**64-1)))[i%7]
    path.write_bytes(bad)
    trial(godot_pck_shaders,str(path),True)

for i in range(208):
    label = f'/fixture/Ω{i:03}'
    calls.clear()
    result = []
    binary, ctl, code = shader(i)
    bundle()
    sharc()
    heaps()
    effects()
    godot()
    if installed: assert calls == {'bundle','sharc','head','pak','comments','hvp','effect','cache','pck'},calls
    print(json.dumps(result,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_godot() -> Result<()> {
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
            "{mode} archive fixtures failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let lines = String::from_utf8(output.stdout)?;
        ensure!(
            lines.lines().count() == 208,
            "Incomplete {mode} archive fixtures"
        );
        Ok(lines)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "Godot, Heaps, SHARC and BND2 round {i}");
    }
    println!("208 rounds of Godot, Heaps, SHARC and BND2 matched the pin");
    Ok(())
}
