//! Real shader trailer readers over byte-identical synthetic images. Both
//! processes use the pinned writer. The installed reader must stay in process.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import ctypes, io, json, os, shutil, struct, sys
from pathlib import Path

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/tools'))
import romfs_image as r
assert Path(r.__file__) == root / 'dm/tools/romfs_image.py'
symbols = set()
def audit(event, args):
    if event in ('subprocess.Popen', 'socket.connect'): raise AssertionError(event)
    if event == 'ctypes.dlsym' and args[1].startswith('feo_msl_trailer'):
        assert installed and Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
        symbols.add(args[1])
sys.addaudithook(audit)

def error(fn, *args):
    try: fn(*args)
    except ValueError as e: return str(e)
    raise AssertionError((seed, fn.__name__, 'expected ValueError'))

def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)

def malformed(data, base):
    # Corrupt one field at a time. Offsets refer to the embedded image.
    a = bytearray(data)
    sub = base['msl_offset']
    idx = sub + r.HEAD.unpack_from(a, sub)[1]
    footer = len(a) - r.FOOTER.size
    n = r.HEAD.unpack_from(a, sub)[3]
    file_row = next(idx+24*i for i in range(n) if a[idx+24*i+22])
    name = idx + n*24 + struct.unpack_from('<I', a, file_row+16)[0]
    case = seed % 28
    if case == 0: return a[:seed % 32]
    if case == 1: return a[:-1]
    if case == 2: return a[:base['base_romfs_size']+1]
    if case == 3: a[0] ^= 1
    if case == 4: struct.pack_into('<Q',a,8,2**64-1)
    if case == 5: a[footer] ^= 1
    if case == 6: a[footer+8] = 2
    if case == 7: a[footer+12] = 5
    if case == 8: a[footer+14] = 25
    if case == 9: a[footer+16] ^= 1
    if case == 10: a[footer+24] ^= 1
    if case == 11: struct.pack_into('<Q',a,footer+32,31)
    if case == 12: a[footer+14] = 1; a[footer+40:] = bytes(24)
    if case == 13: a[footer+14] = 1; a[footer+40:] = b'\xff' + bytes(23)
    if case == 14: a[sub] ^= 2
    if case == 15: struct.pack_into('<Q',a,sub+8,31)
    if case == 16: struct.pack_into('<Q',a,sub+16,2**64-1)
    if case == 17: struct.pack_into('<Q',a,sub+24,0)
    if case == 18: a[idx+22] = 1
    if case == 19: a[idx+23] = 1
    if case == 20: struct.pack_into('<Q',a,idx+8,n)
    if case == 21: struct.pack_into('<I',a,file_row+16,2**32-1)
    if case == 22: a[file_row+22] = 9
    if case == 23: a[file_row+23] = 3
    if case == 24: struct.pack_into('<Q',a,file_row,16)
    if case == 25: struct.pack_into('<Q',a,file_row+8,2**63)
    if case == 26: a[name] = ord('/')
    if case == 27: a[name] = 0
    return a

def edge_cases(folder):
    out = folder / 'dest'
    img = folder / 'edge.img'
    # A single unsanitized name is legal for inspection, never for extraction.
    bad = (b'ab:c', b'abc\\d', b'\xff.bin')[seed % 3]
    rows = [(b'',None,True,1,1),(bad,None,False,32,1)]
    head, index = r.layout(rows,33)
    archive = head + b'z' + index
    base = r.HEAD.pack(r.MAGIC,32,24,1)+r.ENT.pack(1,0,0,0,0,0)
    footer = r.FOOTER.pack(r.MSL_MAGIC,1,3,1,0,len(base),16384,len(archive),bytes(24))
    img.write_bytes(base.ljust(16384,b'\0')+archive+bytes(-len(archive)%8)+footer)
    info = r.inspect_msl(img)
    assert info['files'] == 1
    raw = io.BytesIO(archive)
    listing = r._validate_and_list_slice(raw,0,len(archive),'memory')
    assert raw.tell() == len(archive) and next(iter(listing)).encode('utf-8','surrogateescape') == bad
    with (folder / 'buffered').open('w+b') as file:
        file.write(archive)
        assert r._validate_and_list_slice(file,0,len(archive),'buffered') == listing
    # A virtual reader can expose a descriptor for a larger backing file.
    with img.open('rb') as backing:
        class Slice(io.BytesIO):
            def fileno(self): return backing.fileno()
        assert r._validate_and_list_slice(Slice(archive),0,len(archive),'virtual') == listing
    message = error(r.extract_msl,img,out)
    assert not out.exists()
    return (message, error(r._validate_and_list_slice,raw,-1,33,'negative'),
            error(r._validate_and_list_slice,raw,2**100,33,'overflow'),
            error(r.check_bounds_and_trailer,raw,2**100,32,1,'overflow'))

for seed in range(224):
    folder = Path(f'case {seed} β')
    src, img, msl, out = (folder / p for p in ('base','img','source','out'))
    # Include 16 KiB page boundaries with and without trailer padding.
    write(src / 'x', bytes([seed]) * ((0,1,16302,16303,16304,32700)[seed%6]))
    r.pack(src,img)
    base = img.read_bytes()
    result = [r.inspect_msl(img), error(r.extract_msl,img,out)]
    api = ('nvn','gl','vulkan')[seed%3]
    chain = f'b-{seed:x}' if api == 'nvn' else ''
    top = chain or ('gl' if api == 'gl' else 'vk')
    multi = seed % 5 == 0
    expected = {}
    for j in range(2 if multi else 1):
        prefix = (Path(f'p{j}') if multi else Path()) / top
        for i in range(1 + seed % 4):
            size = (0,1,15,16,17,256,4097)[(seed+i+j)%7]
            data = bytes([seed, i, j]) * size
            expected[prefix / f'β {i}.metallib'] = data
        expected[prefix / 'inputs.tsv'] = b'input\x00data'
    for p,data in expected.items(): write(msl/p,data)
    info = r.append_msl(img,msl)
    assert info['gfx_api'] == api and info['multi_program'] == multi
    assert info['chain'] == chain and info['files'] == len(expected)
    assert r.inspect_msl(img) == info
    image = img.read_bytes()
    assert image[:len(base)] == base
    with img.open('rb') as handle:
        _, at, size, _ = r.HEAD.unpack_from(base)
        footer = r.check_bounds_and_trailer(handle,len(image),at,size,str(img))
        assert handle.tell() == len(image)
        listing = r._validate_and_list_slice(handle,info['msl_offset'],info['msl_size'],'test')
        assert handle.tell() == info['msl_offset'] + info['msl_size']
    result.extend([info,footer,list(listing.items())])
    sentinel = out / 'unrelated'
    write(sentinel,b'unrelated')
    write(out / next(iter(expected)), b'prior')
    extracted = r.extract_msl(img,out)
    assert extracted['out_dir'] == str(out.absolute())
    assert extracted['extracted_bytes'] == sum(map(len,expected.values()))
    assert extracted['extracted_files'] == len(expected)
    assert sentinel.read_bytes() == b'unrelated'
    for p,data in expected.items(): assert (out/p).read_bytes() == data
    assert not any('.part.' in p.name for p in out.rglob('*'))
    result.append(extracted)

    # Preflight the full destination before touching any files.
    victim = out / next(iter(expected))
    victim.unlink()
    victim.symlink_to(sentinel.absolute())
    result.append(error(r.extract_msl,img,out))
    assert sentinel.read_bytes() == b'unrelated'
    victim.unlink()
    victim.mkdir()
    result.append(error(r.extract_msl,img,out))
    shutil.rmtree(out)
    if installed:
        # Never overwrite the image itself or another name of its inode.
        # Even earlier destinations must remain untouched on rejection.
        other = out / list(expected)[-1]
        write(victim, b'prior')
        other.parent.mkdir(parents=True, exist_ok=True)
        other.hardlink_to(img)
        for source in (img, other):
            assert 'overwrite the source image' in error(r.extract_msl,source,out)
            assert img.read_bytes() == image and other.read_bytes() == image
            assert victim.read_bytes() == b'prior'
        shutil.rmtree(out)
    out.symlink_to(src.absolute(),target_is_directory=True)
    result.append(error(r.extract_msl,img,out))
    out.unlink()
    old_entries,old_bytes = r.MSL_EXTRACT_MAX_ENTRIES,r.MSL_EXTRACT_MAX_BYTES
    r.MSL_EXTRACT_MAX_ENTRIES = len(listing) - 1
    result.append(error(r.extract_msl,img,out))
    r.MSL_EXTRACT_MAX_ENTRIES = old_entries
    r.MSL_EXTRACT_MAX_BYTES = extracted['extracted_bytes'] - 1
    result.append(error(r.extract_msl,img,out))
    r.MSL_EXTRACT_MAX_BYTES = old_bytes
    assert not out.exists()

    img.write_bytes(malformed(image,info))
    result.append(error(r.inspect_msl,img))
    result.append(error(r.extract_msl,img,out))
    assert not out.exists()
    if seed % 9 == 0:
        img.write_bytes(image[:-3])
        result.append(error(r.append_msl,img,msl))
        assert r.replace_msl(img,msl) == info
        assert img.read_bytes() == image
    if seed % 4 == 0: result.append(edge_cases(folder))
    print(json.dumps(result).replace(str(Path.cwd()),'<work>'))
    shutil.rmtree(folder)
if installed:
    assert symbols == {'feo_msl_trailer','feo_msl_trailer_free'},symbols
    lib = r._feo_msl_library()
    assert not lib.feo_msl_trailer(-1,None)
    lib.feo_msl_trailer_free(None)
"#;

fn run(h: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let output = h.command(work.path(), PROBE, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} shader trailer probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust module library"]
fn msl_trailer() -> Result<()> {
    let h = Harness::load(&[
        (".feo-module", "dm/mac/libfeo_module.dylib"),
        (".feo-msl-trailer", "dm/tools/romfs_image.py"),
    ])?;
    let reference = run(&h, "reference")?;
    let installed = run(&h, "installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Incomplete shader trailer comparison"
    );
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Trailer trial {i}");
    }
    println!(
        "224 synthetic shader trailers matched, including malformed images and extraction preflight"
    );
    Ok(())
}
