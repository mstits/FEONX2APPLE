//! Differential, synthetic input tests for the installed rewriter's image loader.
//! Extract just the loader so the rest of the patcher never executes.
mod support;

use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import hashlib, json, struct, subprocess, sys
from pathlib import Path
import lz4.block, zbic

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
tools = root / 'dm/tools'
sys.path.insert(0, str(tools))
import nso
assert Path(nso.__file__) == tools / 'nso.py'
if installed:
    _FEO_PACK = root / 'dm/mac/feo-pack'
    script = (tools / 'patch_nso.py').read_text()
    start = script.index('def _feo_load_module(')
    exec(script[start:script.index('MOD = _feo_load_module(src)', start)])
    load = _feo_load_module
else:
    load = nso.cli_read

calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == _FEO_PACK and args[1][1] == 'module-load'
        calls += 1
sys.addaudithook(audit)

def put(image, at, *values):
    struct.pack_into('<' + 'I' * len(values), image, at, *values)

def nro(i):
    sizes = [4096 * (1 + i % 3), 4096 * ((i//3)%4), 4096 * ((i//12)%5)]
    if i == 222: sizes[2] = 72 * 4096
    data = bytearray(sum(sizes))
    data[0x10:0x14] = b'NRO0'
    put(data, 0x18, len(data), 0)
    offset = 0
    for k, size in enumerate(sizes):
        put(data, 0x20 + k*8, offset, size)
        if size: data[offset+size-32:offset+size] = bytes([i ^ k]) * 32
        offset += size
    put(data, 0x38, 0xffffffff - i)
    data[0x40:0x60] = bytes([i]) * 32
    return data + bytes(i % 11)  # Trailing content isn't a segment.

def nso_image(i, flags):
    data = bytearray(256)
    data[:4] = b'NSO0'
    put(data, 12, flags)
    data[0x40:0x60] = bytes([(i + x) % 256 for x in range(32)])
    put(data, 0x3c, 0xffffffff - i)
    at = 0
    for k in range(3):
        n = 1024 + (i*719 + k*301) % 9000
        if i == 251 and k == 0: n = 301123
        if i == 253 and k == 1: n = 0
        plain = (bytes(range(127)) + bytes([k ^ i])) * ((n + 127)//128)
        plain = plain[:n]
        encoded = plain
        if flags & (1 << k) and plain:
            encoded = zbic.compress(plain) if flags & 128 else lz4.block.compress(plain, store_size=False)
        put(data, 0x10 + k*16, len(data), at, n)
        put(data, 0x60 + k*4, len(encoded) if flags & (1 << k) else 0xffffffff)
        data[0xa0+k*32:0xc0+k*32] = hashlib.sha256(plain).digest()
        data.extend(encoded)
        at = ((at + n + 4095) & ~4095) + 4096 * ((i >> k) & 1)
    return data

def bad(i):
    case = i % 16
    d = nso_image(i, 0x3d)
    if case == 0: return d[:4 + i%220]
    if case == 1: return d[:-1]
    if case == 2: put(d, 0x18, 0xffffffff)
    if case == 3: put(d, 0x34, 0xffffe000)
    if case == 4: put(d, 0x24, 21)
    if case == 5: put(d, 0x24, 0)
    if case == 6: put(d, 0x14, 4096)
    if case == 7: put(d, 0x18, 0x70000000)
    if case == 8: put(d, 0x18, 3)
    if case == 9: d[0xc0] ^= 1
    if case == 10: put(d, 0x18, struct.unpack_from('<I', d, 0x18)[0] + 1)
    if case == 11:
        d = nso_image(i, 0xbd)
        d[0xa0] ^= 1
    if case >= 12:
        d = nro(i)
        if case == 12: put(d, 0x1c, 2)
        if case == 13: put(d, 0x2c, 7)
        if case == 14: put(d, 0x18, len(d) + 4096)
        if case == 15: return d[:20 + i%105]
    return d

path = Path('module ü')
def compare(raw, invalid=False):
    path.write_bytes(raw)
    before = calls
    try:
        mod = load(path)
    except SystemExit as error:
        assert invalid and str(error).startswith('[RED] '), error
        # liblz4 reports a decoder-specific byte offset on malformed blocks.
        print(str(error).split(' (invalid LZ4 block')[0])
    else:
        assert not invalid and isinstance(mod, nso.Module)
        assert type(mod.image) is bytearray and type(mod.build_id) is bytes
        assert type(mod.segments) is tuple and all(type(s) is tuple for s in mod.segments)
        assert len(mod.image) == sum(mod.segments[-1])
        print(json.dumps([hashlib.sha256(mod.image).hexdigest(), mod.text_end, mod.bss,
                          mod.build_id.hex(), mod.segments]))
        mod.image.append(0)  # The rewriter must be able to grow its input.
    assert calls == before + int(installed)

for i in range(256):
    compare(nso_image(i, (i & 7) | (0 if i & 16 else 56) | (128 if i & 32 else 0)))
for i in range(224): compare(nro(i))
for i in range(256): compare(bad(i), True)
for i in range(128):
    match, tail = 4 + i // 10, i % 10
    block = bytes([0x10 | (match-4)]) + b'x\x01\x00' + bytes([tail*16]) + b'x'*tail
    d = bytearray(256)
    d[:4] = b'NSO0'
    put(d, 12, 1, 256, 0, 1 + match + tail)
    put(d, 0x24, 4096)
    put(d, 0x34, 4096)
    put(d, 0x60, len(block))
    compare(d + block, tail < 5 or tail + match < 12)
"#;

fn trials(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let out = harness.command(dir.path(), CASES, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} module loading failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac rewriter"]
fn module_load() -> Result<()> {
    let harness = Harness::load(&[(".feo-rewrite", "dm/tools/patch_nso.py")])?;
    let reference = trials(&harness, "reference")?;
    let installed = trials(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 864 && installed.lines().count() == 864,
        "Incomplete module comparison"
    );
    for (case, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Module load differs at case {case}");
    }
    println!(
        "256 NSO and 224 NRO images plus 256 malformed modules and 128 LZ4 tail cases matched"
    );
    Ok(())
}
