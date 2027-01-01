//! Compare provisional Mac profiles with the pinned survey writer.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write,
    fs,
    io::Seek,
    path::{Path, PathBuf},
    process::Command,
};

const CASES: usize = 200;

// Preserve the survey's insertion order for tied counts. Exercise reserved
// shader groups, collisions after sanitization and the top-24 cutoff.
fn survey(i: usize) -> Value {
    let app = 0x0400_1234_0000_0000_u64 + ((i as u64) << 12);
    let child = i.is_multiple_of(7);
    let title = app + if child { 3 } else { 0 };
    let mut dirs = Vec::new();
    for j in 0..i % 33 {
        let folder = match j {
            0 => "Main".to_owned(),
            1 => "OTHER".to_owned(),
            2 => "main!".to_owned(),
            3 => "東京".to_owned(),
            4 => "G".to_owned(),
            _ => format!("shader folder 1234567 {j}"),
        };
        dirs.push((folder, (j + i) % 5 + 1));
    }
    let modules = ["main", "main sdk", "main subsdk2 subsdk10 sdk"][i % 3];
    let mut guesses = json!({
        "modules": [modules, if i.is_multiple_of(2) { "module scan" } else { "" }],
    });
    for (bit, (key, value)) in [
        ("op_mode", "docked"),
        ("pad_layout", "fullkey"),
        ("mem_reserve", "0x140000000"),
        ("mem_alias", "0x118000000"),
        ("mem_stack", "0x10000000"),
        ("app_pool", "0xC0000000"),
        ("sys_resource", "0x0"),
        ("shader_groups", "Archive-Global=global Archive-=game"),
    ]
    .iter()
    .enumerate()
    {
        if i & (1 << bit) != 0 {
            guesses[key] = json!([value, format!("survey {i} → {key}")]);
        }
    }
    let name = ["", "Test App", "Μακ", "O’Brien's 🎮", "漢字", "A/B: TWO"][i % 6];
    json!({
        "app": title, "program_of": child.then_some(app), "guesses": guesses,
        "facts": {
            "name": (!i.is_multiple_of(17)).then_some(name), "survey": format!("report {i}/survey.md"),
            "version": format!("v{}", i * 65536), "display": format!("1.{i}.0"),
            "F": {
                "sdk": (!i.is_multiple_of(4)).then(|| format!("{}.0", 1 + i % 20)),
                "program": (!i.is_multiple_of(5)).then_some(title + 1),
                "mods": {
                    "main": {"bid": format!("{i:032x}")},
                    "subsdk10": {"bid": format!("{:032x}", i + 1000)},
                    "subsdk2": {"bid": format!("{:032x}", i + 2000)},
                    "sdk": {"bid": format!("{:032x}", i + 3000)}
                },
                "romfs": {
                    "dirs": dirs, "biggest": [100 + i, format!("folder {i}/marker.bin")],
                    "extb": {".bin": i * 65536}, "exts": {".bin": 2}, "extc": {".bin": i % 2}
                }
            }
        }
    })
}

// Use separate interpreters so driver imports cannot leak between checkouts.
// Supply the survey decisions directly to test writing independently of guess().
const TRIALS: &str = r#"
import json, subprocess, sys
from collections import Counter
from pathlib import Path
from types import SimpleNamespace

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as driver
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'
driver.pg = SimpleNamespace()  # Normally imported by main after parsing its arguments.
driver.say = print

calls = 0
cli = False
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['write-profile']:
        assert cli and Path(args[0]) == root / 'dm/mac/feo-pack', args
sys.addaudithook(audit)
if installed:
    plan = driver._driver_plan
    def track(stage, **fields):
        global calls, request, notes
        value = plan(stage, **fields)
        if stage == 'profileplan' and fields['op'] == 'write':
            calls += 1
            request, notes = fields['request'], value
        return value
    driver._driver_plan = track

def snapshot(folder):
    return {p.name: (p.stat().st_ino, p.stat().st_mtime_ns, p.read_bytes()) for p in folder.iterdir()}

def unexpected_guess(_):
    raise AssertionError('tried to regenerate an edited profile')

for i, case in enumerate(json.load(sys.stdin)):
    app, facts, parent = case['app'], case['facts'], case['program_of']
    romfs = facts['F']['romfs']
    romfs['dirs'] = Counter(dict(romfs['dirs']))
    folder = Path('profiles ü') / str(i)
    driver.pg.guess = lambda _: case['guesses']
    before = calls
    driver.write_profile(folder, app, facts, program_of=parent)
    if installed:
        assert calls == before + 1, (i, 'Rust writer not called')
    for name in ('game.tsv', 'shader_map.tsv'):
        with (folder / name).open('ab') as out:
            out.write(b'# local edits\n')
    edited = snapshot(folder)
    driver.pg.guess = unexpected_guess
    driver.write_profile(folder, app, {}, program_of=parent)
    assert snapshot(folder) == edited, (i, 'changed an edited profile')
    if installed: assert calls == before + 2 and request is None

if installed:
    driver.pg.guess = lambda _: case['guesses']
    folder = Path('partial')
    folder.mkdir()
    table = folder / 'shader_facts.tsv'
    table.write_bytes(b'# hand-written table\n')
    driver.say = lambda line: None
    driver.write_profile(folder, app, facts)
    assert table.read_bytes() == b'# hand-written table\n'
    assert (folder / 'game.tsv').is_file()

    def reject(folder, inputs):
        try:
            driver.write_profile(folder, app, inputs)
        except driver.BuildError:
            return
        raise AssertionError(f'accepted unsafe input for {folder}')

    for i, bad in enumerate(('x\trow', 'x\nrow', 'x\rrow', 'x\0row', 'x\u2028row', 'x\u2029row')):
        folder = Path(f'bad {i}')
        reject(folder, facts | {'name': bad})
        assert not folder.exists() or not list(folder.iterdir())

    for i, modules in enumerate(('', 'main main', 'main absent', 'sdk=main')):
        folder = Path(f'invalid modules {i}')
        driver.pg.guess = lambda _: {'modules': (modules, '')}
        reject(folder, facts)
        assert not folder.exists() or not list(folder.iterdir())
    driver.pg.guess = lambda _: case['guesses']

    target = Path('unrelated')
    target.mkdir()
    sentinel = target / 'untouched'
    sentinel.write_bytes(b'original')
    alias = Path('linked folder')
    alias.symlink_to(target)
    reject(alias, facts)
    for name in ('game.tsv', 'shader_map.tsv'):
        folder = Path(f'linked {name}')
        folder.mkdir()
        link = folder / name
        link.symlink_to(Path('..') / sentinel)
        reject(folder, facts)
        assert list(folder.iterdir()) == [link] and link.is_symlink()
    assert list(target.iterdir()) == [sentinel] and sentinel.read_bytes() == b'original'

    # The standalone CLI still accepts the request from the driver.
    fresh, standalone = Path('direct-writer'), Path('cli-writer')
    driver.write_profile(fresh, app, facts)
    cli = True
    def command(value):
        result = subprocess.run([driver._FEO_PACK, 'write-profile', standalone],
                                input=json.dumps(value), capture_output=True, encoding='utf-8', check=True)
        return result.stdout.splitlines()
    assert command(request) == [n.replace(str(fresh),str(standalone)) for n in notes]
    assert {p.name:p.read_bytes() for p in fresh.iterdir()} == {
        p.name:p.read_bytes() for p in standalone.iterdir()}
    driver.write_profile(fresh, app, {})
    assert command(None) == [n.replace(str(fresh),str(standalone)) for n in notes]
"#;

fn run(python: &Path, root: &Path, work: &Path, mode: &str) -> Result<String> {
    fs::create_dir(work)?;
    let mut cases = tempfile::tempfile()?;
    serde_json::to_writer(&mut cases, &(0..CASES).map(survey).collect::<Vec<_>>())?;
    cases.rewind()?;
    let output = Command::new(python)
        .current_dir(work)
        .env_clear()
        .env("HOME", work)
        .env("TMPDIR", work)
        .env("PATH", "/usr/bin:/bin")
        .args(["-I", "-B", "-c", TRIALS])
        .arg(root)
        .arg(mode)
        .stdin(cases)
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} profile writer failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust provisional profile writer"]
fn profile_writer() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    let runtime = base.join("runtime").canonicalize()?;
    for (marker, name) in [
        (".feo-script", "scripts/build_ipa_from_nsp.py"),
        (".feo-pack", "dm/mac/feo-pack"),
        (".feo-module", "dm/mac/libfeo_module.dylib"),
    ] {
        let file = runtime.join(name);
        ensure!(file.symlink_metadata()?.is_file(), "Invalid {name}");
        let mut digest = String::new();
        for byte in Sha256::digest(fs::read(file)?) {
            write!(digest, "{byte:02x}")?;
        }
        ensure!(
            fs::read_to_string(runtime.join(marker))?.trim() == digest,
            "Changed {name}"
        );
    }
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine")
        .canonicalize()?;
    let python = base.join("python/bin/python3");
    let work = tempfile::tempdir()?;
    let reference = work.path().join("reference");
    let installed = work.path().join("installed");
    let expected = run(&python, &engine, &reference, "reference")?;
    let actual = run(&python, &runtime, &installed, "installed")?;
    ensure!(
        expected.lines().count() == actual.lines().count(),
        "Incomplete profile progress"
    );
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Profile progress differs at line {}", i + 1);
    }
    for i in 0..CASES {
        let dir = Path::new("profiles ü").join(i.to_string());
        let old = reference.join(&dir);
        let new = installed.join(&dir);
        ensure!(new.read_dir()?.count() == 5, "Unexpected files in case {i}");
        for entry in old.read_dir()? {
            let entry = entry?;
            let name = entry.file_name();
            let mut want = fs::read_to_string(entry.path())?;
            if name == "game.tsv" {
                // These two packaging rows are specific to IPA generation.
                want = want
                    .split_inclusive('\n')
                    .filter(|line| !line.starts_with("ipa\t") && !line.starts_with("zip_store\t"))
                    .collect();
            }
            let got = fs::read_to_string(new.join(&name))?;
            assert_eq!(want, got, "Profile {i} differs in {name:?}");
        }
    }
    println!(
        "{CASES} provisional Mac profiles matched the pinned engine, including edited retries"
    );
    Ok(())
}
