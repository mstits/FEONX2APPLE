//! Differential fixtures for decoded Unreal libraries and inline resources.
//! Load only the pin's shader record readers and synthetic RT serializer.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, os, random, re, struct, sys, types, zlib
from pathlib import Path
import lz4.block

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path[:0] = [str(tools), str(tools.parents[1] / 'tools'), sys.argv[3]]
from shader_binary import CTL_MAGIC, GFX_MAGIC, CS_MAGIC, check, nvn2_stage, red
from decomp import lz4_block
from test_dmsh_rt import fixture
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
ast.parse(script)

# Extract standalone decoded-record helpers without loading a package
# implementation, a game profile, or any host service.
uepak = types.ModuleType('records')
uepak.__dict__.update(struct=struct,re=re)
records = tools / 'uepak.py'
tree = ast.parse(records.read_text())
def wanted(node):
    if isinstance(node,(ast.FunctionDef,ast.ClassDef)):
        return node.name in {'R','archive','_maxwell_sections','lslg','lslg_rt_records','sage_record','raw_record','shader_map_entries'}
    if isinstance(node,ast.Assign):
        return any(isinstance(t,ast.Name) and t.id in {
            'ARCHIVE_VERSION','FREQ','CTL_MAGIC','CTL_NVN2','MAXWELL_SECTION_MIN','LSLG_MIN_SIZE','OODLE_BLOCK'
        } for t in ast.walk(node.targets[0]))
    return False
tree.body = [n for n in tree.body if wanted(n)]
exec(compile(tree, str(records), 'exec'), uepak.__dict__)
def block(start, stop):
    i = script.index(start)
    exec(compile(script[i:script.index(stop, i)], __file__, 'exec'), globals())
installed = sys.argv[2] == 'installed'
calls = set()
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    def _scan_data(kind, data, **fields):
        if kind == 'unreal': calls.add(fields['op'])
        return dispatch(kind,data,**fields)
else:
    block("UE_TAG ={'SV':", 'def main_imports(img):')
block('def glslc_layout(', 'def glslc_section(')
block('ZLIB_HEAD = ', 'def arh_entries(')
block('def ue_shaders(', 'def var_pairs(')

rng = random.Random(4033401)
GLSLC_MAGIC = bytes.fromhex('91688619')
def glslc_shaders(d,label,need,offsets):
    assert not need and offsets==(0,)
    return [(label,'standalone',b'',d)]
def u(*values):
    return struct.pack('<'+'I'*len(values),*values)
def change(d, at, b):
    return d[:at]+b+d[at+len(b):]
def digest(d):
    return hashlib.sha256(d).hexdigest()
def observe(d, *, inline=False, reject=False):
    out, error = [], None
    try:
        if inline:
            assert ue_inline_shaders(d,label,out) is None
        else:
            out = ue_shaders(d,label)
    except (SystemExit, ValueError) as e:
        assert reject, (i,e)
        if isinstance(e,SystemExit): assert str(e).startswith('[RED] ')
        error = (type(e).__name__,str(e))
    assert bool(error)==reject, (i,'unexpected acceptance')
    assert type(out) is list and all(type(row) is tuple for row in out)
    return [(name,stage,digest(ctl),digest(code)) for name,stage,ctl,code in out],error

def library(items, *, compressed=False):
    n = len(items)
    prefix = u(2,i%3)+bytes(20*(i%3))+u(n)+rng.randbytes(20*n)+u(i%4)+rng.randbytes(16*(i%4))+u(n)
    desc = b''
    body = rng.randbytes(i%17)
    for data,f in items:
        desc += struct.pack('<QIIB',len(body),len(data),len(data)+int(compressed),f)
        body += data + rng.randbytes(i%11)
    return prefix+desc+u(i%5)+rng.randbytes(16*(i%5))+u(n)+u(*range(n))+body

def record(prefix,ctl,code):
    return prefix+u(len(code))+code+u(len(ctl))+ctl+bytes(i%31)
def maxwell(st,tagged=True):
    ctl,code = bytearray(0x880+i%73),bytearray(0x60+i%147)
    ctl[:4],ctl[0x20:0x24],ctl[0x704:0x708] = CTL_MAGIC,u(len(ctl)),u(len(code))
    ctl[0x70c:0x710] = u(i)
    code[:4] = CS_MAGIC if st=='cs' else GFX_MAGIC
    code[-8:] = rng.randbytes(8)
    tag = {'vs':b'SV','hs':b'SH','ds':b'SD','gs':b'SG','ps':b'SP','cs':b'SC'}[st]
    return record((b'LSLG'+tag if tagged else b'raw')+lead,bytes(ctl),bytes(code))
def sage(st,tag=b''):
    ctl,code = bytearray(0x80+i%33),bytearray(0x80+i%81)
    ctl[:8],ctl[0x44:0x48] = CTL_MAGIC+u(0xc9),u(len(code))
    ctl[0x56] = {'cs':5,'ts':6,'ms':7}.get(st,0)
    code[:4] = u({'vs':0x461,'hs':0x861,'ds':0xc61,'gs':0x1061,'ps':0x1462}.get(st,0))
    code[-6:] = rng.randbytes(6)
    prefix = b'LSLG'+tag if tag else bytes(0x3e)
    return record(prefix+lead+b'file.usf',bytes(ctl),bytes(code))
def ray(tag,count):
    ctls,codes = [],[]
    for j in range(count):
        m,code,_ = fixture(resource_name=f'fixture_{i}_{j}',versioned=bool(i%2),legacy_outer=bool(i%3))
        ctl = bytearray(0x68)
        ctl[:8],ctl[0x44:0x48] = CTL_MAGIC+u(0xc9),u(len(code))
        ctl[0x56],ctl[0x5c:0x68] = 8,u(len(m),0x68,len(code))
        ctls.append(bytes(ctl)+m+bytes(16))
        codes.append(code)
    return record(b'LSLG'+tag+lead,b''.join(ctls),b''.join(codes))

def blob(data):
    return u(len(data))+data
def packed(data):
    c = lz4.block.compress(data,store_size=False)
    return blob(c)+u(len(data))+b'\x03'
def stream(data):
    return blob(zlib.compress(data, i%10))
def framed(data):
    body = b'\x8c\x0a'+zlib.compress(data)
    return struct.pack('<QI',len(data),len(body))+body
def table(items):
    n = len(items)
    head = u(n)+bytes(20*n)+u(n)
    return head+b''.join(blob(b'\x8c\x0a'+zlib.compress(d) if encode else d)+u(len(d))+bytes([f]) for d,f,encode in items)
def decode(src,size,strict):
    requests.append((digest(src),size,strict))
    try: d = zlib.decompress(src[2:])
    except zlib.error:
        if strict: raise
        return None
    assert len(d)==size
    return d
def oodle_supposed(src,size): return decode(src,size,False)
def oodle(src,size): return decode(src,size,True)

for i in range(256):
    label = f'/Ω/{i}/generated'
    lead = rng.randbytes(i%47)
    calls.clear()
    requests,results = [],[]
    _OODLE = object()
    f = i%6
    classic = ('vs','hs','ds','ps','gs','cs')
    tagged, raw = maxwell(classic[f]),maxwell(classic[f],False)
    stage = ('vs','ms','ts','ps','gs','cs')[f]
    amp = sage(stage)
    results.append(observe(library([(tagged,f),(raw,f),(amp,f)])))
    results.append(observe(library([(tagged,(f+1)%6)]),reject=True))
    results.append(observe(library([(raw,99)]),reject=True))
    results.append(observe(library([(raw+raw,f)]),reject=True))
    results.append(observe(library([(tagged,f)],compressed=True),reject=True))
    results.append(observe(library([(amp,(f+1)%6)]),reject=True))
    results.append(observe(library([(sage(s),j) for j,s in enumerate(('vs','ms','ts','hs','ds','ps','gs','cs'))])))
    short = library([(raw,f)])
    results.append(observe(short[:i%104],reject=True))
    results.append(observe(change(short,0,u(9)),reject=True))

    rt_tag, rt_freq = ((b'S3',6),(b'S2',7),(b'S1',8))[i%3]
    ray_data = ray(rt_tag,1+i%2)
    modules = observe(library([(amp,f),(ray_data,rt_freq)]))
    assert len(modules[0])==2+i%2
    results.append(modules)
    results.append(observe(library([(ray_data,5)]),reject=True))
    k = ray_data.index(CTL_MAGIC+u(0xc9))
    broken = (change(ray_data,k+0x56,b'\x05'),change(ray_data,k+0x44,u(0)),
              change(ray_data,k+0x68+12,u(57)),change(ray_data,k+0x5c,u(0xffffffff)))[i%4]
    results.append(observe(library([(broken,rt_freq)]),reject=True))

    # Inline records are visited in two passes, zlib first and then
    # length-prefixed literals and LZ4 blocks in file order.
    amp_tag = sage('ps',b'SP')
    joined = lead+blob(tagged)+stream(amp_tag)+packed(tagged)+blob(amp_tag)+stream(ray_data)+packed(ray_data)
    mixed = observe(joined,inline=True)
    assert len(mixed[0])==6+2*(i%2), (i,mixed)
    results.append(mixed)
    false = blob(zlib.compress(tagged)+b'extra')+blob(zlib.compress(b'unrelated'+lead))+packed(tagged)[:-2]
    results.append(observe(false,inline=True))
    results.append(observe(blob(broken)+blob(change(tagged,4,b'XX')),inline=True))
    bad_tag = change(tagged,4,b'\xffZ')
    for invalid in (bad_tag,change(amp_tag,4,b'SV'),broken,b'LSLGXX'+lead):
        results.append(observe(stream(tagged)+stream(invalid),inline=True,reject=True))
    standalone = GLSLC_MAGIC+bytes(64)+u(80+len(lead))+bytes(8)+lead
    results.append(observe(standalone,inline=True))

    # Opaque decoder calls are synthetic. Check order, byte ranges, stored
    # entries, a rejected first stream, and an unrelated small framed block.
    resources = table([(tagged,f,True),(amp,f,True),(amp,f,False),(tagged,f,False)])
    results.append(observe(resources,inline=True))
    results.append(observe(table([(tagged,f,True),(bytes(400),f,True)]),inline=True,reject=True))
    rejected = u(1)+bytes(20)+u(1)+blob(b'\x8c\x0aOops')+u(200)+b'\x03'
    results.append(observe(rejected+resources,inline=True))
    frames = framed(tagged)+framed(bytes(2300))+framed(bytes(27))+framed(bad_tag)
    got = observe(frames,inline=True)
    assert len(got[0])==1, (i,got)
    results.append(got)
    _OODLE = None
    results.append(observe(frames,inline=True))
    results.append(requests)
    if installed:
        assert calls == {'archive','inline','entry','probe'}, calls
    print(json.dumps(results,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_unreal() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = harness
            .command(dir.path(), TRIALS, mode)?
            .arg(harness.graphics_tools(false).join("../tests"))
            .output()?;
        ensure!(
            out.status.success(),
            "{mode} Unreal shader fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256,
            "Incomplete {mode} Unreal shader fixtures"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        let expected: Vec<serde_json::Value> = serde_json::from_str(expected)?;
        let actual: Vec<serde_json::Value> = serde_json::from_str(actual)?;
        assert_eq!(expected.len(), actual.len(), "Unreal round {i}");
        for (case, (want, got)) in expected.into_iter().zip(actual).enumerate() {
            assert_eq!(want, got, "Unreal round {i}, case {case}");
        }
    }
    println!(
        "256 rounds of decoded UE4/UE5 records and inline shader resources match the pinned worker"
    );
    Ok(())
}
