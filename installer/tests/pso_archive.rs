//! Compare the installed Mac archive publisher with the pinned pipeline tool.
//! Only the reference trimmer needs Clang. Neither side invokes metal-tt.
mod support;
use anyhow::{Result, ensure};
use std::path::Path;
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, importlib.util, io, json, os, struct, sys, tempfile
from pathlib import Path

engine, root = map(Path, sys.argv[1:])
installed = engine != root
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as po
assert Path(po.__file__) == root / 'dm/gfx/tools/pso_offline.py'

# Reuse the pinned synthetic archive generator. None of its test methods,
# compiler mocks or module setup hooks are run.
spec = importlib.util.spec_from_file_location('fixtures', engine / 'dm/tools/tests/test_pso_offline.py')
fixtures = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixtures)
fixture = fixtures.ArchiveTrim
calls = []
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['pso-archive']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.append(args[1][1])
sys.addaudithook(audit)
stamp = po.trim_state('macos')
assert stamp.startswith('trim-') and stamp == po.trim_state('macos')
assert not po.trim_state('ios')
os.environ['DM_PSO_ARCH_TRIM'] = '0'
assert not po.trim_state('macos')
del os.environ['DM_PSO_ARCH_TRIM']

def image(i, wrapped=False):
    libs = []
    for k in range(1 + i % 4):
        payload = b'BC\xc0\xde' + bytes([(i + k) % 256]) * (252 + 16 * (i + k))
        libs.append(fixture._mtlb29(payload, tail=struct.pack('<QQ', i, k)))
    return fixture._archive(libs, wrapped=wrapped)

def write(path, data):
    path.write_bytes(data)
    return path

def reuse_result(i, out, work, arch, files, most, tag):
    keys = [write(path.with_suffix('.keys'), b'indices') for path in files]
    key = write(work / f'key.{arch}', f'mac key {i}\n'.encode())
    quick = f'run-{i}'
    marker = work / 'run.key'
    def reused():
        return po.run_reused(work, quick, out, [arch], most, tag)
    assert reused() is None
    # Choose fixed (and not exactly representable as seconds) nanosecond stamps.
    for j, path in enumerate(sorted(out.iterdir())):
        ns = 1_700_000_000_000_000_123 + i * 1000 + 3 * j
        os.utime(path, ns=(ns, ns))
    po.save_run(work, quick, out, [arch])
    outputs = po.outputs(out, work, [arch])
    assert json.loads(marker.read_text()) == {'key': quick, 'outputs': outputs}
    for name in ('._detritus', 'prewarm.tsv', f'{arch}-prewarm-1.mtl4a'):
        write(out / name, b'ignored')
    note = reused()
    assert note and len(note) == 1
    if i % 7 == 0:
        marker.write_bytes(b'{')
    elif i % 7 == 1:
        key.unlink()
    elif i % 7 == 2:
        keys[i % len(keys)].unlink()
        # Missing .keys must fail even when run.key matches the new inventory.
        po.save_run(work, quick, out, [arch])
    elif i % 7 == 3:
        t = files[0].stat().st_mtime_ns + 1
        os.utime(files[0], ns=(t, t))
    elif i % 7 == 4:
        key.write_bytes(b'wrong key')
    elif i % 7 == 5:
        files[-1].write_bytes(b'new archive size')
    else:
        po.save_run(work, quick + ' other', out, [arch])
    assert reused() is None
    return [note, outputs]

def trial(i, folder):
    out, work = folder / 'out files', folder / 'work'
    out.mkdir()
    work.mkdir()
    arch = 'applegpu_g' + str(13 + i % 7) + 's'
    plain = image(i)
    src = write(folder / 'original.mtl4a', image(i, i % 2 != 0))
    initial = src.read_bytes()
    dst = src if i % 5 == 0 else folder / 'smaller.mtl4a'
    if i % 7 == 0:
        os.environ['DM_PSO_ARCH_TRIM'] = '0'
        assert not po.trim_archive(src, dst, 'macos')
        assert src.read_bytes() == initial and (src == dst or not dst.exists())
        del os.environ['DM_PSO_ARCH_TRIM']
    assert po.trim_archive(src, dst, 'macos'), i
    result = dst.read_bytes()
    assert len(result) < len(initial)
    if dst != src:
        assert src.read_bytes() == initial
        before = dst.stat().st_mtime_ns
        assert po.trim_archive(src, dst, 'macos') and dst.stat().st_mtime_ns == before
    # Corrupt inputs stay whole. A failed trim cannot replace a prior output.
    invalid = write(folder / 'cut.mtl4a', plain[:1 + i])
    keep = write(folder / 'previous.mtl4a', b'unchanged')
    os.utime(keep, ns=(1, 1))
    with contextlib.redirect_stdout(io.StringIO()):
        assert not po.trim_archive(invalid, keep, 'macos')
    assert keep.read_bytes() == b'unchanged'
    assert not keep.with_name(keep.name + '.tmp').exists()

    # Correct and wrapped __TEXT section offsets, then alternate limits
    # on pipeline counts, pre-metallib data and total piece size.
    p = write(work / 'head', plain)
    pos = po.pre_metallib_bytes(p)
    assert 0 < pos < len(plain) and po.macho_offsets_ok(p)
    bad = bytearray(plain)
    field = bad.index(b'__metallib') + 32
    struct.pack_into('<Q', bad, field, pos + (1 << 32))
    assert not po.macho_offsets_ok(write(work / 'bad', bad))
    pieces = [p] + [write(work / f'piece {j}', bytes([j]) * (1 + (j * 193 + i) % 631))
                    for j in range(1, 2 + i % 9)]
    counts = [(i + 11*j) % 19 + 1 for j in range(len(pieces))]
    po.PART_BYTES = len(plain) + (i % 3 - 1) * 137
    po.PART_OBJECT_BYTES = pos + (i % 5 - 1) * 157
    po.PART_PIPELINES = 5 + i % 32
    most = (i * 3) % 29 if i % 2 else 0
    groups = po.parts_of(pieces, counts, most)
    assert [p for group in groups for p in group] == pieces
    lengths = [len(group) for group in groups]

    n = 101 if i == 223 else 1 + i % 7
    tag = f'trim-{i:012x}' if i % 3 else ''
    record = po.parts_record(work, arch)
    text = po.parts_text(n, most, tag)
    if installed:
        po._store_parts(work, arch, n, most, tag, f'key-{i}')
        assert record.read_text() == text and (work / f'key.{arch}').read_text() == f'key-{i}\n'
    else:
        record.write_text(text)
    # An unchanged note keeps its original time, including CRLF migrations.
    note = out / 'archive.tsv'
    message = f'part\t{i}\n'
    note.write_bytes((message if i % 2 else message.replace('\n', '\r\n')).encode())
    os.utime(note, ns=(12345, 12345))
    prior = note.stat()
    po.write_changed(note, message)
    assert note.stat().st_mtime_ns == prior.st_mtime_ns
    po.write_changed(note, message + 'changed\n')
    assert note.read_text() == message + 'changed\n'
    names = [po.part_name(arch, j+1, n) for j in range(n)]
    files = [write(out / name, plain) for name in names]
    other = write(out / 'applegpu_other-part-01-of-02.mtl4a', b'other')
    def published():
        return po.published_parts(out, work, arch, most=most, trim=tag)
    assert published() == files
    run = reuse_result(i, out, work, arch, files, most, tag)
    if i % 4 == 0:
        files[i % n].unlink()
    elif i % 4 == 1:
        write(out / po.part_name(arch, 1, 2 if n == 1 else 1), plain)
    elif i % 4 == 2:
        record.write_text(po.parts_text(n, most, tag + 'x'))
    else:
        record.write_text(po.parts_text(n, most + 100, tag))
    assert not published()
    assert other.read_bytes() == b'other'

    old = 'applegpu_legacy'
    legacy = write(out / po.part_name(old, 1), plain if i % 6 else bad)
    reuse = po.published_parts(out, work, old, legacy_pipelines=counts[0])
    assert reuse in ([], [legacy])
    return [i, hashlib.sha256(result).hexdigest(), pos, lengths, record.name, text, names, bool(reuse), run]

for i in range(224):
    before = len(calls)
    with tempfile.TemporaryDirectory(dir=Path.cwd()) as td:
        print(json.dumps(trial(i, Path(td))))
    if installed:
        assert len(calls) > before, 'Rust archive command was not invoked'

if installed:
    # Batch mode must publish each valid archive and preserve unrelated
    # files, without an additional subprocess for each input or error.
    batch = Path('batch')
    batch.mkdir(exist_ok=True)
    good = [(write(batch / f'in{i}', image(i)), batch / f'out{i}') for i in range(32)]
    target = write(batch / 'target', b'unchanged')
    link = batch / 'link'
    link.symlink_to('target')
    before = len(calls)
    with contextlib.redirect_stdout(io.StringIO()):
        results = po._trim_archives([*good, (good[0][0], link)], 'macos')
    assert results == [True] * len(good) + [False] and len(calls) == before + 1
    assert all(0 < dst.stat().st_size < src.stat().st_size for src,dst in good)
    assert link.is_symlink() and target.read_bytes() == b'unchanged'
    published = [dst for _, dst in good]
    assert po.macho_offsets_ok(*published) and len(calls) == before + 2
    assert not po.macho_offsets_ok(*published, batch / 'absent')

    # A corrupt record must miss cheaply rather than trust an invalid count.
    out = Path('broken')
    out.mkdir(exist_ok=True)
    for invalid in ('', ' ', '-1', 'unreadable', '9999999999999999999999999'):
        po.parts_record(out, 'applegpu_g16s').write_text(invalid)
        assert not po.published_parts(out, out, 'applegpu_g16s')
"#;

fn trials(harness: &Harness, engine: &Path, mode: &str) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    // Both probes load the synthetic ArchiveTrim fixture from the pinned
    // checkout. Give the probe (fixture root, compiler root) in that order.
    let probe = format!("import sys\nsys.argv[1:] = [sys.argv[3], sys.argv[1]]\n{TRIALS}");
    let output = harness
        .command(scratch.path(), &probe, mode)?
        .arg(engine)
        .output()?;
    ensure!(
        output.status.success(),
        "Archive tests failed for {mode}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine, Xcode tools and installed Mac archive adapter"]
fn pso_archive() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine")
        .canonicalize()?;
    let expected = trials(&harness, &engine, "reference")?;
    let actual = trials(&harness, &engine, "installed")?;
    assert_eq!(expected.lines().count(), 224);
    assert_eq!(actual.lines().count(), 224);
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "Unexpected archive result");
    }
    println!("224 Mac archive trims, part layouts and reuse decisions matched the pinned tool");
    Ok(())
}
