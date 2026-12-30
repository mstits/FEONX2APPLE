//! Compare app metadata with the original Mac driver, including update-only
//! builds, secondary editions and old bundle icons. No title inputs are used.
mod support;
use anyhow::{Result, ensure};
use std::{fs, path::Path};
use support::Harness;

const TRIALS: usize = 256;
const EDITIONS: usize = 32;

fn control(path: &Path, title: &[u8], slot: usize, display: &[u8], len: usize) -> Result<()> {
    let mut data = [0u8; 0x4000];
    let start = slot * 0x300;
    data[start..start + title.len()].copy_from_slice(title);
    data[0x3060..0x3060 + display.len()].copy_from_slice(display);
    fs::write(path.join("control.nacp"), &data[..len])?;
    Ok(())
}

fn fixtures(work: &Path) -> Result<()> {
    // Include embedded NULs, short reads and version strings with suffixes.
    let versions: [&[u8]; 16] = [
        b"",
        b"0",
        b"1.0",
        b"2.3.4 rev 6",
        b"5.6.7.8",
        b"v14",
        b" 5.0",
        b"3.\xff",
        b"6\0.1",
        b"00.03.001",
        b"7..9",
        b"2.3.",
        b"1234567890123456",
        b"?",
        b"",
        b"4.123",
    ];
    for i in 0..EDITIONS {
        let first = 0x0100_aabb_cc00_0000_u64 + ((i as u64) << 12);
        let second = first + (3 << 56) + (i as u64 + 1);
        for (name, id) in [("game_switch1", first), ("game_switch2", second)] {
            let path = work.join(i.to_string()).join("input").join(name);
            fs::create_dir_all(path.join("exefs"))?;
            fs::create_dir(path.join("romfs"))?;
            fs::create_dir_all(path.join("control/Acd_1"))?;
            let mut header = [0_u8; 0x98];
            header[..4].copy_from_slice(b"META");
            header[0x70..0x74].copy_from_slice(&0x80_u32.to_le_bytes());
            header[0x74..0x78].copy_from_slice(&0x18_u32.to_le_bytes());
            header[0x80..0x84].copy_from_slice(b"ACI0");
            header[0x90..].copy_from_slice(&id.to_le_bytes());
            fs::write(path.join("exefs/main.npdm"), header)?;
            fs::write(path.join("id"), format!("{id:016X}"))?;
            fs::write(path.join("control.nacp"), format!("loose-{id}"))?;
            fs::write(path.join("icon.jpg"), format!("loose-icon-{id}"))?;
        }
    }
    for i in 0..TRIALS {
        let dir = work.join(i.to_string());
        let game = dir.join("packed ü");
        let base = dir.join("base");
        let edition = dir.join("edition");
        for path in [game.join("ExeFS"), base.clone(), edition.clone()] {
            fs::create_dir_all(path)?;
        }
        let (v, b) = (i / 16, i % 16);
        let name: &[u8] = match b % 5 {
            0 => b"",
            1 => b"broken\xff",
            2 => b"line\nbreak",
            3 => "Édition / Blue".as_bytes(),
            _ => b"Valid\0noise",
        };
        if v != 14 {
            let len = match v {
                0 => 0x2ff,
                15 => 0x3063,
                _ => 0x4000,
            };
            control(&game, name, b, versions[v], len)?;
        }
        if i % 3 != 0 {
            control(&base, b"Base", 0, b"8.7.6", 0x4000)?;
        }
        if i % 7 == 0 {
            control(&edition, "Lake : 雪".as_bytes(), 2, b"9.0", 0x4000)?;
        }
        if b % 4 != 0 {
            let mut main = [0u8; 0x50];
            main[0x40..].fill(i as u8);
            let end = if b % 4 == 2 { 0x44 } else { 0x50 };
            fs::write(game.join("ExeFS/main"), &main[..end])?;
        }
        for (bit, path) in [edition, game, base].into_iter().enumerate() {
            if i & (1 << bit) != 0 {
                fs::write(path.join("icon.jpg"), [i as u8])?;
            }
        }
    }
    Ok(())
}

// Import each driver in a fresh process. Only the NUP version I/O and sips
// conversion are simulated. The version lookup records whether it was needed.
const PROBE: &str = r#"
import json, plistlib, shutil, struct, sys, textwrap, zlib
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(root / 'scripts'), str(root / 'dm/tools')]
import build_ipa_from_nsp as d, nacp
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
d.nacp = nacp
calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.append(args[1][1])
sys.addaudithook(audit)
if installed:
    d.pack_nup.package_version = lambda p: nacp.version_data(p.meta()[d.pack_nup.T_NACP])
else:
    # Execute the pinned Mac selection block, without running a build.
    source = Path(d.__file__).read_text()
    start = source.index('    if mac_pack and picks[pkg_ver][1] is not None')
    end = source.index('    disposable_work = cleanable_build_folder(', start)
    select = compile(textwrap.dedent(source[start:end]), d.__file__, 'exec')

for i in range(int(sys.argv[3])):
    folder = Path(str(i))
    game, base = folder / 'packed ü', folder / 'base'
    edition = None if i % 5 == 0 else folder / 'edition'
    if i % 11 == 0:
        # Newer title blocks use raw deflate and can contain 32 entries.
        titles = bytearray(0x6000)
        offset = (i % 32) * 0x300
        titles[offset:offset+6] = b'Packed'
        compressed = zlib.compress(titles, wbits=-15)
        with (game / 'control.nacp').open('r+b' if (game / 'control.nacp').exists() else 'wb') as f:
            f.write(struct.pack('<H', len(compressed)) + compressed)
    bid = f'{i:02x}' * (4 if i % 4 == 2 else 16)
    display = ['','?','007','2.4','2.3.0','2.1rc','v0','3.1.1.5'][(i + i//16) % 8]
    rows = {'v0': {'main':bid, 'display':'?'},
            'v1': {'main':bid if i % 3 else 'mismatch', 'display':display}}
    if i % 5 == 1: rows['v2'] = {'main':bid,'display':'6.2.3'}
    g = SimpleNamespace(builds=lambda:rows)
    pkg = 'v1' if i % 6 else 'missing'
    label = '9.8.7' if i % 3 else ''
    update = i % 5 in (1, 2)
    seed = ('7.1' if i % 2 else '') if i % 5 == 3 else None
    reads = []
    def meta():
        reads.append(True)
        return {d.pack_nup.T_NACP: bytes(0x3060) + (b'3.6' if i%2 else b'?')}
    nup = SimpleNamespace(meta=meta) if i%4 < 2 else None
    given = folder / 'explicit.png' if i & 8 else None
    spare = folder / 'spare.png' if i & 16 else None
    dirs = ([edition] if edition else []) + [game, base]
    name = d.extracted_app_name('Chosen' if i%13==0 else '', 'Config' if i%17==0 else '',
                                game, base, 'Profile' if i%2 else '', edition)
    app = ['-.-', ' Lake:/Stone. ', 'A ／ B', name][i%4]
    direct = (d.registered_display(g,game), d.app_display_version(g,game,base,update),
              d.app_version_of(game,base,g,pkg,label,nup_base=nup),
              d.mac_app_name(app), d.app_icon(given,spare,*dirs))
    direct_reads = len(reads)
    reads.clear()
    calls.clear()
    if installed:
        batch = d._feo_app_meta(g,game,base,pkg,app,given,spare,edition,
            update=update,seed=seed,nup_label=label,nup_base=nup if not update and seed is None else None)
        assert calls == ['nacp-meta'], (i,calls)
    else:
        args = dict(mac_pack=True, pkg_ver=pkg, picks={pkg:(None,True if update else None)},
                    existing=False, game=game, base=base, g=g, nup=nup, fam={'base':nup}, nup_label=label,
                    from_seed_arg=seed, seed_meta={'app_version':seed}, out_file=None, out_home=folder,
                    app_name=app, shadowed=False, edition=edition, user_icon=given, spare_icon=spare,
                    args=SimpleNamespace(in_programs=None), work=folder)
        exec(select, vars(d), args)
        batch = args['app_version'],args['out_ipa'].stem,args['icon'],args['stand_in']
    assert batch[2] is None or isinstance(batch[2],Path)
    print(json.dumps([i,name,direct,direct_reads,batch,len(reads)],default=str))

# Both XML and binary property lists. Record which resource would be
# converted, without calling the system image converter on test data.
for i in range(int(sys.argv[4])):
    work = Path(str(i))
    out = work / 'Existing.app'
    res = out / 'Contents/Resources'
    res.mkdir(parents=True)
    key = ['Icon','Icon.icns','Icon.png','../escape','absent','',42,'Blue ü'][i%8]
    info = plistlib.dumps({'CFBundleIconFile':key},
                        fmt=plistlib.FMT_BINARY if i%16>=8 else plistlib.FMT_XML)
    (res.parent / 'Info.plist').write_bytes(b'broken' if i==31 else info)
    for filename in ['Icon.icns','Icon.png','Blue ü.icns'] + (['Icon'] if i>=16 else []):
        (res / filename).touch()
    (res.parent / 'escape').touch()
    converted = []
    def sips(args, **kwargs):
        assert args[:4] == ['sips','-s','format','png']
        converted.append(str(args[4]))
        if i%7 == 0: return SimpleNamespace(returncode=1)
        Path(args[-1]).touch()
        return SimpleNamespace(returncode=0)
    with patch.object(d.subprocess, 'run', sips):
        icon = d.kept_icon(out,work)
    print(json.dumps([i,converted,icon],default=str))

# Rebuild the same edition after progressively removing preferred metadata,
# including the final image. A reused work folder must not leak stale icons.
if not installed: d.pack_dump.clone = shutil.copyfile
for i in range(int(sys.argv[4])):
    work = Path(str(i))
    src = work / 'input'
    old, new = src / 'game_switch1', src / 'game_switch2'
    primary = int((old / 'id').read_text(),16)
    target = int((new / 'id').read_text(),16)
    profile = {'programs': f'2={target+1:016X} 0={primary:016X} 1={target:016X}'}
    def selected():
        folder = d.edition_control(work, primary, {}, src, profile)
        if folder is None: return None
        assert folder == work / 'edition_control'
        return [(p.name,p.read_text()) for p in sorted(folder.iterdir()) if p.is_file()]
    control = new / 'control'
    special = control / 'Acd_1'
    files = [special / 'control.nacp', special / 'icon_AmericanEnglish.dat',
             control / 'control.nacp', control / 'icon_Japanese.dat',
             new / 'icon.jpg', new / 'control.nacp']
    for f in files[:4]: f.write_text(f'{i}/{f.relative_to(new)}')
    print(json.dumps([i,'first',selected()]))
    for f in files:
        f.unlink()
        print(json.dumps([i,str(f),selected()]))
    # The smallest matching sibling index wins, independent of insertion order.
    seen = []
    def sibling(n, index):
        seen.append(index)
        return None,None
    siblings = {i+4:(target,None,None), 1:(target+1,None,None), i+2:(target,None,None)}
    nup = SimpleNamespace(siblings=siblings, packages=[])
    with patch.object(d.pack_nup, 'sibling_package', sibling):
        assert d.edition_control(work, primary, {'nup': nup}, g=profile) is None
    assert seen == [i+2]
    print(json.dumps([i,'sibling',seen]))

    # The Mac adapter replaces only its own regular files. Upstream clears
    # the entire folder, so this last check intentionally runs on Rust only.
    if installed:
        protected = work / 'user-data'
        protected.write_text('keep')
        out = work / 'edition_control'
        out.mkdir(exist_ok=True)
        unexpected = out / ('icon.jpg' if i%2 else 'notes')
        if i%2: unexpected.symlink_to('../user-data')
        else: unexpected.write_text('keep')
        try: selected()
        except d.BuildError: pass
        else: raise AssertionError('overwrote unexpected edition file')
        assert protected.read_text() == unexpected.read_text() == 'keep'

"#;

fn probe(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    fixtures(work.path())?;
    let out = harness
        .command(work.path(), PROBE, mode)?
        .arg(TRIALS.to_string())
        .arg(EDITIONS.to_string())
        .output()?;
    ensure!(
        out.status.success(),
        "{mode} metadata probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust app metadata adapter"]
fn nacp_meta() -> Result<()> {
    let harness = Harness::load(&[])?;
    let expected = probe(&harness, "reference")?;
    let actual = probe(&harness, "installed")?;
    assert_eq!(expected.lines().count(), TRIALS + EDITIONS * 9);
    assert_eq!(actual.lines().count(), TRIALS + EDITIONS * 9);
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "App metadata differs from the pinned driver");
    }
    println!(
        "{TRIALS} Mac app metadata decisions, {EDITIONS} icon recoveries and {} edition choices matched the pinned driver",
        EDITIONS * 8
    );
    Ok(())
}
