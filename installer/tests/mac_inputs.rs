//! The Mac driver resolves the installed Rust packer without any extractor.
//! Exercise the real Rust input probe, stopping before each scanner would
//! inspect game data. All fixtures live under the temporary test home.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
import contextlib, io, os, sys
from pathlib import Path
from unittest.mock import Mock

root, home = Path(sys.argv[1]), Path.cwd()
manifest = set((root / '.engine-files').read_text().splitlines())
for name in ('dm/tools/nx_extract/Program.cs', 'dm/tools/nx_extract/nx_extract.csproj',
             'dm/tools/nx_extract_bin/nx_extract'):
    assert name not in manifest and not os.path.lexists(root / name), name
notice = 'dm/tools/nx_extract_bin/THIRD-PARTY-NOTICES.txt'
assert notice in manifest and (root / notice).stat().st_size

sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
assert d.find_repo(Path(d.__file__)) == root
for helper in ('NX_EXTRACT', 'find_nx_extract', 'package_reader', 'NszDecompressor',
               'extract', 'extract_html', 'nxb_extract', 'reuse_image', 'nx_extract_source_sha'):
    assert not hasattr(d, helper), helper
for removed in ('--keys', '-k'):
    with contextlib.redirect_stderr(io.StringIO()):
        try: d.parse_args([removed, 'unused'])
        except SystemExit as e: assert e.code == 2
        else: raise AssertionError(removed)

# Source trees or neighboring installations must not be selected when the
# expected installed packer or marker is missing.
foreign = home / 'other'
(foreign / 'scripts').mkdir(parents=True)
(foreign / '.engine-id').touch()
(foreign / 'dm/mac').mkdir(parents=True)
(foreign / 'dm/mac/feo-pack').touch()
try: d.find_repo(foreign / 'scripts/build_ipa_from_nsp.py')
except d.BuildError: pass
else: raise AssertionError('foreign runtime was accepted')

class AtScan(Exception): pass

d.apple_silicon = lambda: True
d.check_native_python = lambda: None
d.tool_env = lambda **kwargs: {}
d.ask = Mock(side_effect=AssertionError('unexpected prompt'))
d.say = lambda *args: None
d.PROG = Mock()
calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert Path(args[0]) == root / 'dm/mac/feo-pack', args[0]
        calls.append(args[1][1])
sys.addaudithook(audit)
for i in range(224):
    folder = home / f'case {i} ü'
    folder.mkdir()
    choice = i % 7
    selected, expected = folder, None
    if choice in (0, 1):
        package = folder / ('fixture.NUP' if i % 2 else 'fixture.nup')
        package.write_bytes(b'NUP\x01')
        (folder / '._ignore.nup').write_bytes(b'NUP')
        if choice == 0: selected = package
        expected = 'nup'
    elif choice in (2, 3):
        base = folder if choice == 2 else folder / 'base'
        (base / 'exefs').mkdir(parents=True)
        (base / 'exefs/main').write_bytes(b'main')
        (base / 'exefs/main.npdm').write_bytes(b'meta')
        (base / 'romfs').mkdir()
        expected = 'dump'
    elif choice == 4:
        part = folder / 'extract' / f'v{i * 65536}' / 'ExeFS'
        part.mkdir(parents=True)
        (part / 'main.npdm').write_bytes(b'meta')
        expected = 'existing_build'
    elif choice == 5:
        (folder / 'incomplete.nup').write_bytes(b'bad')
    before = sorted(folder.rglob('*'))
    scans = {}
    for kind in ('nup', 'dump', 'existing_build'):
        scans[kind] = Mock(side_effect=AtScan(kind))
        setattr(d, 'scan_' + kind, scans[kind])
    calls.clear()
    args = d.parse_args([str(selected), '--platform', 'mac' if i % 2 else 'mac-app'])
    try: d.main(args)
    except AtScan as e:
        assert expected and e.args == (expected,), (i,e)
        assert scans[expected].call_args.args[0] == ([package] if expected == 'nup' else folder)
    except d.BuildError as e:
        assert expected is None and 'unencrypted NUP' in str(e), (i,e)
        assert calls == ['existing-build'], calls
    else: raise AssertionError(i)
    assert calls.count('existing-build') == 1 and sorted(folder.rglob('*')) == before
# Exercise the bound seed hooks through legacy folder selection. Stop
# immediately before adoption reads any files or writes the new seed.
assert d.ROMFS_FROM == []
legacy, seed = home / 'legacy', home / 'seeds'
legacy.mkdir()
image = home / 'candidate ü.img'
image.write_bytes(b'fixture')
d.build_seed.adopt_legacy_work = Mock(side_effect=AtScan('seed'))
for images in ([], [home / 'missing.img', image, home / 'later.img']):
    options = ['--from-seed', '--title-id', '0000000000000010',
               '--work-dir', str(legacy), '--seed-cache-dir', str(seed)]
    for path in images: options.extend(['--romfs-from', str(path)])
    try: d.main(d.parse_args(options))
    except AtScan as e: assert e.args == ('seed',)
    else: raise AssertionError('expected seed adoption')
    assert d.ROMFS_FROM == images
    d.build_seed.adopt_legacy_work.assert_called_once_with(
        seed, '0000000000000010', legacy, app_path=None, img_path=image if images else None)
    d.build_seed.adopt_legacy_work.reset_mock()
assert image.read_bytes() == b'fixture'
d.ask.assert_not_called()
"#;

#[test]
#[ignore = "requires the installed Mac build driver"]
fn unencrypted_inputs_use_only_the_rust_packer() -> Result<()> {
    let h = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let scratch = tempfile::tempdir()?;
    let status = h.command(scratch.path(), PROBE, "installed")?.status()?;
    ensure!(status.success(), "Mac input routing failed");
    println!("224 Mac input routes and two seed refresh selections passed without the extractor");
    Ok(())
}
