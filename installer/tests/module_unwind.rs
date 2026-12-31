//! Exercise synthetic lookup tables, raw records and LSDA call-site entries
//! without loading a title or disassembling guest code.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, struct, sys
from pathlib import Path
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
tools = root / 'dm/tools'
sys.path.insert(0, str(tools))
import nso_code as code
assert Path(code.__file__) == tools / 'nso_code.py'
calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] == 'module-unwind'
        calls += 1
sys.addaudithook(audit)

def uleb(value):
    out = bytearray()
    while value >= 128:
        out.append(128 | (value & 127))
        value >>= 7
    out.append(value)
    return bytes(out)

def module(i):
    image = bytearray(0x2000)
    image[:4] = b'INIT' if i & 1 else bytes(4)
    module, header, raw = 64, 0x600, 0x800
    mode = i % 6
    anchor = raw if mode == 0 else header
    struct.pack_into('<I', image, 4, module)
    image[module:module+4] = b'MOD0'
    if i & 2: image[16:20] = b'NRO0'
    def field(value, enc, at):
        if enc & 0x70 == 0x10: value -= at
        if enc & 0x70 == 0x30: value -= anchor
        fmt = enc & 15
        if fmt == 1: return uleb(value)
        return struct.pack('<' + {0:'Q',2:'H',3:'I',4:'Q',10:'h',11:'i',12:'q'}[fmt], value)
    def record(at, tag, payload):
        struct.pack_into('<II', image, at, len(payload)+4, tag)
        stop = at + 8 + len(payload)
        image[at+8:stop] = payload
        return stop

    version = [1, 3, 4][i // 3 % 3]
    aug = [b'zPLR', b'zRPL', b'zLPR', b'zLR', b'zR', b'', b'zPRL'][i % 7]
    enc = [0x1b,0x3b,0x02,0x01,0x0c,0x1a,0x03,0x04,0x0b,0x1c,0x00][i % 11] if aug else 0
    lenc = [0x1b,0x3b,3,1][i // 4 % 4]
    extra = b''.join({80:b'\x9b' + bytes(4), 76:bytes([lenc]), 82:bytes([enc])}[c] for c in aug[1:])
    cie = bytes([version]) + aug + b'\0' + (b'\x08\0' if version >= 4 else b'')
    cie += uleb(1 + i) + b'\xf8\x7f' + (b'\x1e' if version == 1 else uleb(130))
    if aug: cie += uleb(len(extra)) + extra
    pos = record(raw, 0, cie)
    rows = []
    for j, pc in enumerate([0x300, 0x180, 0x240]):
        length = 96 + i % 40
        rows.append((pc, pos))
        payload = field(pc, enc, pos + 8)
        payload += field(length, enc & 15, pos + 8 + len(payload))
        if b'L' in aug:
            lsda = 0x1000 + j * 256
            ptr = field(lsda, lenc, pos + 9 + len(payload))
            payload += uleb(len(ptr)) + ptr
            cse = [1, 2, 3, 4][(i+j) % 4]
            invalid = i % 5 == 0 and j == 1
            entries = [(4, 4, 40), (16, 8, 0), (24, 8, 40),
                       (length - 2 if invalid else 36, 4, 56)]
            content = b''.join(b''.join(field(x,cse,0) for x in row) + uleb(i + j)
                               for row in entries)
            head = b'\xff' if j == 0 else b'\x1b' + field(pc + 4, 0x1b, lsda + 1)
            head += b'\xff' if i & 1 else b'\x03' + uleb(i + 100)
            block = head + bytes([cse]) + uleb(len(content)) + content
            image[lsda:lsda+len(block)] = block
        pos = record(pos, pos + 4 - raw, payload)
    # The raw scanner drops an FDE whose span is zero.
    last = field(0x380, enc, pos + 8)
    record(pos, pos + 4 - raw, last + field(0, enc & 15, pos + 8 + len(last)))
    stop = anchor
    if mode:
        pointer = 0xff if mode == 5 else 0x1b
        count = 0xff if mode == 1 else [1, 2, 3][i // 2 % 3]
        item = {2:0xff, 3:0}.get(mode, [0x3b,0x1b,0x01,0x0a,0x03][i % 5])
        data = bytes([1,pointer,count,item])
        if pointer != 0xff: data += field(raw, pointer, header + len(data))
        if mode >= 4:
            rows = list(reversed(rows)) + [rows[0]]
            data += field(len(rows), count, header + len(data))
            for pc, offset in rows:
                data += field(pc, item, header + len(data))
                data += field(offset, item, header + len(data))
        stop += len(data)
        image[header:stop] = data
    struct.pack_into('<ii', image, module + 16, anchor - module, stop - module)
    return image

def read(image):
    if not installed:
        return code.fde_table(image), code.fde_ranges(image), code.landing_pads(image)
    before = calls
    table, spans, pads = code._feo_unwind(image)
    assert calls == before + 1
    assert all(type(pair) is tuple for pair in table + spans)
    assert all(type(k) is int and all(type(pair) is tuple for pair in rows) for k, rows in pads.items())
    return table, spans, pads

with_pads = 0
for i in range(256):
    image = module(i)
    table, spans, pads = read(image)
    assert len(table) == len(spans) == (4 if i % 6 >= 4 else 3)
    assert spans == sorted(spans)
    if pads: with_pads += 1
    if i < 18:
        assert table == code.fde_table(image)
        assert spans == code.fde_ranges(image)
        assert pads == code.landing_pads(image)
        # The scanner must not ask for another parse in the rewriter.
        before = calls
        blocks = code.data_blocks(image, 0x500, None, **({'ranges':spans} if installed else {}))
        assert calls == before and blocks == ([(8,128)] if i & 2 else [])
    print(json.dumps([table,spans,list(pads.items())]))
assert with_pads > 120
empty = module(0)
empty[80:88] = bytes(8)
assert code.fde_table(empty) == [] and code.fde_ranges(empty) == [] and code.landing_pads(empty) == {}
for malformed in (bytes(5), bytes(64), module(5)[:0x607]):
    try: code.fde_ranges(malformed)
    except (AssertionError, IndexError, ValueError, struct.error): pass
    else: raise AssertionError('accepted truncated frame table')
"#;

fn trials(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} unwind probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust unwind reader"]
fn module_unwind() -> Result<()> {
    let harness = Harness::load(&[(".feo-unwind", "dm/tools/nso_code.py")])?;
    let expected = trials(&harness, "reference")?;
    let actual = trials(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 256 && actual.lines().count() == 256,
        "Incomplete unwind comparisons"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(a, b, "Unwind metadata differs in case {i}");
    }
    println!("256 exception records, range maps and landing pad tables matched the pinned reader");
    Ok(())
}
