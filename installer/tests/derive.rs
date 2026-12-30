//! Derive from synthetic registered and provisional profiles, then vary the
//! copied inputs, split inputs and generated tables independently.
mod support;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{fs, io::Seek, path::Path};
use support::Harness;

const CASES: usize = 48;
const STEPS: usize = 6;

fn fixture(work: &Path, i: usize) -> Result<Value> {
    let title = 0x0100_ffff_0000_0000_u64 + ((i as u64) << 12);
    let alias = title + 0x100000;
    let app = [None, Some(title), Some(alias), Some(alias)][i % 4];
    let dir = work.join(format!("profile ü {i}"));
    let source = dir.join(format!("source/{title:016X}"));
    let extraction = dir.join("extract");
    let exe = extraction.join("ExeFS");
    let rom = extraction.join("RomFS");
    for folder in [&source, &exe, &rom] {
        fs::create_dir_all(folder)?;
    }

    let bid = i as u128 + 0xab00;
    let registered = [bid, bid, bid + 1][i % 3];
    let display = ["1.2.0", "?", "1.2.1 b4"][i % 3];
    let info = if i.is_multiple_of(2) {
        "# Provisional profile\nmem_alias\t256\n"
    } else {
        "# Registered profile\n"
    };
    let target = [0, 30, 60][i % 3];
    let profile = format!(
        "{info}title_id\t{title:016X}\nprogram_id\t{title:016X}\nname\tTest {i} 雪\n\n\
         modules\tmain subsdk1 sdk\nfps_target\t{target}\nromfs_marker\tassets/start\n\
         build\tv0\t{display}\tmain={registered:032x}\nbuild\tv42\t2.0\tmain={:032x}\n\
         package\tv0\nshader_versions\tv0 v42\nshader_covers\tv0\n",
        bid + 2
    );
    fs::write(source.join("game.tsv"), profile)?;
    fs::write(source.join("shader_facts_manual.tsv"), "key\t{}\n")?;
    fs::write(source.join("pso_manifest.tsv"), "R\taa0100\nS\tvertex\n")?;
    for file in ["shader_map.tsv", "gl_capture.tsv", "vk_capture.tsv"] {
        fs::write(source.join(file), format!("# {file} {i}\n"))?;
    }
    let tables = match (i / 3) % 4 {
        0 => String::new(),
        1 => format!("FRAME_STEP = {{'{bid:032x}': 1}}"),
        2 => "FRAME_STEP = {'other': 1}".to_owned(),
        _ => "FRAME_STEP = {'other': 1}\nMATCH_FRAME_STEP = {'main': 2}".to_owned(),
    };
    // A patches module is data here. Derivation must never execute it.
    fs::write(
        source.join("patches.py"),
        format!("raise AssertionError()\n{tables}\n"),
    )?;

    let mut added = json!({});
    for (j, name) in ["main", "subsdk1", "sdk", "subsdk10", "subsdk2"]
        .iter()
        .enumerate()
    {
        if (j == 1 && i.is_multiple_of(2))
            || (j == 2 && i.is_multiple_of(7))
            || (j > 2 && i % 5 > 1)
        {
            continue;
        }
        if j > 2 {
            added[*name] = json!(format!("synthetic {j}"));
        }
        let mut data = [0u8; 0xa0];
        data[..4].copy_from_slice(b"NSO0");
        data[0x40..0x50].copy_from_slice(&(bid + j as u128).to_be_bytes());
        fs::write(exe.join(name), data)?;
    }
    if i % 3 != 1 {
        let mut data = [0u8; 0x98];
        data[..4].copy_from_slice(b"META");
        data[0x70] = 0x80;
        data[0x74] = 0x18;
        data[0x80..0x84].copy_from_slice(b"ACI0");
        data[0x90..].copy_from_slice(&(alias + 3).to_le_bytes());
        fs::write(exe.join("main.npdm"), data)?;
    }
    if i % 5 != 1 {
        let mut data = vec![0; 0x3070];
        let version: &[u8] = match i % 5 {
            0 => b"3.4.5 b7",
            2 => b" 9.0 ",
            3 => b"bad\xff",
            _ => b"",
        };
        data[0x3060..0x3060 + version.len()].copy_from_slice(version);
        fs::write(extraction.join("control.nacp"), data)?;
    }
    fs::create_dir(rom.join("assets"))?;
    if !i.is_multiple_of(5) {
        if i % 5 == 1 {
            fs::write(rom.join("assets/start"), b"a")?;
        }
        fs::write(rom.join("large"), b"largest")?;
        fs::write(rom.join("assets/tie"), b"largest")?;
    }
    Ok(json!({
        "dir": dir, "title": title, "app": app, "added": added,
        "ver": format!("v{}", i * 65536), "shader": (i / 4) % 2 == 1,
        "label": if i % 7 < 3 { "4.0.1" } else { "" }
    }))
}

// Execute both driver versions against the same inputs. Only the import
// survey is mocked, since the synthetic modules are headers without code.
const TRIALS: &str = r#"
import gzip, json, sys
from pathlib import Path

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as driver
import profile_guess, nacp, romfs_image
driver.pg, driver.nacp = profile_guess, nacp
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'

calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen' and len(args[1]) > 1 and args[1][1] == 'derive':
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls += 1
sys.addaudithook(audit)

def contents(directory):
    return {p.name:p.read_bytes() for p in directory.iterdir() if p.is_file()}

for i, spec in enumerate(json.load(sys.stdin)):
    work = Path(spec['dir']).resolve()
    src = work / 'source' / f"{spec['title']:016X}"
    app = spec['app']
    out = work / 'derived' / f"{app or spec['title']:016X}"
    ex = work / 'extract'
    driver.gamemod.HERE = src.parent
    driver.pg.main_modules = lambda exefs, mods: spec['added']
    if i % 8 == 3:
        romfs_image.pack(str(ex / 'RomFS'), str(ex / 'RomFS.img'))
        (ex / 'RomFS').rename(work / 'original folder')
    if app and app != spec['title'] and i % 3 != 0:
        other = src.parent / f'{app:016X}'
        other.mkdir()
        (other/'pso_manifest.tsv.gz').write_bytes(driver.gamemod.gzip_bytes('R\taa010000\nM\tnew\nM\tnew\n'))

    def derive(dest):
        profile = driver.gamemod.Game(src)
        return driver.derive_profile(profile, dest, spec['ver'], ex, ['main', 'subsdk1', 'sdk'],
                                     app, spec['shader'], nup_label=spec['label'])

    def compare(stage):
        messages = []
        driver.say = messages.append
        before, n = contents(src), calls
        display = derive(out)
        assert before == contents(src)
        if installed: assert calls == n + 1, (i, stage, 'Rust derivation not called')
        tables = {k:(gzip.decompress(v) if k.endswith('.gz') else v).decode()
                  for k,v in contents(out).items()}
        keys = [f(out).read_text() for f in (driver.derived_key, driver.derived_split_key)]
        print(json.dumps([i, stage, display, tables, keys, [m.replace(str(out), 'output') for m in messages]], sort_keys=True))

    compare('initial')
    game = out/'game.tsv'
    with game.open('a') as f: f.write('# heap check\nmem_used\t128\n')
    for table in driver.DERIVED_SHADER_TABLES | {'gl_capture.tsv'}:
        (out/table).write_text('generated\n')
    (out/'extra.tsv').write_text('extra\n')
    stamp = game.stat()
    compare('warm')
    assert (stamp.st_ino, stamp.st_mtime_ns) == (game.stat().st_ino, game.stat().st_mtime_ns)
    (src/'README.md').write_text(f'refreshed {i}\n')
    compare('copied input')
    (src/'shader_facts_manual.tsv').write_text('changed\n')
    compare('split input')
    with game.open('a') as f: f.write('name\tedited\n')
    compare('changed profile')
    (out/'shader_map.tsv').write_text('generated\n')
    driver.derived_split_key(out).unlink()
    (src/'README.md').unlink()
    compare('missing split key')

    if installed and i == 0:
        def reject(path):
            try: derive(path)
            except driver.BuildError: return
            raise AssertionError(f'accepted {path}')
        before = contents(src)
        for path in (src, src.parent, src/'nested', ex, ex/'nested'):
            reject(path)
            assert contents(src) == before and (ex/'ExeFS/main').is_file()
        link = work/'symlink'
        link.symlink_to(src, target_is_directory=True)
        reject(link)
        unknown = work/'unrelated'
        unknown.mkdir()
        (unknown/'keep').write_bytes(b'untouched')
        reject(unknown)
        assert contents(unknown) == {'keep': b'untouched'}
        published = contents(out)
        (src/'linked.tsv').symlink_to(game)
        reject(out)
        assert link.is_symlink() and (src/'linked.tsv').is_symlink()
        assert contents(out) == published
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let mut cases = tempfile::tempfile()?;
    let plans = (0..CASES)
        .map(|i| fixture(work.path(), i))
        .collect::<Result<Vec<_>>>()?;
    serde_json::to_writer(&mut cases, &plans)?;
    cases.rewind()?;
    let result = harness
        .command(work.path(), TRIALS, mode)?
        .stdin(cases)
        .output()?;
    ensure!(
        result.status.success(),
        "{mode} profile derivation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust profile derivation"]
fn derive() -> Result<()> {
    let harness = Harness::load(&[])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == CASES * STEPS && actual.lines().count() == CASES * STEPS,
        "Incomplete derivation comparison"
    );
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Profile derivation differs at trial {}", i + 1);
    }
    println!(
        "{} derived profiles and cache transitions matched the pinned driver",
        CASES * STEPS
    );
    Ok(())
}
