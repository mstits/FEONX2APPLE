//! Compare every emitted byte, nested callback and diagnostic against the
//! pinned Python archive readers. No profile or executable is loaded.
mod support;
use anyhow::{Context, Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, struct, subprocess, sys, zlib
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import (CTL_MAGIC, GFX_MAGIC, CS_MAGIC, field, check, nvn2_ctl,
    nvn2_stage, sph_stage, red, zstd_mod)
from decomp import ZSTD_MAGIC
from romfs import os, open
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
tree = ast.parse(script)
def block(start, stop):
    i = script.index(start)
    exec(compile(script[i:script.index(stop, i)], __file__, 'exec'), globals())
installed = sys.argv[2] == 'installed'
calls = set()
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    def _scan_data(kind, data, **options):
        assert kind == 'nlg'
        calls.add(options['mode'])
        return dispatch(kind, data, **options)
else:
    glslc = next(x for x in tree.body if isinstance(x, ast.FunctionDef) and x.name == 'glslc_stage')
    exec(compile(ast.Module([glslc], []), __file__, 'exec'))
block('NLG_DICT = ', 'BHD5, DCX,')

rng = random.Random(0x2ca13)
zs = zstd_mod()
def u(*xs): return struct.pack('<'+'I'*len(xs), *xs)
def replace(d, at, b): return d[:at] + b + d[at+len(b):]
def digest(d): return hashlib.sha256(d).hexdigest()

# Record the complete BNSH callback arguments and their place in the output.
def scan_blob(data, label, out):
    out.append((label, 'nested', b'', data))
def call(fn, *args, reject=False):
    out, message = [], None
    try:
        fn(*args, label, out)
    except SystemExit as e:
        message = str(e)
        assert message.startswith('[RED] '), message
    assert reject == (message is not None), (i, fn.__name__, message, reject)
    assert all(type(x) is tuple for x in out)
    result.append([message, [(n, st, digest(c), digest(k)) for n, st, c, k in out]])
    return out
def archive(index, data, patch=None, reject=False):
    for suffix, raw in [('.dict',index), ('.data',data), ('.patch',patch)]:
        path = Path('fixture'+suffix)
        if raw is None: path.unlink(missing_ok=True)
        else: path.write_bytes(raw)
    return call(nlg_shaders, 'fixture.dict', reject=reject)
def invalid(fn, *args):
    try: fn(*args)
    except SystemExit as e:
        assert str(e).startswith('[RED] ')
        result.append(str(e))
    else: raise AssertionError((i, fn.__name__, 'accepted malformed input'))

def stage(t, salt, headerless=False):
    size = 16 * (6 + salt % 24)
    code = bytearray(rng.randbytes(size))
    ctl = bytearray(stride)
    ctl[:4], ctl[32:36], ctl[0x704:0x708] = CTL_MAGIC, u(stride), u(size)
    ctl[-12:] = rng.randbytes(12)
    if t == 6:
        code[:4] = u(0) if headerless else CS_MAGIC
        ctl[0x748:0x754] = u(1,2,4)
    else:
        code[:4] = GFX_MAGIC
        code[48:52] = u(1 if t == 1 and salt % 2 else t << 10)
    return bytes(ctl), bytes(code)
def hsog(entries):
    ctl, code = [b''.join(a) for a in zip(*entries)]
    return b'HSOG' + u(0, len(code), len(ctl)) + bytes(112) + code + ctl
def chunk(pos, n, stored=0, file=0):
    return struct.pack('<III2xBx',pos,n,stored,file)

def first_revision(entries):
    # Interleaved stage types, more than one program, unshipped file and
    # an unrelated large chunk before the real program storage.
    a, b = hsog(entries), hsog(entries[1:])
    assert len(call(nlg_hsog, a)) == len(entries)
    c = len(a) - stride
    bad = (a[:127], replace(a,12,u(0)), replace(a,c,b'junk'), replace(a,c+32,u(0)),
           replace(a,c+0x704,u(0xffffffff)), replace(a,128+len(entries[0][1]),b'junk'))[i%6]
    call(nlg_hsog,bad,reject=True)
    off = i % 29
    pool = bytes(off) + a + b
    table = u(0x8001b400,8,1) + u(0x1c01b400,len(a),off) + u(0x1b400,len(b),off+len(a))
    d = struct.pack('<4s2s2xI4xHBB', NLG_DICT, b'\x01\x01', 4, 2, 1, 1)
    d += bytes(12) + struct.pack('<4H', 2, 3, 3, 0)
    d += chunk(0,len(table)) + chunk(len(table),len(pool)) + chunk(len(table)+len(pool),len(pool)) + chunk(0,0,0,1) + b'.data\0'
    data = table + bytes(len(pool)) + pool
    assert len(archive(d,data)) == 2*len(entries)-1
    assert not archive(d,None)
    bad, raw = ((d[:i%20],data),(d[:-15],data),(replace(d,38,b'\xff\xff'),data),
                (replace(d,44,u(0)),data),(d,table[:i%35]),(d,data[:len(table)]))[i%6]
    archive(bad,raw,reject=True)

def legacy(entries):
    # First record unavailable, second patched, last unchanged. Section zero
    # is a decoy that matches only the first program. Reuse chunks across
    # variants and exercise both incomplete and complete base zlib streams.
    c, k = (b''.join(parts) for parts in zip(*entries))
    code_id, ctl_id = 1 + i%6, 8 + i%8
    sections = bytearray(16)
    sections[0], sections[code_id], sections[ctl_id] = 3,4,5
    compressed = i % 2
    header = NLG_DICT + bytes([4,1,compressed,0]) + u(0) + bytes([6,3,2,0])
    index = header + (u(0,1) + sections)*3 + chunk(0,0,0,1) + chunk(0,0)*2
    data = rng.randbytes(i%17)
    for raw in (entries[0][1]+bytes(len(k)), k, c):
        block = zlib.compress(raw,i%10) if compressed else raw
        if compressed and i%4 == 3: block = block[:-2]
        index += chunk(len(data),len(raw),len(block) if compressed else 0)
        data += block
    index += b'.data\0.d\xe9bug\0'
    decoded = nlg_dict(index,label)
    assert type(decoded) is tuple and type(decoded[1][0]) is tuple and type(decoded[2][0]) is tuple
    result.append(decoded)
    invalid(nlg_dict,(index[:i%16],index[:64],replace(index,24,b'\xff'),replace(index,12,b'\x02'))[i%4],label)
    assert len(archive(index,data)) == 2*len(entries)
    archive(replace(index, 16+72+16*5+4, u(len(c)+1)), data, reject=True)
    archive(replace(index, 24+24+code_id,b'\0'), data, reject=True)

    # Reorder the first two entries with in-place copies and a preserved
    # interval, then append both kinds of data from the patch body.
    new_c, new_k = stage((i+3)%6+1,i+33,True)
    extra = {code_id:new_k,ctl_id:new_c}
    offsets, body = [], b''
    for s in range(16):
        offsets.append(96 + len(body))
        body += extra.get(s,b'')
    body = u(*offsets) + bytes(32) + body
    table = u(1<<31,2,1) + u(1<<31,3,3) + u(1<<31,3,6)
    sizes, ends = [0]*16, [0]*16
    for part,s,old in [(1,code_id,k),(0,ctl_id,c)]:
        a,b = len(entries[0][part]),len(entries[1][part])
        sizes[s], ends[s] = a+b+len(extra[s]), a
        kind = (s<<27) | ((i%5)<<22)
        table += u(kind,b,a) + u(kind,a,0) + u(kind,len(extra[s]),len(old))
    ztable, zbody = zlib.compress(table), zlib.compress(body)
    start = 24 + 2*208
    rec = u(start + len(zbody),len(ztable),9,1,*sizes,*ends,*([0]*16))
    patch = u(3,0,start,len(zbody),len(body),0) + bytes(208) + rec + zbody + ztable
    got = archive(index,data,patch)
    assert [x[2:] for x in got[:3]] == [entries[1],entries[0],(new_c,new_k)]
    assert len(got) == len(entries)+3
    archive(index,data,replace(patch,16,u(len(body)+1)) if i%2 else replace(patch,24+208+8,u(8)),reject=True)

def frame(raw):
    return zs.compress(raw,options={zs.CompressionParameter.checksum_flag:i%2, zs.CompressionParameter.content_size_flag:(i//2)%2})
def stream(raw):
    mid = rng.randrange(len(raw)+1)
    return frame(raw[:mid]) + bytes(i%9) + frame(raw[mid:]) + bytes(i%5)
def table(rows):
    raw = bytes((i%8)*4)
    for kn,ko,cn,co in rows:
        for j,(n,o) in enumerate([(kn,ko),(cn,co),(kn,0xffffffff),(cn,0xffffffff)]):
            raw += u((j%2+1) | ((i+1)<<8) | ((j+1)<<24), n, o)
    return raw + b'trail'

def fourth_revision():
    # The index and patch body can be multiple padded frames. Both can
    # contain BNSH data unrelated to the explicit program table.
    a = rng.randbytes(i*5+7)
    b = b'X'*(70000+i if i%19 == 0 else i+1)
    padded = b'abcd'+frame(a)+bytes(i%11)+frame(b)+bytes(i%9)
    assert zstd_frame_len(padded,4) == len(frame(a))
    plain = nlg4_unzs(padded[4:])
    assert plain == a+b
    result.append(digest(plain))
    invalid(nlg4_unzs,padded[4:]+b'junk')
    marker = b'BNSH'+bytes(4)
    c0,k0 = stage(1+i%6,i)
    c1,k1 = stage(1+(i+1)%6,i+1)
    c2,k2 = stage(1+(i+2)%6,i)
    co, ko = (i%8)*4, (i%11)*4
    first = (len(k0),ko,len(c0),co)
    second = (len(k1),ko+len(k0),len(c1),co+len(c0))
    head = NLG_DICT + NLG4_DICT + b'\x03\0' + bytes(56)
    idx = head + stream(table([first,second]))
    lead = (marker if i%2 else b'') + bytes(ko + 8)
    data = lead + k0 + k1 + bytes(co + 8) + c0 + c1
    raw = stream(data)
    got = archive(idx,raw)
    assert [x[2:] for x in got[-2:]] == [(c0,k0),(c1,k1)]
    ctl, code = bool(i&1), bool(i&2)
    row = (len(k0),ko+len(k0+k1) if code else ko, len(c0),co+len(c0+c1) if ctl else co)
    body = table([second,row]) + marker + k2 + c2
    def patch(buf): return NLG_DICT + NLG4_PATCH + b'\x03\0' + u(len(buf)) + bytes(12) + stream(buf)
    got = archive(idx,raw,patch(body))
    assert [x[2:] for x in got[-2:]] == [(c1,k1),(c2 if ctl else c0, k2 if code else k0)]
    assert got[0][1] == 'nested'
    if i%8 == 0: archive(idx,raw,patch(b'not a table'),reject=True)
    elif i%8 == 1: archive(idx,raw,replace(patch(body),4,b'nope'),reject=True)
    elif i%8 == 2: archive(idx,raw,replace(patch(body),8,u(0)),reject=True)
    elif i%8 == 3: archive(idx,raw,patch(table([row])),reject=True)
    elif i%8 == 4: archive(idx,stream(replace(data,len(lead),b'bad!')),reject=True)
    elif i%8 == 5: archive(idx,stream(replace(data,len(data)-stride+0x704,u(2))),reject=True)
    elif i%8 == 6: archive(idx,stream(replace(data,len(lead)+48,u(0x3c00))),reject=True)
    else: assert len(archive(head + frame(bytes(48)),raw,patch(marker))) == 2

for i in range(208):
    label = f'/Ω/fixture-{i:03}.dict'
    calls.clear()
    result = []
    stride = (0x760,0x7c0,0x850,0x880)[i%4]
    entries = [stage(i%6+1,i,True),stage(1+i%5,i+1)]
    entries += [stage(1+(i+j)%6,i+2+j,True) for j in range(i%4)]
    first_revision(entries)
    legacy(entries)
    fourth_revision()
    if installed: assert calls == {'dict','index1','rev1','hsog','legacy','frame','unpack','rev4'}, calls
    print(json.dumps(result,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup, zstd and the pinned shader tools"]
fn split_nlg() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let mut command = harness.command(dir.path(), TRIALS, mode)?;
        if mode == "reference" {
            // Only the pinned reader shells out to zstd.
            command.env("PATH", std::env::var_os("PATH").context("Missing PATH")?);
        }
        let output = command.output()?;
        ensure!(
            output.status.success(),
            "{mode} NLG archives failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let lines = String::from_utf8(output.stdout)?;
        ensure!(
            lines.lines().count() == 208,
            "Incomplete {mode} NLG fixtures"
        );
        Ok(lines)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "NLG archive round {i}");
    }
    println!(
        "208 rounds of NLG dictionary, revision 1, patched and revision 4 archives matched the pin"
    );
    Ok(())
}
