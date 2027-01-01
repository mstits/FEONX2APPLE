//! Exercise the pinned XNB reader and its staged binary bridge without any
//! profile discovery. Build LZX streams from synthetic canonical alphabets.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import random, struct, sys, zlib
from pathlib import Path
from lz4.block import compress, decompress as lz4_block

installed = sys.argv[2] == 'installed'
__file__ = str(Path(sys.argv[1])/'dm/gfx/tools/shader_split.py')
script = Path(__file__).read_text()
if installed:
    sys.path.insert(0, str(Path(sys.argv[1]) / 'dm/tools'))
    exec(script[script.index('def _scan_data('):script.index('\nSTAGES = ')])
    dispatch = _scan_data
    calls = []
    def _scan_data(kind, data, **fields):
        calls.append((kind, fields))
        return dispatch(kind, data, **fields)

start = script.index('class LzxError(')
end = script.index('\n', script.index('    return d[14:]', start))
exec(script[start:end])
rng = random.Random(5278)

def bits(n, width):
    return format(n, '0%db' % width) if width else ''

def words(stream):
    stream += '0' * (-len(stream) % 16)
    return b''.join(struct.pack('<H', int(stream[i:i+16], 2)) for i in range(0, len(stream), 16))

def frame(data, size=32768):
    return (struct.pack('>H', len(data)) if size == 32768 else struct.pack('>BHH', 255, size, len(data))) + data

def xnb(body, size, flags=128):
    return b'XNBS\x05' + struct.pack('<BII', flags, 14 + len(body), size) + body

def raw(data, header='0', offsets=(1,1,1)):
    return words(header + '011' + bits(len(data), 24)) + struct.pack('<3I', *offsets) + data

def canonical(lengths):
    code = 0
    result = {}
    for width, symbol in sorted((n,s) for s,n in lengths.items()):
        result[symbol] = bits(code >> (16 - width), width)
        code += 1 << (16 - width)
    assert code == 65536
    return result

# A complete pretree with zero runs, repeated deltas and individual symbols.
pre = [4] * 12 + [5] * 8
pc = canonical(dict(enumerate(pre)))
def lengths(new, old, first, end):
    out = ''.join(bits(n, 4) for n in pre)
    pos = first
    while pos < end:
        run = 1
        while pos + run < end and new.get(pos + run, 0) == new.get(pos, 0):
            run += 1
        delta = (old.get(pos, 0) - new.get(pos, 0)) % 17
        if pos not in new and run >= 20:
            run = min(run, 51)
            out += pc[18] + bits(run - 20, 5)
        elif pos not in new and run >= 4:
            out += pc[17] + bits(run - 4, 4)
        elif run >= 4:
            run = min(run, 5)
            out += pc[19] + bits(run - 4, 1) + pc[delta]
        else:
            run = 1
            out += pc[delta]
        pos += run
    return out

def compressed(i, kind, prev=({}, {})):
    # Literals, all repeat offsets, a variable slot and an extended length.
    slot = 3 + i % 29
    syms = [65, 66, 67, 68, 232, 256, 265, 274, 256 + 8 * slot + 7]
    if i % 3:
        main = dict(zip(syms, [3] * 7 + [4, 4]))
    else:
        main = dict(zip(list(range(8)) + syms, list(range(1,16)) + [16,16]))
    length = {0:1, 10:2, 248:2}
    codes, long = canonical(main), canonical(length)
    seq = []
    for sym in syms[:5] + rng.choices(syms, k=i % 27) + syms[5:][::-1]:
        stream = codes[sym]
        count = 1
        if sym >= 256:
            count = 2 + (sym & 7)
            if count == 9:
                add = rng.choice(list(length))
                extra = slot // 2 - 1
                stream += long[add] + bits(rng.randrange(1 << extra), extra)
                count += add
        seq.append((stream, count))
    size = sum(n for _,n in seq)
    header = bits(kind, 3) + bits(size, 24)
    if kind == 2:
        header += '011' * 8   # aligned low three bits use identity codes
    header += lengths(main, prev[0], 0, 256) + lengths(main, prev[0], 256, 512)
    header += lengths(length, prev[1], 0, 249)
    return header, seq, (main, length)

def check(data, valid=True):
    row = []
    for first in (False, True):
        if installed: calls.clear()
        try:
            out = xnb_decompress(data, first_block=first)
            assert isinstance(out, bytes)
            row.append(zlib.compress(out, 1).hex())
        except (LzxError, IndexError, ValueError, struct.error) as e:
            if valid: raise
            row.append((type(e).__name__, str(e)))
        if installed:
            expected = [('lzx', {'first_block':first})] if len(data) >= 14 and data[5] & 0x80 else []
            assert calls == expected, calls
    print(row)

for i in range(64):
    # A raw LZX block crossing XNB frames, including signed E8 relocation.
    data = rng.randbytes(2 + i) + b'\xe8' + struct.pack('<i', i if i%2 else -2) + bytes(i + 12)
    header = '1' + bits(0xffffffff - i, 32) if i % 3 else '0'
    src = raw(data, header)
    cut = 1 + i % (len(data) - 1)
    rest = len(data) - cut
    body = frame(src[:-rest], cut) + frame(src[-rest:], rest)
    check(xnb(body, len(data), 192 if i % 5 == 0 else 128))

    # A compressed block crossing frames, and a second one whose lengths
    # are deltas against its predecessor in the same bitstream.
    h, seq, tables = compressed(i, 1 + i % 2)
    mid = rng.randrange(1, len(seq))
    parts = [seq[:mid], seq[mid:]]
    body = b''.join(frame(words(prefix + ''.join(s for s,n in part)), sum(n for s,n in part))
                    for prefix,part in zip((header+h, ''), parts))
    size = sum(n for _,n in seq)
    check((bytes, bytearray, memoryview)[i%3](xnb(body, size)))
    h2, seq2, _ = compressed(i+1, 2 - i % 2, tables)
    stream = header + h + ''.join(s for s,n in seq) + h2 + ''.join(s for s,n in seq2)
    total = size + sum(n for _,n in seq2)
    packet = xnb(frame(words(stream), total), total)
    check(packet)

    # Implicit 32 KiB frames fill the ring; previous offsets and bytes
    # are still live when the next block starts at position zero.
    prefix = raw(bytes(range(256)) * 256, '0', (6, i+2, 65535))
    body = frame(prefix[:-32768]) + frame(prefix[-32768:]) + frame(words(stream[len(header):]), total)
    check(xnb(body, 65536 + total))

    # Partial frames, early end markers, invalid tables and short headers.
    check(packet[:rng.randrange(len(packet))], False)
    check(xnb(frame(words('0' + bits(i%8, 3) + bits(i, 24) + '0001' * 20), i + 1), i + 1), False)
    check(xnb(frame(src[:-1 - i%20], len(data)), len(data)), False)
    check(xnb((b'\xff\x00\x00\x00\x01', b'\x00\x00', b'\xff', b'')[i%4], i), False)

# A malformed pretree whose long codes exhaust its node budget.
check(xnb(frame(words('0001' + bits(1,24) + '1111' * 20), 1), 1), False)
for to_buffer in (memoryview, bytearray):
    check(to_buffer(xnb(b'\xff', 50)), False)
check(xnb(b'plain', 5, 0))
check(xnb(compress(b'fallback', store_size=False), 8, 64))
"#;

#[test]
#[ignore = "requires setup and the pinned shader tools"]
fn xnb_lzx() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-split", "dm/gfx/tools/shader_split.py"),
    ])?;
    let compare = |mode: &str| -> Result<String> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), TRIALS, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} XNB fixtures failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows = String::from_utf8(out.stdout)?;
        ensure!(rows.lines().count() == 517, "Incomplete {mode} XNB results");
        Ok(rows)
    };
    let reference = compare("reference")?;
    let actual = compare("installed")?;
    for (i, (want, got)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "XNB round {i}");
    }
    println!("517 XNB inputs matched for full and first-frame decoding");
    Ok(())
}
