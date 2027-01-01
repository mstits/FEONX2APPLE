//! Differential tests of the MonoGame readers using synthetic NVN and
//! GLSLC sections. Load just the reader definitions, without any profile.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, re, struct, sys, zlib
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(tools), str(tools / '../../tools'), sys.argv[3]]
from romfs import os, open
from shader_binary import CTL_MAGIC, CS_MAGIC, GFX_MAGIC, check, nvn2_ctl, nvn2_stage, red, sph_stage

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
        if kind == 'effects': calls.add(fields['op'])
        return dispatch(kind, data, **fields)
else:
    load('def _zlib_header(', 'def mtarc_members(')
load('def glslc_stage(', 'def ycd_shaders(')
load('def glslc_layout(', 'def parc_shaders(')
load('MGFX = b' if installed else 'class _Rd:', 'def rel_targets(')
for key in ('GZIP_FLOOR', 'NEST'): load(key+' = ', '\n')

rng = random.Random(812193)
def word(n): return struct.pack('<i', n)
def u8(n): return bytes([n])
def varint(n): return u8(n) if n < 128 else u8(128 | (n & 127)) + varint(n >> 7)
def string(b): return varint(len(b)) + b
def sized(b): return word(len(b)) + b

def shader(vs, legacy):
    code = GFX_MAGIC + bytes(44) + word(0x461 if vs else 0x1462) + rng.randbytes(80+i%127)
    ctl = bytearray(CTL_MAGIC + bytes(0x75c+4*(i%68)))
    ctl[32:36] = word(len(ctl))
    ctl[0x704:0x708] = word(len(code))
    if not legacy: return sized(ctl) + sized(code)
    hdr = bytearray(GLSLC_MAGIC + bytes(0x11c))
    hdr[0x44:0x48] = word(len(hdr)+len(ctl)+len(code))
    hdr[0x4c:0x50] = word(1)
    hdr[0x90:0x98] = word(len(ctl)+len(code)) + word(len(hdr))
    hdr[0xc4:0xd0] = word(len(ctl)) + word(len(code)) + word(len(ctl))
    return bytes(hdr) + ctl + code

def effect(version):
    count = word if version == 10 else u8
    none = -1 if version == 10 else 255
    legacy = version == 5
    d = bytearray(b'MGFX' + bytes([version, i%256]) + (b'' if legacy else word(i)))
    d += count(i%4)
    for b in range(i%4):
        if not legacy: d += string(b'prefix_MGFX_buffer' + bytes(i%151))
        d += bytes(2) + count(b) + bytes(b*(6 if version == 10 else 3))
    n = 1+i%3
    d += count(n)
    stage = len(d)
    for j in range(n):
        vs = (i+j)%2
        d += u8(vs) + sized(shader(vs, legacy)) + u8(i%3)
        for k in range(i%3):
            state = k and not legacy
            d += bytes([j,k,0,state]) + bytes(20*state)
            if not legacy: d += string(b'Texture')
            d += u8(k)
        d += u8(i%4) + bytes(range(i%4))
        if not legacy: d += u8(j) + (string(b'attribute')+bytes(4))*j
    def param(typ, depth):
        base = bytes([0, typ]) + string(b'v') + string(b'') + count(0) + bytes([2,3])
        if depth:
            child = count(1) + param(typ, depth-1)
            return base + (child + count(0) if depth%2 else count(0) + child)
        value = bytes(24) if typ in (1,2,3) else string(b'abc') if typ == 4 else b''
        return base + count(0)*2 + value
    params = len(d)
    d += count(i%6) + b''.join(param(k, (k+i)%5) for k in range(i%6))
    tech = len(d)
    d += count(1) + string(b'Basic')
    anno = len(d)
    d += count(0) + count(1) + string(b'Pass') + count(0)
    index = len(d)
    d += count(none if i%2 else 0) + count(none if i%3 else n-1)
    for bit, size in enumerate([18,25,12]):
        present = (i >> bit) & 1
        d += u8(present) + bytes(present*size)
    if version == 10: d += b'MGFX'
    bad = d.copy()
    choices = [(stage,u8(2)), (stage,u8(d[stage]^1)), (stage+1,word(-1)),
               (stage+5,word(0)), (anno,count(1)), (index,count(n+1)),
               (stage+1,word(3)), (0,b'MGFX\x07')]
    if version == 10: choices += [(tech,word(4096)), (params,word(-1))]
    at, data = choices[i%len(choices)]
    bad[at:at+len(data)] = data
    return bytes(d), bytes(bad)

def digest(b): return hashlib.sha256(b).hexdigest()
def probe(fn, *args):
    try: result = fn(*args)
    except SystemExit as e: return str(e)
    if result is None: return None
    if isinstance(result, bytes): return digest(result)
    return [(label,stage,digest(ctl),digest(code)) for label,stage,ctl,code in result]

def compressed(body, xnz, damage):
    path = 'probe.XNZ' if xnz else 'probe.zxnb'
    comp = zlib.compressobj(i%10, wbits=15 if xnz else -15)
    packed = comp.compress(body) + comp.flush()
    if xnz: packed = word(len(body)+(damage==1)) + packed
    if damage == 2: packed = packed[:-2]
    if damage == 3: packed = b'not deflate'
    if damage == 4: packed = b''
    if damage == 5: packed = packed[:-1] + u8(packed[-1]^1)
    Path(path).write_bytes(packed)
    return probe(deflated_xnb_effect,path,'/Ω_'+path)

for i in range(256):
    output = [i]
    for version in (5,8,10):
        good, bad = effect(version)
        prefix = rng.randbytes(i%51)
        label = '/Ω.XNB' if i%2 else 'embedded'
        cut = rng.randrange(len(good)) if i%2 else len(good)-1-i%83
        out = probe(mgfx_effect,prefix+good,len(prefix),label)
        assert isinstance(out,list) and len(out) == 1+i%3
        output.extend([out, probe(mgfx_shaders,bad,label), probe(mgfx_shaders,good[:cut],label),
                       probe(mgfx_shaders,good+b'x','/data.xnz'),
                       probe(mgfx_shaders,good+prefix+good,'embedded',iter([len(good)+len(prefix),0]))])
    data = varint(rng.randrange(1<<35)) if i%2 else rng.randbytes(i%7)
    output.extend([_xnb_varint(data,0),_xnb_varint(b'\x80'*5+i.to_bytes(1,'little'),i%3)])
    readers = [b'FillerReader'+bytes(i%169)]*(i%17)
    readers.append(b'Xna.EffectReader' if i%3 else b'Xna.SoundEffectReader')
    table = varint(len(readers)) + b''.join(string(name)+word(1) for name in readers)
    flags = (0x80 if i%2 else 0x40) if i%7 == 0 else 1
    body = table + good + bytes(70000 if i%13 == 0 else i)
    xnb = b'XNBS\x05' + u8(flags) + word(10+len(body)) + body
    output.extend([_xnb_has_effect_reader(x) for x in (table,table[:-1],xnb,xnb[:10],xnb[:-len(body)+i])])
    output.extend([probe(mgfx_shaders,xnb,'/fx.xnb'),probe(mgfx_shaders,table,'/fx.ZXNB')])
    for xnz in (False, True):
        output.extend([compressed(xnb,xnz,0),compressed(xnb,xnz,1+i%5)])
    print(json.dumps(output, separators=(',',':')))
if installed: assert calls == {'scan','reader','inflate','varint'}
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn mono_game_effects() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h
            .command(dir.path(), TRIALS, mode)?
            .arg(h.graphics_tools(false).join("../../tools"))
            .output()?;
        ensure!(
            out.status.success(),
            "{mode} effect reader fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 256, "Incomplete {mode} effects");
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
                assert_eq!(a, &b, "MonoGame round {i}, result {j}");
            }
        }
    }
    println!("256 rounds each of MGFX v5/v8/v10, XNB, ZXNB and XNZ matched the pinned splitter");
    Ok(())
}
