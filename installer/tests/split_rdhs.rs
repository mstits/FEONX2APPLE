//! Differential checks for RDHS revisions, FZLC, shadercache.nx and FXP.
//! Exercise the real binary bridge without loading profiles or running shaders.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, struct, sys, zlib
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import (CTL_MAGIC, GFX_MAGIC, CS_MAGIC, NVN2_KEY_CTL, check,
                           field, nvn2_ctl, nvn2_stage, red, span, sph_stage, zstd_mod)
from decomp import ZSTD_MAGIC
from romfs import mmap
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
    def audit(kind, data, **options):
        if kind == 'rdhs': calls.add(options['mode'])
        return dispatch(kind, data, **options)
    # The bridge caches its FFI functions on _scan_data itself.
    _scan_data = audit
else:
    block('def glslc_stage(', 'def ycd_shaders(')
    block('def _zlib_header(', 'def mtarc_members(')
block('RDHS, FZLC = ', 'def bsa_shaders(')

# Observe every byte, name and need flag supplied to the independent GLSLC parser.
def glslc_shaders(d, label, need=True):
    assert need is False
    return [(label, 'joined', b'', d)] if d else []

rng = random.Random(880170)
zstd = zstd_mod()
u = lambda *words: struct.pack('<' + 'I'*len(words), *words)
def change(data, at, replacement):
    return data[:at] + replacement + data[at+len(replacement):]
def digest(b):
    return hashlib.sha256(b).hexdigest()
def trial(fn, *args, reject=False):
    try:
        out = fn(*args)
    except SystemExit as e:
        assert reject and str(e).startswith('[RED] '), (fn.__name__, i, e)
        return str(e)
    assert not reject, (fn.__name__, i, 'accepted invalid input')
    if fn is rdhs_nvn2_payload: out = [out]
    assert type(out) is list and all(type(row) is tuple for row in out)
    return [(name, st, digest(ctl), digest(code)) for name, st, ctl, code in out]

# Synthetic NVN1/NVN2 sections include headerless compute, both SPH encodings
# for vertex programs, varying metadata and non-graphics NVN2 stages.
def sections(st, ampere, salt, *, n=None, m=None):
    if n is None: n = 0x80 + salt%79
    if m is None: m = 0x68 + salt%71 if ampere else (0x760,0x850,0x880,0x912)[salt%4]
    ctl = bytearray(m)
    code = bytearray(rng.randbytes(n))
    ctl[:4] = CTL_MAGIC
    sph = {'vs':1 if salt%2 else 0x461, 'hs':0x800, 'ds':0xc00, 'gs':0x1000, 'ps':0x1400}
    if ampere:
        ctl[4] = 0xc9
        ctl[0x30:0x34], ctl[0x44:0x48] = u(m), u(n)
        ctl[0x56] = {'cs':5,'ts':6,'ms':7,'rt':8}.get(st,0)
        code[:4] = u(sph.get(st,0))
    else:
        ctl[0x20:0x24],ctl[0x704:0x708] = u(m),u(n)
        if st == 'cs':
            code[:4] = CS_MAGIC if salt%2 else bytes(4)
            ctl[0x748:0x754] = u(2,4,8)
        else:
            code[:4],code[0x30:0x34] = GFX_MAGIC,u(sph[st])
    return bytes(ctl),bytes(code)
def descriptor(st, salt, n=None):
    ctl,code = sections(st, True, salt, n=n)
    meta = rng.randbytes((salt%23)*3)
    return struct.pack('<8xII28xI',len(code),len(ctl),len(meta)//3) + code + ctl + meta
def plain(blobs, key):
    return b''.join(rng.randbytes(key) + u(len(b)) + b for b in blobs)
def packed(b, codec, delta=0, suffix=b''):
    data = codec(b) + suffix
    return struct.pack('<QBII', rng.getrandbits(64), 1,len(b)+delta,len(data))+data
def checked_frame(body):
    options={zstd.CompressionParameter.checksum_flag:1,zstd.CompressionParameter.content_size_flag:0}
    return zstd.compress(body,options=options)
def concat(body):
    mid=len(body)//2
    return zstd.compress(body[:mid])+checked_frame(body[mid:])
def v5(records):
    return records + b'index' + struct.pack('<Q8xQ',len(records),len(records)) + RDHS_SWITCH2
def v3(records):
    return records + b'ignored' + struct.pack('<Q',len(records)) + RDHS + u(3)
def fzlc(parts):
    at = 12 + 12*len(parts)
    table,body = FZLC + u(len(parts),at), b''
    for j,part in enumerate(parts):
        data = zstd.compress(part) if j%2 and part else part
        at += len(data)
        table += u(len(data),len(part),at)
        body += data
    return table+body

def nx(parts, wide, delta=0):
    out=u(28 if wide else 13,len(parts))
    for p in parts:
        raw=zlib.compress(p,i%10)
        out+=u(len(raw)) + (u(len(p)+delta) if wide else b'') + raw
    return out
def fxp(st, salt):
    ctl,code=sections(st,bool(salt%3),salt)
    body=u(16,len(ctl),16+len(ctl),len(code))+ctl+code
    return u(FXP_RECORD,len(body))+rng.randbytes({'cs':40,'vs':32,'ps':72}[st])+body

for i in range(224):
    label=f'/Ω/{i:03}/fixture'
    calls.clear()
    result=[]
    blobs=[descriptor(('cs','vs','hs','ds','gs','ps','ts','ms')[(i+j)%8],i+j)
           for j in range(1+i%4)]
    b=blobs[0]
    lead=rng.randbytes(i%14)
    result.append(trial(rdhs_nvn2_payload,lead+b+b'padding',len(lead),len(lead)+len(b),label))
    bad=(change(b,8,u(3)),change(b,12,u(0)),change(b,44,u(0xffff_ffff)),
         descriptor('vs',i,n=4),descriptor('rt',i),b[:i%48])[i%6]
    result.append(trial(rdhs_nvn2_payload,bad,0,len(bad),label,reject=True))

    records=plain(blobs,16)
    footer=struct.pack('<I16s',len(blobs),bytes(range(16)))+RDHS_SWITCH2
    result.append(trial(rdhs_switch2_shaders,records+footer,label))
    result.append(trial(rdhs_switch2_shaders,records+change(footer,0,u(99)),label,reject=True))
    result.append(trial(rdhs_switch2_shaders,v5(b''.join(packed(p,zlib.compress) for p in blobs)),label))
    malformed=packed(b,zlib.compress,delta=(0,-1,1)[i%3],suffix=b'extra' if i%3==0 else b'')
    result.append(trial(rdhs_switch2_shaders,v5(malformed),label,reject=True))
    if i < 28:
        result.append(trial(rdhs_switch2_shaders,bytes(i),label,reject=True))
        result.append(trial(rdhs_switch2_shaders,v5(packed(b,lambda x:zlib.compress(x)[:-1])),label,reject=True))

    material=records+lead+struct.pack('<8xQ24x',len(records))+RDHS_MATERIAL
    result.append(trial(rdhs_nvn2_shaders,material,label,False))
    result.append(trial(rdhs_nvn2_shaders,change(material,len(material)-40,struct.pack('<Q',len(records)-1)),label,False,reject=True))
    prefix=lead+CTL_MAGIC+u(0xc9)+bytes(64)
    static=prefix+plain(blobs,8)+struct.pack('<4xI8x',len(blobs))+RDHS_STATIC+bytes(8)
    path=Path('synthetic.cache')
    path.write_bytes(static)
    with path.open('rb') as file, mmap.mmap(file.fileno(),0,access=mmap.ACCESS_READ) as mapped:
        result.append(trial(rdhs_nvn2_shaders,mapped,label,True))
    result.append(trial(rdhs_nvn2_shaders,change(static,len(static)-28,u(0)),label,True,reject=True))

    # Joined and concatenated Zstandard frames and raw FZLC chunks.
    records=b''.join(packed(p,concat if i%2 else zstd.compress) for p in blobs)
    path.write_bytes(v3(records))
    result.append(trial(rdhs_shaders,path,label))
    bad=(change(records,8,b'\x02'), change(records,9,u(0)), change(records,21,b'\x08'),records[:1+i%16])[i%4]
    path.write_bytes(v3(bad))
    result.append(trial(rdhs_shaders,path,label,reject=True))
    if i == 0:
        # Empty index, continuation after 16 MiB and a later corrupt record
        # which must not mask a prior GLSLC callback failure.
        path.write_bytes(v3(b''))
        result.append(trial(rdhs_shaders,path,label))
        path.write_bytes(v3(packed(bytes(16<<20),zstd.compress)+records))
        result.append(trial(rdhs_shaders,path,label))
        for first in (b'',b'first'):
            path.write_bytes(v3(packed(first,zstd.compress)+b'truncated'))
            result.append(trial(rdhs_shaders,path,label,reject=True))
        for magic in (b'BAD!',bytes([10,8,39,195])):
            path.write_bytes(change(v3(records),len(v3(records))-8,magic))
            result.append(trial(rdhs_shaders,path,label,reject=True))
    chunks=fzlc([lead,b,b'',b''.join(blobs),b[-12:]])
    path.write_bytes(chunks)
    result.append(trial(fzlc_shaders,path,label))
    path.write_bytes(change(chunks,28,u(len(b)+7)) if i%2 else chunks[:-1])
    result.append(trial(fzlc_shaders,path,label,reject=True))

    # Split inside control magic, code, padding and across 32 KiB.
    st=('vs','hs','ds','gs','ps')[i%5]
    ctl,code=sections(st,False,i,m=0x880+i%41)
    rec=u(len(ctl),len(code),0,0)+code+ctl
    prefix=lead+CTL_MAGIC+bytes(12)+(bytes(32768) if i%19==0 else b'')
    stream=prefix+rec+rec
    cut=len(prefix)+16+len(code)+i%4
    data=nx([stream[:cut],stream[cut:cut+17],stream[cut+17:]],bool(i%2))
    assert shadercache_nx_framing(data)==(8 if i%2 else 4) and is_shadercache_nx(data)
    assert not is_shadercache_nx(data[:-1]) and not is_shadercache_nx(data+b'x')
    result.append(trial(shadercache_nx,data,label))
    unknown=change(rec,16+0x30,u(15<<10))
    result.append(trial(shadercache_nx,nx([unknown],False),label,reject=True))
    result.append(trial(shadercache_nx,nx([b+lead],False),label,False))
    invalid=(nx([stream],True,1 if i%8 else -3),data[:-1],nx([b],False),data[:i%8])[i%4]
    result.append(trial(shadercache_nx,invalid,label,reject=True))

    group=u(1,1)+fxp('vs',i)+fxp('ps',i+1)
    pack=group+u(1)+fxp('cs',i+2)
    result.append(trial(fxp_shaders,pack,label))
    invalid=(change(pack,8,u(0)),change(pack,48,u(18)),pack[:-1],u(1,0)+fxp('ps',i),pack[:i%8])[i%5]
    result.append(trial(fxp_shaders,invalid,label,reject=True))
    if i == 0:
        # Rust and Python codecs explain damaged blocks differently. Both
        # must use the reader's precise record prefix and SystemExit type.
        damaged=v5(packed(b,lambda _:b'not-zlib'))
        reason=trial(rdhs_switch2_shaders,damaged,label,reject=True)
        assert reason.startswith(f'[RED] {label} RDHS record at 0x0: invalid zlib stream (')
        bad_frame=bytearray(packed(b,checked_frame))
        bad_frame[-1]^=1
        path.write_bytes(v3(bad_frame))
        reason=trial(rdhs_shaders,path,label,reject=True)
        assert reason.startswith(f'[RED] {label}: record 0 at 0x0: invalid zstd frame (')
    if installed:
        assert calls == {'payload','switch2','material','static','legacy','fzlc','framing','nx','fxp'}, calls
    print(json.dumps(result,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_rdhs() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} cache fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 224,
            "Incomplete {mode} cache fixtures"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "Cache reader round {i}");
    }
    println!("224 rounds of RDHS, FZLC, shadercache.nx and FXP matched the pinned worker");
    Ok(())
}
