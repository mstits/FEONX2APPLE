//! Compare synthetic shader table decisions and diagnostics with the pinned driver.
mod support;
use anyhow::{Result, ensure};
use serde_json::json;
use std::{fs, path::Path};
use support::Harness;

const CASES: usize = 256;
const MAP: usize = 0;
const FACTS: usize = 1;
const PAIRS: usize = 2;
const PSO: usize = 3;
const GEO: usize = 4;

fn tables(dir: &Path, rows: &[String; 5], newline: &str) -> Result<()> {
    fs::create_dir_all(dir)?;
    for (name, content) in [
        "shader_map",
        "shader_facts",
        "shader_pairs",
        "pso_pairs",
        "geo_pairs",
    ]
    .iter()
    .zip(rows)
    {
        fs::write(
            dir.join(format!("{name}.tsv")),
            content.replace('\n', newline),
        )?;
    }
    Ok(())
}

fn trial(dir: &Path, i: usize) -> Result<()> {
    let dir = dir.join(format!("trial {i}"));
    let batch = i / 32;
    let prefix = ["aoc/1", "mods", "glslc_play"][batch % 3];
    let mut source = format!(
        "/dir ü/{} #compute/{i}",
        ["plain", "漢", "α", "🍎"][batch % 4]
    );
    let key = format!("{i:016x}");
    let mut original = [
        format!(
            "# map {i}\npackage\tindex\tstage\tkey\tsource\na.bin\t0\tvertex\tv\t/root/{i}\na.bin\t1\tpixel\tp\t/p\na.bin\t2\tvertex\tx\t/{prefix}/cached\n"
        ),
        format!("# facts\nv\tfact\t{i}\np\t{{}}\nx\toptional\n"),
        "v\tp\nx\tp\n".into(),
        "x\tp\n".into(),
        "v\tg\n".into(),
    ];
    let mut optional = original.clone();
    let mut compute = original.clone();
    // First alter the optional shader set, then vary pair evidence while
    // keeping the original stages and package assignments.
    if i % 32 < 19 {
        optional[MAP].push_str(&format!("mod.bin\t3\tpixel\tz\t/{prefix}/added\n"));
        optional[FACTS].push_str("z\tnew\n");
    }
    match i % 32 {
        0 => {}
        1 => optional[MAP] = optional[MAP].replace("\t1\t", "\t42\t"),
        2 => optional[MAP] = optional[MAP].replace("\t0\t", "\tinvalid\t"),
        3 => optional[MAP] = optional[MAP].replace("/root/", "/mods/"),
        4 => optional[MAP].push_str("incomplete\t0\n"),
        5 => optional[MAP].push_str("a.bin\t5\tpixel\tp\t/p\n"),
        6 => optional[MAP] = optional[MAP].replace("mod.bin", "wrong.ext"),
        7 => optional[MAP] = optional[MAP].replace(&format!("/{prefix}/added"), "/mods_extra/a"),
        8 => optional[MAP] = optional[MAP].replace("vertex\tv", "compute\tv"),
        9 => optional[FACTS] = optional[FACTS].replace("fact", "changed"),
        10 => optional[FACTS] = optional[FACTS].replace("x\toptional", "x\tupdated"),
        11 => optional[FACTS].push_str("x\tduplicate\n"),
        12 => optional[FACTS].push_str("missing separator\n"),
        13 => optional[FACTS].push_str("\u{2003}\u{2028}# extra\n"),
        14 => optional[FACTS] = "p\t{}\n".to_owned() + &optional[FACTS].replace("p\t{}\n", ""),
        15 => optional[FACTS] = optional[FACTS].replace("p\t{}\n", ""),
        16 => optional[FACTS].insert_str(0, "p\t{}\n"),
        17 => optional[MAP] = optional[MAP].replace("mod.bin\t", "#mod.bin\t"),
        18 => optional[MAP] = optional[MAP].replace("a.bin", "other.bin"),
        19 => optional[PAIRS].push_str("x\tv\n"),
        20 => optional[PAIRS].push_str("v\tx\n"),
        21 => optional[PAIRS].push_str("x\tv\tp\n"),
        22 => optional[PAIRS].push_str("v\tx\nv\tv\n"),
        23 => optional[PAIRS] = "v\tp\n".into(),
        24 => optional[PAIRS] = "x\tp\nv\tp\n".into(),
        25 => optional[PSO].push_str("v\tx\n"),
        26 => optional[PSO].clear(),
        27 => optional[PSO].push_str("v\tp\n"),
        28 => optional[PSO].push_str("# ignored\n"),
        29 => optional[MAP] = optional[MAP].replace("/cached", "/revision"),
        30 => {
            optional[MAP] = optional[MAP]
                .lines()
                .filter(|l| !l.contains("\tx\t"))
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => {}
    }

    // An added compute kernel from a mod can satisfy both promotions.
    // The pinned driver checks the optional change first.
    if i % 32 == 31 && batch >= 4 {
        source = format!("/mods/{i}");
    }
    compute[MAP].push_str(&format!("b.bin\t3\tcompute\t{key}\t{source}\n"));
    compute[FACTS].push_str(&format!("{key}\t{{}}\n"));
    let mut log = format!(
        "start\nunity compute source: {}\nfinish",
        json!([key, source])
    );
    match i % 32 {
        0 => {}
        1 => {
            let index = ["99", "²", "③", "０", "٢", "⅓", "", "1a"][batch];
            compute[MAP] = compute[MAP].replace("\t0\t", &format!("\t{index}\t"));
        }
        2 => compute[MAP] = compute[MAP].replace("\t3\t", "\t-1\t"),
        3 => compute[MAP] = compute[MAP].replace("/root/", "/changed/"),
        4 => compute[MAP] = compute[MAP].replace("compute\t", "pixel\t"),
        5 => compute[MAP].push_str("b.bin\t4\tcompute\tv\t/other\n"),
        6 => compute[MAP] = compute[MAP].replace("a.bin", "b.bin"),
        7 => compute[MAP] = original[MAP].clone(),
        8 => log.clear(),
        9 => log = log.replace(&source, "/other"),
        10 => log.push_str("\nunity compute source: invalid"),
        11 => log.push_str("\nunity compute source: [1,2]"),
        12 => log.push_str("\nunity compute source: [\"x\"]"),
        13 => log = log.replace("unity", " unity"),
        14 => log = log.repeat(2).replace('\n', "\u{2028}"),
        15 => compute[FACTS] = original[FACTS].clone(),
        16 => compute[FACTS].push_str("extra\t{}\n"),
        17 => compute[FACTS].push_str("x\tduplicate\n"),
        18 => compute[FACTS] = compute[FACTS].replace("fact\t", "changed\t"),
        19 => compute[PAIRS] = "x\tp\nv\tp\n".into(),
        20 => compute[PAIRS].push_str("x\tp\n"),
        21 => compute[PSO].push_str("v\tp\n"),
        22 => compute[PSO].push_str(&format!("v\t{key}\n")),
        23 => compute[PSO].push_str("p\tv\n"),
        24 => compute[PSO].clear(),
        25 => compute[PSO].push_str("\t \n"),
        26 => compute[GEO].clear(),
        27 => compute[GEO].push_str("a\tb\n"),
        28 => {
            compute[MAP].push_str("b.bin\t4\tcompute\tsecond\t/b\n");
            compute[FACTS].push_str("second\t{}\n");
            log.push_str("\nunity compute source: [\"second\",\"/b\"]");
        }
        29 => compute[MAP].push_str("b.bin\t4\tcompute\tsecond\t/b\n"),
        30 => compute[PAIRS].push_str("# extra header\n"),
        _ if batch < 4 => original[FACTS].push_str("invalid\n"),
        _ => {}
    }
    tables(&dir.join("profile"), &original, "\n")?;
    tables(
        &dir.join("optional"),
        &optional,
        ["\n", "\r", "\r\n"][batch % 3],
    )?;
    tables(
        &dir.join("compute"),
        &compute,
        ["\r\n", "\n", "\r"][batch % 3],
    )?;
    fs::write(dir.join("log"), log)?;
    match batch {
        0 => fs::remove_file(dir.join("profile/pso_pairs.tsv"))?,
        1 => fs::remove_file(dir.join("profile/geo_pairs.tsv"))?,
        2 if i.is_multiple_of(32) => fs::remove_file(dir.join("compute/pso_pairs.tsv"))?,
        3 if i.is_multiple_of(32) => fs::remove_file(dir.join("optional/shader_facts.tsv"))?,
        4 if i.is_multiple_of(32) => fs::write(dir.join("compute/shader_map.tsv"), b"\xff\n")?,
        5 if i.is_multiple_of(32) => fs::write(dir.join("optional/shader_facts.tsv"), b"\xff\n")?,
        _ => {}
    }

    // Byte-level diagnostics preserve leading spaces, duplicate multiplicity,
    // replacement characters and the first differing row in profile order.
    let mut rows = format!("# heading\nr{i}\n\n # data\nr{i}\nz\n").into_bytes();
    let split = match i % 8 {
        0 => format!("z\nr{i}\nr{i}\n\n # data\n").into_bytes(),
        1 => rows.repeat(201),
        2 => b"\xff\x80\n".to_vec(),
        3 => b"# only\n".to_vec(),
        4 => format!("r{i}\r\nz\r").into_bytes(),
        5 => {
            rows.insert(0, 0xff);
            b"\n".to_vec()
        }
        6 => rows.clone(),
        _ => b"\t\0\x0b\x0c\n".to_vec(),
    };
    fs::write(dir.join("before"), rows)?;
    fs::write(dir.join("after"), split)?;
    Ok(())
}

// Exercise the three compatibility functions and the normal split path, where
// a single Rust call handles promotions and all differing tables together.
const BRIDGE: &str = r#"
import json, sys
from pathlib import Path
from types import SimpleNamespace
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root/'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root/'scripts/build_ipa_from_nsp.py'
calls = 0
def audit(event, args):
    if event == 'subprocess.Popen': raise AssertionError(args[:2])
    if event == 'ctypes.dlsym' and args[1] == 'feo_driver_shader_rows':
        assert Path(args[0]._name) == root/'dm/mac/libfeo_module.dylib'
sys.addaudithook(audit)
if installed:
    lib = d._driver_library()
    evaluate = lib.feo_driver_shader_rows
    def count(*args):
        global calls
        calls += 1
        return evaluate(*args)
    lib.feo_driver_shader_rows = count

def reference(g, tables, log, dlc, compute, names):
    if dlc and d.optional_shader_change(g, tables): return 'dlc', ''
    if compute and d.compute_reader_additions(g, tables, log): return 'compute', ''
    differences = []
    for name in names:
        profile, split = g.table(name).read_bytes(), (tables/name).read_bytes()
        if d.data_rows(profile) != d.data_rows(split):
            differences.append(d.table_difference(name, profile, split))
    return '', '\n'.join(differences)

for i in range(int(sys.argv[3])):
    case = Path(f'trial {i}')
    g = SimpleNamespace(table=(case/'profile').joinpath)
    log = (case/'log').read_text()
    before = calls
    diff = d.table_difference('shader_map.tsv', (case/'before').read_bytes(), (case/'after').read_bytes())
    optional = d.optional_shader_change(g, case/'optional')
    additions = d.compute_reader_additions(g, case/'compute', log)
    if installed: assert calls == before + 3, (i, calls, before)
    folder = case/('optional' if (i + i//32) % 2 else 'compute')
    names = tuple(n for n in d.tool_inputs.SPLIT_GENERATED_TABLES if g.table(n).is_file() and (folder/n).is_file())
    dlc, compute = i//32 not in (0, 5), i//32 not in (1, 5)
    before = calls
    decide = d._feo_shader_rows if installed else reference
    decision = decide(g, folder, log, dlc, compute, names)
    if installed: assert calls == before + 1, (i, calls, before)
    print(json.dumps((i, diff, optional, additions, decision)))
"#;

fn decisions(harness: &Harness, dir: &Path, mode: &str) -> Result<String> {
    let output = harness
        .command(dir, BRIDGE, mode)?
        .arg(CASES.to_string())
        .output()?;
    ensure!(
        output.status.success(),
        "{mode} shader reconciliation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust shader table reader"]
fn shader_rows() -> Result<()> {
    let harness = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let temp = tempfile::tempdir()?;
    for i in 0..CASES {
        trial(temp.path(), i)?;
    }
    let expected = decisions(&harness, temp.path(), "reference")?;
    let actual = decisions(&harness, temp.path(), "installed")?;
    assert_eq!(expected.lines().count(), CASES);
    assert_eq!(actual.lines().count(), CASES);
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(
            want, got,
            "Shader table decision differs from pinned driver"
        );
    }
    println!(
        "{CASES} shader table diagnostics, optional changes, compute additions and combined decisions matched the pinned driver"
    );
    Ok(())
}
