//! Exercise the two Yaz0 callers, both SARC validation policies and bounded
//! EMZ inflation through the actual installed binary bridge.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r##"
import ast, ctypes, functools, hashlib, json, mmap, os, random, struct, sys, zlib
from pathlib import Path

root = Path(sys.argv[1])
tools = root / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import field, red
import decomp
installed = sys.argv[2] == 'installed'
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
ast.parse(script)
def block(start, end):
    i = script.index(start)
    exec(compile(script[i:script.index(end, i)], __file__, 'exec'), globals())

if installed:
    assert not (tools / 'yaz0.c').exists() and not (root / 'dm/tools/native_c.py').exists()
    assert 'yaz0_native(' not in script and 'native_c' not in Path(decomp.__file__).read_text()
    block('def _scan_data(', '\nSTAGES = ')
    real = decomp._scan_data
    calls = set()
    def audit(kind, data, **opts):
        assert kind == 'decomp'
        calls.add((opts['op'], opts.get('dictionaries', False), opts.get('shared', False)))
        return real(kind, data, **opts)
    decomp._scan_data = audit

block('_YAZ0_NATIVE = ' if installed else 'YAZ0_RUNS = ', 'NV_STAGES = ')
block('def emz_decode(', 'def frame_size(')
rng = random.Random(327414)
def digest(data):
    return hashlib.sha256(data).hexdigest()

def packed(n, payload):
    return b'Yaz0' + struct.pack('>I',n) + bytes(8) + payload
def stream(i):
    raw, coded = bytearray(), bytearray()
    for g in range(1 + i%19):
        group = bytearray()
        tag = 0
        for j in range(8):
            if not raw or rng.randrange(4) < 2 or i%13 == 0:
                tag |= 128>>j
                byte = rng.randrange(256)
                raw.append(byte)
                group.append(byte)
            else:
                dist = rng.randint(1,min(4096,len(raw)))
                length = rng.choice([3, 17, 18, 273, rng.randint(3,273)])
                w = (((length-2) if length<18 else 0)<<12) | (dist-1)
                group.extend(struct.pack('>H', w))
                if length>=18: group.append(length-18)
                for _ in range(length): raw.append(raw[-dist])
        coded.append(tag)
        coded.extend(group)
    return packed(len(raw),coded), bytes(raw)

def archive(i, order):
    n = 1+i%7
    header = 20+i%4*4
    entries, names, body = bytearray(), bytearray(), bytearray()
    for j in range(n):
        attr = 0
        if (i+j)%3:
            attr = 0x1000000 + len(names)//4
            names.extend(('name Ω %d'%j).encode() + (b'\xff' if i%2 else b'') + bytes(1))
            names.extend(bytes(-len(names)%4))
        start=len(body)
        if (i+j)%4: body.extend(decomp.ZDICT_MAGIC + struct.pack('<I',j%2))
        body.extend(rng.randbytes((i+j)%23))
        entries.extend(struct.pack(order+'4I',0,attr,start,len(body)))
    base = header + 12 + n*16 + 8 + len(names)
    first = struct.pack(order+'4sHHII',b'SARC',header,0xfeff,base+len(body),base)
    table = struct.pack(order+'4sHHI',b'SFAT',12,n,101) + entries
    return first.ljust(header,b'\0') + table + b'SFNT' + bytes(4) + names + body, header,n

def change(d, offset, replacement):
    return d[:offset] + replacement + d[offset+len(replacement):]

def trial(fn, *args, **kwargs):
    seen = []
    try:
        out = fn(*args, **kwargs)
        if fn is sarc_members:
            for name,data in out: seen.append((name,digest(data)))
            return seen
        if fn is decomp.sarc_zs_dicts:
            return [(k,digest(v)) for k,v in out.items()]
        assert isinstance(out, bytes)
        return digest(out)
    except (SystemExit,ValueError) as e:
        return [type(e).__name__,str(e),seen]

def check_round(i):
    global _YAZ0_NATIVE
    label = f'/archive/{i}/\u03a9'
    blob, want = stream(i)
    results = []
    for fast in (True,False):
        _YAZ0_NATIVE = fast
        os.environ['DM_YAZ0_NATIVE'] = '1' if fast else '0'
        if not installed and not fast: decomp._YAZ0_FN = None
        if not installed and fast: decomp._YAZ0_FN = False
        assert yaz0(blob,label) == decomp.yaz0_decompress(blob,where=label) == want
        bad = [blob[:i%17], blob[:-1], packed(1,b'\x80'), packed(8,b'\0\x10\x05'),
               packed(2,b'\0\0\0'), packed(23,b'\x80t\x01'), packed(0xffffffff,b'\x80g')]
        for d in bad:
            results.append(trial(yaz0,d,label))
            results.append(trial(decomp.yaz0_decompress,d,where=label))
        # The splitter trims copies at the advertised boundary. The
        # nonaccelerated archive path explicitly reports an overrun.
        overflow=packed(5,b'\x80d\xf0\0')
        assert yaz0(overflow) == b'd'*5
        if not fast: results.append(trial(decomp.yaz0_decompress,overflow))
    assert yaz0(bytearray(blob)) == want
    assert decomp.yaz0_decompress(memoryview(blob)) == want
    if not i%17:
        path = Path('stream')
        path.write_bytes(blob)
        with path.open('rb') as f, mmap.mmap(f.fileno(),0,access=mmap.ACCESS_READ) as mapped:
            assert yaz0(mapped,label) == want
    for order in ('<','>'):
        data, head, count = archive(i,order)
        last = head+12+16*(count-1)
        assert len(list(sarc_members(data,label))) <= count
        cases=[data, data[:i%29], change(data,6,b'XX'), change(data,head,b'NONE'),
               change(data,12,bytes(4)), change(data,last+8,struct.pack(order+'2I',20,19)),
               change(data,last+8,struct.pack(order+'2I',0xffffffff,0xffffffff)),
               change(data,last+8,struct.pack(order+'2I',len(data),len(data))),
               change(data,last+4,struct.pack(order+'I',0xffffffff))]
        for d in cases:
            results.append(trial(sarc_members,d,label))
            results.append(trial(decomp.sarc_zs_dicts,d,label))
    start=16+i%37
    raw=want if i%9 else b''
    encoder=zlib.compressobj(i%10,wbits=-15)
    comp=encoder.compress(raw)+encoder.flush()
    data=struct.pack('<4s4xII',b'#EMZ',len(raw),start).ljust(start,b'X')+comp
    assert emz_decode(data,label,len(raw)) == raw
    for d in [data[:i%16], data[:-1], data+b'x', change(data,12,bytes(4)),
              change(data,8,struct.pack('<I',len(raw)+1)),data[:start]+b'\x07']:
        results.append(trial(emz_decode,d,label,len(raw)+1))
    results.append(trial(emz_decode,data,label,len(raw)//2))
    if installed:
        assert calls == {('yaz0',False,False), ('yaz0',False,True), ('sarc',True,False),
                         ('sarc',False,False),('emz',False,False)}
        calls.clear()
    return results
for i in range(224):
    print(json.dumps(check_round(i), separators=(',',':')))
"##;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_decomp() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
        (".feo-decomp", "dm/tools/decomp.py"),
    ])?;
    let compare = |mode| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        ensure!(text.lines().count() == 224, "Missing {mode} archive rounds");
        Ok(text)
    };
    let expected = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (left, right)) in expected.lines().zip(actual.lines()).enumerate() {
        let parse = |line| serde_json::from_str::<Vec<serde_json::Value>>(line);
        let (left, right) = (parse(left)?, parse(right)?);
        assert_eq!(left.len(), right.len());
        for (case, (a, b)) in left.iter().zip(right.iter()).enumerate() {
            assert_eq!(a, b, "Archive round {i} case {case}");
        }
    }
    println!("224 rounds matched the pinned Yaz0, SARC and EMZ decoders");
    Ok(())
}
