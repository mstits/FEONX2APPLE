//! Synthetic Vulkan cache archives. Always encode test modules with the pinned
//! SMOL-V implementation, then compare its standalone decoder and the installed
//! Rust decoder through the same framed pipes and public archive API.
mod support;
use anyhow::{Result, ensure};
use std::{fs, path::Path, process::Command};
use support::Harness;

// This fixture is the only encoder. Neither production path depends on it.
const ENCODER: &str = r#"
#include "smolv.h"
#include <cstdio>
int main() {
    uint32_t n;
    while (std::fread(&n, 1, 4, stdin) == 4) {
        if (n % 4 || n > (1u << 20)) return 1;
        std::vector<uint32_t> input(n / 4);
        smolv::ByteArray output;
        if (std::fread(input.data(), 1, n, stdin) != n ||
            !smolv::Encode(input.data(), n, output)) return 2;
        n = static_cast<uint32_t>(output.size());
        if (std::fwrite(&n, 1, 4, stdout) != 4 ||
            std::fwrite(output.data(), 1, n, stdout) != n) return 3;
    }
    return std::ferror(stdin) ? 4 : 0;
}
"#;

fn helpers(source: &Path, work: &Path) -> Result<()> {
    fs::write(work.join("encode.cpp"), ENCODER)?;
    for (name, src, args) in [
        ("smolv.o", source.join("smolv.cpp"), "-c"),
        ("encode", work.join("encode.cpp"), "smolv.o"),
        ("decode", source.join("decode.cpp"), "smolv.o"),
    ] {
        let out = Command::new("xcrun")
            .current_dir(work)
            .args(["--sdk", "macosx", "clang++", "-std=c++11", "-O2", "-I"])
            .arg(source)
            .arg(src)
            .arg(args)
            .arg("-o")
            .arg(name)
            .output()?;
        ensure!(
            out.status.success(),
            "Building {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

const CASES: &str = r#"
import hashlib, struct, subprocess, sys, warnings, zipfile
from pathlib import Path
root, mode, helpers = Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3])
tools = root / 'dm/gfx/tools'
sys.path[:0] = [str(tools), str(root / 'dm/tools')]
import vk_gro as gro
assert Path(gro.__file__).samefile(tools / 'vk_gro.py')
decoder = [helpers / 'decode'] if mode == 'reference' else [root / 'dm/mac/feo-pack', 'smolv']
MAX = 16 * 1024 * 1024

def op(code, *args):
    return [((len(args)+1)<<16) | code, *args]

def literal(text):
    b = text.encode('utf-8')
    b += bytes(4-len(b)%4)
    return struct.unpack(f'<{len(b)//4}I', b)

def shader(i):
    # Compute modules with scalar and aggregate constants, shuffled vectors,
    # adjacent member decorations, debug names, and large positive/negative
    # result-ID deltas. No binaries or data from a title are used.
    entry = 1000 + i * 193
    fields = 1 + i % 23
    width = 2 + i % 3
    words = [0x07230203, 0x10000 + i%7*0x100, i, entry+20, 0]
    words += op(17,1) + op(14,0,1) + op(15,5,entry,*literal('main'))
    words += op(16,entry,17,1+i%16,1+i%4,1)
    words += op(5,entry,*literal('kernel_' + str(i) + '_' + 'a'*(i%63)))
    words += op(5,17,*literal('buffer_' + str(i)))
    for m in range(fields):
        words += op(6,14,m,*literal('value_'+str(m)))
    words += op(71,14,2) + op(71,17,34,i%8) + op(71,17,33,i%32)
    for m in range(fields):
        words += op(72,14,m,35,m*16)
        if (i+m)%3 == 0: words += op(72,14,m,0)
    words += op(19,1) + op(33,2,1) + op(22,3,32)
    for w in (2,3,4): words += op(23,2+w,3,w)
    for j in range(4): words += op(43,3,7+j,0x3f800000+i*8192+j)
    words += op(44,6,11,7,8,9,10) + op(44,6,12,10,9,8,7)
    words += op(30,14,*([6]*fields)) + op(32,15,2,14) + op(59,15,17,2)
    words += op(54,1,entry,0,2) + op(248,entry+1)
    shuffle = [(i+j)%(4 if i&1 else 8) for j in range(width)]
    if i%13 == 0: shuffle[-1] = 0xffffffff
    words += op(79,2+width,32,11,12,*shuffle)
    words += op(129,2+width,entry+2,32,32)
    words += op(81,3,33,entry+2,i%width) + op(80,4,entry+3,33,7)
    words += op(253) + op(56)
    return struct.pack(f'<{len(words)}I', *words)

def word(n): return struct.pack('<I', n)
def frame(data): return word(len(data)) + data
def unpack_frames(buf):
    pos = 0
    while pos < len(buf):
        n, = struct.unpack_from('<I',buf,pos)
        pos += 4
        assert n and pos+n <= len(buf)
        yield buf[pos:pos+n]
        pos += n

raw = [shader(i) for i in range(256)]
data = b''.join(map(frame, raw))
encoded = subprocess.run([helpers / 'encode'], input=data, capture_output=True, check=True).stdout
records = list(unpack_frames(encoded))
assert len(set(records)) == 256 and all(r.startswith(b'LOMS') for r in records)
# Every opcode in these shaders shares its encoding between versions 0
# and 1. Both streams must round-trip to the same uncompressed modules.
legacy = [r[:7]+bytes(1)+r[8:] for r in records]
for stream in [encoded, b''.join(map(frame,legacy))]:
    assert subprocess.run(decoder, input=stream, capture_output=True, check=True).stdout == data
assert subprocess.run(decoder, input=b'', capture_output=True, check=True).stdout == b''

# A failed request must leave the previous reply intact. Exercise short
# envelopes and rejected metadata without interpreting any external data.
for i,r in enumerate(records):
    cycle, k = divmod(i, 12)
    if k == 0: bad = word(len(r))[:1+cycle%3]
    elif k == 1: bad = word(cycle%24)
    elif k == 2: bad = word(MAX+1+i)
    elif k == 3: bad = frame(r)[:-1-cycle%9]
    elif k == 4: bad = frame(word(cycle)+r[4:])
    elif k == 5: bad = frame(r[:7]+bytes([2+cycle])+r[8:])
    elif k == 6: bad = frame(r[:4]+word(0x10700+i)+r[8:])
    elif k == 7: bad = frame(r[:20]+word(cycle)+r[24:])
    elif k == 8: bad = frame(r[:20]+word(MAX+4+4*cycle)+r[24:])
    elif k == 9: bad = frame(r[:20]+word(len(raw[i])+1+cycle%3)+r[24:])
    elif k == 10: bad = frame(r[:24])
    else: bad = frame(r[:20]+word(len(raw[i])+4)+r[24:])
    run = subprocess.run(decoder, input=frame(r)+bad, capture_output=True, timeout=10)
    assert run.returncode > 0 and run.stdout == frame(raw[i]), (i,run.returncode,len(run.stdout))
    print('framing', i, run.returncode)

folder = 'ShaderCache/VLK-SPV/'
head = b'PK\x03\x04'
name = folder + 'test.shc'
ignored = ['test.shc', folder+'test.SHC', folder+'deeper/test.shc',
           'shadercache/VLK-SPV/test.shc', 'ShaderCache/VLK-SPV-extra/test.shc',
           folder+'test.shc.bak', 'ShaderCache\\VLK-SPV\\test.shc']
for i,r in enumerate(records):
    path = Path('probe'+['.gro','.Gro','.zip','.GRO'][i%4])
    member = ignored[i%len(ignored)] if i&4 else name
    header = b'PK' if i&8 else head+b'other'
    payload = r if i&16 else b'FAKE'+r[4:]
    with zipfile.ZipFile(path, 'w', compression=zipfile.ZIP_DEFLATED) as z:
        z.writestr(member, payload+word(i))
    actual = gro.is_shader_archive(path if i&32 else str(path), header)
    assert actual is (i%4 != 2 and i&28 == 16), i
    print('archive', i, actual)
badzip = Path('bad.gro')
badzip.write_bytes(head+b'incomplete')
assert not gro.is_shader_archive(badzip, head)

# Distinguish duplicate filenames from duplicate payloads. The trailing four
# bytes belong to the cache record and must not influence de-duplication.
archive = Path('mixed.GRO')
expected = []
with warnings.catch_warnings(), zipfile.ZipFile(archive, 'w') as z:
    warnings.simplefilter('ignore', UserWarning)
    for path in ignored: z.writestr(path, records[0]+word(1))
    z.writestr(folder+'empty.shc', b'')
    z.writestr(folder+'bad-magic.shc', b'none')
    for i,r in enumerate(records):
        path = name if i % 29 == 0 else folder+f'entry-{i}-é.shc'
        z.writestr(path, r+word(i), compress_type=zipfile.ZIP_DEFLATED if i%2 else zipfile.ZIP_STORED)
        z.writestr(folder+f'duplicate-{i}.shc', r+word(512+i))
        expected.append((path,raw[i]))
    # The cache de-duplicates compressed bytes. An earlier entry with the
    # same decoded SPIR-V but a different encoding must survive.
    for i,r in enumerate(legacy):
        path = folder+f'legacy-{i}.shc'
        z.writestr(path, r+word(i))
        expected.append((path,raw[i]))
assert gro.is_shader_archive(archive, head)
modules = list(gro.shader_modules(archive))
assert len(modules) == len(expected)
for i,((path,blob),ref) in enumerate(zip(modules,expected)):
    assert type(blob) is bytes and (path,blob) == ref, i
    print('module', i, path, len(blob), hashlib.sha256(blob).hexdigest())

# Preserve diagnostics, including the archive/member name, and output
# already yielded before the rejected member.
for i,invalid in enumerate([b'LOMS', records[0][:24]+word(0), records[0][:25]+word(0),
                            b'LOMS'+bytes(MAX-3)]):
    path = Path(f'invalid-{i}.gro')
    with zipfile.ZipFile(path, 'w', compression=zipfile.ZIP_DEFLATED) as z:
        z.writestr(name,records[i]+word(i))
        z.writestr(folder+'bad.shc',invalid)
    it = iter(gro.shader_modules(path))
    assert next(it) == (name,raw[i])
    try: next(it)
    except ValueError as e:
        expected = 'SMOL-V decoder rejected the shader' if len(invalid)==29 else f'invalid shader record size {len(invalid)}'
        assert str(e) == f'{path}!{folder}bad.shc: {expected}', str(e)
        print('error', i, e)
    else: raise AssertionError('invalid record accepted')
"#;

#[test]
#[ignore = "requires pinned SMOL-V sources and installed Vulkan archive tools"]
fn vulkan_shader_archives() -> Result<()> {
    let h = Harness::load(&[(".feo-shader-vk-gro", "dm/gfx/tools/vk_gro.py")])?;
    let tmp = tempfile::tempdir()?;
    helpers(&h.graphics_tools(false).join("smolv"), tmp.path())?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let output = h
            .command(work.path(), CASES, mode)?
            .arg(tmp.path())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows = String::from_utf8(output.stdout)?;
        for (prefix, count) in [
            ("module ", 512),
            ("framing ", 256),
            ("archive ", 256),
            ("error ", 4),
        ] {
            ensure!(
                rows.lines().filter(|row| row.starts_with(prefix)).count() == count,
                "Missing {mode} {prefix}rows"
            );
        }
        Ok(rows)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    assert_eq!(reference.lines().count(), installed.lines().count());
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b);
    }
    println!(
        "512 SMOL-V v0/v1 records, 256 decoder rejections, 256 archive probes and 4 GRO errors matched"
    );
    Ok(())
}
