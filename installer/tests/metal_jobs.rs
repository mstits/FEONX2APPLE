//! Compare the entire prewarm cache and publication tree, ordered compiler
//! inputs, omitted entries and reuse decisions without invoking the Metal SDK.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, io, json, os, random, sys, tempfile
from pathlib import Path
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'
os.environ['DM_PSO_ARCH_TRIM'] = '0'
calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        if args[1][1:] == ['pso-records']: return
        assert args[1][1:] == ['metal-jobs']
        calls += 1
sys.addaudithook(audit)

def hashed(value):
    return hashlib.sha256(json.dumps(value, separators=(',', ':')).encode()).hexdigest()

def trial(n, directory):
    rng = random.Random(12921+n)
    case = n % 32
    export, out, work = [directory / d for d in ('export', 'out', 'work')]
    for d in (export, out, work): d.mkdir()
    targets = ['applegpu_fake', 'applegpu_other'][:2 if case in (17,18,28) else 1]
    platform = 'ios' if case == 19 else 'macos'
    size = rng.choice([10,11,19,20,25])
    if case == 20: size = 0
    if case == 21: size = 1
    if n in (30,62): size = 256
    count = (size or 12) * rng.choice([1,2,3]) + rng.randrange(5)
    if n in (30,62): count = 1300
    libs = [dict(label=f'ab{i:02x}', path=f'test {n}/λ {i}.metallib', extra=i) for i in range(6)]
    functions = [dict(label=f'fn{i}', name=f'main{i}', library=f'lib:ab{i%6:02x}') for i in range(11)]
    specs = [dict(label='specA', function_descriptor='fnd:fn0', values=[True, 5e-7, -0.0]),
             dict(label='specB', function_descriptor='fnd:specA', values=['💥', 1<<71]),
             dict(label='specC', function_descriptor='fnd:fn4')]
    refs = ['fnd:specA','fnd:specB','specC','fn3','fnd:fn2','fnd:fn8','fnd:missing','']
    entries = []
    for i in range(count):
        desc = dict(label=f'trial-{n}-🧪-{i}', nested={'z': [None, 1e-9, False], 'a': 'line\n\x7f'})
        for field in rng.sample(p.PIPELINE_FN_FIELDS, rng.randrange(1,7)):
            desc[field] = rng.choice(refs)
        entries.append(dict(kind=rng.choice(p.PIPELINE_KINDS), key=f'{(1<<64)-1-i:016X}', desc=desc,
                            sparse_fallback_key=f'{i+1:016x}'))
    doc = dict(pipelines=entries, libraries=libs, function_descriptors=dict(
        library_function_descriptors=functions, specialized_function_descriptors=specs))
    if case == 22: entries[1]['key'] = entries[0]['key']
    if case == 23: entries[2].pop('key')
    if case == 24: entries[2]['key'] = '0'
    if case == 21: entries.append(dict(entries[0], key='ABC'))
    toolchain = f'compiler {n} λ\n🧪'
    trace, result, identities = [], [], {}
    def compile(config, batch, dst, folder, arch, platform, osmin, lib_dir, sparse_out):
        trace.append((arch, hashed(config), [e.get('key') for e in batch]))
        if case == 28 and arch == targets[0]: raise p.PrewarmFailed('synthetic compiler failure')
        dst.write_bytes(('synthetic-' + hashed(config)).encode())
        if case == 25: sparse_out.add((0, batch[0]['kind']))
        return [(0, batch[0]['kind'], 'omitted')] if case == 26 else []
    p.compile_prewarm_batch = compile
    def run():
        before = calls
        (export / 'prewarm_export.json').write_text(json.dumps(doc))
        with contextlib.redirect_stdout(io.StringIO()):
            files, failed = p.prewarm_compile(export, out, targets, platform, '27.0', toolchain, work, directory, size)
        assert calls - before == int(installed), (n, calls, before)
        contents = []
        for folder in (out,work):
            for path in sorted(folder.rglob('*')):
                if path.is_file():
                    rel = str(path.relative_to(directory))
                    identity = path.stat().st_ino, path.stat().st_mtime_ns
                    contents.append((rel, hashlib.sha256(path.read_bytes()).hexdigest(), identities.get(rel) == identity))
                    identities[rel] = identity
        result.append(([str(f.relative_to(directory)) for group in files.values() for f in group],
                       failed, list(trace), contents))
        trace.clear()
    if installed and n == 0:
        saved = entries[-1]['key']
        for invalid in ('0x+1', '0X+2', '++3', '0x', '10000000000000000'):
            entries[-1]['key'] = invalid
            try: run()
            except p.PrewarmFailed as e: assert 'Invalid Metal pipeline key' in str(e), str(e)
            else: raise AssertionError(invalid)
            assert not trace and not result
            assert not any(f.is_file() for d in (out, work) for f in d.rglob('*'))
        entries[-1]['key'] = saved
    if n < 12:
        cfg = p.prewarm_batch_script(*p.prewarm_maps(doc), entries[:3])
        result.append((cfg, p.prewarm_batch_key(cfg, targets[0], platform, '27.0', toolchain)))
    run()
    folder = work / 'prewarm' / targets[0]
    members = folder / 'batch-00.members'
    index = folder / 'batch-00.keys'
    if case in (1,2,3,4,5,6,7,8,9,10,11,12,17,19,20,25,26,27,28,29,30,31):
        entries.pop(0)
    if case == 2: entries[0]['desc']['label'] += '-changed'
    if case == 3: entries.pop(0)
    if case == 4: functions[0]['name'] = 'replacement'
    if case == 5: members.write_bytes(members.read_bytes()[:-1] + bytes([members.read_bytes()[-1] ^ 1]))
    if case == 6: members.unlink()
    if case in (7,8,9,10):
        stem = folder / members.read_bytes()[32:44].hex()
        if case == 7: stem.with_suffix('.sparse').touch()
        if case == 8: stem.with_suffix('.failed').write_text('legacy failure')
        if case == 9: stem.with_suffix('.key').write_text('wrong hash')
        if case == 10: stem.with_suffix('.mtl4a').write_bytes(b'')
    if case == 11: toolchain += ' v2'
    if case == 12: libs[0]['path'] += '.moved'
    if case == 13: rng.shuffle(entries)
    if case == 14:
        for i,e in enumerate(entries): e['key'] = f'{i+1000:x}'
    if case == 15: index.write_bytes(b'truncated')
    if case == 16:
        for f in folder.glob('batch-*.keys'): f.unlink()
        entries.reverse()
    if case == 18: targets.reverse()
    if case == 27:
        for i in range(size+1):
            entries.insert(0,dict(entries[-1], key=f'{i+1:x}', desc=dict(entries[-1]['desc'], label=f'new{i}')))
    if case == 29: index.write_bytes(index.read_bytes()[:16] + b'\0'*8*size)
    if case == 30: specs[0]['values'][1] = 0.5
    if case == 31: entries.reverse()
    if n < 32:
        target = (targets[0], platform, '27.0', toolchain) if len(targets) == 1 and size and platform == 'macos' else None
        batches = p.prewarm_batches(entries, size or len(entries), out, targets, work / 'prewarm', p.prewarm_maps(doc), target)
        result.append([(hashed(batch), sub[0] if sub else None) for batch, sub in batches])
    run()
    if n % 4 == 0 or case == 27: run()
    return hashed(result)

for n in range(224):
    with tempfile.TemporaryDirectory(dir='.') as directory:
        print(trial(n, Path(directory)))
"#;

#[test]
#[ignore = "requires setup and pinned Metal builder"]
fn metal_jobs() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let trials = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode} Metal jobs failed after {} trials: {}",
            result.stdout.iter().filter(|&&b| b == b'\n').count(),
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    };
    let reference = trials("reference")?;
    let installed = trials("installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Missing Metal job trials"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        ensure!(a == b, "Divergent Metal prewarm output at trial {i}");
    }
    println!("224 synthetic Metal prewarm cache and publication trials matched");
    Ok(())
}
