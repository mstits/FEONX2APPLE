//! Synthetic Snowdrop slices, WEST trees, Needle shaders and PACx archives.
//! Exercise the actual pinned Python functions without loading a profile.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, os, random, re, struct, sys, zlib
from pathlib import Path
import lz4.block

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import (CS_MAGIC, CTL_MAGIC, GFX_MAGIC, NVN2_KEY_CTL, check, nvn2_ctl,
                           nvn2_stage, red, sph_stage, field, span, zstd_mod)
from decomp import ZSTD_MAGIC, lz4_block
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
ast.parse(script)
def load(start, stop):
    pos = script.index(start)
    exec(script[pos:script.index(stop, pos)], globals())

calls = set()
if sys.argv[2] == 'installed':
    load('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    def _scan_data(kind, data, **fields):
        assert kind == 'snows'
        calls.add(fields['op'])
        return dispatch(kind, data, **fields)
load('def glslc_stage(ctl, code):', '\n\ndef ')
load('SNOWDROP_RECORD = ', 'IDRK, PDRK = ')
# Use the pinned synthetic archive writer, without importing its profile.
fixture = Path(sys.argv[3]).read_text()
exec(fixture[fixture.index('def lz4_chunks('):fixture.index('class NeedleTests')])

rng = random.Random(1736727)
zstd = zstd_mod()
def digest(b): return hashlib.sha256(b).hexdigest()
def summary(found):
    return [(name,stage,digest(ctl),digest(code)) for name,stage,ctl,code in found]
def error(fn, *args):
    try: fn(*args)
    except (ValueError,IndexError,SystemExit) as e: return type(e).__name__, str(e)
    raise AssertionError('Malformed input accepted')

def shader(n, ampere):
    ctl = bytearray((0x60 if ampere else 0x760) + 4*(n%20))
    ctl[:4] = CTL_MAGIC
    code = bytearray(rng.randbytes(0x80 + n%97))
    struct.pack_into('<I', ctl, 0x30 if ampere else 0x20, len(ctl))
    struct.pack_into('<I', ctl, 0x44 if ampere else 0x704, len(code))
    if ampere:
        ctl[4] = 0xc9
        if n%8 >= 5: ctl[0x56] = n%8
    elif n%7 == 6:
        struct.pack_into('<3I', ctl, 0x748, 8, 4, 1)
    else:
        code[:4] = CS_MAGIC if n%7 == 5 else GFX_MAGIC
    if n%(8 if ampere else 7) < 5:
        struct.pack_into('<I', code, 0 if ampere else 0x30, ((n%5+1)<<10) | 1)
    return bytes(ctl + code)

def descriptor(n, ampere):
    data = shader(n,ampere)
    ctl, = struct.unpack_from('<I', data, 0x30 if ampere else 0x20)
    gap = bytes(0 if ampere else n%37)
    desc = bytearray(0x98 if ampere else 0x90)
    struct.pack_into('<4I', desc,0x30,len(desc),len(desc)+ctl+len(gap),len(data)-ctl,ctl+len(gap))
    return bytes(desc) + data[:ctl] + gap + data[ctl:]

def needle_cases(n, name):
    prefix = rng.randbytes(n%23)
    body = descriptor(n,False) + b'variant' + descriptor(n,True)
    container = NEEDLE + struct.pack('>I',len(body)+12) + body
    blob = prefix+container+NEEDLE
    hits = needle_shaders(blob,name)
    assert len(hits) == 2 and hits == needle_shaders(blob,name,iter([len(prefix)]))
    invalid = bytearray(container)
    struct.pack_into('<I', invalid, 12+(0x34 if n&1 else 0x3c), 0xffffffff if n&1 else 0)
    results = [summary(hits),error(needle_shaders,invalid+container,name)]
    for version in (402,403,405):
        part = bytes(0x11000 if n%27==0 else n%71) + blob
        blocks = [(None if n%2 else b'primary',part),(b'other\xff',container)] if n%7 else []
        types = b'ComputeShader\0' + (blob if not blocks else b'') if n%5 else b'Material\0'
        data = pacx4(blocks,types=types,deps=8*(n%9),version=version)
        outer = pacx402_outer(data)
        assert (outer is not None) == (version==402)
        if outer:
            at,_,size,pairs = outer
            results.extend([outer,digest(pacx4_unchunk(data,at,pairs,size,name))])
        else:
            results.append(error(pacx4_parts,data[:-1],name))
        parts = pacx4_parts(data,name)
        assert len(parts) == (len(blocks)+1 if n%5 else 0)
        results.append([(key,digest(raw)) for key,raw in parts])
    return results

def record(raw, tag):
    if tag == 0xabcd00c6:
        params = zstd.CompressionParameter
        options = {params.checksum_flag: i&1, params.content_size_flag: (i>>1)&1}
        cut = len(raw)//3 if i%5 == 0 else len(raw)
        body = zstd.compress(raw[:cut],options=options)
        if cut < len(raw):
            if i%2: body += struct.pack('<II',0x184d2a50+(i%16),3)+b'abc'
            body += zstd.compress(raw[cut:])
    else:
        body = zlib.compress(raw, i%10)
    return struct.pack('<5I', tag, i, 0, len(raw), len(body)) + body

def zblocks(data):
    parts = []
    for pos in range(0, len(data), 65536):
        compressor = zlib.compressobj(i%10, zlib.DEFLATED, 9+i%7)
        parts.append(compressor.compress(data[pos:pos+65536]) + compressor.flush())
    return b''.join(parts)

def lblocks(data):
    return b''.join(lz4.block.compress(data[n:n+65536], store_size=False) for n in range(0,len(data),65536))

def leaf(parts, name):
    extra = i % 4
    head = bytes([65+len(parts)+(11 if name else 0)]) + bytes(4) + bytes([extra])
    if extra: head += rng.randbytes(extra+8)
    return head + b''.join(parts) + (bytes([len(name)])+name if name else b'')

def west(tree, version=43):
    data = zlib.compress(tree)
    return b'WEST' + struct.pack('<3I', version,len(tree),len(data)) + bytes(80) + data + b'massive\0' + bytes(32) + b'ubisoft\0'

toc, package = Path('test.sdftoc'), Path('sdf-A-0002.sdfdata')
for i in range(256):
    name = f'/synthetic/Ω {i}'
    raw = rng.randbytes(i%61) + shader(i,False) + b'gap' + shader(i,True) + CTL_MAGIC + bytes(i%33)
    direct = snowdrop_objects(raw,name)
    assert len(direct) == 2
    # Cross both independent 64 KiB blocks and zstd's 128 KiB boundary.
    pad = rng.randbytes(0x20010 if i%47 == 0 else 0xfff0 if i%17 == 0 else i%29)
    body = pad + raw
    bare = struct.pack('<5I',0xabcd00d4,i,0,len(body),len(body)) + body
    legacy = zblocks(bare) + zblocks(b'not a shader'*17)
    v23 = struct.pack('<5I',0xbbcdd991,0x13c,0,len(body),0) + body
    block = lblocks(v23)
    header = b'BERG\x17\0\0\0' + rng.randbytes(i%41)
    first = record(raw, 0xabcd00c6)
    second = record(body, 0xabcd00c5)
    nested = zstd.compress(second)
    data = header + block + first + legacy + nested + ZSTD_MAGIC + b'not a frame'
    cut_frame = zstd.compress(second, options={zstd.CompressionParameter.checksum_flag:1})[:-1]
    found = snowdrop_shaders(data,name)
    assert len(found) == 8, (i,summary(found))
    chunks = [(a,b,digest(buf)) for a,b,buf in snowdrop_wrapped(data,name)]
    assert len(chunks) == 1
    seq = lz4_sequence_length(b'!\xff' + bytes([i%255]),1,15)
    end, decoded = snowdrop_lz4_block(header+block,len(header),min(65536,len(v23)))
    prefix_end, prefix = snowdrop_lz4_block(block,0,20,prefix=True)
    assert decoded == v23[:65536] and prefix == v23[:20]
    invalid = [error(snowdrop_shaders,cut_frame,name),
               error(lz4_sequence_length,b'\xff',0,15),
               error(snowdrop_lz4_block,b'\x10x\0\0',0,7),
               error(snowdrop_lz4_block,b'\x10x\1\0',0,5),
               error(snowdrop_lz4_block,b'\xf0\x19x',0,2),
               error(snowdrop_lz4_shaders, header+block[:-1],name),
               error(snowdrop_zlib,zblocks(bare+b'extra'),name),
               error(snowdrop_shaders,first[:-1],name,False),
               error(snowdrop_shaders,second[:12]+bytes(4)+second[16:],name,False)]

    # WEST has a shared latin1 prefix, suffix leaves, names entirely in
    # prefix nodes, variable-width fields, streamed parts and block lists.
    indexed = record(raw, 0xdabc02ef if i&1 else 0xabcd00c5)
    package.write_bytes(header+indexed)
    plain = b'\x05'+struct.pack('<HBH',len(indexed),len(header),2)
    n = i%8
    size = 65537+i
    flags = 0x22 | (n<<2) | (0x40 if i%3 else 0)
    packed = bytes([flags]) + size.to_bytes(3,'little') + bytes([2, 0x21, i]) + bytes(2)
    packed += rng.randbytes(n) + b'\x03\0' + (b'\0\0\xfa\0' if i%3 == 0 else b'')
    prefix = b'\x05caf\xe9/'
    left = leaf([plain], b'file.mcache')
    right = b'\x08x.mcache'+leaf([packed,plain],b'')
    tree = prefix + b'\x80' + struct.pack('<I',len(prefix)+5+len(left)) + left + right
    toc.write_bytes(west(tree,43+i))
    groups = snowdrop_sdf_toc(toc,name)
    assert list(groups)==[2,3] and all(isinstance(row[4],tuple) for group in groups.values() for row in group)
    selected = []
    snowdrop_sdf_shaders(package,'sample',groups[2][:1],selected)
    assert len(selected) == 2
    toc.write_bytes(west(tree)[:-1])
    invalid.append(error(snowdrop_sdf_toc,toc,name))
    print(json.dumps([i,needle_cases(i,name),summary(direct),summary(found),chunks,seq,end,prefix_end,invalid,groups,summary(selected),
                      summary(snowdrop_zlib(legacy,name)),summary(snowdrop_lz4_shaders(header+block,name)),
                      summary(snowdrop_shaders(second,name,False))],separators=(',',':')))

if sys.argv[2] == 'installed':
    assert calls == {'wrapped','block','sequence','indexed','objects','lz4','zlib','scan','records','toc',
                     'needle','outer','parts','unpack'}, calls
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn snowdrop_slices() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine/dm/gfx/tests/test_needle.py");
        let out = h.command(dir.path(), TRIALS, mode)?.arg(fixture).output()?;
        ensure!(
            out.status.success(),
            "{mode} Snowdrop fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256,
            "Incomplete {mode} Snowdrop fixtures"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "Snowdrop archive round {i}");
    }
    println!("256 Snowdrop, Needle and PACx archive sets matched the pinned splitter");
    Ok(())
}
