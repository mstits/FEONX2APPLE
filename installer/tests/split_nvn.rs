//! Compare eight NVN container readers with the pinned implementation. All
//! tables, control sections and code are generated in memory, without a profile.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, re, struct, sys
from pathlib import Path
import lz4.block

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
pin = Path(sys.argv[3])
sys.path[:0] = [str(tools), str(pin), str(pin.parent/'tests')]
from shader_binary import CTL_MAGIC, GFX_MAGIC, CS_MAGIC, check, ctl_len, field, nvn2_ctl, nvn2_stage, red, span, sph_stage
from decomp import lz4_block
from test_dmsh_rt_build import record

__file__ = str(tools/'shader_split.py')
script = Path(__file__).read_text()
installed = sys.argv[2] == 'installed'
# Load only the public readers and their helpers, without executing the CLI.
names = set(('hbh1_shader nndxdhsc_shader mshd_shaders bnsh_shaders shn_shaders nxsd_shaders '
             'nxsh_shader nxsh_embedded bahs_shaders bahs_binary_records bahs_variations '
             'glslc_stage _nvn_scan _nvn_rows _bahs_pairs _scan_data').split())
for node in ast.parse(script).body:
    if isinstance(node, ast.FunctionDef) and node.name in names:
        exec(compile(ast.Module(body=[node], type_ignores=[]), __file__, 'exec'))
    if isinstance(node, ast.Assign) and getattr(node.targets[0], 'id', '') in ('NNDXDHSC_STAGE','STAGES','NXSH_STAGES','NXSH_RE','BAHS_VAR'):
        exec(compile(ast.Module(body=[node], type_ignores=[]), __file__, 'exec'))
calls = set()
if installed:
    bridge = _scan_data
    def _scan_data(kind, d, **fields):
        assert kind == 'nvn'
        calls.add(fields['op'])
        return bridge(kind, d, **fields)

rng = random.Random(102431)
rt, _ = record()
def put(data, at, fmt, *values): struct.pack_into('<'+fmt, data, at, *values)
def shader(slot, modern, nc=0x880):
    if slot == 6: return rt['control'], rt['code']
    size = rng.randrange(128, 233)
    ctl = bytearray(0xe0 if modern else nc)
    code = bytearray(rng.randbytes(size))
    ctl[:4] = CTL_MAGIC
    if modern:
        put(ctl, 4, 'I', 0xc9)
        put(ctl, 0x44, 'I', size)
        ctl[0x56] = (0,1,2,3,4,5,8,6,7)[slot]
    else:
        put(ctl, 0x20, 'I', nc)
        put(ctl, 0x704, 'I', size)
        code[:4] = CS_MAGIC if slot == 5 else GFX_MAGIC
    if slot < 5:
        word = 0x61 if slot == 0 and i%3 == 0 else ((slot+1)<<10)|1
        put(code, 0 if modern else 0x30, 'I', word)
    return bytes(ctl), bytes(code)

def bnsh():
    count = i%3+1
    prog = 0x100 + count*0x40
    desc = prog + count*0x50
    d = bytearray(desc + count*9*0x20)
    d[:4], d[0x60:0x64] = b'BNSH', b'grsc'
    put(d, 0x7c, 'IQ', count, 0x100)
    for var in range(count):
        p = prog + var*0x50
        put(d, 0x110+var*0x40, 'Q', p)
        for slot in sorted({0, (i+var)%9, 4, 6, 7, 8}):
            ctl, code = shader(slot, slot >= 6 or bool(i&1))
            put(d, p+8+slot*8, 'Q', desc)
            put(d, desc+8, 'QQII', len(d), len(d)+len(ctl), len(code), len(ctl))
            d.extend(ctl+code)
            desc += 0x20
    mode = i%19
    if mode == 0: d[0x60] = 0
    if mode == 1: del d[0x80:]
    if mode in (2,3,4,5): put(d, (0x80,0x110,prog+8,prog+0x38)[mode-2], 'Q', 2**64-1)
    if mode == 6: del d[-rng.randrange(1,150):]
    if mode == 7: put(d, 0x110, 'Q', 0)
    if mode in (8,9,10):
        at, = struct.unpack_from('<Q',d,prog+0x38)
        c, = struct.unpack_from('<Q',d,at+8)
        if mode == 8: put(d, c+0x5c, 'I', 0)
        if mode == 9: put(d, at+0x1c, 'I', 0x57)
        if mode == 10: put(d, c+0xe0+16, 'I', 0)
    return rng.randbytes(base) + d

def shn():
    h, count = i%23, 1+i%3
    table = h+0x40
    meta = bytearray(table+count*9*0x50)
    meta[h:h+8] = b'SHDROUNC'
    put(meta, h+12, 'I', count)
    put(meta, h+0x30, 'Q', table)
    gpu = bytearray()
    for v in range(count):
        for slot in sorted({i%9, 5, 7, 8}):
            ctl, code = shader(slot, True)
            at = table + (9*v+slot)*0x50
            put(meta, at, 'QQ', len(gpu), len(meta))
            put(meta, at+0x40, 'II', len(code), len(ctl))
            meta.extend(ctl)
            gpu.extend(code)
    mode = i%17
    if mode == 0: meta[h] = 0
    if mode == 1: put(meta, h+0x30, 'Q', 2**64-1)
    if mode == 2: put(meta, h+12, 'I', 2**32-1)
    if mode == 3: del gpu[-1]
    if mode == 4: meta[table+count*9*0x50] = 0
    if mode == 5: del meta[h+15:]
    d = bytearray(0x44)
    d[:4] = b'SHN!'
    for j, (at, raw) in enumerate(((4,meta), (0x24,gpu))):
        payload = lz4.block.compress(raw, store_size=False) if i & (1<<j) else raw
        put(d, at, 'III', len(d), len(payload), len(raw))
        d.extend(payload)
    if mode in (0,6): put(d, 0x24, 'I', 3)
    if mode == 7: put(d, 12, 'I', 2**32-1)
    if mode == 8: del d[0x40:]
    return d if i%5 == 0 else bytes(d)

def nxsd():
    n, table = 2+i%5, 0x40+i%11
    controls = table + 24*n
    codes = controls + n*0x880
    d = bytearray(codes)
    d[:4] = b'NXSD'
    order = list(range(n))
    rng.shuffle(order)
    for k in range(n):
        c, code = shader((k+i)%6, False)
        off = controls+k*0x880
        put(d, table+24*order[k], 'III', k*0x880, 0, len(d)-codes)
        d[off:off+0x880] = c
        d.extend(code)
    put(d, 4, '7I', 0x100,len(d),codes,0,n,n*0x880,len(d)-codes)
    put(d, 0x28, '3Q', table, controls, codes)
    mode = i%21
    if mode <= 5: put(d, (4,8,12,20,0x28,0x30)[mode], 'I', 0)
    if mode == 6: d[table:table+4] = d[table+24:table+28]
    if mode == 7: put(d, table+8, 'I', 1)
    if mode == 8: put(d, controls+0x704, 'I', len(d))
    if mode == 9: d[controls] = 0
    if mode == 10: d[codes] = 0
    if mode == 11: del d[0x35:]
    return bytes(d)

def nxsh(slot, mutate):
    ctl, code = shader(slot, bool((i//6)&1))
    header = 0x20+i%16
    d = bytearray(header)
    d[:4] = (b'NXVS',b'NXHS',b'NXDS',b'NXGS',b'NXFS',b'NXCS')[slot]
    c, k = (header,header+len(ctl)) if i&1 else (header+len(code),header)
    d.extend(ctl+code if i&1 else code+ctl)
    put(d, 4, '6I', len(d), 0, c, len(ctl), k, len(code))
    mode = i%19 if mutate else -1
    if mode in range(6): put(d, 4+4*mode, 'I', 0xffffffff)
    if mode == 6: put(d, 20, 'I', c)
    if mode == 7: d[:4] = b'NXZZ'
    if mode == 8: d[:4] = b'NXVS'
    if mode == 9: d[c] = 0
    if mode == 10: del d[0x19:]
    if mode == 11 and not ((i//6)&1):
        put(d, c+0x748, '3I', 2,4,8)
        d[k:k+4] = bytes(4)
    return bytes(d)

def bahs():
    n = 2+i%6
    arr = 0x40
    programs = arr+8+n*0x20
    region = 0x200+n*0x900
    d = bytearray(region+n*0x100)
    put(d, 0, '4sII', b'BAHS', 9, len(d))
    put(d, 0x18, 'II', n*0x100, region)
    put(d, arr, 'II', programs-arr, n)
    taken = set()
    for j in range(n):
        a = arr + 0x18 + j*0x20
        kind = (0,1,0,1,3,0,1)[j]
        put(d, a-16, 'II', 0x20, kind)
        slot = (0,4,5,5)[kind]
        ctl, code = shader(slot, bool((i+j)&1), (0x848,0x880,0x88c)[i%3])
        c = 0x200+j*0x900
        k = region+0x100*j
        d[c:c+len(ctl)] = ctl
        d[k:k+len(code)] = code
        put(d, a, 'IIIi', 0x100*j,0,len(ctl),c-a)
        taken.add(a)
    put(d, programs, 'II', 40,2)
    for j in (0,1): put(d, programs+8+j*16, '4I', 16,0,0,j*(n//2))
    mode = i%19
    if mode in (0,1,2): put(d, (arr,arr+4,arr+8)[mode], 'I', 0)
    if mode in (3,4,5): put(d, (programs,programs+4,programs+20)[mode-3], 'I', 0xffffffff)
    if mode == 6: put(d, 0x58+12, 'i', -128)
    if mode == 7: put(d, 0x18, 'I', len(d))
    if mode == 8: d = d[:28]
    if mode == 9: d[0x200:] = bytes(len(d)-0x200)
    if mode in (10,11,12,13):
        # Descriptor-shaped words within a control or elsewhere in the payload.
        a = 0x220 if mode%2 == 0 else 0x1f0
        c = 0xb00
        put(d, a, 'IIIi', 0x100,0,0xe0 if i%2 == 0 else 0x880,c-a)
        if mode >= 12: put(d, arr+4, 'I', 0)
    if mode == 14:
        a = region-0x50
        put(d, a, 'IIIi', 0,0,0xe0 if i%2 else 0x880,0x200-a)
        put(d, arr+4, 'I', 0)
    return bytes(d), region, taken

def level5(nxgl):
    slot = i%6 if nxgl else i%9
    modern = not nxgl and (slot >= 6 or i%2 == 0)
    ctl, code = shader(slot, modern)
    start = 0x40 + base if nxgl else 0
    at = start+8 if nxgl else 0x48
    h = 0x20 if nxgl else 0x80
    d = bytearray(start+h)
    if nxgl:
        d[:4] = b'HBH1'
        put(d, 0x24, 'II', start, h+len(ctl)+len(code))
        put(d, start, '4sI', b'NXGL', 1)
    else:
        put(d, 0, '8sII', b'NNDXDHSC',1,(1,0,0,3,2,6,0,0,0)[slot])
    if nxgl or i%3:
        k, c = h, h+len(code)
        d.extend(code+ctl)
    else:
        c, k = h, h+len(ctl)
        d.extend(ctl+code)
    put(d, at, '4I', k,len(code),c,len(ctl))
    mode = i%23
    if mode == 0: del d[0x26:]
    if mode == 1: put(d, start+4 if nxgl else 8, 'I', i+10)
    if mode == 2: put(d, 0x28 if nxgl else 12, 'I', 1)
    if mode == 3: put(d, at+4, 'I', 0x38)
    if mode == 4: put(d, at, 'I', c)
    if mode == 5: put(d, at+12, 'I', 0xffffffff)
    if mode == 6: d[start+c] = 0
    if mode == 7: d[start+k:start+k+4] = bytes(4)
    if mode == 8 and not modern:
        put(d, start+c+0x748, 'III', 2,3,4)
        d[start+k:start+k+4] = bytes(4)
    return d if i%7 else bytes(d)

def mshd():
    d = bytearray(b'MSHD' + rng.randbytes(base))
    mode = i%17
    count = 2*(1+i%3) - int(mode == 0)
    for j in range(count):
        ctl, code = shader((0,4)[j%2], False, 0x880 + 4*(i%8))
        c = len(d)
        gap = rng.randrange(0x401)
        if mode in (1,2): gap = 0x400 + mode - 1
        d.extend(ctl + bytes(gap) + code)
        if j == 0:
            if mode == 3: put(d, c+0x20, 'I', 0x87f)
            if mode == 4: put(d, c+0x704, 'I', 0x33)
            if mode == 5: put(d, c+0x704, 'I', 0xffffffff)
            if mode == 6: put(d, c+len(ctl)+gap+0x30,'I', 0x1462)
            if mode == 7: put(d, c+len(ctl)+gap+0x30,'I', 0)
    if mode == 8: d.extend(CTL_MAGIC)
    if mode == 9: return b'MSHD'
    return d

def result(fn, *args):
    BAHS_VAR.clear()
    try: rows = fn(*args)
    except SystemExit as exc: return str(exc)
    if rows is None: return None
    if fn in (nxsh_shader, hbh1_shader, nndxdhsc_shader):
        assert isinstance(rows, tuple)
        rows = [rows]
    assert isinstance(rows,list) and all(isinstance(r,tuple) for r in rows)
    def payload(data): return (type(data).__name__,len(data),hashlib.sha256(data).hexdigest())
    return [(name,st,payload(c),payload(k)) for name,st,c,k in rows], sorted(BAHS_VAR.items())

for i in range(240):
    base = i%33
    label = f'synthetic Ω/{i}' + ('.sharcfb' if i%19 == 9 else '.bin')
    d = rng.randbytes(base) + nxsh(i%6, True)
    second = len(d)+5
    embedded = d + bytes(5) + nxsh((i+1)%6, False) + b'NXVS'
    archive, region, taken = bahs()
    array = bahs_binary_records(archive,region,taken) if len(archive)>=region else None
    BAHS_VAR.clear()
    if array:
        assert isinstance(array,tuple) and all(isinstance(r,tuple) for r in array[0])
        bahs_variations(archive,label,taken,*array)
    variations = sorted(BAHS_VAR.items())
    reports = [
        result(bnsh_shaders,bnsh(),base,label),
        result(shn_shaders,shn(),label),
        result(nxsd_shaders,nxsd(),label),
        result(nxsh_shader,d,base,label),
        result(nxsh_shader,d,base,label,False),
        result(nxsh_embedded,embedded,label),
        result(nxsh_embedded,embedded,label,iter([base,base,base+1,second,second+8])),
        result(bahs_shaders,archive,label),
        result(hbh1_shader,level5(True),label),
        result(nndxdhsc_shader,level5(False),label),
        result(mshd_shaders,mshd(),label),
    ]
    print(json.dumps([i,array,variations,reports],separators=(',',':')))
if installed: assert calls == {'hbh1','nndxdhsc','mshd','bnsh','block','shn','nxsd','nxsh','embedded','bahs','records','variations'}, calls
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn nvn_containers() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h
            .command(dir.path(), TRIALS, mode)?
            .arg(h.graphics_tools(false))
            .output()?;
        ensure!(
            out.status.success(),
            "{mode} NVN fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 240, "Incomplete {mode} containers");
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        if want != got {
            let pos = want
                .bytes()
                .zip(got.bytes())
                .position(|(a, b)| a != b)
                .unwrap_or(want.len().min(got.len()));
            let excerpt = |s: &str| {
                s.chars()
                    .skip(pos.saturating_sub(64))
                    .take(160)
                    .collect::<String>()
            };
            anyhow::bail!(
                "NVN round {i} mismatch at byte {pos}: expected {}, got {}",
                excerpt(want),
                excerpt(got)
            );
        }
    }
    println!(
        "240 rounds each of BNSH, SHN, NXSD, NXSH, BAHS, HBH1, NNDXDHSC and MSHD matched the pinned splitter"
    );
    Ok(())
}
