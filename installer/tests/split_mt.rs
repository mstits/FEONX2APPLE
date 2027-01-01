//! Synthetic, differential tests of the installed Rust shader readers and
//! the pinned Python readers. Only the tested functions are loaded.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, os, random, re, struct, sys, zlib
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
        if kind == 'mt': calls.add(options['mode'])
        return dispatch(kind, d, **options)
    _scan_data = audit
else:
    load('def glslc_stage(', 'def ycd_shaders(')
load('def glslc_layout(', 'def parc_shaders(')
load('def saber_sdc_blocks(', 'def zip_jobs(')
load('def pgdat_members(', 'FALCOM_PKA = ')
const('PG_STAGES')
const('VIPER_GLSLC')
zstd = zstd_mod()
rng = random.Random(171377)
u = lambda *v: struct.pack('<'+'I'*len(v), *v)
q = lambda *v: struct.pack('<'+'Q'*len(v), *v)
def put(d, at, value):
    return d[:at] + value + d[at+len(value):]
def digest(data):
    return hashlib.sha256(data).hexdigest()
def record(name, value):
    results.setdefault(name, []).append(value)
def trial(fn, d, *args, reject=False, miss=False):
    seen = []
    try:
        output = fn(d, label, *args)
        if output is None:
            assert miss
            seen = None
        else:
            for row in output:
                assert type(row) is tuple, (fn, row[:2])
                if len(row) == 2:
                    seen.append((row[0], digest(row[1])))
                else:
                    name, st, ctl, code = row
                    seen.append((name, st, digest(ctl), digest(code)))
    except (SystemExit, struct.error, OverflowError, zstd.ZstdError) as e:
        assert reject, (fn.__name__, i, str(e))
        if isinstance(e,SystemExit): assert str(e).startswith('[RED] ')
        seen.append((type(e).__name__, str(e)))
    else:
        assert not reject, (fn.__name__, i, 'accepted invalid data')
    record(fn.__name__, seen)
    return seen

def sections(seed, amp=False, graphics=False):
    st = ('vs','hs','ds','gs','ps','cs','ts','ms')[seed % (5 if graphics else 8 if amp else 6)]
    ctl = bytearray((0x68+seed%51) if amp else (0x760,0x838,0x850,0x880,0x912)[seed%5])
    code = bytearray(rng.randbytes(0x80 + seed%97))
    ctl[:4] = CTL_MAGIC
    sph = {'vs':1 if seed%2 else 0x461, 'hs':0x800, 'ds':0xc00, 'gs':0x1000, 'ps':0x1400}
    if amp:
        ctl[4] = 0xc9
        ctl[0x30:0x34], ctl[0x44:0x48] = u(len(ctl)), u(len(code))
        ctl[0x56] = {'cs':5,'ts':6,'ms':7}.get(st,0)
        code[:4] = u(sph.get(st,0))
    else:
        ctl[0x20:0x24], ctl[0x704:0x708] = u(len(ctl)), u(len(code))
        if st == 'cs':
            ctl[0x748:0x754] = u(2,4,8)
            code[:4] = CS_MAGIC
        else:
            code[:4], code[4], code[0x30:0x34] = GFX_MAGIC, 0, u(sph[st])
    return st, bytes(ctl), bytes(code)

def dat(parts, width):
    n = len(parts)
    ot, st, nt = 28, 28+4*n, 28+8*n
    names = [b'\xffpath-of-asset' if j%2 else f'{i}/{j}'.encode() for j in range(n)]
    head = b'DAT\0' + u(n,ot,0,nt,st,0)
    table = u(width) + b''.join(nm[:width].ljust(width,b'\0') for nm in names)
    start = nt + len(table)
    return (head + u(*(start+sum(map(len,parts[:j])) for j in range(n))) +
            u(*map(len,parts)) + table + b''.join(parts))

def spk(form, records):
    data = b'SPK\0' + u(i)
    for j, (_, ctl, code) in enumerate(records):
        if form == 'headed':
            data += rng.randbytes((i+j)%33) + u(i,len(ctl)+len(code),j,i,0,len(ctl),len(code),len(ctl))
        data += code+ctl if form == 'code' else ctl+code
    return data

def arc(version, width, entries):
    # Verify the v7 high flag bits and both narrow and wide directory ranks.
    header = b'ARC\0' + struct.pack('<HH',version,len(entries))
    start = 8 + len(entries) * (width + (20 if version == 9 else 16)) + i%20
    body = b''
    for j, (stored,size) in enumerate(entries):
        name = b'\xe9\\path\\' + str(j).encode()
        if version == 7: size |= (i%8) << 29
        header += name.ljust(width,b'\0') + u(j,len(stored),size)
        if version == 9: header += u(2)
        header += u(start+len(body) if stored else 0)
        body += stored
    return header.ljust(start,b'\0') + body + b'pad'

def bea(inline, entries):
    count = len(entries)
    at = 48 + (0 if inline else 8*count)
    width = 0x48 + 8*(i%4) if inline else 0x30
    header = b'SCNE' + bytes(28) + q(count,48)
    if not inline: header += q(*(at+width*j for j in range(count)))
    start = at + width*count
    body = b''
    for j, (stored,size) in enumerate(entries):
        path = b'\xff/raw' if j%2 else f'\u03b1/{i}/{j}'.encode()
        name = struct.pack('<H',len(path)) + path
        entry = b'ASST' + u(width) + bytes(12) + u(len(stored),size)
        header += entry.ljust(width-16,b'\0') + q(start+len(body)+len(name),start+len(body))
        body += name + stored
    return header+body

def record_sdc(stages):
    data = rng.randbytes(i%17)
    for _,ctl,code in stages:
        data += q(32,len(ctl),len(code),32+len(ctl)) + ctl + code
    return data
def combined(body):
    stream = zlib.compress(body, i%10)
    return u(20230112,len(stream),len(body)) + stream
def indexed(parts):
    index, data = b'', b''
    for j, part in enumerate(parts):
        stream = zlib.compress(part,(i+j)%10)
        suffix = rng.randbytes((i+j)%31)
        index += u(len(stream),1,777,len(part),len(suffix)) + suffix
        data += stream
    return u(len(parts),len(parts),len(data),i) + index + data

def program(ctl, code):
    data = bytearray(0x120)
    data[:4] = GLSLC_MAGIC
    data[0x44:0x48] = u(len(data)+len(ctl)+len(code))
    data[0x4c:0x50] = u(1)
    data[0x90:0x98] = u(len(ctl)+len(code),len(data))
    data[0xc0:0xd0] = u(0,len(ctl),len(code),len(ctl))
    return bytes(data)+ctl+code
def civ(legacy, stages):
    width = 0x48 if legacy else 0x50
    data = bytearray(0x90+len(stages)*width)
    data[:12] = CIVBSF + u(0x1118 if legacy else 0x1218)
    data[0x20:0x28], data[0x68:0x6c] = q(0x90),u(len(stages))
    for j,(_,ctl,code) in enumerate(stages):
        p = 0x98+width*j
        data[p:p+8] = q(len(data))
        if legacy:
            out = program(ctl,code)
            payload = b'NVBC'+bytes(4)+q(len(out),len(out),0,0)+out+out
            for platform in range(3): data += q(0)+u(0,platform)
            data += q(len(data)+16)+u(len(payload),3)+payload
        else:
            ctl += rng.randbytes((i+j)%41)
            payload = u(0xff00ff00,len(code),len(ctl),i)+code+ctl
            data += q(len(data)+17,len(payload))+b'x'+payload
    data[12:16]=u(len(data))
    return bytes(data)

for i in range(256):
    label = f'/\u03a9/fixture/{i}'
    results = {}
    calls.clear()
    st,ctl,code = sections(i)
    tag = next(k for k,v in PG_STAGES.items() if v == st)
    obj = tag + u(i,len(ctl),24,len(code),24+len(ctl)) + ctl + code
    prefix = 4*(1+i%60)
    sized = u(prefix)+rng.randbytes(prefix-4)+u(len(code))+code+u(len(ctl))+ctl
    octane = q(len(ctl))+ctl+(bytes(4)+code[4:] if st == 'cs' else code)
    _,nv,body = sections(i,True)
    vip = VIPER_GLSLC+u(len(body),len(nv),0)+q(i)+body+nv
    for fn, blob in ((pg_shader,obj),(pg_sized_shader,sized),(octane_shader,octane),(viper_shader,vip)):
        found = trial(fn,blob)
        assert len(found) == 1
        if installed:
            def auto(d,label):
                return _mt_rows('object',d,label,stage=PG_STAGES.get(d[:4]))
            assert auto(blob,label) == fn(blob,label)
    trial(pg_shader,put(obj,8,u(0xffffffff)),reject=True)
    trial(pg_shader,put(obj,0,b'CSO\0' if st != 'cs' else b'PSO\0'),reject=True)
    trial(pg_sized_shader,sized[:-1])
    trial(pg_sized_shader,put(sized,len(sized)-len(ctl)+0x704,u(0)),reject=True)
    trial(octane_shader,put(octane,8+0x704,u(0)),reject=True)
    trial(octane_shader,put(octane,0,q(2**64-1)))
    trial(viper_shader,vip+b'x',miss=True)
    trial(viper_shader,put(vip,24+len(body)+0x44,u(1)),reject=True)
    bad = put(put(vip,24,u(15<<10)),24+len(body)+0x56,b'\0')
    trial(viper_shader,bad,reject=True)
    trial(viper_shader,put(vip,24+len(body)+0x56,b'\x08'),reject=True)

    archive = dat([obj,sized,vip,b''], i%29)
    trial(pgdat_members,archive)
    trial(pgdat_members,put(archive,28,u(0xffffffff)),miss=True)
    trial(pgdat_members,put(archive,4,u(0)))
    trial(pgdat_members,archive[:4+i%20],reject=True)
    stages = [sections(i+j,graphics=True) for j in range(1+i%4)]
    for form in ('headed','ctl','code'):
        package = spk(form, stages)
        rows = trial(mtspk_shaders, package)
        assert len(rows) == len(stages)
        assert mtspk_headed(package,package.find(CTL_MAGIC)) == (form == 'headed')
        if form == 'headed':
            assert trial(mtspk_headed_shaders,package) == rows
            trial(mtspk_shaders,package+CTL_MAGIC,reject=True)
            # The graphics magic can overlap a control magic by two bytes.
            trial(mtspk_shaders,put(package,package.find(GFX_MAGIC)+4,b'\x76\x98'),reject=True)
        else:
            trial(mtspk_shaders,package+b'pad',reject=True)
        trial(mtspk_shaders,package[:-1],reject=True)
    trial(mtspk_shaders,CTL_MAGIC+bytes(i),reject=True)
    trial(mtspk_shaders,b'none',reject=True)
    zipped = zlib.compress(package, i%10)
    for version,width in ((7,64),(7,128),(9,64)):
        data = arc(version,width,[(zipped,len(package)),(b'',0),(obj,len(obj))])
        trial(mtarc_members,data)
        out = []
        mtarc_shaders(data,label,out)
        assert len(out) == len(stages)
        record('arc-labels',[row[0] for row in out])
        trial(mtarc_members,arc(version,width,[(obj,len(obj)),(zipped,len(package)+1)]),reject=True)
        trial(mtarc_members,data[:8],reject=True)
    trial(mtarc_members,put(data,4,u(16)),reject=True)
    raw = zstd.compress(package) + zstd.compress(obj)
    for inline in (True,False):
        data = bea(inline,[(raw,len(package)+len(obj)),(obj,len(obj)),(b'',0)])
        assert len(trial(bea_members,data)) == 3
        trial(bea_members,bea(inline,[(obj,len(obj)),(raw,len(package))]),reject=True)
        trial(bea_members,put(data,48 if inline else 72, b'BAD!'),reject=True)
        trial(bea_members,data[:i%48],reject=True)
    parts = [record_sdc(stages),record_sdc([sections(i,True)]),b'empty']
    for flag, data in ((True,combined(b''.join(parts))),(False,indexed(parts))):
        trial(saber_sdc_blocks,data,flag)
        assert len(trial(saber_sdc_shaders,data,flag)) == len(stages)+1
        trial(saber_sdc_shaders,data[:-1],flag,reject=True)
        trial(saber_sdc_shaders,put(data,0,u(0)),flag,reject=True)
    trial(saber_sdc_shaders,combined(b'none'),True,reject=True)
    trial(saber_sdc_shaders,combined(q(32,100,1,132)+ctl+code),True,reject=True)
    trial(saber_sdc_shaders,combined(q(32,0x760,2**64-1,0x780)+ctl+code),True,reject=True)
    for legacy in (True,False):
        data = civ(legacy,stages)
        assert len(trial(civbsf_shaders,data)) == len(stages)
        for bad in [data[:-1],put(data,8,u(0)),put(data,0x98,q(2**64-1)),put(data,0x68,u(0xffffffff))]:
            trial(civbsf_shaders,bad,reject=True)
        at = struct.unpack_from('<Q',data,0x98)[0]
        trial(civbsf_shaders,put(data,at+8,q(2**64-1)),reject=True)
    if i == 0:
        # Batches resume at the next entry, even when the directory is inline.
        large = bytes(8 << 20)
        frame = zstd.compress(large)
        trial(bea_members,bea(True,[(frame,len(large)),(obj,len(obj))]))
        trial(mtarc_members,arc(9,64,[(zlib.compress(large),len(large)),(obj,len(obj))]))
        file = Path('mapped.dat')
        file.write_bytes(archive)
        with file.open('rb') as f, mmap.mmap(f.fileno(),0,access=mmap.ACCESS_READ) as view:
            trial(pgdat_members,view)
        # Equal-size zlib streams and a false positive header in v9.
        equal = next(bytes(n) for n in range(1,64) if len(zlib.compress(bytes(n))) == n)
        blob = zlib.compress(equal)
        trial(mtarc_members,arc(9,64,[(blob,len(blob)),(blob[:5],5)]))
    if installed:
        assert calls == {'pgdat','pg','pg-sized','octane','viper','object','spk','headed',
                         'spk-headed','arc','bea','sdc-index','sdc-block','civ'}, calls
    print(json.dumps({k:digest(json.dumps(v).encode()) for k,v in results.items()},sort_keys=True))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_mt() -> Result<()> {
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
            "{mode} shader fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256,
            "Incomplete {mode} shader fixtures"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(want, got, "Shader archive reader round {i}");
    }
    println!(
        "256 rounds of DAT, PGSO, SPK, ARC, BEA, SDC, Viper, Octane and CIVBSF matched the pin"
    );
    Ok(())
}
