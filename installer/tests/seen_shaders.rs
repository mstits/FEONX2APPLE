//! Compare partial shader selections, cache notices, and regression reports
//! using synthetic inputs and private home directories for both drivers.
mod support;
use anyhow::{Result, ensure};
use std::fmt::Write;
use std::{fs, path::Path};
use support::Harness;

const CASES: usize = 200;

fn fixtures(work: &Path) -> Result<()> {
    // A cache hit only needs the input digest. Never run the actual translator.
    let tools = work.join("fixture/dm/gfx/tools");
    fs::create_dir_all(&tools)?;
    fs::write(
        tools.join("dmsh_chain.py"),
        "import sys\nassert sys.argv[1:] == ['--inputs']\nprint('inputs current')\n",
    )?;
    for i in 0..CASES {
        let dir = work.join(format!("input ü {i}"));
        fs::create_dir(&dir)?;
        let keys: Vec<_> = (0..13)
            .map(|j| format!("{:016x}", 0xabcdef0000000000u64 + (i * 257 + j) as u64))
            .collect();
        let [a, b, c, d, e, f, g, h, j, k, l, m, unknown] = keys.as_slice() else {
            unreachable!()
        };
        let mut map = String::from("package\tindex\tstage\tkey\tsource\n");
        if i % 23 != 1 {
            for (n, key) in keys[..12].iter().enumerate().rev() {
                if (n + i) % 5 == 0 {
                    continue;
                }
                writeln!(map, "p.bin\t{n}\tvs\t{key}\t/normal/ü")?;
            }
            if i & 1 != 0 {
                writeln!(map, "p.bin\t0\tvs\t{d}\t/glslc_play/0")?;
            }
            if i & 2 != 0 {
                writeln!(map, "p.bin\t1\tfs\t{e}\t/mods/a")?;
                writeln!(map, "p.bin\t2\tfs\t{d}\t/mods/b")?;
            }
        }
        writeln!(map, "p.BIN\t3\tfs\t{unknown}\t/normal")?;
        writeln!(map, "bad.bin\t4\tfs\t{unknown}")?;
        // A listed key needs a word boundary. A saved list needs a whole line.
        let mut seen =
            format!("# old\r\n{unknown}\tfs\r\n{a}\tvs\n{a}\n{f}_x\n{g}é\n{h}.ok\r{j}:fs\n");
        // Cover grouped counts in the no-match error and the successful summary.
        if i == 1 || i == CASES - 1 {
            for key in 0..1_007 {
                writeln!(seen, "{key:016x}\tvs")?;
                if i != 1 {
                    writeln!(map, "large.bin\t{key}\tvs\t{key:016x}\t/normal")?;
                }
            }
        }
        if i % 23 != 0 {
            fs::write(dir.join("shader_map.tsv"), map)?;
        }
        fs::write(dir.join("shader_seen.tsv"), seen)?;
        let log = format!(
            "[RED] shader {b} (pixel) failed to load: missing\r\n[RED] failed to load shader {c}_b: missing\n[RED] failed to load shader {unknown}_b: absent\n[RED] shader {} (vs) failed to load: wrong case\n",
            f.to_uppercase()
        );
        if i % 3 != 0 {
            fs::write(
                dir.join("current.log"),
                [&[0xff][..], log.as_bytes()].concat(),
            )?;
        }
        if i & 4 != 0 {
            fs::write(
                dir.join("previous.log"),
                format!("info [RED] failed to load shader {l}_b: old\n"),
            )?;
        }
        if i & 8 != 0 {
            fs::write(
                dir.join("missing.txt"),
                format!("{k}\r\n{g} x\n {f}\n{l}0\n{m}\n{}", &g[..14]),
            )?;
        }
        if i & 16 != 0 {
            fs::write(dir.join("earlier"), format!(" {d}\t{unknown}\n{f} {f}\n"))?;
        }
    }
    Ok(())
}

const PROBE: &str = r#"
import json, os, sys
from pathlib import Path
from types import SimpleNamespace

root = Path(sys.argv[1])
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = []
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['seen-shaders']:
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.append(args[1][2])
sys.addaudithook(audit)
notes = []
d.say = notes.append
d.PROG = SimpleNamespace(say=notes.append)
def observe(fn, *args, **opts):
    notes.clear()
    try: result = ['ok', fn(*args, **opts)]
    except d.BuildError as error: result = ['error', str(error)]
    return result + [notes.copy()]

def library(folder, stamp, rows, packed, mtime):
    files = {'test_b.metallib': b'fixture', '_b_build.json': json.dumps(rows).encode()}
    if stamp: files['inputs.tsv'] = stamp.encode()
    if packed:
        dest = str(folder) + '.img'
        d.shader_lib.write(files, dest)
    else:
        folder.mkdir()
        for name, data in files.items(): (folder / name).write_bytes(data)
        dest = folder / '_b_build.json'
    os.utime(dest, (mtime, mtime))

def check_cache(i, profile, target):
    chain = 'aace00000001'
    cache = target / 'cache'
    cache.mkdir()
    past = [dict(key=f'{n:016x}', st='ok' if n else 'fail', err='old') for n in range(17)]
    now = [dict(key=f'{n:016x}', st='ok' if i % 7 == 0 else 'fail', err=f'bad {n}') for n in range(18)]
    stamp = 'game\tsynthetic\ninputs\t' + ('current' if i & 1 else 'old') + '\n'
    if i % 9 != 0:
        library(cache / ('b-' + chain), stamp if i % 6 else '', now, i & 2, 300)
    if i % 5 != 0:
        library(cache / 'b-aaa', stamp, past, i & 4, 100)
        # Only a complete folder should supersede a packed library.
        if i & 4:
            library(cache / 'b-aaa', stamp if i & 1 else '', past[:2], False, 250)
    # A newer or equally recent report can belong to a different profile.
    other = stamp if i & 8 else 'game\tother\ninputs\told\n'
    library(cache / 'b-bbb', other, past[:4], i & 1, 200 if i & 16 else 100)
    dirs = [cache] + ([target / 'absent'] if i % 2 else [])
    stale = d.stale_shaders(sys.executable, Path('../fixture'), os.environ.copy(), dirs, chain, profile)
    d.ALLOW_SHADER_REGRESSIONS = bool(i & 1)
    result = observe(d.shader_regressions, sys.executable, root, cache, chain, target)
    report = target / 'shader_regressions.log'
    return stale, result, report.read_text() if report.is_file() else None

for i in range(int(sys.argv[3])):
    src, target = Path(f'../input ü {i}'), Path(f'build {i}')
    profile = SimpleNamespace(table=src.joinpath)
    sh = target / 'shader'
    written = sh / 'partial-keys.txt'
    if (src / 'earlier').exists():
        sh.mkdir(parents=True)
        written.write_bytes((src / 'earlier').read_bytes())
    result = [i, observe(d.seen_keys, profile, sh,
                         [src / 'current.log', src / 'previous.log'], [src / 'missing.txt'])]
    result.append(written.read_bytes().decode() if written.exists() else None)
    if i % 8 == 0:
        result.append(observe(d.seen_keys, profile, sh, []))
    if i < 32:
        app = 0x0100abcd12340000 + i
        for paths in (d.seen_logs, d.seen_lists):
            result.append([os.path.relpath(p) for p in paths(target, app)])
        result.extend([sorted(d.shader_keys(profile, prefix)) for prefix in ('', '/mods/', '/glslc_play/')])
        result.append(sorted(d.seen_listed(profile)))
        # The normal Mac build gathers the log locations and merges in one call.
        logs, lists = d.seen_logs(target, app), d.seen_lists(target, app)
        for item, path in zip(('previous.log', 'current.log', 'current.log', 'missing.txt', 'missing.txt'), logs + lists):
            if (src / item).exists():
                assert path.resolve().is_relative_to(Path.cwd()), path
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes((src / item).read_bytes())
        if sys.argv[2] == 'installed':
            result.append(d._shader_selection('sizes', profile.table('shader_map.tsv'), profile.table('shader_seen.tsv')))
            start = len(calls)
            result.append(observe(d.seen_keys, profile, target / 'partial', (), work=target, app=app))
            assert calls[start:] == ['partial'], calls[start:]
        else:
            result.append([len(d.shader_keys(profile)), len(d.seen_listed(profile))])
            result.append(observe(d.seen_keys, profile, target / 'partial', logs, lists))
        target.mkdir(exist_ok=True)
        result.append(check_cache(i, profile, target))
    print(json.dumps(result))
if sys.argv[2] == 'installed':
    assert calls.count('merge') >= int(sys.argv[3]), 'Rust partial shader path was not exercised'
    assert {'map','listed','paths','stale','regressions'}.issubset(calls), set(calls)
"#;

fn probe(harness: &Harness, work: &Path, mode: &str) -> Result<String> {
    let home = work.join(mode);
    fs::create_dir(&home)?;
    let out = harness
        .command(&home, PROBE, mode)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        out.status.success(),
        "{mode} shader list probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires pinned engine and installed Rust shader list adapter"]
fn seen_shaders() -> Result<()> {
    let harness = Harness::load(&[])?;
    let work = tempfile::tempdir()?;
    fixtures(work.path())?;
    let expected = probe(&harness, work.path(), "reference")?;
    let actual = probe(&harness, work.path(), "installed")?;
    ensure!(
        expected.lines().count() == CASES && actual.lines().count() == CASES,
        "Incomplete shader trials"
    );
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Shader trial {i} differs from pinned driver");
    }
    println!(
        "{CASES} partial shader selections and 32 cache and regression scenarios matched the pinned driver"
    );
    Ok(())
}
