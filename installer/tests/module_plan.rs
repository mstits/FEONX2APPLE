//! Exercise the installed module planner with synthetic headers and inert
//! metadata files. Neither side invokes a rewriter or executes guest code.
mod support;
use anyhow::{Result, ensure};
use std::{fmt::Write, fs, path::Path};
use support::Harness;

const CASES: usize = 208;

fn hex(bytes: &[u8]) -> Result<String> {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(out, "{byte:02x}")?;
    }
    Ok(out)
}

fn fixture(dir: &Path, i: usize) -> Result<()> {
    let ex = dir.join("ExeFS");
    fs::create_dir_all(&ex)?;
    let mut ids = vec![];
    for (k, module) in ["main", "subsdk10", "subsdk2", "sdk", "subsdk0"]
        .into_iter()
        .enumerate()
    {
        let id = (i as u128 + 1) * 32 + k as u128;
        let mut header = vec![0; 0x40];
        header[..4].copy_from_slice(b"NSO0");
        header.extend_from_slice(&id.to_le_bytes());
        // The original reader uses the bytes available in a truncated ID.
        if k == 1 && i.is_multiple_of(17) {
            header.truncate(0x45);
        }
        ids.push(hex(&header[0x40..])?);
        if k != 4 || !i.is_multiple_of(3) {
            fs::write(ex.join(module), header)?;
        }
    }
    let mut modules = "main sdk".to_string();
    if i & 1 != 0 {
        modules.push_str(" subsdk10");
    }
    if i & 2 != 0 {
        modules.push_str(" subsdk2");
    }
    let mut row = format!("build\tv{i}\t1.2\tmain={}", ids[0]);
    if i & 4 != 0 {
        row.push_str(&format!("\tsdk={}", ids[3]));
    }
    if i & 8 != 0 {
        row.push_str(&format!("\tsubsdk10={}", ids[1]));
    }
    let profile = dir.join("profile");
    fs::create_dir(&profile)?;
    fs::write(
        profile.join("game.tsv"),
        format!(
            "title_id\t0100AAAA00000000\n# prior choice\nmodules\t{modules}\n# retained\nbuild\tv999\t3.0\tmain=other\nbuild\tshort\n{row}\n"
        ),
    )?;

    // The files are only searched as text. Keep the shared entries empty
    // and exercise selection by ID, by name, and through extra directories.
    for (name, id) in [
        ("dm/tools/sdk_patches.py", ""),
        ("dm/tools/engine_patches.py", ""),
        ("dm/games/c/patches.py", "not-selected"),
        ("dm/games/b/patches.py", ids[1].as_str()),
        ("dm/games/a/patches.py", ids[0].as_str()),
        ("extra: 1/x/patches.py", ids[3].as_str()),
        ("extra: 1/a/patches.py", ids[2].as_str()),
    ] {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, [b"# \xfe ".as_slice(), id.as_bytes()].concat())?;
    }
    Ok(())
}

const TRIALS: &str = r#"
import json, os, sys
from pathlib import Path
from unittest.mock import Mock
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
import profile_guess
d.pg = profile_guess
d.PROG = Mock()
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = set()
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['module-plan']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.add(args[1][2])
sys.addaudithook(audit)

for i in range(int(sys.argv[3])):
    case = Path.cwd() / str(i)
    exe = case / 'ExeFS'
    profile = case / 'profile'
    table = profile / 'game.tsv'
    notes = []
    d.say = notes.append
    # Synthetic facts replace symbol inspection. Subsdk10 and subsdk2 must
    # sort in numeric load order, including when the profile omits both.
    def imports(ex, nros, mods):
        return {m:'kind'+str(j) for j,m in enumerate(('subsdk10','subsdk0','subsdk2'))
                if i & (16 << j) and m not in mods}
    d.pg.nro_modules = imports
    nros = {} if i % 13 == 0 else {'sample': 'unused'}
    g = d.provisional_modules(d.gamemod.Game(profile), exe, nros)
    first = table.read_bytes()
    os.utime(table, ns=(1000000000, 1000000000))
    g = d.provisional_modules(g, exe, nros)
    assert table.read_bytes() == first and table.stat().st_mtime_ns == 1000000000
    extra = case / 'extra: 1'
    os.environ['DM_GAMES_DIR'] = d.gamemod.join_games_dir([extra, case / 'dm/games', extra])
    selected = [None,'c','parent/c/','x','missing'][i%5]
    mods = [m for j,m in enumerate(('main','subsdk10','subsdk2','sdk')) if i & (1<<j)]
    paths = [p.relative_to(case).as_posix() for p in d.patch_files(case, exe, mods, selected)]
    result = [i, first.decode(), g.words('modules'), notes, paths]

    loose = case / 'loose'
    (loose / '.nrr').mkdir(parents=True)
    (loose / 'nested').mkdir()
    count = 1 + i % 24
    for n in range(count):
        sub = 'nested' if n%2 else '.nrr'
        (loose / sub / f'item {i}-{n}.nrr').write_bytes(b'fixture')
    (loose / 'skip.NRR').write_bytes(b'unrelated')
    image = case / 'RomFS.img'
    d.romfs_image.pack(loose, image)
    (loose / 'broken.nrr').symlink_to('missing')
    def inventory(path):
        base = d.rfs.Path(path)
        return [p.relative_to(base).as_posix() for p in d._nrr_files(base)]
    names = inventory(loose)
    assert names == inventory(image) and len(names) == count
    dst = case / 'modules'
    runs = []
    def collect(cmd, log, env=None):
        runs.append(1)
        out = Path(cmd[3])
        out.mkdir()
        (out / 'nro.tsv').write_text('# comment\n\nrefused\tignored\nfirst\t00\nsecond\t01\n')
        (out / 'first.nro').write_bytes(b'inert')
    d.run = collect
    def scan(path, dlc=()):
        return [(k,p.name) for k,p in d.collect_nros(Path(sys.executable),root,d.rfs.Path(path),
                                                    dst,{},case / 'logs',dlc_roms=dlc).items()]
    source = (loose, image)[i % 2]
    extras = () if i % 3 else [image if source is loose else loose]
    got = scan(source, extras)
    assert got == scan(source, extras) and len(runs) == 1
    seed = scan(case / 'absent')
    assert got == [('first','first.nro'),('second','second.nro')]
    assert seed == [('first','first.nro')]
    if installed:
        # The Rust reader explicitly refuses broken manifest names.
        # The older reader passes them through, so test this separately.
        invalid = ('../bad', 'bad/name', 'bad\\name', '.', '..', 'bad name', 'bad=id', '')
        (dst / 'nro.tsv').write_text(invalid[i % len(invalid)] + '\t01\n')
        try:
            scan(case / 'absent')
        except d.BuildError as e:
            assert 'module name' in str(e), e
        else:
            raise AssertionError('Malformed manifest accepted')
    empty = case / 'empty'
    empty.mkdir()
    assert not scan(empty) and not dst.exists() and not (case / 'modules.key').exists()
    result.extend([names, got, seed])
    print(json.dumps(result))
if installed:
    assert {'patches','provisional','inventory','manifest'} <= calls, calls
"#;

fn compare(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    for i in 0..CASES {
        fixture(&work.path().join(i.to_string()), i)?;
    }
    let output = harness
        .command(work.path(), TRIALS, mode)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} module planner trials failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust module planner"]
fn module_plan() -> Result<()> {
    let harness = Harness::load(&[])?;
    let expected = compare(&harness, "reference")?;
    let actual = compare(&harness, "installed")?;
    ensure!(
        expected.lines().count() == CASES && actual.lines().count() == CASES,
        "Incomplete module trials"
    );
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "Module plan differs from pinned engine");
    }
    println!(
        "{CASES} module profiles and metadata selections matched, including folder/image comparisons and cache checks"
    );
    Ok(())
}
