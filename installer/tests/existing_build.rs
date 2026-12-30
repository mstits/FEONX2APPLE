//! Compare Mac input discovery against the pinned driver's decisions.
//! All fixtures are inert. No module is ever rewritten, executed or copied.
mod support;
use anyhow::{Result, ensure};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};
use support::Harness;

const CASES: usize = 256;
const ID: u64 = 0x0100_abcd_0000_0000;

fn put(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, bytes)?;
    Ok(())
}

fn npdm(id: u64) -> [u8; 160] {
    let mut data = [0; 160];
    data[..4].copy_from_slice(b"META");
    data[12] = 1;
    data[112] = 128;
    data[116] = 32;
    data[128..132].copy_from_slice(b"ACI0");
    data[144..152].copy_from_slice(&id.to_le_bytes());
    data
}

// One payload byte and two 24-byte entries, the root and its child.
fn image() -> [u8; 82] {
    let mut data = [0; 82];
    data[..8].copy_from_slice(b"DMROMFS1");
    data[8] = 33;
    data[16] = 49;
    data[24] = 2;
    data[32] = 42;
    data[33] = 1;
    data[41] = 1;
    data[57] = 32;
    data[65] = 1;
    data[77] = 1;
    data[79] = 1;
    data[81] = b'x';
    data
}

// A shader trailer follows the base image at a 16 KiB boundary.
fn with_trailer(valid: bool) -> Vec<u8> {
    let mut bytes = image().to_vec();
    let mut footer = [0; 64];
    footer[..8].copy_from_slice(b"DMMSLTR1");
    footer[8] = 1;
    footer[12] = if valid { 3 } else { 4 };
    footer[16..24].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
    footer[24..32].copy_from_slice(&16384_u64.to_le_bytes());
    footer[32] = 32;
    bytes.resize(16384 + 32, 0);
    bytes.extend_from_slice(&footer);
    bytes
}

fn version(root: &Path, number: &str, id: u64) -> Result<PathBuf> {
    let path = root.join("extract").join(format!("v{number}"));
    put(&path, "ExeFS/main.npdm", &npdm(id))?;
    put(&path, "ExeFS/main", b"synthetic")?;
    put(&path, "RomFS.img", &image())?;
    Ok(path)
}

fn layout(root: &Path, seed: usize) -> Result<()> {
    let id = ID + ((seed as u64) << 12);
    let current = version(root, &(seed + 20).to_string(), id)?;
    fs::create_dir_all(root.join("extract/v01"))?;
    fs::create_dir_all(root.join("extract/v3.tmp"))?;
    put(root, "extract/v8", b"not a directory")?;
    match seed % 16 {
        0..=2 => {
            for number in ["10", "2", "0", "18446744073709551616"] {
                version(root, number, id)?;
            }
        }
        3 => {
            version(root, "0", id + 4096)?;
        }
        4 => fs::remove_file(current.join("ExeFS/main"))?,
        5 => fs::remove_file(current.join("ExeFS/main.npdm"))?,
        6 => fs::remove_file(current.join("RomFS.img"))?,
        7 => put(&current, "ExeFS/main.npdm", b"META")?,
        8 => put(&current, "ExeFS/main.npdm", &npdm(id)[..151])?,
        9 => put(&current, "romfs_programs/2.IMG", b"invalid sibling")?,
        10 => {
            put(&current, "romfs_programs/2.img", &image())?;
            put(
                &current,
                "RomFS.img",
                &with_trailer((seed / 16).is_multiple_of(2)),
            )?;
        }
        11 => put(&current, "romfs_programs/._3.img", b"ignored")?,
        12 => {
            let mut invalid = image();
            let (offset, value) = [
                (8, 1),
                (24, 0),
                (33, 0),
                (57, 1),
                (65, 2),
                (79, 3),
                (80, 2),
                (81, b'.'),
                (81, b'/'),
                (81, b'\\'),
            ][(seed / 16) % 10];
            invalid[offset] = value;
            put(&current, "RomFS.img", &invalid)?;
        }
        13 => put(&current, "RomFS.img", &image()[..seed / 16])?,
        14 => fs::rename(&current, root.join("extract/v-3"))?,
        _ => fs::rename(root.join("extract"), root.join("old"))?,
    }

    match (seed / 16 + seed) % 8 {
        0 => {
            put(root, "exefs/main.npdm", &npdm(id))?;
            fs::create_dir_all(root.join("romfs"))?;
        }
        1 => {
            put(root, "base/exefs/main.npdm", &npdm(id))?;
            fs::create_dir_all(root.join("updates/0002/romfs"))?;
        }
        2 => {
            put(root, "updates/9/exefs/main.npdm", &npdm(id))?;
            fs::create_dir_all(root.join("updates/9/romfs"))?;
        }
        3 | 4 => {
            for (program, index) in [("game_switch1", 0), ("game_switch2", (seed % 2) as u64)] {
                let path = root.join(program);
                put(&path, "exefs/main.npdm", &npdm(id + index))?;
                fs::create_dir_all(path.join("romfs"))?;
            }
        }
        5 => put(root, "base/exefs/main.npdm", &npdm(id))?,
        6 => fs::create_dir_all(root.join("updates/bad/romfs"))?,
        _ => {}
    }
    put(root, "._skip.NSP", b"ignored")?;
    put(root, "._skip.nup", b"NUP")?;
    fs::create_dir_all(root.join("not-file.nup"))?;
    let direct = if seed.is_multiple_of(3) {
        b"NU".as_slice()
    } else {
        b"NUP"
    };
    put(root, "direct.bin", direct)?;
    if !seed.is_multiple_of(3) {
        put(root, "z.NuP", b"NUP")?;
        put(root, "a.extra.nup", b"NUP sample")?;
        put(root, "bad.nup", b"nup")?;
    }
    if seed.is_multiple_of(5) {
        put(root, ["a.NSP", "b.xCi", "c.NsZ", "d.XCZ"][seed % 4], b"")?;
    }
    Ok(())
}

const TRIALS: &str = r#"
import json, sys
from pathlib import Path

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as driver
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'

calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] == 'existing-build'
        calls.append(args[1][2])
sys.addaudithook(audit)

def discovery(path):
    if installed:
        before = len(calls)
        result = driver._feo_inputs(path)
        assert calls[before:] == ['probe']
        return result
    nups = driver.nup_files(path)
    kind = 'nup' if nups else 'folder' if driver.dump_folder(path) else None
    return nups, kind, False if kind else driver.existing_build_folder(path)

def scan(path, want):
    app, family = driver.scan_existing_build(path, want)
    assert set(family) == {'base', 'updates', 'dlc', 'extracted'}
    assert family['base'] is None and family['dlc'] == [] and family['extracted'] is True
    assert all(type(v) is int and isinstance(p,Path) for v,p in family['updates'])
    return app, family, list(driver.nsp_versions(family).items())

def call(fn, *args):
    try:
        return fn(*args)
    except driver.BuildError as e:
        # Include failure category while omitting OS-specific error details.
        for reason in ('no ExeFS/main', 'no valid RomFS.img', 'invalid sibling RomFS image',
                       'not an NPDM', 'no ACI0 section', 'different title IDs',
                       'no extract/v*', 'no game ', 'not a folder or a NUP file'):
            if reason in str(e): return ['error', reason]
        raise

for i, path in enumerate(sorted(Path('cases').iterdir())):
    if (i + i // 16) % 2: path = path.absolute()
    tid = int(sys.argv[3]) + (i << 12)
    want = [None,tid,tid + 1][i % 3]
    values = [driver.existing_build_folder(path), driver.dump_folder(path), driver.nup_files(path),
              discovery(path), call(driver.nup_files, path / 'direct.bin'),
              call(discovery, path / 'direct.bin'), call(scan, path, want)]
    print(json.dumps([i, values], sort_keys=True, default=str))

if installed:
    assert set(calls) >= {'probe', 'looks', 'folder', 'nups', 'scan'}
    for path in Path('unsafe').iterdir():
        try: scan(path, None)
        except driver.BuildError: continue
        raise AssertionError(f'accepted symlink in {path}')
"#;

fn trials(harness: &Harness, mode: &str, work: &Path) -> Result<String> {
    let out = harness
        .command(work, TRIALS, mode)?
        .arg(ID.to_string())
        .output()?;
    ensure!(
        out.status.success(),
        "{mode} discovery trials failed after {} layouts: {}",
        out.stdout.split(|b| *b == b'\n').count() - 1,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires pinned engine and installed Rust existing-build scanner"]
fn existing_build() -> Result<()> {
    let harness = Harness::load(&[])?;
    let temp = tempfile::tempdir()?;
    let work = temp.path().canonicalize()?;
    for i in 0..CASES {
        layout(&work.join(format!("cases/build ü {i:03}")), i)?;
    }
    let safe = work.join("safe");
    version(&safe, "0", ID)?;
    fs::create_dir(work.join("unsafe"))?;
    symlink(&safe, work.join("unsafe/root"))?;
    for (i, name) in [
        "extract",
        "extract/v0",
        "extract/v0/ExeFS",
        "extract/v0/ExeFS/main.npdm",
        "extract/v0/RomFS.img",
    ]
    .iter()
    .enumerate()
    {
        let dir = work.join(format!("unsafe/{i}"));
        version(&dir, "0", ID)?;
        fs::rename(dir.join(name), dir.join("old"))?;
        symlink(safe.join(name), dir.join(name))?;
    }
    let expected = trials(&harness, "reference", &work)?;
    let actual = trials(&harness, "installed", &work)?;
    assert_eq!(expected.lines().count(), CASES);
    assert_eq!(actual.lines().count(), CASES);
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "Build layout differs from pinned driver");
    }
    println!("{CASES} mixed input layouts matched, including version order and damaged images");
    Ok(())
}
