//! Compare synthetic zlib, aPLib, Haxe and LZSS blocks against
//! the pinned splitter, including malformed blocks and exact diagnostics.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, base64, json, random, struct, sys, zlib
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
from shader_binary import field, red
from decomp import lz4_block
import lz4.block
__file__ = str(tools / 'shader_split.py')
script = Path(__file__).read_text()
ast.parse(script)
def block(start, end):
    at = script.index(start)
    exec(script[at:script.index(end, at)], globals())

installed = sys.argv[2] == 'installed'
calls = []
if installed:
    block('def _scan_data(', '\nSTAGES = ')
    dispatch = _scan_data
    def _scan_data(kind, data, **fields):
        assert kind == 'aplib'
        calls.append(fields['codec'])
        return dispatch(kind, data, **fields)
block('def _chunked_zlib(' if installed else 'def kt_gz(', 'def kt_shaders(')
block('def _checked_zlib(' if installed else 'def apf_decompress(', 'def apf_entries(')
block('def ktgl_lnk_inflate(', 'def ktgl_lnk_shaders(')
block('def inflate_exact(', 'def gdat_shaders(')
block('HAXE_B64_DEC = ', '\n')
block('def haxe_b64_decode(', 'def kha_shaders(')
block('def aplib_decompress(', 'def keen_pak_shaders(')
block('def cry_lzss(', 'def cpck_shaders(')
block('def retro_lzss8(', 'def retro_main_forms(')

rng = random.Random(367859)
def probe(codec, fn, data, *args):
    calls.clear()
    try:
        result = fn(data, *args)
        assert result is None or type(result) is bytes
        return None if result is None else result.hex()
    except (ValueError, OverflowError, KeyError, SystemExit, struct.error) as error:
        return [type(error).__name__, str(error)]
    finally:
        if installed: assert calls == [codec], calls

def gamma(n):
    return '1'.join(bin(n)[3:]) + '0'

# Interleave tag bits with offset and literal bytes. Exercise both sides of
# each distance threshold, including a reference to overlapping output.
def aplib_block(i):
    out = bytearray([i])
    left = 0
    def emit(*items):
        nonlocal left, tag
        for item in items:
            if isinstance(item, int):
                out.append(item)
                continue
            for bit in item:
                if not left:
                    tag, left = len(out), 8
                    out.append(0)
                left -= 1
                out[tag] |= int(bit) << left
    tag = 0
    for b in rng.randbytes(i % 11): emit('0', b)
    emit('110', 2 + i%2, '1110000')  # short match followed by a zero
    emit('10', gamma(2), gamma(i+2)) # repeat the previous offset
    edges = [127, 128, 1279, 1280, 31999, 32000]
    dist = edges[i] if i < len(edges) else rng.randint(1, 400)
    emit('10', gamma(2), 3, gamma(dist+2))
    emit('10', gamma(2+(dist>>8)), dist&255, gamma(2+i%17))
    emit('111', f'{i%8:04b}', '10', gamma(3), 1, gamma(2+i%16))
    emit('0', i, '110', i&1)
    return bytes(out)

def lzss(i, cry):
    out, size = bytearray(), 0
    for group in range(120 if i%32 == 0 else 1+i%13):
        flags = rng.getrandbits(8)
        if not cry and not size: flags &= 127
        out.append(flags)
        for bit in range(8):
            if bool(flags & (1 << (bit if cry else 7-bit))) == cry:
                out.append(rng.randrange(256))
                size += 1
                continue
            length = rng.randint(3, 18)
            if cry:
                pos = rng.choice([rng.randrange(4096), (4078+size-rng.randint(1,18))&4095])
                out.extend([pos&255, (pos>>8)<<4 | (length-3)])
            else:
                dist = rng.randint(1, min(size, 4095))
                out.extend([(length-3)<<4 | (dist>>8), dist&255])
            size += length
    return bytes(out), size

def word(n):
    return struct.pack('<I', n)

def sized(data):
    return word(len(data)) + data

def chunk_trials(i, raw):
    # Vary the alignment, final partial length, stored chunks, compression
    # levels, and both lax and strict treatment of trailing stream bytes.
    payload = raw + bytes(1 + i*3)
    chunk = 65536 << (i%3)
    parts = ([bytes(chunk)] if i%16 == 0 else []) + [payload]
    records = []
    for j, part in enumerate(parts):
        encoded = sized(zlib.compress(part, i%10) + bytes(i%4))
        records.append(part if (i+j)%3 == 0 or len(encoded) == len(part) else encoded)
    kt = struct.pack('<III', chunk, len(parts), sum(map(len, parts)))
    kt += b''.join(word(len(b)) for b in records)
    for record in records:
        kt += bytes(-len(kt)%128) + record
    assert probe('kt', kt_gz, memoryview(kt)) == b''.join(parts).hex()
    row = [probe('kt', kt_gz, kt[:-1]), probe('kt', kt_gz, raw)]
    if i == 0:
        row.append(probe('kt', kt_gz, struct.pack('<4I', chunk, 1, 2, 1)+bytes(113)))
    streams = [zlib.compress(raw[:k], (i+k)%10) for k in range(0, i+1, 37)]
    body = b''.join(map(sized, streams)) + word(0)
    expected = b''.join(raw[:k] for k in range(0, i+1, 37))
    for codec, fn, prefix in [('gust', gust_gz, b''), ('ktgl', ktgl_zl, word(len(expected)))]:
        assert probe(codec, fn, bytearray(prefix+body)) == expected.hex()
        for bad in [body[:-1], body+b'x', sized(streams[0]+b'x')+word(0), raw]:
            row.append(probe(codec, fn, prefix+bad))
    row.append(probe('ktgl', ktgl_zl, word(len(expected)+1)+body))
    return row

def checked_trials(i, raw):
    label = f'fixture Ω #{i}'
    raw += bytes(32768 if i%32 == 0 else 0)
    n = len(raw)
    stream = zlib.compress(raw, i%10)
    assert probe('apf', apf_decompress, raw, n, 0, label) == raw.hex()
    assert probe('apf', apf_decompress, stream, n, 1, label) == raw.hex()
    assert probe('exact', inflate_exact, b'abc'+stream+b'd', 3, len(stream), n, label) == raw.hex()
    packed = lz4.block.compress(raw, store_size=False)
    assert apf_decompress(packed, n, 5, label) == raw
    assert apf_decompress(raw, n, 37, label) is None
    row = [probe('apf', apf_decompress, raw, n+1, 0, label),
           probe('apf', apf_decompress, stream, 1032*len(stream)+1, 1, label)]
    for data, size in [(stream[:-1], n), (stream+b'x', n), (stream, n//2), (stream, n+1),
                       (stream[:-1]+bytes([stream[-1]^1]), n), (raw, n)]:
        row.append(probe('apf', apf_decompress, data, size, 1, label))
        row.append(probe('exact', inflate_exact, data, 0, len(data), size, label))

    # Mixed raw and compressed chunks, prefix reads, relative alignment,
    # and malformed headers at the start and after a valid prefix.
    blob = b''
    step = 8192 if n > 8192 else 1 + i%47
    for j in range(0, n, step):
        part = raw[j:j+step]
        if (j+i)%2:
            part = zlib.compress(part, i%10)
            blob += word(0x8000|len(part)) + part
        else:
            blob += sized(part)
        blob += bytes(-len(blob)%16)
    pad = bytes(i%23)
    def lnk(data, size, limit=None, extra=0):
        return probe('lnk', ktgl_lnk_inflate, pad+data, len(pad), len(data)+extra, size, label, limit)
    assert lnk(blob, n) == raw.hex()
    assert lnk(blob + word(0), n+1, i%19) == raw[:i%19].hex()
    # A prefix stops before a corrupt checksum. Conversely, a complete
    # stream must reject distances that reach into unwritten history.
    if i == 0:
        damaged = bytes.fromhex('780173610200008a0045')
        assert lnk(word(0x8000|len(damaged))+damaged, 2, 1) == '44'
        invalid = bytes.fromhex('78da63af0cf20e327e7b6233032c000033e3040b')
        row.append(probe('exact', inflate_exact, invalid, 0, len(invalid), 18, label))
        row.append(lnk(word(0x8000|len(damaged))+damaged, 2**64-1))
        row.append(lnk(blob, n, -1))
        obj = zlib.compressobj(zdict=b'plain')
        stream = obj.compress(b'plane') + obj.flush()
        row.append(probe('apf', apf_decompress, stream, 5, 1, label))
    row += [lnk(blob, n+1), lnk(blob, n//2), lnk(blob[:-1], n), lnk(raw, n),
            lnk(raw[:2], n, extra=5), lnk(word(0x8003)+b'bad', n),
            lnk(word(0x8000), n), lnk(word(0x8100), n), lnk(word(300), n)]
    return row

for i in range(256):
    raw = rng.randbytes(i)
    encoded = base64.b64encode(raw, altchars=b'%:').rstrip(b'=')
    assert probe('haxe', haxe_b64_decode, encoded) == raw.hex()
    row = [probe('haxe', haxe_b64_decode, encoded+b'='),
           probe('haxe', haxe_b64_decode, bytes([i])+b'AA')]
    row.extend(chunk_trials(i, raw))
    row.extend(checked_trials(i, raw))
    block_data = aplib_block(i)
    decoded = probe('aplib', aplib_decompress, block_data, 65536)
    assert isinstance(decoded, str)
    row.extend([decoded, probe('aplib', aplib_decompress, block_data, i%31),
                probe('aplib', aplib_decompress, block_data[:rng.randrange(len(block_data))], 65536),
                probe('aplib', aplib_decompress, raw, 1024)])
    for codec, fn, args in [('cry', cry_lzss, ('sample Ω',)), ('retro', retro_lzss8, ())]:
        data, n = lzss(i, codec == 'cry')
        decoded = probe(codec, fn, data, n, *args)
        assert isinstance(decoded, str) and len(decoded) == 2*n
        row.extend([decoded, probe(codec, fn, data, rng.randrange(n), *args),
                    probe(codec, fn, data[:-1], n, *args), probe(codec, fn, raw, i-1, *args)])
    if i == 0:
        for data in [b'', b'A', b'A\x00', b'A\xc0', b'A\xa0', b'A\x80',
                     b'A\xe4', b'A\xc0\x04', b'A\xa0\0', b'A\xbf'+b'\xff'*6]:
            row.append(probe('aplib', aplib_decompress, data, 16))
        row.append(probe('retro', retro_lzss8, b'\0ABC', 2**64+31))
    print(json.dumps(row, separators=(',',':')))
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn split_block_codecs() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = harness.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} split codecs failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(
            rows.lines().count() == 256,
            "Incomplete {mode} codec trials"
        );
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        ensure!(want == got, "Different shader block decoding in round {i}");
    }
    println!("256 rounds for each of ten shader block helpers matched the pinned worker");
    Ok(())
}
