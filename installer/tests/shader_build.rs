//! Compare the pinned and installed builder on synthetic shader packages,
//! profile maps, pair tables and partial builds. No compiler is launched.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, json, mmap, os, re, sys, threading
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
installed = sys.argv[2] == 'installed'
if installed:
    sys.path.insert(0, str(tools))
    import dmsh_abi
    bridge = dmsh_abi._feo_shader
    calls = collections.Counter()
    def _feo_shader(stage, action, **fields):
        assert stage == 'build'
        calls[action] += 1
        return bridge(stage, action, **fields)
    dmsh_abi._feo_shader = _feo_shader

source = (tools / 'dmsh_build.py').read_text()
ast.parse(source)
def block(start, end):
    first = source.index(start)
    return compile(source[first:source.index(end, first)], 'dmsh_build.py', 'exec')
options = block("IOSOUT = os.environ.get('IOSOUT')", 'if IOSOUT:\n    sys.path.insert')
exec(block('def record_index(', 'def clone('))
exec(block('def rec_of(', 'def plan_rt('))
exec(block('def load_pairs(', 'PAIRS = load_pairs('))
parse_map = block('pc_of, loc, RT_KEYS =', 'def vertex_ab(')
select = block('if want: want = set(keys)', 'OLD_IMAGE = {}')
rt = (tools / 'dmsh_rt_compile.py').read_text()
exec(rt[rt.index('_RT_KEY ='):rt.index('\n', rt.index('_RT_KEY ='))])
exec(rt[rt.index('def is_rt_key('):rt.index('def index_document(')])
dmsh_rt_compile = SimpleNamespace(is_rt_key=is_rt_key)
shader_lib = SimpleNamespace(read_stamp=lambda target: {'inputs': stamps[target]})
def label_dir(label): return label if label in stamps else ''
SOURCE_ONLY = False
packs_lock = threading.Lock()
dm_dir = 'split λ/pkg'
folder = Path(dm_dir)
folder.mkdir(parents=True)
profile = Path('profile')
profile.mkdir()
game = SimpleNamespace(table=lambda table: profile / table)
MAP = str(profile / 'shader_map.tsv')

def write(path, text):
    if text is None: path.unlink(missing_ok=True)
    else: path.write_bytes(text.encode())

def compiler_options(i):
    env = {}
    if i%2: env['IOSOUT'] = 'alternate'
    if i%3: env['DMSH_IOS_PULL'] = str(i%3-1)
    choices = [None,'','  ', 'mac', 'ios', 'mac, ios', ',ios,mac,mac,', 'mac,Ω,extra',
               '\u2002mac\x1c', f'x{i},,mac']
    selected = choices[(i//2)%len(choices)]
    if selected is not None: env['DMSH_TARGETS'] = selected
    scope = dict(os=os,sys=sys,SOURCE_ONLY=bool(i%7==0),_feo_shader=globals().get('_feo_shader'))
    with patch.dict(os.environ,env,clear=True):
        try: exec(options,scope)
        except SystemExit as e: return str(e)
    return sorted(scope['TARGETS']),scope['IOSOUT'],scope['IOS_PULL']

def records(i, v, p):
    global packs, loc
    name = 'pack λ.bin'
    path = folder / name
    marker = b'BTCDBTCD'
    head = lambda k: marker + bytes.fromhex(k) + bytes(40)
    data = head(v) + bytes([i]) * (1 + i%29) + head(p) + b'fragment'
    if i%5 == 1: data += head(v) + b'latest'
    if i%5 == 2: data += marker + bytes(range(i%9))
    if i%5 == 3: data += marker + b'BTCD' + marker
    if i%17 == 7: data = head('0'*16) * 2
    if i%19 == 8: data = b''
    with path.open('wb') as f:
        if i < 32: f.seek((1<<20) - 16 + i)
        else: f.write(b'x' * (i%23))
        f.write(data)
    packs = {}
    # Deliberately incorrect ordinals. A lookup must use the key at +8.
    loc = {v:(name,1), p:(name,0), 'missing':(name,2)}
    result = []
    try:
        for k in loc:
            try:
                package, raw = rec_of(k)
                result.append((package,raw.hex()))
            except SystemExit as e: result.append(str(e))
        fd, index = packs[name]
        assert os.lseek(fd,0,os.SEEK_CUR) == 0
        assert all(isinstance(span,tuple) for span in index.values())
        return result, list(index.items())
    finally:
        for fd, _ in packs.values(): os.close(fd)

def tables(i, v, p, rt):
    nl = ['\n','\r\n','\r'][i%3]
    raw = ['dm_name\tn\tstage\tkey\tpc','short',f'ignored\t1\tvs\t{v}\tnonfile',
           f'pack λ.bin\t+1_2\tvs\t{v}\tfirst\textra', f'other.bin\t3\tps\t{p}\tpixel']
    if i%4: raw += [f'last.bin\t4\trt\t{v}\tsecond',f'rt.bin\t٣\traytracing\t{rt}\tthird']
    if i%13 == 5: raw += [f'bad.bin\tinvalid\tvs\t{v}\tbad']
    if i%17 == 8: raw = []
    write(Path(MAP), nl.join(raw) + (nl if i%2 else ''))
    conflicts = ['#\tcomment', 'dm_foo\tignored', 'short', f'{v}\told', 'absent\tunknown',
                 f'{p}\t', f'{v}\tfinal λ{i}\textra']
    write(Path(MAP+'.conflicts.tsv'), nl.join(conflicts) if i%7 else None)
    try: exec(parse_map,globals())
    except ValueError as e: return str(e)
    as_raw = lambda table: [(k,raw.hex()) for k,raw in table.items()]
    return list(pc_of.items()), list(loc.items()), sorted(RT_KEYS), as_raw(MAP_ROWS), as_raw(MAP_CONFLICT_ROWS)

def partners(i, v, p):
    for j, table in enumerate(('shader_pairs.tsv','pso_pairs.tsv')):
        sep = ['\t', '  ', '\u2002', '\x1e'][(i+j)%4]
        row = v + sep + p
        body = f'# header\r\n\n{row}\n{row}\r{v}\t{j}\n'
        if i%17 == 2: body += 'missing'
        if i%17 == 3: body += 'extra token here'
        if i%17 == 4: body += '  # indented'
        mode = (i//(4**j))%4
        write(profile / table, [None,body,'',None][mode])
        write(folder.parent / table, [None,'unused wrong data',body,body][mode])
    try: result = load_pairs(game,dm_dir)
    except ValueError as e: return str(e)
    assert result.default_factory is set
    return [(v,sorted(ps)) for v,ps in result.items()]

def targets(i, v, p, rt):
    global stamps, INPUTS, keys, want, RT_KEYS
    INPUTS = f'inputs{i}'
    stamps = {'mac': [None,'old',INPUTS][i%3]}
    if i%2: stamps['ios'] = [None,INPUTS,'old'][i%3]
    RT_KEYS = {rt} if i%5 else set()
    want = [set(),{v},{rt},{p,rt}][(i//2)%4]
    keys = sorted(want or {v,p,rt})
    consume = [v,p,rt,'rt_library','rt_library_01abef2345','rt_library_bad']
    exec(select,globals())
    return keys, sorted(want), BUILD_RT, [[owned_output(t,k) for k in consume] for t in stamps]

for i in range(256):
    v, p, rt = [f'{3*i+n+1:016x}' for n in range(3)]
    row = [records(i,v,p), tables(i,v,p,rt), partners(i,v,p), targets(i,v,p,rt), compiler_options(i)]
    print(json.dumps(row, separators=(',',':')))
if installed:
    assert calls == dict(records=256,map=256,pairs=256,ownership=256,targets=256), calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let output = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} shader build input probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_build() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 256 && actual.lines().count() == 256,
        "Incomplete shader build comparison"
    );
    for (i, (a, b)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(a == b, "Shader build input mismatch in trial {i}");
    }
    Ok(())
}
