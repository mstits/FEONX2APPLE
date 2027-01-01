//! Compare the installed BSA, PPKG and BPAK readers to the pin using only
//! synthetic effect records, tables, compressed blocks and malformed data.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, hashlib, json, random, re, struct, sys
from pathlib import Path
import lz4.block, lz4.frame

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path[:0] = [str(tools), str(tools.parents[1] / 'tools')]
from shader_binary import CTL_MAGIC,GFX_MAGIC,CS_MAGIC,red,field,span,check,sph_stage,nvn2_stage,nvn2_ctl
from decomp import LZ4_MAX_RATIO,lz4_block
from romfs import open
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
    def _scan_data(kind, data, **fields):
        if kind == 'bsa': calls.add(fields['op'])
        return dispatch(kind, data, **fields)
    block('def _rdhs(', 'def rdhs_nvn2_payload(')
else:
    block('def glslc_stage(', 'def ycd_shaders(')
block('BSA105 = ', 'KTGL_DATABIN = ')

rng = random.Random(780018)
def u(*args): return struct.pack('<'+'I'*len(args), *args)
def q(*args): return struct.pack('<'+'Q'*len(args), *args)
def change(d,at,b): return d[:at]+b+d[at+len(b):]
def digest(d): return hashlib.sha256(d).hexdigest()
path = Path('generated.bin')
def trial(fn, d, reject=False):
    if fn is not pfx_shaders:
        path.write_bytes(d)
        d = path
    try:
        got = fn(d,label)
    except (SystemExit,RuntimeError) as e:
        assert reject, (fn.__name__,i,e)
        if isinstance(e,SystemExit): assert str(e).startswith('[RED] ')
        return type(e).__name__,str(e)
    assert not reject, (fn.__name__,i,'accepted invalid input')
    assert type(got) is list and all(type(row) is tuple for row in got)
    return [(name,st,digest(c),digest(k)) for name,st,c,k in got]

def sections(stage):
    n = 96+i%123
    ctl,code = bytearray(0x880),bytearray(n)
    ctl[:4],ctl[0x20:0x24],ctl[0x704:0x708] = CTL_MAGIC,u(len(ctl)),u(n)
    ctl[0x7d0:0x7e8] = rng.randbytes(24)
    code[:4] = CS_MAGIC if stage==5 else GFX_MAGIC
    code[0x30:0x34] = u((0x61,0x1462,0x1061,0x861,0xc61,0)[stage])
    code[-16:] = rng.randbytes(16)
    return bytes(ctl),bytes(code)
def fxp(stage):
    ctl,code=sections(stage)
    body=u(16,len(ctl),16+len(ctl),len(code))+ctl+code
    return u(FXP_RECORD,len(body))+rng.randbytes({0:32,1:72,5:40}[stage])+body
def pfx(stage):
    ctl,code=sections(stage)
    return code+ctl
def sbc(stage):
    ctl,code=sections(stage)
    return u(stage,len(ctl),len(code),i)+code+ctl

def bsa(folders, flags):
    index = 36 + len(lead)
    ndirs = len(folders)
    files = [f for group in folders for f in group]
    names = b''.join(name+b'\0' for name,_,_ in files)+bytes(i%11)
    dirs = [f'dir{j}'.encode()+b'\0' for j in range(ndirs)]
    n = sum(map(len,dirs))
    head = BSA105+u(index,flags,ndirs,len(files),n,len(names),0)+lead
    directory = index+24*ndirs
    at = directory+ndirs+n+16*len(files)+len(names)
    table,records,data = b'',b'',b''
    for name,group in zip(dirs,folders):
        table += struct.pack('<QI4xQ',i,len(group),directory+len(records)+len(names))
        records += bytes([len(name)])+name
        for _,content,compressed in group:
            if compressed: content = u(len(content))+lz4.frame.compress(content)
            if flags&0x100: content = bytes([len(lead)])+lead+content
            size = len(content) | (int(compressed != bool(flags&4))<<30)
            records += q(i)+u(size,at+len(data))
            data += content
    return head+table+records+names+data

def ppkg(items, pad=b''):
    size = sum(len(name)+84 for name,_,_ in items)+len(pad)
    head = PPKG2+u(len(items),size)+bytes(32)
    index,data = b'',b''
    for name,content,codec in items:
        body = lz4.frame.compress(content) if codec==2 else content
        index += u(len(name))+name+bytes(4)+q(48+size+len(data),0,len(body),len(content))+u(codec)+bytes(40)
        data += b'PKGB'+body
    return head+index+pad+data

def bpak(items, pad=b''):
    index,data = b'',b''
    for name,content in items:
        body = lz4.block.compress(content,store_size=False)
        index += b'\0'+u(len(name))+name+u(len(content),len(body))+q(i,len(data))
        data += body
    return BPAK_SHADER+u(len(items),len(index)+len(pad))+data+index+pad

for i in range(256):
    calls.clear()
    lead = rng.randbytes(i%47)
    label = f'/Ω/{i}/fixture'
    results = []
    compute = u(1)+fxp(5)
    graphics = u(1,1)+fxp(0)+fxp(1)
    groups = [[(b'light.fxP',graphics,bool(i%2)),(b'ignored.bin',lead or b'-',False)],
              [(b'\xffshaders.FXP',compute,not i%2)]]
    flags = 3+4*((i//2)%2)+0x100*((i//4)%2)
    archive = bsa(groups,flags)
    good = trial(bsa_shaders,archive)
    assert len(good)==3
    results.append(good)
    results.append(trial(bsa_shaders,change(archive,12,u(1))))
    offset = 36+len(lead)
    row = offset+48+6
    bad = (archive[:-1],change(archive,offset+16,q(0)),change(archive,offset+8,u(0xffffffff)),
           change(archive,row+12,u(1)),change(archive,8,u(31)),change(archive,28,u(0)),
           change(archive,row+8,u(0)),archive[:i%36])[i%8]
    results.append(trial(bsa_shaders,bad,True))
    # Earlier member decoding takes precedence over a broken later index.
    invalid = bsa([[(b'a.fxp',b'!',True)],[(b'b.fxp',compute,False)]],flags)
    results.append(trial(bsa_shaders,change(invalid,offset+24+16,q(0)),True))
    embedded = bsa([[(b'a.fxp',b'!',False)]],0x103)
    results.append(trial(bsa_shaders,change(embedded,len(embedded)-len(lead)-2,b'\xff'),True))
    simple = bsa([[(b'a.fxp',compute,True)]],3)
    body = struct.unpack_from('<I',simple,offset+24+6+12)[0]
    results.append(trial(bsa_shaders,change(simple,body,u(len(compute)+1)),True))

    effect = b'UNDEFINDENDI'+lead+pfx(i%6)+pfx((i+1)%6)
    direct = trial(pfx_shaders,effect)
    assert len(direct)==2
    results.append(direct)
    ctl = effect.index(CTL_MAGIC)
    bad = (effect[1:],effect[:-1],change(effect,ctl+0x704,u(0xffffffff)),
           change(effect,12+len(lead),b'????'))[i%4]
    results.append(trial(pfx_shaders,bad,True))
    name = b'f\\\xffx.PfX'
    items = [(name,effect,2),(b'skip.txt',b'ignored',3),(b'more.pfx',effect,0)]
    package = ppkg(items)
    good = trial(ppkg_shaders,package)
    assert len(good)==4
    results.append(good)
    pos = 48+4+len(name)
    start = 48+struct.unpack_from('<I',package,12)[0]
    bad = (package[:-1],change(package,start,b'BAD!'),change(package,pos+36,u(17)),
           change(package,pos+4,q(1)),change(package,pos+28,q(len(effect)+1)),ppkg(items,b'x'),
           change(package,pos+20,q(10)),change(package,48,u(0xffffffff)),package[:i%16],
           change(package,start+4,b'bad!'))[i%10]
    results.append(trial(ppkg_shaders,bad,True))
    results.append(trial(ppkg_shaders,ppkg([(name,b'no effect',0)],b'x'),True))

    parts = [(b'a',sbc(i%6)),(b'\xffN'+lead,sbc((i+1)%6))]
    packed = bpak(parts)
    good = trial(bpak_shaders,packed)
    assert len(good)==2
    results.append(good)
    at = len(packed)-struct.unpack_from('<I',packed,20)[0]
    bad = (change(packed,at,b'\1'),change(packed,at+1,u(0)),change(packed,at+6+16,q(0xffffffffffffffff)),
           change(packed,at+6,u(len(parts[0][1])+1)),change(packed,at+10,u(0)),
           change(packed,24,b'\x00'*8),change(packed,16,u(0)),packed[:i%24],bpak(parts,b'x'),
           bpak([(b'bad',change(sbc(2),0,u(5)))]),bpak([(b'bad',change(sbc(2),0,u(10)))]),
           bpak([(b'bad',change(sbc(2),4,u(30)))]))[i%12]
    results.append(trial(bpak_shaders,bad,True))
    if installed: assert calls == {'bsa','pfx','ppkg','bpak','sbc'}, calls
    print(json.dumps(results,separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_bsa() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} archive fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256,
            "Incomplete {mode} archive fixtures"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let installed = compare("installed")?;
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        let expected: Vec<serde_json::Value> = serde_json::from_str(expected)?;
        let actual: Vec<serde_json::Value> = serde_json::from_str(actual)?;
        assert_eq!(expected.len(), actual.len(), "Archive round {i}");
        for (case, (want, got)) in expected.into_iter().zip(actual).enumerate() {
            assert_eq!(want, got, "Archive round {i}, case {case}");
        }
    }
    println!("256 BSA, PPKG, PFX and BPAK archive rounds matched the pinned worker");
    Ok(())
}
