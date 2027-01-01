//! Differential RFRM walks and SNVN/NVN2 program extraction. Inputs are
//! fabricated in memory, including zlib and concatenated Zstandard frames.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
from pathlib import Path
import random, re, struct, sys, zlib
try: from compression import zstd
except ImportError: import backports.zstd as zstd

tools = Path(sys.argv[1])/'dm/gfx/tools'
sys.path.insert(0,str(tools))
from shader_binary import CTL_MAGIC, NVN2_KEY_CTL, nvn2_ctl
installed = sys.argv[2] == 'installed'
__file__ = str(tools/'shader_split.py')
script = Path(__file__).read_text()
calls = []
if installed:
    exec(script[script.index('def _scan_data('):script.index('\nSTAGES = ')])
    dispatch = _scan_data
    def _scan_data(kind, data, **fields):
        assert kind == 'snvn'
        calls.append(fields['op'])
        return dispatch(kind, data, **fields)

def red(message): raise ValueError(message)
def zstd_mod(): return zstd
exec(script[script.index('RFRM, SNVN, NVN2 = '):script.index('def snvn_shaders(')])
rng = random.Random(66251)

def program(n):
    pairs = []
    controls = b''
    for j in range(1+n%4):
        code = rng.randbytes(1+(n+j*19)%117)
        if nvn2:
            ctl = bytearray(0xd8 + 4 * (j%4))
            ctl[4:8] = b'\xc9\0\0\0'
            struct.pack_into('<I16xI', ctl, 0x30, len(ctl), len(code))
        else:
            ctl = bytearray(0x880)
            extra = rng.randrange(8) * 12
            struct.pack_into('<I', ctl, 0x20, len(ctl))
            struct.pack_into('<I', ctl, 0x704, len(code))
            struct.pack_into('<II', ctl, 0x7e8, len(ctl), extra)
            ctl += rng.randbytes(extra)
        ctl[:4] = CTL_MAGIC
        if n % 3: controls += bytes(-len(controls)%16)
        controls += ctl
        pairs.append((bytes(ctl), code))
    return b''.join(code for _,code in pairs), controls, pairs

def record(code, ctl, mode, tail=b''):
    data = code + ctl
    if mode == 0: src = zlib.compress(data, i%10)
    elif mode == 1: src = zstd.compress(data) + zstd.compress(b'')
    elif mode == 2: src = zstd.compress(code) + zstd.compress(ctl)
    else: src = zstd.compress(data)
    src += tail
    return struct.pack(order+'IIBI', len(code), len(ctl), 0, len(src)) + src

def leaf(tag, data):
    return tag + struct.pack(order+'QIII', len(data), 0, 1, 1) + data

def form(data, extra=0):
    return b'RFRM' + struct.pack(order+'QQ4sII', len(data)+extra, 0, b'MTRL', 1, 1) + data

def scan(data, a, b):
    return snvn_records(data,a,b,'fixture Ω',order,nvn2=nvn2)

for i in range(256):
    order = '<>'[i%2]
    nvn2 = bool(i&2)
    tag = NVN2 if nvn2 else SNVN
    prefix = rng.randbytes(i%13)
    expected = []
    payload = rng.randbytes(i%25)
    for j in range(1+i%3):
        code, ctl, pairs = program(i+j)
        payload += record(code, ctl, (i//4+j)%4) + bytes(44)
        expected.append(pairs)
    # A plausible tag inside another leaf must never be parsed as a sibling.
    decoy = leaf(b'SDX ', tag + struct.pack(order+'Q', 2**63+1) + bytes(12))
    archive = decoy + leaf(tag, payload)
    for depth in range(i%6): archive = form(archive)
    data = prefix + form(archive, 8 if i%7 == 0 else 0)
    data = (bytes, bytearray, memoryview)[i%3](data)
    calls.clear()
    rows = list(rfrm_chunks(data,len(prefix),len(data),order if i%5 == 0 else None))
    assert [bytes(t) for t,*_ in rows] == [b'SDX ',tag]
    _,a,b,e = rows[-1]
    got = scan(data,a,b)
    assert [stages for _,stages in got] == expected, i
    if installed: assert calls == ['chunks','records']
    # Damaged records with proven lengths must raise the same diagnostics.
    # Invalid streams and wrong lengths are rejected as false positives.
    mode = (i//4)%8
    bad = bytearray(ctl)
    tail = b''
    if mode == 0: bad[0] ^= 1
    elif mode == 1: bad = bad[:4]
    elif mode == 2: bad = bad[:0x100]
    elif mode == 3: struct.pack_into('<I', bad, 0x44 if nvn2 else 0x704, len(code)+1)
    elif mode == 4: bad = bad[:-1]
    elif mode == 5: tail = b'\xff'
    elif mode == 6: tail = zstd.compress(b'excess')
    else: bad = bad[:0x7ec] if not nvn2 else bad[:0x40]
    blob = record(code, bytes(bad), (i//32)%4, tail)
    try: result = [offset for offset,_ in scan(blob,0,len(blob))]
    except (ValueError,struct.error) as err: result = (type(err).__name__,str(err))
    print([(bytes(t),x,y,e) for t,x,y,e in rows], [offset for offset,_ in got], result)
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn snvn_programs() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} SNVN fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256,
            "Incomplete {mode} SNVN results"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "SNVN round {i}");
    }
    println!("256 RFRM chunk walks, program lists and damaged records matched");
    Ok(())
}
