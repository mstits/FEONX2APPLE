//! Compare table loading, the exact bytes used for each cache key, and
//! command-line coverage reports using generated profiles only.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, io, json, os, random, runpy, sys
from collections import Counter
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(tools))
profile = Path.cwd() / 'synthetic profile'
profile.mkdir()
(profile / 'game.tsv').write_text('name\tSynthetic\n')
os.environ['DM_GAME'] = str(profile)
table = profile / 'shader_facts.tsv'
calls = Counter()
if installed:
    import dmsh_abi
    invoke = dmsh_abi._feo_shader
    def count(stage, action, **kwargs):
        assert stage == 'facts'
        calls[action] += 1
        return invoke(stage, action, **kwargs)
    dmsh_abi._feo_shader = count

import dmsh_facts as facts
script = str(tools / 'dmsh_facts.py')
assert facts.__file__ == script and Path(facts.TABLE) == table

def cli(*args):
    before, sys.argv = sys.argv, [script, *args]
    stream = io.StringIO()
    try:
        with contextlib.redirect_stdout(stream):
            runpy.run_path(script, run_name='__main__')
    except SystemExit as e:
        return e.code
    finally:
        sys.argv = before
    return stream.getvalue()

assert cli('bad') == 'usage: see the file header'
assert facts.load() == {}
assert cli() == '0 keys: tex 0, img 0, attr 0, fout 0, local 0, shared 0\n'
for bad in ('bad', '  #not-a-comment', 'key\t', 'a\t[]{}', 'x\tbad\nx\t{}', 'x\t{"a":1,}'):
    table.write_text(bad)
    try: facts.load()
    except ValueError: pass
    else: raise AssertionError(bad)

rng = random.Random(314159)
names = ['tex', 'img', 'attr', 'fout', 'local', 'shared']
values = [None, '', [], {}, False, True, 0, -1, 1e-7, -0.0, 1e20, 5e-324,
          1.2345678901234567, 2**100 + 1, 'Ω\n\t\x00\x1f\\"🐦', [0], {'x': False}]
for i in range(256):
    rng.shuffle(names)
    key = ('', ' key ', 'κ"\\', f'{i:016x}')[i % 4]
    record = {n: rng.choice(values) for n in names[:i % 7]}
    record['detail'] = [{'z': rng.choice(values), 'a': i}, {'🐦': i, 'β': [i], '10': 'x', '2': 'y'}]
    replacement = {'shared': i, 'tex': [i] if i % 2 else []}
    lines = ['# fixture', ' \u2002\t', 'z\t{}', key + '\t \t' + json.dumps(record, ensure_ascii=i%2),
             'z\t' + json.dumps(replacement), 'a\t{"local": [ ], "attr": { }, "img": 3, "img":0}']
    ending = ['\r\n', '\r', '\n'][i % 3]
    table.write_bytes((ending.join(lines) + (ending if i & 2 else '')).encode())
    data = facts.load()
    assert list(data) == ['z', key, 'a'] and data[key] == record and data['z'] == replacement
    rows = [facts.row(k, v) for k, v in data.items()]
    assert rows[1] == facts.row(key, record)
    print(json.dumps([data, rows, cli()], separators=(',', ':')))

if installed:
    assert calls == {'load': 263, 'summary': 257, 'row': 1024}, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let output = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} shader facts trials failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires the pinned shader tools and the installed Rust adapter"]
fn shader_facts() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-facts", "dm/gfx/tools/dmsh_facts.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && actual.lines().count() == 256,
        "Incomplete shader facts comparison"
    );
    for (i, (expected, observed)) in reference.lines().zip(actual.lines()).enumerate() {
        assert_eq!(observed, expected, "Shader facts case {i}");
    }
    println!("256 synthetic shader tables, cache rows and coverage reports matched");
    Ok(())
}
