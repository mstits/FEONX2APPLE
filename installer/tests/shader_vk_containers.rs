//! Compare byte positions, payloads, ordering and Python slice types. Inputs
//! are synthetic buffers. No shader compiler, archive or driver is required.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import struct, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import vk_shaders as vk
assert Path(vk.__file__).samefile(tools / 'vk_shaders.py')

def module(i, body=b''):
    body += bytes(-len(body) % 4)
    return struct.pack('<6I', 0x07230203, 65536, i, i + 1, 0, (1 + len(body)//4) << 16) + body

def broken(i):
    good = module(i)
    return [b'', good[:20], good + b'!', b'bad!' + good[4:],
            good[:16] + struct.pack('<II', 1, 65536),
            good[:20] + bytes(4), good[:20] + struct.pack('<I', 2 << 16)][i % 7]

def bgfx(i, payload):
    tag = [b'VSH\x05', b'FSH\x05', b'VSH\x06', b'FSH\x06',
           b'VSH\x08', b'FSH\x08', b'CSH\x03'][i % 7]
    n = (i // 7) % 6
    header = tag + bytes(8 if tag[-1] >= 6 else 4) + struct.pack('<H', n)
    for j in range(n):
        length = [0, 1, 19, 255, i % 61][(j+i) % 5]
        header += bytes([length]) + b'x' * length + bytes(8 if tag[-1] == 8 else 6)
    return header + struct.pack('<I', len(payload)) + payload

def forge(i, payloads, header):
    base = header + 24 * len(payloads)
    table = b'@FSL' + struct.pack('<I', len(payloads)) + bytes(header - 8)
    data = b''
    for j, payload in enumerate(payloads):
        data += bytes((i + j) % 4)
        table += struct.pack('<QQQ', i+j, base+len(data), len(payload))
        data += payload
    return table + data

def read(scanner, data):
    it = scanner(data)
    assert iter(it) is it
    next(it, None)
    it.close()
    return [(pos, type(part).__name__, bytes(part).hex()) for pos, part in scanner(data)]

for i in range(384):
    wrap = [bytes, bytearray, memoryview][i % 3]
    one, two = module(i), module(i+1, bytes(i % 53))
    # Two valid records at unrelated alignments, an invalid module, and
    # a partially truncated tail. Invalid versions never enter the output.
    first = bgfx(i, one)
    second = bgfx(i+1, two)
    raw = bytes(i % 15) + first + bgfx(i+2, broken(i)) + bytes(i % 4) + second
    invalid = b'CSH\x05' + bgfx(0, one)[4:] + b'VSH\x03' + bgfx(6, one)[4:]
    raw += invalid + first[:i % len(first)]
    rows = read(vk.bgfx_modules, wrap(raw))
    assert len(rows) == 2 and all(row[1] == 'bytes' for row in rows)
    nested = bgfx(i+5, module(i+3, second))
    assert len(read(vk.bgfx_modules, wrap(nested))) == 2
    truncated = b'VSH\x06' + bytes(8) + b'\xff\xff' + bytes(i % 21)
    huge = b'CSH\x03' + bytes(6) + b'\xff'*4 + one
    assert not read(vk.bgfx_modules, wrap(truncated + huge))

    header = 12 if i & 1 else 36
    table = forge(i, [one, broken(i), two], header)
    parts = read(vk.fsl_modules, wrap(table))
    assert len(parts) == 2 and all(row[1] == wrap.__name__ for row in parts)
    # A bad final offset invalidates the earlier records. Include overflow,
    # metadata overlap and a range extending past the end.
    bad = bytearray(table)
    off, size = [(0, len(two)), (len(table)-len(two)-1, len(two)+5),
                 (len(table), 1), (2**64-2, 7), (len(table), 2**64-1)][i % 5]
    struct.pack_into('<QQ', bad, header + 2*24 + 8, off, size)
    assert not read(vk.fsl_modules, wrap(bad))
    # Both header sizes have well-formed tables. Only the first table with
    # at least one complete module wins.
    primary = one if i % 2 else broken(i)
    dual = (b'@FSL' + struct.pack('<II', 1, 0)
            + struct.pack('<QQQ', 0, 60 + len(primary), len(two))
            + struct.pack('<QQQ', 1, 60, len(primary)) + primary + two)
    choice = read(vk.fsl_modules, wrap(dual))
    assert len(choice) == 1 and choice[0][0] == (60 if i % 2 else 60 + len(primary))
    for malformed in (b'', b'@FSL' + bytes(33), b'@FSL' + b'\xff'*60,
                      table[:i % (header + 24)], b'xxxx' + table[4:]):
        assert not read(vk.fsl_modules, wrap(malformed))
    print(i, rows, read(vk.bgfx_modules, wrap(nested)), parts, choice)
"#;

#[test]
#[ignore = "requires pinned and installed Vulkan shader tools"]
fn vulkan_containers() -> Result<()> {
    let h = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-vk", "dm/gfx/tools/vk_shaders.py"),
    ])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = h.command(work.path(), CASES, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows = String::from_utf8(output.stdout)?;
        ensure!(
            rows.lines().count() == 384,
            "Missing {mode} container cases"
        );
        Ok(rows)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b);
    }
    println!(
        "384 bgfx and FSL container pairs matched module offsets, order, bytes and slice types"
    );
    Ok(())
}
