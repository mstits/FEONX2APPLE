//! Exercise the standalone dump CLI and the driver's selected-version path.
//! File contents, messages, failures and reuse are compared independently.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, io, json, shutil, struct, sys
from pathlib import Path
from unittest.mock import patch
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as driver
d = driver.pack_dump
assert Path(d.__file__) == root / 'scripts/pack_dump.py'
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = []
def audit(event, args):
    if event == 'subprocess.Popen' and installed:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.append(args[1][1])
sys.addaudithook(audit)

def put(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)

def fixture(src, app, tag):
    offset = 0x80 + (seed % 7) * 8
    header = bytearray(offset + 0x20)
    header[0:4], header[0x20:0x24] = b'META', b'ACI0'
    struct.pack_into('<II', header, 0x70, offset, 0x20)
    header[offset:offset + 4] = b'ACI0'
    struct.pack_into('<Q', header, offset + 0x10, app)
    put(src / 'exefs/main.npdm', header)
    put(src / 'exefs/main', bytes([tag, seed]))
    put(src / 'exefs/.listing', b'ignored')
    put(src / 'romfs/dir/same', bytes([seed]) * tag)
    put(src / f'romfs/dir/{tag}', bytes([tag]))
    if seed % 3: put(src / 'control.nacp', b'loose')
    if seed % 5: put(src / 'icon.jpg', b'jpeg')
    if seed % 4:
        put(src / 'control/icon_Z.dat', b'unknown')
        put(src / 'control/icon_BritishEnglish.dat', b'gb')
        put(src / 'control/icon_BrazilianPortuguese.dat', b'br')
        put(src / 'control/Acd_1/icon_Japanese.dat', b'jp')
    if seed % 7:
        meta = bytearray(0x4000)
        struct.pack_into('<QQ', meta, 0x3070, aoc, owner)
        put(src / 'control/control.nacp', meta)
        put(src / 'control/Acd_1/control.nacp', meta + b'edition')

def tree(folder):
    entries = {}
    for p in sorted(folder.rglob('*')):
        if not p.is_file(): continue
        if p.name.endswith('.inputs.json'):
            stamp = json.loads(p.read_bytes())
            assert isinstance(stamp['source'], str) and isinstance(stamp['image'], list)
            value = 'stamp'
        else: value = hashlib.sha256(p.read_bytes()).hexdigest()
        entries[str(p.relative_to(folder))] = value
    return entries

def probe(fn, *args):
    try: return fn(*args)
    except (driver.BuildError, d.Error) as exc: return ['failed', str(exc)]

def cli(folder, work, version):
    args = ['pack_dump.py', str(folder)]
    if work: args += ['--work-dir', str(work)]
    if version is not None: args += ['--version', str(version)]
    stdout = io.StringIO()
    error = None
    with patch.object(sys, 'argv', args), contextlib.redirect_stdout(stdout):
        try: d.main()
        except SystemExit as exc: error = str(exc)
    output = tree(work) if work else [tree(p) for p in sorted(folder.glob('*_build'))]
    return stdout.getvalue(), error, output

for seed in range(224):
    case = seed % 28
    calls.clear()
    home = Path(f'case {seed} β')
    folder = home / 'input'
    owner = 0x010000F000000000 + (seed << 16)
    app = owner + (seed % 7)
    edition = app + (3 << 56)
    aoc = owner + (0x6000 if seed % 7 and seed % 3 else 0x1000)
    base = folder if case in (1, 18) else folder / 'base'
    latest = 3000 + seed
    newer = folder / f'updates/{latest}'
    older = folder / 'updates/007'
    if case not in (3, 4): fixture(base, app, 1)
    fixture(newer, edition if case % 3 == 0 and case != 3 else app, 2)
    if case % 2: fixture(older, app, 3)
    if case == 2: shutil.rmtree(base / 'romfs')
    if case == 5: shutil.rmtree(newer / 'exefs')
    if case == 6: (newer / 'exefs/main').unlink()
    if case == 7: put(newer / 'exefs/main.npdm', b'META')
    if case == 8: fixture(newer, app + 1, 7)
    if case == 9: fixture(base, app | 0x800, 9)
    if case == 10: shutil.rmtree(newer / 'romfs')
    if case == 11: put(base / 'exefs/main.npdm', bytes(0x90))
    if case == 12: put(newer / 'exefs/main.npdm', b'META' + bytes(0x7c))
    if case == 13: fixture(older, app + 2, 4)
    if case == 14: fixture(folder / 'updates/0', app, 6)
    if case == 15: shutil.rmtree(folder / 'updates')
    if case == 16: shutil.rmtree(older if older.exists() else newer)
    if case == 17: shutil.rmtree(older / 'exefs')
    if case in (22, 23, 24):
        fixture(folder / 'game_switch1', owner, 4)
        fixture(folder / 'game_switch2', owner + (3 << 56) + (0 if case == 23 else 5), 5)
        if case == 24: put(folder / 'game_switch2/exefs/main.npdm', b'broken')
    if case == 25: shutil.rmtree(folder / 'updates'); shutil.rmtree(base / 'romfs')
    if case == 26: put(folder / 'dlc/wrong/romfs/data', b'bad')
    if case == 27: put(folder / f'dlc/{aoc + 2001:016x}/romfs/data', b'bad')
    if case in (18, 19, 20, 21):
        sub = folder / f'dlc/{aoc + 1:016x}'
        if case == 19: sub.mkdir(parents=True)
        else: put(sub / ('romfs' if case == 18 else '0/romfs') / 'item', b'one')
        if case == 20: put(sub / '1/romfs/item', b'two')

    version = {4:0, 5:latest, 12:latest, 15:99, 16:-3, 17:7}.get(case)
    if version is None and seed >= 112: version = (None, 0, 7, latest)[(seed // 28) % 4]
    package = '' if version is None else f'v{version}'
    answer = [d.is_dump(folder), d.base_of(folder), d.programs(folder), sorted(d.updates(folder).items())]
    if not answer[2]: answer.append(probe(driver.scan_dump, folder, None, package))
    before = len(calls)
    answer.append(cli(folder, home / 'custom' if seed % 2 else None, version))
    if installed: assert calls[before:] == ['dump-pack'], calls

    # A second independent path exercises the API used for layered editions,
    # unsorted sibling programs, and ordered DLC packs including edge indices.
    src, lower = home / 'selected', home / 'under'
    fixture(src, edition if seed % 2 else app, 6)
    put(lower / 'dir/lower', b'under')
    put(lower / 'dir/same', b'old')
    out = home / 'version'
    pid = edition if seed % 2 else app
    answer.append(d.control_sources(src))
    answer.append(d.version_program_id(src, app))
    answer.append(d.layered_size(lower, src / 'romfs'))
    if seed % 8 == 0:
        d.copy_control(src, out)
        answer.append(tree(out))
        put(out / 'extract.key', b'old')
        (out / 'html.key').write_text('marker')
        put(out / 'html/html1/page.bin', b'old')
        (out / 'romfs.layered').mkdir()
    sibs = {4095: lower, 0: src / 'romfs'} if seed % 3 == 1 else {}
    under = lower if seed % 3 == 2 else None
    messages = []
    before = len(calls)
    d.pack_version(src, pid, out, messages.append, under, sibs)
    if installed: assert calls[before:] == ['dump-pack', 'dump-pack'], calls
    if seed % 6 == 0:
        inode = (out / 'RomFS.img').stat().st_ino
        d.pack_version(src, pid, out, messages.append, under, sibs)
        assert inode == (out / 'RomFS.img').stat().st_ino
    assert not any((out / p).exists() for p in ('html','html.key','romfs.layered','extract.key'))
    addon = home / 'aoc'
    supplied = aoc if seed % 2 else None
    first = supplied or owner + 0x1000
    dlc = {first + 2000:lower, first + 1:src / 'romfs'} if seed % 4 else {}
    before = len(calls)
    d.pack_dlc(app, dlc, addon, messages.append, aoc_base=supplied)
    if installed: assert calls[before:] == ['dump-pack'], calls
    answer.extend([messages, tree(out), tree(addon)])
    if installed: assert all(op == 'dump-pack' for op in calls)
    print(json.dumps(answer, default=str, sort_keys=True).replace(str(Path.cwd()), '<work>'))
    shutil.rmtree(home)
"#;

fn collect(h: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = h.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} dump probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac build driver"]
fn dump_pack() -> Result<()> {
    let h = Harness::load(&[(".feo-dump", "scripts/pack_dump.py")])?;
    let expected = collect(&h, "reference")?;
    let actual = collect(&h, "installed")?;
    ensure!(
        expected.lines().count() == 224 && actual.lines().count() == 224,
        "Incomplete dump comparison"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(a, b, "Dump case {i} diverged");
    }
    println!("224 synthetic folder selections, CLI runs, version and DLC packs matched");
    Ok(())
}
