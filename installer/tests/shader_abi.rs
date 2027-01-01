//! Exercise the strict shader ABI reader using generated headers. Compare
//! declaration order, Python value types, file errors and line diagnostics.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, hashlib, importlib.util, json, os, sys
from pathlib import Path

root = Path(sys.argv[1])
tools = root / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi as abi
assert Path(abi.__file__) == tools / 'dmsh_abi.py'
assert Path(abi.HEADER).resolve() == (root / 'dm/gfx/nvn/dmsh_abi.h').resolve()
installed = sys.argv[2] == 'installed'
assert abi.load() == abi.parse(Path(abi.HEADER).read_text()) == abi.VALUES
assert abi.KINDS == {v for k,v in abi.VALUES.items() if k.startswith('KIND_')}
assert all(getattr(abi, k) == v for k,v in abi.VALUES.items())
assert not hasattr(abi, 'THIS_SLOT_IS_ABSENT')
if installed:
    bridge, calls = abi._feo_shader, collections.Counter()
    def observe(stage, action, **fields):
        assert stage == 'abi'
        calls[action] += 1
        return bridge(stage, action, **fields)
    abi._feo_shader = observe

def digest(value):
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode()).hexdigest()

def outcome(fn, *args):
    try:
        values = fn(*args)
        return [(name,type(v).__name__,v) for name,v in values.items()]
    except (ValueError, OSError) as error:
        return [type(error).__name__, str(error)]

# Import the actual module beside a synthetic header. The module must reject
# collisions with its public globals before any caller asks for a value.
sandbox = Path('fixture/dm')
script = sandbox / 'gfx/tools/dmsh_abi.py'
header = sandbox / 'gfx/nvn/dmsh_abi.h'
script.parent.mkdir(parents=True)
header.parent.mkdir(parents=True)
script.write_bytes(Path(abi.__file__).read_bytes())
if installed:
    (sandbox / 'mac').mkdir()
    (sandbox / 'mac/libfeo_shader.dylib').symlink_to(root / 'dm/mac/libfeo_shader.dylib')
def fresh(text):
    header.write_text(text)
    spec = importlib.util.spec_from_file_location('fixture_abi', script)
    module = importlib.util.module_from_spec(spec)
    try: spec.loader.exec_module(module)
    except ValueError as error: return str(error).replace(str(Path.cwd()), '<sandbox>')
    return [list(module.VALUES.items()), sorted(module.KINDS)]
collisions = [fresh('#define DMSH_' + name + ' 17\n') for name in ('KINDS','VALUES','HEADER')]
assert all('names this module uses itself' in error for error in collisions)
sample = fresh('#define DMSH_KIND_BUFFER "buffer"\n#define DMSH_SIZE 8\n')
assert sample == [[('KIND_BUFFER', 'buffer'), ('SIZE', 8)], ['buffer']]
path = Path('header λ.h')
path.write_bytes(b'//\xff')
errors = [outcome(abi.load, arg) for arg in (path, 'absent.h', '.', 'bad\0name')]
print(digest([list(abi.VALUES.items()), sorted(abi.KINDS), sample, collisions, errors]))

breaks = ['\n','\r','\r\n','\v','\f','\x1c','\x1d','\x1e','\x85','\u2028','\u2029']
def trial(i):
    gap = (' ', '\t', ' \t ')[i % 3]
    edge = (' ', '\t', '\u2003', '\x1f')[i % 4]
    sep = breaks[i % len(breaks)]
    name = f'FIELD_{i}'
    number = (0, 1, i, (1<<64)-1, 1<<64, (1<<121)+i)[i % 6]
    define = '#define DMSH_' + name + gap
    lines = [' // prefix λ', '#pragma once', '', edge + define + str(number) + edge,
             f'#define DMSH_MASK_{i} 0x{number:024X}\t// mask',
             f'#define DMSH_KIND_{i} "test // {i} λ" // value',
             '#define DMSH_EMPTY ""']
    valid = sep.join(lines)
    bad = [define + token for token in ('01', '-1', '1u', '(1 + 2)', '"a\\b"', '0X5', '0x',
           '1//x', '1 /* x */', '1\t+ 3', '1.0', '"a" "b"', '0x2z', '', '５')]
    bad += ['#define DMSH_lower 1', '#define DMSH_0TEST 2', '#define DMSH_ 3',
            '#define  DMSH_TEST 4', '#define DMSH_V\u00a01', '#pragma once // bad',
            'enum { DMSH_X = 1 };', define + '0', '#define DMSH_EMPTY ""']
    invalid = sep.join(lines[:3]) if i % 25 == 24 else valid + sep + bad[i % len(bad)]
    arg = (path, str(path), os.fsencode(path))[i % 3]
    good, fail = outcome(abi.parse, valid, arg), outcome(abi.parse, invalid, arg)
    assert good[0] == (name, 'int', number) and fail[0] == 'ValueError', (good,fail)
    path.write_text(valid)
    loaded = outcome(abi.load, arg)
    assert loaded == good
    path.write_text(invalid)
    rejected = outcome(abi.load, arg)
    assert rejected == fail
    return [good,fail,loaded,rejected]

for i in range(288):
    print(digest(trial(i)))
if installed:
    assert calls == {'parse': 576, 'load': 580}, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} ABI header check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = String::from_utf8(output.stdout)?;
    ensure!(
        rows.lines().count() == 289,
        "Incomplete {mode} ABI header output"
    );
    Ok(rows)
}

#[test]
#[ignore = "requires setup and pinned shader tools"]
fn shader_abi() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Shader ABI output differs in row {i}");
    }
    println!(
        "Shader ABI import and 288 valid and malformed header pairs matched the pinned reader"
    );
    Ok(())
}
