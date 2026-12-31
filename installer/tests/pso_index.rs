//! A new lookup writer invalidates the published .keys and the quick run,
//! while the compiler can still reuse its original untrimmed batch.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import contextlib, io, json, os, struct, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

root = Path(sys.argv[1])
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'
def audit(event, args):
    if event == 'subprocess.Popen':
        assert Path(args[0]) == root / 'dm/mac/feo-pack', args[0]
sys.addaudithook(audit)

# One synthetic function with no constants. Only the public tables are read.
header = bytearray(88)
header[:4] = b'MTLB'
name = b'NAME\x06\0main0\0ENDT'
names = struct.pack('<II', 1, len(name) + 4) + name
meta = struct.pack('<I', 4) + b'ENDT'
struct.pack_into('<4Q', header, 24, 88, len(names), 88 + len(names), len(meta))
image = Path.cwd() / 'b-example.img'
p.shader_lib.write({'one_b.metallib': bytes(header) + names + meta,
                    'one_b.json': b'{"chain":"example","entry":"main0"}'}, str(image))
pairs = Path('pairs.tsv')
pairs.write_text('one\tone\n')
options = SimpleNamespace(msl=image, gpu='trial', script_only=False, batch_size=5, os_min='26.1',
                          pairs=[str(pairs)], shader_map=[], manifest=[], depth='gl', platform='macos',
                          no_compute=True, prewarm_host='', part_pipelines=0)
work, out = Path.cwd()/'work', Path.cwd()/'out'

# Keep the installed driver untouched. The quick run hashes loaded files,
# including the generated script containing the index writer's revision.
source = Path(p.__file__).read_text()
original = p._FEO_INDEX
assert len(original) == 64 and original in source
shadow = Path.cwd() / 'mock/dm/gfx/tools/pso_offline.py'
shadow.parent.mkdir(parents=True)
abi = shadow.parent / 'abi.h'
abi.write_bytes(Path(p.abi.HEADER).read_bytes())
run_key = p.run_key
def quick(*args, **kwargs):
    with patch.object(p, '__file__', str(shadow)), patch.object(p.abi, 'HEADER', str(abi)):
        return run_key(*args, **kwargs)
p.run_key = quick

# A fake compiler produces one stable piece. Simulate an evolving index
# format by emitting a distinct lookup value through the real Rust writer.
os.environ['DM_PSO_ARCH_TRIM'] = '0'
p.tool_version = lambda platform: 'synthetic'
calls = []
def compile_piece(lib, bases, computes, script, part, *args, **kwargs):
    assert len(bases) == 1 and not computes
    calls.append('compile')
    part.write_bytes(b'archive')
    return [], []
def write_index(path, *args, **kwargs):
    calls.append('index')
    p.write_keys3(path, [int(p._FEO_INDEX, 16)])
p.compile_isolating = compile_piece
p._feo_archive_index = write_index

# A helper edit changes the quick signature only. A writer edit must also
# republish the index. Repeat each case to verify the next run is a hit.
previous = None
with patch.object(p, 'plan', wraps=p.plan) as plan:
    for version, helper, expected in [
        (1, 0, ['compile', 'index']),
        (1, 1, []),
        (2, 1, ['index']),
        (2, 2, []),
    ]:
        p._FEO_INDEX = f'{version:064x}'
        shadow.write_text(source.replace(original, p._FEO_INDEX) + f'\n# helper {helper}\n')
        for repeat in (False, True):
            case = version, helper, repeat
            calls.clear()
            plan.reset_mock()
            with contextlib.redirect_stdout(io.StringIO()):
                assert p.build(options, image, out, work, None) == 0, case
            current = json.loads((work/'run.key').read_text())['key']
            assert (current == previous) == repeat, case
            assert plan.call_count == int(not repeat), case
            assert calls == ([] if repeat else expected), (case, calls)
            index = (out/'applegpu_trial.keys').read_bytes()
            assert index == b'DMPSOIX3' + struct.pack('<IIQ', 1, 1, version), case
            assert (out/'applegpu_trial.mtl4a').read_bytes() == b'archive', case
            previous = current
"#;

#[test]
#[ignore = "requires the installed Mac Metal pipeline driver"]
fn pso_index_revision() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    let result = harness.command(work.path(), PROBE, "installed")?.output()?;
    ensure!(
        result.status.success(),
        "Metal index reuse failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}
