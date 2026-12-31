//! Run the pinned and installed scheduler with a synthetic translator. The
//! test isolates the planning and dispatch blocks from the build's CLI.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, collections, json, os, re, shutil, sys, tempfile
import concurrent.futures as cf
import concurrent.futures.process
from pathlib import Path
from types import SimpleNamespace

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
source = (tools / 'dmsh_build.py').read_text()
installed = sys.argv[2] == 'installed'
if installed:
    sys.path.insert(0, str(tools))
    from dmsh_abi import _feo_shader as bridge
    calls = collections.Counter()
    def _feo_shader(port, action, **fields):
        assert port == 'batch'
        calls[action] += 1
        return bridge(port, action, **fields)
def block(start, stop):
    a = source.index(start)
    return compile(source[a:source.index(stop, a)], 'dmsh_build.py', 'exec')
ast.parse(source)
exec(block('def build_keys(', 'def partner_inputs('))
plan = block('NMISS', 'DONE = collections.Counter()')
dispatch = block('STAGE_RESETS =', 'def rt_finish(')

def rec_of(key):
    return 'synthetic', key

def job_for(key, name, record, directory):
    assert key == record and name == 'synthetic'
    prepared.append(key)
    return {'key': key, 'index': int(key, 16)}, b''

def spawn(args, *, capture_output, text):
    tool, path, directory = args
    assert capture_output and text and tool == XLATE and Path(path).parent == Path(directory)
    lane = [job['key'] for job in json.loads(Path(path).read_text())]
    lanes.append(lane)
    logs = ['noise', '[RED] not-a-key: ignored', '[RED] same: ' + lane[0]]
    for key in lane:
        if int(key,16) % 4 == 0:
            logs += ['[RED] ' + key + ': initial', '[RED] ' + key + ': ' + 'λ' * 170]
    return SimpleNamespace(stderr='\r\n'.join(logs) + '\u2028[RED] tail: ' + lane[-1])

def submit(batch, directory):
    submitted.append([batch, len(res)])
    assert Path(directory).is_dir()
    return batch
def results(fs):
    if reset:
        STORE.resets += 1
    return fs

XLATE = 'synthetic'
dmsh_pch = SimpleNamespace(spawn_run=spawn)
px = PROGRESS = None
for i in range(224):
    NJ = 1 + (i * 5) % 8
    BATCH = 4 * NJ
    rows = [f'{i*1000+j:016x}' for j in range((i*17)%91)]
    loc = {k: ('synthetic',) for k in reversed(rows)}
    PAIRS = {k: {rows[(j+2)%len(rows)], 'absent'} for j,k in enumerate(rows)
             if i % 11 == 1 or (i % 11 and j % 3 == 0)}
    keys = build_keys(set(rows[::4]) if i%3 == 1 else set(), loc, PAIRS)
    cache_hits = {k for j,k in enumerate(keys) if i%7 == 1 or (i%7 and j%3 == 0)}
    submitted, prepared, lanes = [], [], []
    jobs, c1s = {}, {}
    reset = i%17 == 3 and bool(keys)
    STORE = SimpleNamespace(resets=0)
    PRE_STATS = collections.Counter(hit=len(cache_hits))
    digests = dict.fromkeys(keys, 'expected')
    def restore_cache(key, digest):
        return int(key,16) % 2 == 1
    with tempfile.TemporaryDirectory() as w:
        exec(plan)
        try:
            exec(dispatch)
            assert not reset
        except SystemExit as error:
            assert reset and 'reset during' in str(error)
            if installed: assert not Path(w).exists()
            # Cleanup may race an already queued prefetch. Only the
            # committed batches are deterministic after cancellation.
            prepared.clear()
            lanes.clear()
            xerr.clear()
        if not reset:
            assert not list(Path(w).iterdir())
            for key in sorted(cache_hits)[:3]:
                assert restored(key, w) == (int(key,16) % 2 == 1)
        print(json.dumps([keys, NMISS, submitted, res, prepared, sorted(lanes), xerr, PRE_STATS],
                         sort_keys=True, ensure_ascii=False, separators=(',', ':')))
if installed:
    assert calls['select'] == calls['schedule'] == 224 and calls['errors'] > 200, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let home = tempfile::tempdir()?;
    let result = harness.command(home.path(), TRIALS, mode)?.output()?;
    ensure!(
        result.status.success(),
        "{mode} synthetic translation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_batch() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Incomplete shader scheduler comparison"
    );
    for (index, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(
            actual == expected,
            "Shader scheduling mismatch in trial {index}"
        );
    }
    Ok(())
}
